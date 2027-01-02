// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2019, Valerian Saliou <valerian@valeriansaliou.name>
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

use std::collections::HashMap;
use std::sync::{Arc, RwLock, RwLockReadGuard};

use crate::store::kv::KvStoreId;
use crate::store::{
    AsCollectionHash, GenericIid, GenericOid, GenericOidOwned, StoreItemPart, Timestamp,
};
use crate::util::hash::NoopU32HasherBuilder;

mod types;

mod count;
mod flushb;
mod flushc;
mod flushf;
mod flusho;
mod list;
mod push;
mod query;
mod reindex;
mod suggest;

use crate::Context as _;

pub use push::PushOptions;
pub use query::{MatchWithSnippets, QueryOptions, QueryResult, QuerySnippetsConfig};
pub use reindex::ReindexOptions;
pub use types::*;

pub struct Executor<'a> {
    pub app_conf: &'a crate::Config,
    pub kv_pool: &'a crate::store::kv::KvStorePool,
    pub fst_pool: &'a crate::store::fst::FstStorePool,
    pub object_store_pool: &'a crate::store::object::ObjectStorePool,
    pub dynamic_conf_store: &'a DynamicConfigStore,

    /// When using `NEW` with `PUSH`, a new IID is automatically created.
    /// However, if the input data is larger than the allowed buffer size Sonic
    /// would end up indexing the same document across multiple IIDs
    /// (see [issue #405 “Experimental flag `NEW` is incompatible with content > `buffer_size`”](https://github.com/valeriansaliou/sonic/issues/405)).
    ///
    /// To fix it, we keep track of the last “assumed new” OID and its IID so
    /// we can reuse it on subsequent `PUSH … NEW` requests.
    last_assumed_new_oid: Option<(GenericOidOwned, GenericIid)>,

    multipart_push_context: MultipartPushContextOpt,
}

impl<'a> Executor<'a> {
    pub fn new(
        app_conf: &'a crate::Config,
        kv_pool: &'a crate::store::kv::KvStorePool,
        fst_pool: &'a crate::store::fst::FstStorePool,
        object_store_pool: &'a crate::store::object::ObjectStorePool,
        dynamic_conf_store: &'a DynamicConfigStore,
    ) -> Self {
        Self {
            app_conf,
            kv_pool,
            fst_pool,
            object_store_pool,
            dynamic_conf_store,
            last_assumed_new_oid: None,
            multipart_push_context: MultipartPushContextOpt::new(),
        }
    }
}

// impl Drop for Executor {
//     fn drop(&mut self) {
//         dbg_!(&self.multipart_push_context);
//     }
// }

impl<'a> std::fmt::Debug for Executor<'a> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // NOTE: Deconstructing to future-proof this function.
        let Self {
            kv_pool,
            fst_pool,
            object_store_pool,
            dynamic_conf_store,
            last_assumed_new_oid,
            multipart_push_context,
            // NOTE: We don’t care about the app configuration,
            //   we can see it elsewhere if needed.
            app_conf: _app_conf,
        } = self;

        f.debug_struct("Executor")
            .field("kv_pool", kv_pool)
            .field("fst_pool", fst_pool)
            .field("object_store_pool", object_store_pool)
            .field("dynamic_conf_store", dynamic_conf_store)
            .field("last_assumed_new_oid", last_assumed_new_oid)
            .field("multipart_push_context", multipart_push_context)
            .finish_non_exhaustive()
    }
}

/// A wrapper over a `RwLock<HashMap>` that doesn’t leak private types.
#[derive(Default)]
pub struct DynamicConfigStore(RwLock<HashMap<u32, Arc<dyn DynamicConfig>, NoopU32HasherBuilder>>);

impl DynamicConfigStore {
    pub fn insert(&self, collection: StoreItemPart, config: Arc<dyn DynamicConfig>) {
        (self.0.write().unwrap()).insert(collection.to_compact(), config);
    }

    pub fn read<'a>(&'a self) -> DynamicConfigStoreReadGuard<'a> {
        DynamicConfigStoreReadGuard(self.0.read().unwrap())
    }
}

impl std::fmt::Debug for DynamicConfigStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use crate::util::fmt::AsPrettyRwLock;

        f.debug_tuple("DynamicConfStore")
            .field(&AsPrettyRwLock(&self.0))
            .finish()
    }
}

pub struct DynamicConfigStoreReadGuard<'a>(
    RwLockReadGuard<'a, HashMap<u32, Arc<dyn DynamicConfig>, NoopU32HasherBuilder>>,
);

impl<'a> DynamicConfigStoreReadGuard<'a> {
    pub fn iter(&self) -> impl Iterator<Item = (&u32, &Arc<dyn DynamicConfig>)> {
        self.0.iter()
    }

    pub fn get(&self, key: impl AsCollectionHash) -> Option<&Arc<dyn DynamicConfig>> {
        self.0.get(key.as_collection_hash())
    }
}

pub trait DynamicConfig: std::fmt::Debug + std::any::Any + Send + Sync {
    fn as_any(&self) -> &dyn std::any::Any;

    fn are_janitor_tasks_enabled(&self) -> bool;

    fn is_fst_consolidate_task_enabled(&self) -> bool;

    // NOTE: Used for both the KV and Object stores (both are key-value stores).
    fn is_kv_flush_task_enabled(&self) -> bool;

    fn update_kv_store_options(
        &self,
        options: &mut rocksdb::Options,
        config: &crate::config::RocksDbDatabaseConfig,
    );

    fn update_kv_store_cf_options(
        &self,
        cf_name: &'static str,
        options: &mut rocksdb::Options,
        config: &crate::config::RocksDbDatabaseConfig,
    );

