// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

use std::path::{Path, PathBuf};

use crate::Context as _;
use crate::config::KvStoreConfig;
use crate::store::kv::{INCOMPRESSIBLE_CF_NAME, IidToTermsEntry, KvStore, TermToIidsEntry, keys};
use crate::store::{
    Bucket, FragmentCount, GenericIid, GenericOid, IidIncr, ObjectCount, StoreTermHash,
};

pub(crate) struct SstWriter<'conf, 'db> {
    kv_store_path: &'conf Path,
    target_sst_file_size: u64,

    thread_id: usize,
    seqno: usize,

    /// A SST that contains keys sorted by object OID.
    /// NOTE: Because Object store keys are iterated in lexicographic
    ///   order, OIDs are guaranteed to be in ascending order.
    sst_per_oid: rocksdb::SstFileWriter<'db>,
    sst_per_oid_paths: Vec<PathBuf>,

    /// A SST that contains keys sorted by object IID.
    /// NOTE: Because IIDs are generated sequencially and stored in
    ///   big-endian, lexicographic order is guaranteed.
    sst_per_iid: rocksdb::SstFileWriter<'db>,
    sst_per_iid_paths: Vec<PathBuf>,

    /// A SST that contains keys sorted by object IID, using the
    /// “incompressible” column family.
    /// NOTE: Because IIDs are generated sequencially and stored in
    ///   big-endian, lexicographic order is guaranteed.
    sst_per_iid_cf_incompressible: rocksdb::SstFileWriter<'db>,
    sst_per_iid_cf_incompressible_paths: Vec<PathBuf>,
}

impl<'conf, 'db> SstWriter<'conf, 'db> {
    pub(crate) fn new(
        kv_store_config: &'conf KvStoreConfig,
        target_sst_file_size: u64,
        thread_id: usize,
        cf_options_default: &'db rocksdb::Options,
        cf_options_incompressible: &'db rocksdb::Options,
    ) -> Self {
        let sst_per_oid = rocksdb::SstFileWriter::create(cf_options_default);

        let sst_per_iid = rocksdb::SstFileWriter::create(cf_options_default);

        let sst_per_iid_cf_incompressible =
            rocksdb::SstFileWriter::create(cf_options_incompressible);

        Self {
            kv_store_path: kv_store_config.path.as_path(),
            target_sst_file_size,
            thread_id,
            seqno: 1,
            sst_per_oid,
            sst_per_oid_paths: Vec::with_capacity(1),
            sst_per_iid,
            sst_per_iid_paths: Vec::with_capacity(1),
            sst_per_iid_cf_incompressible,
            sst_per_iid_cf_incompressible_paths: Vec::with_capacity(1),
        }
    }

    pub(crate) fn init(&mut self) {
        debug_assert_eq!(self.sst_per_oid.file_size(), 0);

        let path = Self::new_sst_path(self.kv_store_path, self.thread_id, &mut self.seqno);
        self.sst_per_oid.open(&path).unwrap();
        self.sst_per_oid_paths.push(path);

        debug_assert_eq!(self.sst_per_iid.file_size(), 0);
        let path = Self::new_sst_path(self.kv_store_path, self.thread_id, &mut self.seqno);
        self.sst_per_iid.open(&path).unwrap();
        self.sst_per_iid_paths.push(path);

        debug_assert_eq!(self.sst_per_iid_cf_incompressible.file_size(), 0);
        let path = Self::new_sst_path(self.kv_store_path, self.thread_id, &mut self.seqno);
        self.sst_per_iid_cf_incompressible.open(&path).unwrap();
        self.sst_per_iid_cf_incompressible_paths.push(path);
    }

    fn new_sst_path(kv_store_path: &Path, thread_id: usize, seqno: &mut usize) -> PathBuf {
        let path = kv_store_path.join(format!("tmp-{thread_id:03}-{seqno:05}.sst"));

        *seqno = (seqno.checked_add(1)).expect("No one should ever reach `usize::MAX`");

        path
    }

    pub(crate) fn rotate_ssts_if_necessary(&mut self) {
        for (sst_writer, paths) in [
            (&mut self.sst_per_oid, &mut self.sst_per_oid_paths),
            (&mut self.sst_per_iid, &mut self.sst_per_iid_paths),
            (
                &mut self.sst_per_iid_cf_incompressible,
                &mut self.sst_per_iid_cf_incompressible_paths,
            ),
        ] {
            if sst_writer.file_size() >= self.target_sst_file_size {
                tracing::debug!("Rotating SST writers…");

                sst_writer.finish().unwrap();

                let path = Self::new_sst_path(self.kv_store_path, self.thread_id, &mut self.seqno);
                sst_writer.open(&path).unwrap();
                paths.push(path);
            }
        }
    }

