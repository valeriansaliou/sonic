// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2019, Valerian Saliou <valerian@valeriansaliou.name>
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

use std::fmt;
use std::sync::{Arc, RwLock};
use std::time::Instant;

use crate::Leveled;
use crate::store::generic::*;
pub use crate::store::rocksdb::pool::{GenericKvStorePool, KvStoreId};
use crate::store::rocksdb::{
    GenericRocksDbStore, GenericRocksDbStorePub, RocksDbHandle, RocksDbWriteOptionsBuilder,
};
use crate::store::types::*;

pub type ObjectStorePool = GenericKvStorePool<ObjectStore>;

// MARK: - Store

pub struct ObjectStore {
    database: RocksDbHandle,
    last_used: RwLock<Instant>,
    last_flushed: RwLock<Instant>,
    pub lock: RwLock<()>,
    write_options_builder: RocksDbWriteOptionsBuilder,
}

impl GenericStore for ObjectStore {
    fn kind() -> &'static str {
        "Object"
    }

    fn ref_last_used(&self) -> &RwLock<Instant> {
        &self.last_used
    }
}

impl GenericRocksDbStorePub for ObjectStore {
    type PoolStats = ();
}

impl GenericRocksDbStore for ObjectStore {
    #[tracing::instrument(
        level = "debug",
        skip_all, fields(%store_id),
    )]
    fn open(
        store_id: &KvStoreId,
        config: &crate::config::KvStoreConfig,
        dyn_config: Option<&dyn crate::DynamicConfig>,
    ) -> Result<RocksDbHandle, crate::Error> {
        tracing::debug!("Opening Object store…");

        // Configure database options.
        let mut db_options = rocksdb::Options::from(&config.database);

        db_options.set_merge_operator_associative("object_merge", merge::object_merge_operator);

        if let Some(dyn_config) = dyn_config {
            dyn_config.update_object_store_options(&mut db_options, &config.database);
        }

        // Open database connection.
        let conn = rocksdb::DB::open(&db_options, config.store_path(store_id)).as_error()?;

        Ok(RocksDbHandle {
            conn,
            opts: db_options,
        })
    }

    fn new(
        db: RocksDbHandle,
        write_options_builder: RocksDbWriteOptionsBuilder,
        _pool_stats: Arc<Self::PoolStats>,
    ) -> Self {
        let now = Instant::now();

        Self {
            database: db,
            last_used: RwLock::new(now),
            last_flushed: RwLock::new(now),
            lock: RwLock::new(()),
            write_options_builder,
        }
    }

    fn database(&self) -> &rocksdb::DB {
        &self.database.conn
    }

    fn write_options_builder(&self) -> &RocksDbWriteOptionsBuilder {
        &self.write_options_builder
    }

    fn last_flushed(&self) -> &RwLock<Instant> {
        &self.last_flushed
    }

    fn lock(&self) -> &RwLock<()> {
        &self.lock
    }

    fn bucket_key_ranges(bucket: &Bucket) -> Vec<(Option<&'static str>, std::ops::Range<Vec<u8>>)> {
        vec![(None, keys::prefix_range(bucket))]
    }
}

impl Drop for ObjectStore {
    fn drop(&mut self) {
        // Flush to disk, to ensure no data is ever lost.
        self.flush().unwrap()
    }
}

// MARK: - Repository

#[derive(Debug)]
pub struct ObjectRepository<'a> {
    bucket: Bucket<'a>,
    store: &'a ObjectStore,
}

impl ObjectStore {
    pub fn to_repository<'a>(&'a self, bucket: Bucket<'a>) -> ObjectRepository<'a> {
        ObjectRepository {
            bucket,
            store: self,
        }
    }
}

impl<'a> ObjectRepository<'a> {
    #[inline]
    pub fn write(&self, batch: rocksdb::WriteBatch) -> Result<(), crate::Error> {
        self.store.write(batch, Default::default())
    }

    pub fn put_object_original(
        &self,
        oid: GenericOid,
        fragment_oid: Option<GenericOid>,
        text: impl AsRef<[u8]>,
        metadata: FragmentMetadata,
        batch: &mut rocksdb::WriteBatch,
    ) {
        use zerocopy::IntoBytes as _;

        batch.put(keys::object_data_key(&self.bucket, oid, fragment_oid), text);
        batch.put(
            keys::object_metadata_key(&self.bucket, oid, fragment_oid),
            metadata.as_bytes(),
        );
    }

