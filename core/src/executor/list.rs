// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2022, Troy Kohler <troy.kohler@zalando.de>
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

use super::types::{QuerySearchLimit, QuerySearchOffset};
use crate::store::StoreItemPart;

impl super::Executor {
    /// Return one page of external object IDs and the next cursor, if any.
    /// Each page holds a read lock only for the duration of its scan.
    pub fn listo(
        &self,
        collection: StoreItemPart,
        bucket: StoreItemPart,
        limit: QuerySearchLimit,
        cursor: u32,
    ) -> Result<(Vec<String>, Option<u32>), ()> {
        if limit == 0 {
            return Err(());
        }
        let _kv_read_guard = self.kv_pool.lock_read_access();
        let Some(kv_store) = self.kv_pool.acquire(false, collection, None, |_| {})? else {
            return Ok((Vec::new(), None));
        };
        executor_kv_lock_read!(kv_store);
        kv_store
            .access_read_only(bucket)
            .list_objects(limit, cursor)
    }

    pub fn list(
        &self,
        collection: StoreItemPart,
        bucket: StoreItemPart,
        limit: QuerySearchLimit,
        offset: QuerySearchOffset,
    ) -> Result<Vec<String>, ()> {
        // Important: acquire graph access read lock, and reference it in context. This \
        //   prevents the graph from being erased while using it in this block.
        let _fst_read_guard = self.fst_pool.lock_read_access();

        if let Ok(fst_store) = self.fst_pool.acquire(collection, bucket) {
            tracing::debug!("running list");

            return fst_store.list_words(limit as usize, offset as usize);
        }

        Err(())
    }
}
