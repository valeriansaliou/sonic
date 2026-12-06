// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2019, Valerian Saliou <valerian@valeriansaliou.name>
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::Instant;
use std::{fmt, fs};

use crossbeam_utils::sync::ShardedLock;
use hashbrown::{DefaultHashBuilder, HashMap};

use crate::Context as _;
use crate::DynamicConfig;
use crate::store::generic::*;
use crate::store::rocksdb::{
    GenericRocksDbStore, GenericRocksDbStorePub, RocksDbWriteOptionsBuilder,
};
use crate::store::types::*;

// MARK: - Store pool

pub type KvStoreId = CollectionHash;

// NOTE: This type cannot be generic over a lifetime as spawning threads would
//   force it to be `'static`.
pub struct GenericKvStorePool<Store: GenericRocksDbStorePub> {
    // NOTE:
    //   - The `RwLock` is there to provide inner mutability, for cases where
    //     the pool is wrapped in a `Arc`.
    //   - The `Arc` unties a store’s lifetime with the pool’s. This way,
    //     manipulating another key (e.g. opening/closing a store) doesn’t have
    //     to wait for all readers to finish (could introduce long delays).
    //   - The `ShardedLock` allows `close` to wait until all other store
    //     references are dropped, without looping on `Arc::try_unwrap` using an
    //     arbitrary wait duration.
    //   - The final `Option` prevents race conditions in `close`. Without it,
    //     there would always be a risk of undefined behavior (because of `Arc`).
    pool: RwLock<HashMap<KvStoreId, Arc<ShardedLock<Option<Store>>>>>,
    pub(super) kv_store_config: Arc<crate::config::KvStoreConfig>,
    pub(crate) dynamic_configs: RwLock<HashMap<KvStoreId, Arc<dyn DynamicConfig>>>,
    pub(super) store_access_lock: RwLock<()>,
    store_acquire_lock: Mutex<()>,
    store_flush_lock: Mutex<()>,
    pub stats: Arc<Store::PoolStats>,
}

impl<Store: GenericRocksDbStorePub> GenericKvStorePool<Store> {
    pub fn new(kv_store_config: Arc<crate::config::KvStoreConfig>) -> Self {
        Self {
            pool: Default::default(),
            kv_store_config,
            dynamic_configs: Default::default(),
            store_access_lock: Default::default(),
            store_acquire_lock: Default::default(),
            store_flush_lock: Default::default(),
            stats: Arc::default(),
        }
    }

    pub fn count(&self) -> usize {
        self.pool.read().unwrap().len()
    }

    pub fn lock_read_access<'a>(&'a self) -> RwLockReadGuard<'a, ()> {
        self.store_access_lock.read().unwrap()
    }

    pub fn lock_write_access<'a>(&'a self) -> RwLockWriteGuard<'a, ()> {
        self.store_access_lock.write().unwrap()
    }
}

impl<Store: GenericRocksDbStore> GenericStorePool for GenericKvStorePool<Store> {
    type StoreId = KvStoreId;
    type Store = Store;
    type HashBuilder = DefaultHashBuilder;

    fn consider_inactive_after_secs(&self) -> u64 {
        self.kv_store_config.pool.inactive_after
    }

    fn access_lock(&self) -> &RwLock<()> {
        &self.store_access_lock
    }

    fn proceed_erase_collection(&self, collection: StoreItemPart) -> Result<u32, crate::Error> {
        self.erase_collection(collection, None)
    }

    #[tracing::instrument(
        level = "debug",
        skip_all, fields(store = %Self::kind(), ?collection, ?bucket),
    )]
    fn proceed_erase_bucket(
        &self,
        collection: StoreItemPart,
        bucket: Bucket,
    ) -> Result<u32, crate::Error> {
        let kv_store = (self.acquire(false, collection, None))
            .context("Failed opening store for bucket erasure")?;

        let Some(locked_store) = kv_store else {
            tracing::debug!("Store does not exist, consider bucket already erased");
            return Ok(0);
        };

        let kv_store = locked_store.read()?;

        // Important: acquire bucket store write lock
        let _write_guard = kv_store.lock().write().unwrap();

        tracing::trace!("Store exists, erasing bucket");

        // Notice: we cannot use the provided KV bucket erasure helper there, as \
        //   erasing a bucket requires a database lock, which would incur a dead-lock, \
        //   thus we need to perform the erasure from there.
        let n = kv_store.batch_erase_bucket(&bucket)?;

        tracing::debug!("Bucket erased successfully");

        Ok(n)
    }
}