    /// Appends text to an object.
    ///
    /// WARN: Make sure you have spaces or newlines between chunks, otherwise
    ///   snippet retrieval won’t work properly (terms might get merged).
    pub fn push_object_original(
        &self,
        oid: GenericOid,
        fragment_oid: Option<GenericOid>,
        text: impl AsRef<[u8]>,
        metadata: FragmentMetadata,
        batch: &mut rocksdb::WriteBatch,
    ) {
        use zerocopy::IntoBytes as _;

        batch.merge(keys::object_data_key(&self.bucket, oid, fragment_oid), text);
        batch.put(
            keys::object_metadata_key(&self.bucket, oid, fragment_oid),
            metadata.as_bytes(),
        );
    }

    pub fn get_object_original(
        &self,
        oid: GenericOid,
        fragment_oid: Option<GenericOid>,
    ) -> Result<Option<impl AsRef<[u8]> + use<'a>>, rocksdb::Error> {
        let store_key: Vec<u8> = keys::object_data_key(&self.bucket, oid, fragment_oid);

        self.store.database().get_pinned(&store_key)
    }
}

// MARK: - Metadata

#[derive(zerocopy::FromBytes, zerocopy::Immutable, zerocopy::KnownLayout)]
#[derive(zerocopy::IntoBytes)]
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct LangCode([u8; 3]);

impl LangCode {
    pub fn as_str(&self) -> &str {
        // SAFETY: ASCII by construction.
        std::str::from_utf8(&self.0).unwrap()
    }

    pub fn parse(bytes: [u8; 3]) -> Option<Self> {
        if bytes.iter().all(u8::is_ascii_lowercase) {
            Some(Self(bytes))
        } else {
            None
        }
    }

    pub fn to_lang(&self) -> Option<whatlang::Lang> {
        whatlang::Lang::from_code(self.as_str())
    }
}

impl From<whatlang::Lang> for LangCode {
    fn from(lang: whatlang::Lang) -> Self {
        let bytes = (lang.code().as_bytes())
            .try_into()
            .expect("ISO 639-3 codes are always 3 bytes");

        Self(bytes)
    }
}

/// Equivalent of `Option<LangCode>` which interfaces with `zerocopy`.
#[derive(zerocopy::FromBytes, zerocopy::Immutable, zerocopy::KnownLayout)]
#[derive(zerocopy::IntoBytes)]
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct OptionalLangCode([u8; 3]);

impl OptionalLangCode {
    pub const NONE: Self = Self([0; 3]);

    #[inline]
    pub const fn some(code: LangCode) -> Self {
        Self(code.0)
    }

    pub fn get(&self) -> Option<&LangCode> {
        if self.0 == [0; 3] {
            None
        } else {
            // SAFETY: LangCode has the same representation.
            Some(unsafe { &*(self.0.as_ptr() as *const LangCode) })
        }
    }
}

impl Default for OptionalLangCode {
    #[inline]
    fn default() -> Self {
        Self::NONE
    }
}

#[derive(zerocopy::FromBytes, zerocopy::Immutable, zerocopy::KnownLayout)]
#[derive(zerocopy::IntoBytes)]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[repr(C, packed)]
pub struct FragmentMetadata {
    lang: OptionalLangCode,
}

impl FragmentMetadata {
    pub fn new(lang: Option<whatlang::Lang>) -> Self {
        let lang_opt = lang
            .map(LangCode::from)
            .map_or(OptionalLangCode::NONE, OptionalLangCode::some);

        Self { lang: lang_opt }
    }

    pub fn lang(&self) -> Option<whatlang::Lang> {
        self.lang.get().and_then(LangCode::to_lang)
    }
}

pub(crate) mod keys {
    use crate::store::{Bucket, GenericOid, ITEM_PART_MAX_LEN_ERROR};

    #[allow(dead_code)]
    pub(super) mod discriminators {
        pub(crate) mod bucket {
            // WARN: Don’t change values here, it would break the index! Only add new cases.
            // NOTE: There’s only one case for now, but it’s there to future-proof the
            //   Object store index structure. It’s considered the source of truth in
            //   Sonic v2, we must keep it backward compatible.
            crate::util::impl_int_enum!(pub(crate) ObjectStoreBucketDiscriminator(pub(crate) u8):
                Object (OBJECT) = 0,
            );
        }

        pub(crate) mod object {
            // WARN: Don’t change values here, it would break the index! Only add new cases.
            // NOTE: There’s only one case for now, but it’s there to future-proof the
            //   Object store index structure. It’s considered the source of truth in
            //   Sonic v2, we must keep it backward compatible.
            crate::util::impl_int_enum!(pub(crate) ObjectStoreObjectDiscriminator(pub(crate) u8):
                Data (DATA) = 0,
                Metadata (METADATA) = 1,
                Fragment (FRAGMENT) = 2,
            );
        }

