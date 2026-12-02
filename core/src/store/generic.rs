// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2019, Valerian Saliou <valerian@valeriansaliou.name>
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

use core::cmp::Eq;
use core::hash::Hash;
use crossbeam_utils::sync::ShardedLock;
use hashbrown::HashMap;
use std::fmt::Display;
use std::sync::{Arc, RwLock, RwLockWriteGuard};
use std::time::Instant;

use crate::Context as _;
use crate::store::{Bucket, StoreItemPart};

#[allow(
    drop_bounds,
    reason = "We should implement a `StoreGuard` type or whatever, but this is good enough. \
        We just want rustc to complain if we forget to implement flush on drop for a store."
)]
pub(super) trait GenericStore: Drop {
    fn kind() -> &'static str;

    fn ref_last_used(&self) -> &RwLock<Instant>;
}

pub(super) trait GenericStorePool:
    std::ops::Deref<
        Target = RwLock<
            HashMap<Self::StoreId, Arc<ShardedLock<Option<Self::Store>>>, Self::HashBuilder>,
        >,
    >
{
    type StoreId: Hash + Eq;
    type Store: GenericStore;
    type HashBuilder: std::hash::BuildHasher;

    fn kind() -> &'static str {
        Self::Store::kind()
    }

    fn consider_inactive_after_secs(&self) -> u64;

    fn access_lock(&self) -> &RwLock<()>;

    fn proceed_erase_collection(&self, collection: StoreItemPart) -> Result<u32, crate::Error>;

    fn proceed_erase_bucket(
        &self,
        collection: StoreItemPart,
        bucket: Bucket,
    ) -> Result<u32, crate::Error>;
}

pub struct LockedStore<Store>(Arc<ShardedLock<Option<Store>>>);

impl<Store> LockedStore<Store> {
    pub fn new(store: Arc<ShardedLock<Option<Store>>>) -> Self {
        Self(store)
    }

    #[track_caller]
    pub fn read<'a>(&'a self) -> Result<UnwrappedReadGuard<'a, Store>, crate::Error> {
        match UnwrappedReadGuard::new(&self.0) {
            Some(guard) => Ok(guard),
            None => Err(crate::Error::from(crate::error::warning!(
                "Pool entries should be deleted at the same time as stores are nulled out"
            ))),
        }
    }

    #[track_caller]
    pub fn write<'a>(&'a self) -> Result<UnwrappedWriteGuard<'a, Store>, crate::Error> {
        match UnwrappedWriteGuard::new(&self.0) {
            Some(guard) => Ok(guard),
            None => Err(crate::Error::from(crate::error::warning!(
                "Pool entries should be deleted at the same time as stores are nulled out"
            ))),
        }
    }
}

pub struct UnwrappedReadGuard<'a, T>(crossbeam_utils::sync::ShardedLockReadGuard<'a, Option<T>>);

impl<'a, T> UnwrappedReadGuard<'a, T> {
    pub fn new(lock: &'a ShardedLock<Option<T>>) -> Option<Self> {
        // TODO: Log / record stat if acquiring this lock took a long time.
        let guard = lock.read().unwrap();
        guard.is_some().then(|| Self(guard))
    }
}

impl<T> std::ops::Deref for UnwrappedReadGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // Invariant: checked `Some` in `new`, and the read guard prevents writes.
        self.0.as_ref().unwrap()
    }
}

pub struct UnwrappedWriteGuard<'a, T>(crossbeam_utils::sync::ShardedLockWriteGuard<'a, Option<T>>);

impl<'a, T> UnwrappedWriteGuard<'a, T> {
    pub fn new(lock: &'a ShardedLock<Option<T>>) -> Option<Self> {
        // TODO: Log / record stat if acquiring this lock took a long time.
        let guard = lock.write().unwrap();
        guard.is_some().then(|| Self(guard))
    }
}

impl<T> std::ops::Deref for UnwrappedWriteGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // Invariant: checked `Some` in `new`, and the write guard prevents writes.
        self.0.as_ref().unwrap()
    }
}

impl<T> std::ops::DerefMut for UnwrappedWriteGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // Invariant: checked `Some` in `new`, and the write guard prevents writes.
        self.0.as_mut().unwrap()
    }
}