#[allow(private_bounds)]
impl<Store: GenericRocksDbStore> GenericKvStorePool<Store> {
    // TODO(refactor): Replace `create_if_missing` and `override_options` by a
    //   struct. I(@RemiBardon) had suggested adding `bypass_cache: bool` before,
    //   but I don’t remember why.
    // TODO(refactor): Make an Entry-style API instead of passing `create_if_missing`.
    #[allow(clippy::type_complexity, reason = "We can’t really avoid it")]
    #[tracing::instrument(
        level = "debug",
        skip_all, fields(store = %Self::kind(), store_id = tracing::field::Empty),
    )]
    pub fn acquire<'a>(
        &'a self,
        create_if_missing: bool,
        collection: StoreItemPart,
        write_guard: Option<
            &mut RwLockWriteGuard<'a, HashMap<KvStoreId, Arc<ShardedLock<Option<Store>>>>>,
        >,
    ) -> Result<Option<LockedStore<Store>>, crate::Error> {
        use hashbrown::hash_map::Entry;

        let store_id = KvStoreId::from_part(collection);

        tracing::Span::current().record("store_id", tracing::field::display(&store_id));

        // Freeze acquire lock, and reference it in context
        // Notice: this prevents two databases on the same collection to be opened at the same time.
        let _acquire = self.store_acquire_lock.lock().unwrap();

        // Return cached value if store is already open.
        let vacant_entry = match write_guard {
            Some(store_pool_write) => match store_pool_write.entry(store_id) {
                Entry::Occupied(entry) => {
                    return Ok(Self::proceed_acquire_cache(entry.get()));
                }
                Entry::Vacant(entry) => Some(entry),
            },
            None => {
                let store_pool_read = self.pool.read().unwrap();

                if let Some(store_kv) = store_pool_read.get(&store_id) {
                    return Ok(Self::proceed_acquire_cache(store_kv));
                }

                None
            }
        };

        tracing::trace!("Store not in pool");

        // Check if can open database?
        let can_open_db = create_if_missing || self.kv_store_config.store_path(&store_id).exists();

        // Do not create a new KV database file tree if the database does not
        // exist yet on disk and we are just looking to read data from it.
        if !can_open_db {
            return Ok(None);
        }

        let open = |entry| {
            match entry {
                Entry::Occupied(entry) => Ok(Self::proceed_acquire_cache(entry.get())),
                Entry::Vacant(entry) => {
                    tracing::trace!("Opening store…");

                    // Open KV database.
                    self.proceed_acquire_open(|pool, store_id| pool.build(store_id), entry)
                        .map(Some)
                }
            }
        };

        match vacant_entry {
            Some(vacant_entry) => open(Entry::Vacant(vacant_entry)),
            // NOTE: Someone might have inserted an entry concurrently,
            //   we must check again using a write lock.
            None => open(self.pool.write().unwrap().entry(store_id)),
        }
    }

    #[tracing::instrument(
        level = "trace",
        skip_all, fields(store = %Self::kind(), %store_id),
    )]
    fn build(&self, store_id: &KvStoreId) -> Result<Store, crate::Error> {
        let dyn_confs = self.dynamic_configs.read().unwrap();
        let dyn_conf_opt = dyn_confs.get(store_id).map(Arc::as_ref);

        let db = Store::open(store_id, &self.kv_store_config, dyn_conf_opt)
            .context("Failed opening store")?;

        let mut write_options_builder =
            RocksDbWriteOptionsBuilder::new(&self.kv_store_config.database);

        if let Some(dyn_conf) = dyn_conf_opt {
            dyn_conf.update_write_options_builder(&mut write_options_builder);
        }

        Ok(Store::new(
            db,
            write_options_builder,
            Arc::clone(&self.stats),
        ))
    }

    #[allow(clippy::type_complexity, reason = "We can’t really avoid it")]
    pub fn close<'a>(
        &'a self,
        store_id: KvStoreId,
        write_guard: Option<
            &mut RwLockWriteGuard<'a, HashMap<KvStoreId, Arc<ShardedLock<Option<Store>>>>>,
        >,
    ) {
        tracing::debug!("Closing {} store {store_id}", Self::kind());

        let store_pool_write = match write_guard {
            Some(guard) => guard,
            None => &mut self.pool.write().unwrap(),
        };

        if let Some(arc_locked_store) = store_pool_write.remove(&store_id) {
            match Arc::try_unwrap(arc_locked_store) {
                // No other code is currently using the store. Drop the whole lock.
                Ok(locked_store) => drop(locked_store),

                // Some code is currently using the store. Wait for exclusive access then drop the store.
                Err(locked_store) => {
                    let mut guard = locked_store.write().unwrap();

                    if let Some(store) = guard.take() {
                        drop(store);
                    }

                    // NOTE: We can’t assume anything about the lock itself, as
                    //   it might still be referenced somewhere without the store
                    //   being explicitly accessed yet. Just let it die normally.
                }
            }
        }
    }

    // NOTE: This wrapper makes `janitor` public, while `proceed_janitor` comes
    //   from a private trait.
    pub fn janitor(&self, filter: impl Fn(&KvStoreId) -> bool) {
        self.proceed_janitor(filter)
    }

    #[tracing::instrument(
        level = "info",
        skip_all, fields(store = %Self::kind()),
    )]
    pub fn flush(&self, force: bool, filter: impl Fn(&KvStoreId) -> bool) {
        let kind = Self::kind();

        tracing::trace!("Scanning for {kind} stores to flush to disk");

        // Acquire flush lock, and reference it in context
        // Notice: this prevents two flush operations to be executed at the same time.
        let _flush = self.store_flush_lock.lock().unwrap();

        // Step 1: List keys to be flushed
        let mut keys_flush: Vec<KvStoreId> = Vec::new();

        let store_pool_read = self.pool.read().unwrap();

        'stores: for (store_id, locked_store) in store_pool_read.iter().filter(|(k, _)| filter(k)) {
            let store_guard = locked_store.read().unwrap();

            let Some(store) = store_guard.as_ref() else {
                continue 'stores;
            };

            let not_flushed_for = store.last_flushed().read().unwrap().elapsed();

            if force
                || (self.kv_store_config.database.flush_after)
                    .is_some_and(|n| not_flushed_for.as_secs() >= n)
            {
                tracing::debug!(
                    "{kind} store {store_id} not flushed for {not_flushed_for:.1?}, may flush"
                );

                keys_flush.push(*store_id);
            } else {
                tracing::trace!(
                    "{kind} store {store_id} not flushed for {not_flushed_for:.1?}, no flush"
                );
            }
        }

        // Early release lock.
        drop(store_pool_read);

        // Exit trap: Nothing to flush yet? Abort there.
        if keys_flush.is_empty() {
            tracing::trace!("No {kind} store needs to be flushed at the moment");

            return;
        }

        // Step 2: Flush KVs, one-by-one (sequential locking; this avoids global locks)
        let mut count_flushed = 0;

        'stores: for store_id in keys_flush.iter() {
            let pool_guard = self.pool.read().unwrap();

            if let Some(locked_store) = pool_guard.get(store_id) {
                tracing::trace!("Store {store_id} flush started");

                let store_guard = locked_store.read().unwrap();

                let Some(store) = store_guard.as_ref() else {
                    continue 'stores;
                };

                if let Err(error) = store.flush() {
                    crate::log!(error.context(format!("Store {store_id} flush failed")));
                } else {
                    count_flushed += 1;

                    tracing::debug!("Store {store_id} flush complete");
                }

                // Bump 'last flushed' time
                *store.last_flushed().write().unwrap() = Instant::now();
            }

            // Early release the lock.
            drop(pool_guard);

            // Give a bit of time to other threads before continuing
            std::thread::yield_now();
        }

        tracing::info!("Flushed {count_flushed} store(s) to disk");
    }

    #[tracing::instrument(
        level = "info",
        skip_all, fields(store = %Self::kind()),
    )]
    pub fn compact(
        &self,
        collections_opt: Option<&[StoreItemPart]>,
    ) -> Result<(), Vec<(KvStoreId, crate::Error)>> {
        match collections_opt {
            Some(collections) => tracing::debug!("Compacting {collections:?}…"),
            None => tracing::debug!("Compacting all collections…"),
        }

        let store_ids: Vec<KvStoreId> = match collections_opt {
            Some(collections) => collections
                .iter()
                .map(|&c| KvStoreId::from_part(c))
                .collect(),
            None => {
                let pool_guard = self.pool.read().unwrap();

                let store_ids = pool_guard.keys().map(KvStoreId::to_owned).collect();

                drop(pool_guard);

                store_ids
            }
        };

        let mut errors = Vec::new();

        'stores: for store_id in store_ids.iter() {
            let pool_guard = self.pool.write().unwrap();

            let Some(locked_store) = pool_guard.get(store_id).map(Arc::clone) else {
                tracing::warn!("Cannot compact {store_id}: no open connection");
                continue;
            };

            // Early release the lock.
            drop(pool_guard);

            let store_guard = locked_store.read().unwrap();

            let Some(store) = store_guard.as_ref() else {
                continue 'stores;
            };

            // store.dump_levels();

            // Compact whole range of keys (we can hardly predict the range here).
            store.database().compact_range::<&[u8], &[u8]>(None, None);

            let wait_opts = rocksdb::WaitForCompactOptions::default();

            if let Err(error) = store.database().wait_for_compact(&wait_opts) {
                errors.push((*store_id, error.into()));
            }

            // store.dump_levels();

            // Give a bit of time to other threads before continuing
            // PERF: Compactions can take a very long time, and collections are
            //   likely to be very few, so it’s better to yield between runs.
            std::thread::yield_now();
        }

        tracing::info!("Done compacting {store_ids:?}");

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    pub fn erase(
        &self,
        collection: StoreItemPart,
        bucket: Option<Bucket>,
    ) -> Result<u32, crate::Error> {
        self.dispatch_erase(collection, bucket)
            .context("KV erasure failed")
    }

    #[allow(clippy::type_complexity, reason = "We can’t really avoid it")]
    #[tracing::instrument(
        level = "debug",
        skip_all, fields(store = %Self::kind(), ?collection, collection_path = tracing::field::Empty),
    )]
    pub fn erase_collection<'a>(
        &'a self,
        collection: StoreItemPart,
        write_guard: Option<
            &mut RwLockWriteGuard<'a, HashMap<KvStoreId, Arc<ShardedLock<Option<Store>>>>>,
        >,
    ) -> Result<u32, crate::Error> {
        let store_id = KvStoreId::from_part(collection);
        let collection_path = self.kv_store_config.store_path(&store_id);

        tracing::Span::current().record("collection_path", tracing::field::debug(&collection_path));

        // Force a KV store close
        self.close(store_id, write_guard);

        if !collection_path.exists() {
            tracing::debug!("Store does not exist, consider collection already erased");
            return Ok(0);
        }

        tracing::trace!("Store exists, erasing collection");

        // Remove KV store storage from filesystem.
        fs::remove_dir_all(&collection_path).context("Failed erasing store")?;

        tracing::debug!("Store erased successfully");

        Ok(1)
    }
}

