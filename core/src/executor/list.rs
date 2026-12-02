// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2022, Troy Kohler <troy.kohler@zalando.de>
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

use super::types::{QuerySearchLimit, QuerySearchOffset};
use crate::store::{Bucket, StoreItemPart};

impl<'a> super::Executor<'a> {
    #[tracing::instrument(
        level = "info",
        skip_all, fields(?collection, ?bucket),
    )]
    pub fn list(
        &self,
        collection: StoreItemPart,
        bucket: Bucket,
        limit: QuerySearchLimit,
        offset: QuerySearchOffset,
    ) -> Result<Vec<String>, crate::Error> {
        // Important: acquire graph access read lock, and reference it in context. This \
        //   prevents the graph from being erased while using it in this block.
        let _fst_read_guard = self.fst_pool.lock_read_access();

        let Some(locked_fst_store) = self.fst_pool.acquire(collection, bucket, None)? else {
            tracing::debug!("FST store does not exist, considering bucket empty.");
            return Ok(vec![]);
        };

        // Acquire a read lock to prevent concurrent store erasure.
        let fst_store = locked_fst_store.read()?;

        tracing::debug!("Running LIST");

        let fst_repo = fst_store.to_repository();

        fst_repo.list_words(limit as usize, offset as usize)
    }
}