pub(super) trait StoreGenericPoolExt: GenericStorePool {
    fn proceed_acquire_cache(
        locked_store: &Arc<ShardedLock<Option<Self::Store>>>,
    ) -> Option<LockedStore<Self::Store>>
    where
        Self::StoreId: Display,
    {
        tracing::debug!("Store acquired from pool");

        let res = LockedStore(Arc::clone(&locked_store));

        match res.read() {
            Ok(store) => {
                // Bump store last used date (avoids early janitor eviction)
                *store.ref_last_used().write().unwrap() = Instant::now();

                drop(store);
            }
            Err(error) => {
                crate::log!(error);
                return None;
            }
        }

        Some(res)
    }

    #[allow(clippy::type_complexity, reason = "We can’t avoid it")]
    fn proceed_acquire_open<'a, 'b>(
        &'a self,
        build: impl FnOnce(&'a Self, &Self::StoreId) -> Result<Self::Store, crate::Error>,
        vacant_entry: hashbrown::hash_map::VacantEntry<
            'b,
            Self::StoreId,
            Arc<ShardedLock<Option<Self::Store>>>,
        >,
    ) -> Result<LockedStore<Self::Store>, crate::Error>
    where
        Self::StoreId: Display + Clone,
    {
        let store = build(self, vacant_entry.key()).context("Failed opening store")?;

        tracing::debug!("Opened and cached store");

        let locked_store = vacant_entry.insert(Arc::new(ShardedLock::new(Some(store))));

        Ok(LockedStore(Arc::clone(&locked_store)))
    }

    #[tracing::instrument(
        level = "debug",
        skip_all, fields(store = %Self::kind()),
    )]
    fn proceed_janitor(&self, filter: impl Fn(&Self::StoreId) -> bool)
    where
        Self::StoreId: Display + Clone,
    {
        tracing::debug!("Scanning for stores to janitor…");

        // Acquire access lock (in blocking write mode), and reference it in context
        // Notice: this prevents store to be acquired from any context
        let _access = self.access_lock().write().unwrap();

        let mut removal_register: Vec<Self::StoreId> = Vec::new();

        let store_pool_read = self.read().unwrap();

        'stores: for (store_id, locked_store) in
            store_pool_read.iter().filter(|(key, _)| filter(key))
        {
            let store_guard = locked_store.read().unwrap();

            let Some(store) = store_guard.as_ref() else {
                continue 'stores;
            };

            let last_used_elapsed = store.ref_last_used().read().unwrap().elapsed();

            if last_used_elapsed.as_secs() >= self.consider_inactive_after_secs() {
                tracing::trace!(
                    %store_id,
                    "Found expired store; elapsed time: {last_used_elapsed:.1?}",
                );

                // Notice: the bucket value needs to be cloned, as we cannot reference as value \
                //   that will outlive referenced value once we remove it from its owner set.
                removal_register.push(store_id.clone());
            } else {
                tracing::trace!(
                    %store_id,
                    "Found non-expired store; elapsed time: {last_used_elapsed:.1?}",
                );
            }
        }

        let store_pool_read = if removal_register.is_empty() {
            store_pool_read
        } else {
            drop(store_pool_read);

            let mut store_pool_write = self.write().unwrap();

            for store_id in removal_register.iter() {
                store_pool_write.remove(store_id);
            }

            RwLockWriteGuard::downgrade(store_pool_write)
        };

        tracing::debug!(
            "Done scanning for stores to janitor, expired {} items, now has {} items",
            removal_register.len(),
            store_pool_read.len(),
        );
    }

    fn dispatch_erase(
        &self,
        collection: StoreItemPart,
        bucket: Option<Bucket>,
    ) -> Result<u32, crate::Error> {
        if let Some(bucket) = bucket {
            self.proceed_erase_bucket(collection, bucket)
        } else {
            self.proceed_erase_collection(collection)
        }
    }
}

impl<Pool: GenericStorePool> StoreGenericPoolExt for Pool {}

#[inline]
pub(super) fn u32_from_hex(hex: &str) -> Result<u32, std::io::Error> {
    u32::from_str_radix(hex, 16).map_err(std::io::Error::other)
}