// MARK: - Helpers

impl crate::config::KvStoreConfig {
    #[inline]
    pub(crate) fn store_path(&self, id: &KvStoreId) -> PathBuf {
        self.path.join(id.to_hex())
    }
}

// MARK: - Boilerplate

impl<Store: GenericRocksDbStorePub> std::ops::Deref for GenericKvStorePool<Store> {
    type Target = RwLock<HashMap<KvStoreId, Arc<ShardedLock<Option<Store>>>>>;

    fn deref(&self) -> &Self::Target {
        &self.pool
    }
}

impl<Store: GenericRocksDbStorePub + fmt::Debug> fmt::Debug for GenericKvStorePool<Store>
where
    Store::PoolStats: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use crate::util::fmt::{AsPrettyMutex, AsPrettyRwLock};

        // NOTE: Deconstructing to future-proof this function.
        let Self {
            pool,
            dynamic_configs,
            store_access_lock,
            store_acquire_lock,
            store_flush_lock,
            stats,
            // NOTE: We don’t care about the configuration,
            //   we can see it elsewhere if needed.
            kv_store_config: _kv_store_config,
        } = self;

        f.debug_struct("KvStorePool")
            .field("pool", &AsPrettyRwLock(pool))
            .field("dynamic_configs", &AsPrettyRwLock(dynamic_configs))
            .field("store_access_lock", &AsPrettyRwLock(store_access_lock))
            .field("store_acquire_lock", &AsPrettyMutex(store_acquire_lock))
            .field("store_flush_lock", &AsPrettyMutex(store_flush_lock))
            .field("stats", &stats)
            .finish_non_exhaustive()
    }
}
