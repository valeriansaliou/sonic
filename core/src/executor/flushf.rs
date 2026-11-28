// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2019, Valerian Saliou <valerian@valeriansaliou.name>
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

use rocksdb::WriteBatch;

use crate::Context as _;
use crate::store::{Bucket, GenericOid, StoreItemPart};

impl<'a> super::Executor<'a> {
    #[tracing::instrument(
        level = "info",
        skip_all, fields(?collection, ?bucket, object = ?object_oid, fragment = ?fragment_oid),
    )]
    pub fn flushf(
        &self,
        collection: StoreItemPart<'_>,
        bucket: Bucket<'_>,
        object_oid: GenericOid<'_>,
        fragment_oid: GenericOid<'_>,
    ) -> Result<u32, crate::Error> {
        // Important: acquire database access read lock, and reference it in context. This \
        //   prevents the database from being erased while using it in this block.
        let _kv_read_guard = self.kv_pool.lock_read_access();

        let Some(locked_kv_store) = self.kv_pool.acquire(false, collection, None)? else {
            tracing::debug!("Collection store does not exist, consider bucket empty.");
            return Ok(0);
        };

        // Acquire a read lock to prevent concurrent store erasure.
        let kv_store = locked_kv_store.read().unwrap();

        let kv_repo = kv_store.to_repository_read_write(bucket);

        // Try to resolve existing OID to IID (if it does not exist, there is
        // nothing to be flushed)
        let Some(object_iid) = kv_repo.get_oid_to_iid(object_oid)? else {
            return Ok(0);
        };
        let Some(fragment_iid) = kv_repo.get_fragment_oid_to_iid(object_oid, fragment_oid)? else {
            return Ok(0);
        };

        // Resolve terms associated to IID
        let object_terms = (kv_repo.get_iid_to_terms(object_iid))
            .context("Failed getting IID-To-Terms")?
            .into_iter()
            .flatten()
            .map(|entry| entry.term_hash());

        let mut batch = WriteBatch::default();

        // Flush bucket (batch operation, as it is shared w/ other executors)
        let batch_count = kv_repo.delete_fragment(
            &mut batch,
            object_iid,
            fragment_iid,
            object_oid,
            fragment_oid,
            object_terms,
        );

        kv_repo.write(batch)?;

        Ok(batch_count)
    }
}