    fn update_object_store_options(
        &self,
        options: &mut rocksdb::Options,
        config: &crate::config::RocksDbDatabaseConfig,
    );

    fn update_write_options_builder(
        &self,
        builder: &mut crate::store::rocksdb::RocksDbWriteOptionsBuilder,
    );
}

impl<'a> Executor<'a> {
    #[tracing::instrument(
        level = "info",
        skip_all, fields(?collection, kv_store_id = tracing::field::Empty),
    )]
    pub fn set_dynamic_conf(
        &self,
        collection: StoreItemPart,
        new_conf: Arc<dyn DynamicConfig>,
    ) -> Result<(), crate::Error> {
        let kv_store_id = KvStoreId::from_part(collection);

        tracing::Span::current().record("kv_store_id", tracing::field::display(&kv_store_id));

        // TODO: Refactor both blocks into one.
        {
            tracing::debug!(
                "Re-opening KV store connection with new dynamic configuration overrides…"
            );

            let mut kv_pool_write_guard = self.kv_pool.write().unwrap();

            self.kv_pool
                .close(kv_store_id, Some(&mut kv_pool_write_guard));

            (self.kv_pool.dynamic_configs.write().unwrap())
                .insert(kv_store_id, Arc::clone(&new_conf));

            self.kv_pool
                .acquire(true, collection, Some(&mut kv_pool_write_guard))
                .context("Error re-opening connection")?;

            drop(kv_pool_write_guard);

            tracing::info!("KV store connection successfully re-opened");
        }

        {
            tracing::debug!(
                "Re-opening Object store connection with new dynamic configuration overrides…"
            );

            let mut object_store_pool_write_guard = self.object_store_pool.write().unwrap();

            self.object_store_pool
                .close(kv_store_id, Some(&mut object_store_pool_write_guard));

            (self.object_store_pool.dynamic_configs.write().unwrap())
                .insert(kv_store_id, Arc::clone(&new_conf));

            self.object_store_pool
                .acquire(true, collection, Some(&mut object_store_pool_write_guard))
                .context("Error re-opening connection")?;

            drop(object_store_pool_write_guard);

            tracing::info!("Object store connection successfully re-opened");
        }

        self.dynamic_conf_store.insert(collection, new_conf);

        Ok(())
    }
}

/// Equivalent of `Option<MultipartPushContext>`, but in a way that keeps
/// allocated memory across calls (to avoid repeatedly reserving large chunks
/// of memory).
struct MultipartPushContextOpt {
    inner: Option<MultipartPushContext>,
    text_buffer: String,
}

impl MultipartPushContextOpt {
    const fn new() -> Self {
        Self {
            inner: None,
            text_buffer: String::new(),
        }
    }

    fn init(
        &mut self,
        object: GenericOidOwned,
        fragment: Option<GenericOidOwned>,
        assume_new: bool,
        timestamp: Option<Timestamp>,
        capacity: Option<usize>,
        original_text: &str,
    ) {
        debug_assert!(self.inner.is_none());

        let mut ctx = MultipartPushContext {
            object,
            fragment,
            assume_new,
            timestamp,
            original_text: std::mem::take(&mut self.text_buffer),
        };

        // Clear previous string, as it wasn’t emptied on [`MultipartPushContextOpt::clear`]
        // (for performance reasons).
        ctx.original_text.clear();

        // Reserve more capacity before pushing the initial string slice.
        if let Some(capacity) = capacity {
            let additional_capacity = capacity.saturating_sub(ctx.original_text.capacity());
            ctx.original_text.reserve(additional_capacity);
        }

        ctx.original_text.push_str(original_text);

        self.inner = Some(ctx);
    }

    fn clear(&mut self) -> (&str, bool, Option<Timestamp>) {
        debug_assert!(self.inner.is_some());

        if let Some(mut inner) = self.inner.take() {
            // Store allocated string before dropping the temporary context.
            std::mem::swap(&mut self.text_buffer, &mut inner.original_text);

            (&self.text_buffer, inner.assume_new, inner.timestamp)
        } else {
            (&self.text_buffer, false, None)
        }
    }
}

impl std::ops::Deref for MultipartPushContextOpt {
    type Target = Option<MultipartPushContext>;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl std::ops::DerefMut for MultipartPushContextOpt {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}

impl std::fmt::Debug for MultipartPushContextOpt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.inner.is_some() {
            std::fmt::Debug::fmt(&self.inner, f)
        } else {
            f.debug_tuple("None")
                .field(&format!("<reserved:{}>", self.text_buffer.capacity()))
                .finish_non_exhaustive()
        }
    }
}

/// Data that has to be kept in memory while multiple parts of a long `PUSH`
/// arrive, so they can be written once.
///
/// See [Issue #422 “Add a `PUSH` flag to signal partial input”](https://github.com/valeriansaliou/sonic/issues/422).
#[derive(Debug)]
struct MultipartPushContext {
    object: GenericOidOwned,

    fragment: Option<GenericOidOwned>,

    /// `NEW` in any multipart chunk is considered `NEW` on commit.
    assume_new: bool,

    /// `TIMESTAMP` can be put in any multipart chunk.
    timestamp: Option<Timestamp>,

    original_text: String,
}

impl MultipartPushContext {
    fn has_matching_ids(&self, object_oid: GenericOid, fragment_oid: Option<GenericOid>) -> bool {
        object_oid == self.object
            && match (fragment_oid, &self.fragment) {
                (Some(a), Some(b)) => a == *b,
                (None, None) => true,
                _ => false,
            }
    }
}