    pub(crate) fn finish(self, kv_store: &KvStore) {
        // Deconstruct to ensure we don’t forget a SST writer/file.
        let Self {
            kv_store_path: _,
            target_sst_file_size: _,
            seqno: _,
            thread_id: _,
            mut sst_per_oid,
            mut sst_per_oid_paths,
            mut sst_per_iid,
            mut sst_per_iid_paths,
            mut sst_per_iid_cf_incompressible,
            mut sst_per_iid_cf_incompressible_paths,
        } = self;

        for (sst, paths) in [
            (&mut sst_per_oid, &mut sst_per_oid_paths),
            (&mut sst_per_iid, &mut sst_per_iid_paths),
            (
                &mut sst_per_iid_cf_incompressible,
                &mut sst_per_iid_cf_incompressible_paths,
            ),
        ] {
            match sst.finish() {
                Ok(()) => {}
                Err(error) if error.to_string().contains("file with no entries") => {}
                Err(error) => crate::log!(crate::Error::from(error)),
            }

            if sst.file_size() == 0 {
                // TODO: Refactor SST writers and paths into a struct that also holds the
                //   last uncommitted path so we don’t have to do this error-prone pop.
                if let Some(path) = paths.pop() {
                    std::fs::remove_file(path).unwrap_or_else(|error| {
                        crate::log!(crate::Error::from(error).context("Failed deleting empty SST."))
                    });
                };
            }
        }

        let mut opts = rocksdb::IngestExternalFileOptions::default();
        opts.set_allow_blocking_flush(true);
        opts.set_allow_global_seqno(true);
        opts.set_move_files(true);

        let db = &kv_store.database.conn;

        let incompressible_cf = db.cf_handle(INCOMPRESSIBLE_CF_NAME).unwrap();

        db.ingest_external_file_opts(&opts, sst_per_oid_paths)
            .unwrap();
        db.ingest_external_file_opts(&opts, sst_per_iid_paths)
            .unwrap();
        db.ingest_external_file_cf_opts(
            incompressible_cf,
            &opts,
            sst_per_iid_cf_incompressible_paths,
        )
        .unwrap();
    }

    pub(crate) fn assign_object_iid(
        &mut self,
        bucket: Bucket<'_>,
        object_oid: GenericOid<'_>,
        object_iid: GenericIid,
    ) {
        use zerocopy::IntoBytes as _;

        sst_put(
            &mut self.sst_per_oid,
            keys::ObjectOidToIid { bucket, object_oid },
            object_iid.as_bytes(),
        );
        sst_put(
            &mut self.sst_per_iid,
            keys::ObjectIidToOid { bucket, object_iid },
            object_oid.as_bytes(),
        );
    }

    pub(crate) fn assign_fragment_iid(
        &mut self,
        bucket: Bucket<'_>,
        object_oid: GenericOid<'_>,
        object_iid: GenericIid,
        fragment_oid: GenericOid<'_>,
        fragment_iid: GenericIid,
    ) {
        use zerocopy::IntoBytes as _;

        sst_put(
            &mut self.sst_per_oid,
            keys::FragmentOidToIid {
                bucket,
                object_oid,
                fragment_oid,
            },
            fragment_iid.as_bytes(),
        );
        sst_put(
            &mut self.sst_per_iid,
            keys::FragmentIidToOid {
                bucket,
                object_iid,
                fragment_iid,
            },
            fragment_oid.as_bytes(),
        );
    }

    pub(crate) fn set_iid_to_terms(
        &mut self,
        bucket: Bucket<'_>,
        object_iid: GenericIid,
        iid_to_terms: Vec<IidToTermsEntry>,
    ) {
        use zerocopy::IntoBytes as _;

        sst_put(
            &mut self.sst_per_iid_cf_incompressible,
            keys::ObjectIidToTerms { bucket, object_iid },
            iid_to_terms.as_bytes(),
        );
    }

    pub(crate) fn set_bucket_term_to_objects(
        &mut self,
        bucket: Bucket<'_>,
        term_to_iids: impl Iterator<Item = (StoreTermHash, Vec<TermToIidsEntry>)>,
    ) {
        use zerocopy::IntoBytes as _;

        for (term_hash, entries) in term_to_iids {
            sst_put(
                &mut self.sst_per_oid,
                keys::TermToObjects { bucket, term_hash },
                entries.as_bytes(),
            );
        }
    }

    pub(crate) fn set_object_term_to_fragments(
        &mut self,
        bucket: Bucket<'_>,
        object_iid: GenericIid,
        term_to_iids: impl Iterator<Item = (StoreTermHash, Vec<TermToIidsEntry>)>,
    ) {
        use zerocopy::IntoBytes as _;

        for (term_hash, entries) in term_to_iids {
            sst_put(
                &mut self.sst_per_iid,
                keys::TermToFragments {
                    bucket,
                    object_iid,
                    term_hash,
                },
                entries.as_bytes(),
            );
        }
    }

    pub(crate) fn set_bucket_metas(
        &mut self,
        bucket: Bucket<'_>,
        object_count: ObjectCount,
        iid_incr: IidIncr,
    ) {
        use zerocopy::IntoBytes as _;

        sst_put(
            &mut self.sst_per_iid,
            keys::ObjectIidIncr { bucket },
            iid_incr.as_bytes(),
        );
        sst_put(
            &mut self.sst_per_iid,
            keys::ObjectCount { bucket },
            object_count.as_bytes(),
        );
    }

    pub(crate) fn set_object_metas(
        &mut self,
        bucket: Bucket<'_>,
        object_iid: GenericIid,
        fragment_count: FragmentCount,
        iid_incr: IidIncr,
    ) {
        use zerocopy::IntoBytes as _;

        sst_put(
            &mut self.sst_per_iid,
            keys::FragmentIidIncr { bucket, object_iid },
            iid_incr.as_bytes(),
        );
        sst_put(
            &mut self.sst_per_iid,
            keys::ObjectFragmentCount { bucket, object_iid },
            fragment_count.as_bytes(),
        );
    }
}

#[track_caller]
fn sst_put(sst: &mut rocksdb::SstFileWriter, key: impl keys::ToKvStoreKey, value: &[u8]) {
    sst.put(&key.to_bytes(), value).unwrap()
}