        pub(crate) mod fragment {
            // WARN: Don’t change values here, it would break the index! Only add new cases.
            // NOTE: There’s only one case for now, but it’s there to future-proof the
            //   Object store index structure. It’s considered the source of truth in
            //   Sonic v2, we must keep it backward compatible.
            crate::util::impl_int_enum!(pub(crate) ObjectStoreFragmentDiscriminator(pub(crate) u8):
                Data (DATA) = 0,
                Metadata (METADATA) = 1,
            );
        }
    }

    pub(super) fn prefix_range(bucket: &Bucket) -> std::ops::Range<Vec<u8>> {
        let bucket_bytes = bucket.as_bytes();

        let mut start = Vec::with_capacity(bucket_bytes.len() + 1);
        start.push(u8::try_from(bucket_bytes.len()).expect(ITEM_PART_MAX_LEN_ERROR));
        start.extend_from_slice(bucket_bytes);

        let mut end = Vec::clone(&start);
        // SAFETY: We’ve already pushed at least one byte.
        *end.last_mut().unwrap() += 1;

        start..end
    }

    fn object_key(bucket: &Bucket, oid: GenericOid, fragment_oid: Option<GenericOid>) -> Vec<u8> {
        let capacity = bucket.len() + oid.len() + 4 + fragment_oid.map_or(0, |id| id.len() + 2);
        let mut key = Vec::with_capacity(capacity);

        let bucket_bytes = bucket.as_bytes();
        key.push(u8::try_from(bucket_bytes.len()).expect(ITEM_PART_MAX_LEN_ERROR));
        key.extend_from_slice(bucket_bytes);

        key.push(discriminators::bucket::OBJECT);

        let oid_bytes = oid.as_bytes();
        key.push(u8::try_from(oid_bytes.len()).expect(ITEM_PART_MAX_LEN_ERROR));
        key.extend_from_slice(oid_bytes);

        if let Some(fragment) = fragment_oid {
            key.push(discriminators::object::FRAGMENT);

            let fragment_bytes = fragment.as_bytes();
            key.push(u8::try_from(fragment_bytes.len()).expect(ITEM_PART_MAX_LEN_ERROR));
            key.extend_from_slice(fragment_bytes);
        }

        debug_assert!(key.len() <= capacity, "{} > {capacity}", key.len());

        key
    }

    pub(super) fn object_data_key(
        bucket: &Bucket,
        oid: GenericOid,
        fragment_oid: Option<GenericOid>,
    ) -> Vec<u8> {
        let mut key = object_key(bucket, oid, fragment_oid);

        if fragment_oid.is_some() {
            key.push(discriminators::fragment::DATA);
        } else {
            key.push(discriminators::object::DATA);
        }

        key
    }

    pub(super) fn object_metadata_key(
        bucket: &Bucket,
        oid: GenericOid,
        fragment_oid: Option<GenericOid>,
    ) -> Vec<u8> {
        let mut key = object_key(bucket, oid, fragment_oid);

        if fragment_oid.is_some() {
            key.push(discriminators::fragment::METADATA);
        } else {
            key.push(discriminators::object::METADATA);
        }

        key
    }
}

mod merge {
    pub(super) fn object_merge_operator(
        _key: &[u8],
        existing_val: Option<&[u8]>,
        operands: &rocksdb::MergeOperands,
    ) -> Option<Vec<u8>> {
        concat_bytes(existing_val, operands)
    }

    fn concat_bytes(
        existing_val: Option<&[u8]>,
        operands: &rocksdb::MergeOperands,
    ) -> Option<Vec<u8>> {
        let current: &[u8] = existing_val.unwrap_or_default();

        let operands_total_len = operands.iter().fold(0, |acc, op| acc + op.len());

        let mut res: Vec<u8> = Vec::with_capacity(current.len() + operands_total_len);

        res.extend_from_slice(current);

        for op in operands {
            res.extend_from_slice(op);
        }

        assert!(
            !res.is_empty(),
            "{existing_val:?}, {operands:?}",
            operands = operands.iter().collect::<Vec<_>>()
        );

        Some(res)
    }
}

// MARK: - Boilerplate

impl fmt::Debug for ObjectStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use crate::util::fmt::AsPrettyRwLock;

        // NOTE: Deconstructing to future-proof this function.
        let Self {
            database,
            last_used,
            last_flushed,
            lock,
            write_options_builder,
        } = self;

        f.debug_struct("ObjectStore")
            .field("database", database)
            .field("last_used", &AsPrettyRwLock(last_used))
            .field("last_flushed", &AsPrettyRwLock(last_flushed))
            .field("lock", &AsPrettyRwLock(lock))
            .field("write_options_builder", write_options_builder)
            .finish_non_exhaustive()
    }
}
