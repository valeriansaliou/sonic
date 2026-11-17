// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

//! Executor methods to rebuild the Sonic index for an entire Sonic database
//! or a subset of it (collection, bucket…).
//!
//! For now, we focus on high-level implementations (database, collection),
//! but over time we’ll introduce more granularity (bucket, object, fragment).

use indexmap::IndexMap;
use zerocopy::IntoBytes as _;

use crate::Context as _;
use crate::lexer::preprocessor::Preprocessor;
use crate::store::kv::keys::ToKvStoreKey as _;
use crate::store::kv::{self, TermToIidsEntry};
use crate::store::object::keys::{extract_bucket, extract_object_oid};
use crate::store::{Bucket, BucketOwned, GenericIid, IidIncr, StoreItemPart, StoreTermHash};

// TODO: Factor all of this with existing KV store code.

impl super::Executor {
    /// Sequentially runs [`sonic::Executor::reindexc`] for all collections.
    #[tracing::instrument(level = "info", skip_all)]
    pub fn reindex(&self) -> Result<usize, crate::Error> {
        todo!()
    }

    #[tracing::instrument(
        level = "info",
        skip_all, fields(?collection),
    )]
    pub fn reindexc(&self, collection: StoreItemPart) -> Result<usize, crate::Error> {
        let _object_read_guard = self.object_store_pool.lock_read_access();

        let object_store = (self.object_store_pool.acquire(true, collection, None))?
            .context("Object store does not exist, but it should have been created")?;

        // Lock the Object store to prevent parallel reindexing.
        // FIXME: Concurrency issues can still happen, as not every code path
        //   will check for this lock. Ideally we should have more safety around
        //   this (e.g. leveraging lifetimes), but the current architecture
        //   doesn’t make it easy.
        let _lock = object_store.lock.write().unwrap();

        let mut res = 0usize;

        let preprocessor = Preprocessor::new(
            self.app_conf.tokenization,
            self.app_conf.normalization,
            self.app_conf.stopwords.clone(),
            true,
            true,
        );

        for bucket_prefix in object_store.bucket_prefixes() {
            let bucket_prefix = bucket_prefix?;
            println!("{:02x?}", bucket_prefix);

            res = res.saturating_add(1);

            let mut term_to_objects: IndexMap<StoreTermHash, Vec<TermToIidsEntry>> =
                IndexMap::new();
            let mut bucket_iid_incr: Option<IidIncr> = None;

            let bucket_prefix_len = bucket_prefix.len();

            let fixme = "unwrap";
            let mut kv_store = self.kv_pool.acquire(true, collection, None)?.unwrap();

            let bucket = BucketOwned::from(extract_bucket(&bucket_prefix));

            let kv_store_path = self.app_conf.store.kv.path.as_path();

            let mut seqno = 1usize;
            let mut new_sst_path = || {
                let path = kv_store_path.join(format!("tmp-{seqno:05}.sst"));

                seqno += (seqno.checked_add(1)).expect("No one should ever reach `usize::MAX`");

                path
            };

            // A SST that contains keys sorted by object OID.
            // NOTE: Because Object store keys are iterated in lexicographic
            //   order, OIDs are guaranteed to be in ascending order.
            let mut sst_per_oid = rocksdb::SstFileWriter::create(kv_store.database_opts());
            let fixme = "unwrap";
            sst_per_oid.open(new_sst_path()).unwrap();

            // A SST that contains keys sorted by object IID.
            // NOTE: Because IIDs are generated sequencially and stored in
            //   big-endian, lexicographic order is guaranteed.
            let mut sst_per_iid = rocksdb::SstFileWriter::create(kv_store.database_opts());
            let fixme = "unwrap";
            sst_per_iid.open(new_sst_path()).unwrap();

            let fixme = "Compute this based on max_open_files and expected index size";
            let target_sst_file_size: u64 = 256 * 1024 * 1024;

            for object_prefix in object_store.object_prefixes(bucket_prefix) {
                let object_prefix: Vec<u8> = object_prefix?;
                println!("{:02x?}", object_prefix);

                let bucket = Bucket::from(&bucket);

                let object_oid = extract_object_oid(&object_prefix, bucket_prefix_len);
                let object_iid = bucket_iid_incr
                    .map(|mut iid_incr| {
                        iid_incr.increment();
                        iid_incr
                    })
                    .get_or_insert_default()
                    .into_inner();

                let fixme = "unwraps";
                sst_per_oid
                    .put(
                        kv::keys::OidToIid {
                            bucket,
                            oid: object_oid,
                        }
                        .to_bytes(),
                        object_iid.as_bytes(),
                    )
                    .unwrap();
                sst_per_iid
                    .put(
                        kv::keys::IidToOid {
                            bucket,
                            iid: object_iid,
                        }
                        .to_bytes(),
                        object_oid.as_bytes(),
                    )
                    .unwrap();

                let mut term_frequencies: IndexMap<StoreTermHash, u8> = IndexMap::new();

                // Index object text if it exists.
                if let Some(object_data) = object_store.get_object_data(&object_prefix)? {
                    let object_meta = object_store
                        .get_object_metadata(&object_prefix)?
                        .unwrap_or_default();
                    println!(
                        "{:02x?} -> {:?} ({:?})",
                        object_prefix,
                        str::from_utf8(object_data.as_ref()).unwrap(),
                        object_meta.lang(),
                    );

                    let text = &String::from_utf8_lossy(object_data.as_ref());
                    let input = preprocessor.preprocess(text, object_meta.lang());

                    for token in input.tokens() {
                        let token_hash = token.hash();

                        (term_frequencies.entry(token_hash))
                            .and_modify(|tf| *tf = tf.saturating_add(1))
                            .or_insert(1);

                        todo!()
                    }
                }

                let mut term_to_fragments: IndexMap<StoreTermHash, GenericIid> = IndexMap::new();

                for fragment_prefix in object_store.fragment_prefixes(object_prefix) {
                    let fragment_prefix: Vec<u8> = fragment_prefix?;
                    println!("{:02x?}", fragment_prefix);

                    let object_data = object_store.get_object_data(&fragment_prefix)?.unwrap();
                    let object_meta = object_store
                        .get_object_metadata(&fragment_prefix)?
                        .unwrap_or_default();
                    println!(
                        "{:02x?} -> {:?} ({:?})",
                        fragment_prefix,
                        str::from_utf8(object_data.as_ref()).unwrap(),
                        object_meta.lang(),
                    );
                }

                if sst_per_oid.file_size() >= target_sst_file_size {
                    let fixme = "unwrap";
                    sst_per_oid.finish().unwrap();

                    let fixme = "unwrap";
                    sst_per_oid.open(new_sst_path()).unwrap();
                }
            }

            let fixme = "unwrap";
            sst_per_oid.finish().unwrap();
        }

        let fixme = "Delete previously indexed data. As-is it’s not a problem, but if one object was deleted, then the max IID is one lower, and a new PUSH appends data to an existing key which should have been deleted. Is it sufficient to delete the key range from the last written key? Think about it, but likely yes.";

        let mut opts = rocksdb::IngestExternalFileOptions::default();
        opts.set_allow_blocking_flush(true);
        opts.set_allow_global_seqno(true);
        opts.set_move_files(true);

        // let kv_store = KvStore::

        Ok(res)
    }

    #[tracing::instrument(
        level = "info",
        skip_all, fields(?collection, ?bucket),
    )]
    pub fn reindexb(
        &self,
        collection: StoreItemPart,
        bucket: Bucket,
    ) -> Result<usize, crate::Error> {
        todo!()
    }
}
