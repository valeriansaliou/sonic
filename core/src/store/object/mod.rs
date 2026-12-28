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
use crate::store::rocksdb::util::RocksDbKeyPrefixIter;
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
        vec![(None, keys::bucket_range(bucket))]
    }
}

impl Drop for ObjectStore {
    fn drop(&mut self) {
        // Flush to disk, to ensure no data is ever lost.
        self.flush().unwrap()
    }
}

impl ObjectStore {
    pub fn bucket_prefixes(&self) -> impl Iterator<Item = Result<Vec<u8>, crate::Error>> {
        RocksDbKeyPrefixIter::new(
            &self.database.conn,
            rocksdb::PrefixRange(vec![]),
            keys::extract_bucket_prefix,
        )
    }

    pub fn object_prefixes(
        &self,
        bucket_prefix: Vec<u8>,
    ) -> impl Iterator<Item = Result<Vec<u8>, crate::Error>> {
        let bucket_prefix_len = bucket_prefix.len();

        let mut object_range_prefix = bucket_prefix;
        object_range_prefix.push(keys::discriminators::bucket::OBJECT);

        RocksDbKeyPrefixIter::new(
            &self.database.conn,
            rocksdb::PrefixRange(object_range_prefix),
            move |key| keys::extract_object_prefix(key, bucket_prefix_len),
        )
    }

    pub fn fragment_prefixes(
        &self,
        object_prefix: Vec<u8>,
    ) -> impl Iterator<Item = Result<Vec<u8>, crate::Error>> {
        let object_prefix_len = object_prefix.len();

        let mut fragment_range_prefix = object_prefix;
        fragment_range_prefix.push(keys::discriminators::object::FRAGMENT);

        RocksDbKeyPrefixIter::new(
            &self.database.conn,
            rocksdb::PrefixRange(fragment_range_prefix),
            move |key| keys::extract_fragment_prefix(key, object_prefix_len),
        )
    }

    pub fn get_object_data<'a>(
        &'a self,
        object_prefix: &[u8],
        opts: &rocksdb::ReadOptions,
    ) -> Result<Option<impl AsRef<[u8]> + use<'a>>, rocksdb::Error> {
        let mut key = Vec::with_capacity(object_prefix.len() + 1);
        key.extend_from_slice(object_prefix);
        key.push(keys::discriminators::object::DATA);

        self.database().get_pinned_opt(key, opts)
    }

    pub fn get_object_metadata(
        &self,
        object_prefix: &[u8],
        opts: &rocksdb::ReadOptions,
    ) -> Result<Option<FragmentMetadata>, crate::Error> {
        use zerocopy::FromBytes as _;

        let mut key = Vec::with_capacity(object_prefix.len() + 1);
        key.extend_from_slice(object_prefix);
        key.push(keys::discriminators::object::METADATA);

        let Some(bytes) = self.database().get_pinned_opt(key, opts)? else {
            return Ok(None);
        };

        match FragmentMetadata::read_from_bytes(&bytes) {
            Ok(meta) => Ok(Some(meta)),
            Err(error) => Err(crate::error!(error.to_string()).into()),
        }
    }

    pub fn get_fragment_data<'a>(
        &'a self,
        fragment_prefix: &[u8],
        opts: &rocksdb::ReadOptions,
    ) -> Result<Option<impl AsRef<[u8]> + use<'a>>, rocksdb::Error> {
        let mut key = Vec::with_capacity(fragment_prefix.len() + 1);
        key.extend_from_slice(fragment_prefix);
        key.push(keys::discriminators::fragment::DATA);

        self.database().get_pinned_opt(key, opts)
    }

    pub fn get_fragment_metadata(
        &self,
        fragment_prefix: &[u8],
        opts: &rocksdb::ReadOptions,
    ) -> Result<Option<FragmentMetadata>, crate::Error> {
        use zerocopy::FromBytes as _;

        let mut key = Vec::with_capacity(fragment_prefix.len() + 1);
        key.extend_from_slice(fragment_prefix);
        key.push(keys::discriminators::fragment::METADATA);

        let Some(bytes) = self.database().get_pinned_opt(key, opts)? else {
            return Ok(None);
        };

        match FragmentMetadata::read_from_bytes(&bytes) {
            Ok(meta) => Ok(Some(meta)),
            Err(error) => Err(crate::error!(error.to_string()).into()),
        }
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

        batch.put(
            keys::object_metadata_key(&self.bucket, oid, fragment_oid),
            metadata.as_bytes(),
        );
        batch.put(keys::object_data_key(&self.bucket, oid, fragment_oid), text);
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

        batch.put(
            keys::object_metadata_key(&self.bucket, oid, fragment_oid),
            metadata.as_bytes(),
        );
        batch.merge(keys::object_data_key(&self.bucket, oid, fragment_oid), text);
    }

    pub fn get_object_original(
        &self,
        oid: GenericOid,
        fragment_oid: Option<GenericOid>,
    ) -> Result<Option<impl AsRef<[u8]> + use<'a>>, rocksdb::Error> {
        let store_key: Vec<u8> = keys::object_data_key(&self.bucket, oid, fragment_oid);

        self.store.database().get_pinned(&store_key)
    }

    pub fn get_object_metadata(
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
#[derive(Clone, Default, PartialEq, Eq)]
#[repr(C, packed)]
pub struct FragmentMetadata {
    lang: OptionalLangCode,

    /// Timestamp associated to the object/fragment.
    ///
    /// While ingestion order used to be sufficient to keep data ordered, Sonic
    /// v2 bulk ingestion and index migration paths make it impossible to keep
    /// such information (and be correct). Because Sonic should still prioritize
    /// recent entries over old ones in case of scoring ties, we must store a
    /// timestamp.
    ///
    /// It’s unfortunate we have to use 8 whole bytes for this, but using 4
    /// would limit timestamps to `2106-02-07` which isn’t acceptable. By
    /// switching to 64-bit, we can support microsecond precision while still
    /// supporting basically any timestamp. Because Sonic operations are in the
    /// microsecond range, we can store a default timestamp of “now” to avoid
    /// forcing Sonic users to provide one, without worrying about conflicts
    /// (which would be numerous with second precision during a bulk ingestion).
    timestamp: Timestamp,
}

impl FragmentMetadata {
    pub fn new(lang: Option<whatlang::Lang>, timestamp: Timestamp) -> Self {
        let lang_opt = lang
            .map(LangCode::from)
            .map_or(OptionalLangCode::NONE, OptionalLangCode::some);

        Self {
            lang: lang_opt,
            timestamp,
        }
    }

    pub fn lang(&self) -> Option<whatlang::Lang> {
        self.lang.get().and_then(LangCode::to_lang)
    }

    pub fn timestamp(&self) -> &Timestamp {
        &self.timestamp
    }

    #[inline]
    pub fn into_timestamp(self) -> Timestamp {
        self.timestamp
    }
}

pub mod keys {
    use crate::store::{Bucket, GenericOid, ITEM_PART_MAX_LEN_ERROR};

    #[allow(dead_code)]
    pub mod discriminators {
        pub mod bucket {
            // WARN: Don’t change values here, it would break the index! Only add new cases.
            // NOTE: There’s only one case for now, but it’s there to future-proof the
            //   Object store index structure. It’s considered the source of truth in
            //   Sonic v2, we must keep it backward compatible.
            crate::util::impl_int_enum!(pub(crate) ObjectStoreBucketDiscriminator(pub u8):
                Object (OBJECT) = 0,
            );
        }

        pub mod object {
            // WARN: Don’t change values here, it would break the index! Only add new cases.
            // NOTE: There’s only one case for now, but it’s there to future-proof the
            //   Object store index structure. It’s considered the source of truth in
            //   Sonic v2, we must keep it backward compatible.
            crate::util::impl_int_enum!(pub(crate) ObjectStoreObjectDiscriminator(pub u8):
                Data (DATA) = 19,
                Metadata (METADATA) = 13,
                Fragment (FRAGMENT) = 2,
            );
        }

        pub mod fragment {
            // WARN: Don’t change values here, it would break the index! Only add new cases.
            // NOTE: There’s only one case for now, but it’s there to future-proof the
            //   Object store index structure. It’s considered the source of truth in
            //   Sonic v2, we must keep it backward compatible.
            crate::util::impl_int_enum!(pub(crate) ObjectStoreFragmentDiscriminator(pub u8):
                Data (DATA) = 31,
                Metadata (METADATA) = 25,
            );
        }
    }

    pub fn bucket_prefix(bucket: &Bucket) -> Vec<u8> {
        let bucket_bytes = bucket.as_bytes();

        let mut prefix = Vec::with_capacity(bucket_bytes.len() + 1);
        prefix.push(u8::try_from(bucket_bytes.len()).expect(ITEM_PART_MAX_LEN_ERROR));
        prefix.extend_from_slice(bucket_bytes);

        prefix
    }

    pub fn bucket_range(bucket: &Bucket) -> std::ops::Range<Vec<u8>> {
        let start = bucket_prefix(bucket);

        let mut end = Vec::clone(&start);
        // SAFETY: We’ve already pushed at least one byte.
        *end.last_mut().unwrap() += 1;

        start..end
    }

    pub fn object_range(object_prefix: Vec<u8>) -> std::ops::Range<Vec<u8>> {
        let start = object_prefix;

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

    /// Given `[3, f, o, o, OBJECT, 3, b, a, r, FRAGMENT, 3, b, a, z, DATA]`,
    /// extracts `[3, f, o, o]`.
    pub(super) fn extract_bucket_prefix(key: &[u8]) -> &[u8] {
        let bucket_len = usize::from(key[0]);

        // Soundness check.
        const _: () = assert!(size_of::<usize>() > size_of::<u8>());

        // SAFETY: `bucket_len` fits in a `u8` so `+1` cannot overflow as a `usize`.
        &key[..(bucket_len + 1)]
    }

    /// Given `[3, f, o, o, OBJECT, 3, b, a, r, FRAGMENT, 3, b, a, z, DATA]`,
    /// extracts `[f, o, o]`.
    pub(crate) fn extract_bucket(key: &[u8]) -> Bucket<'_> {
        let bucket_len = usize::from(key[0]);

        let bucket_bytes = &key[1..][..bucket_len];

        let bucket_str =
            str::from_utf8(bucket_bytes).expect("Key parts are valid UTF-8 per construction");

        // SAFETY: Conditions already checked before writing to the DB, and some
        //   of them already enforced by construction (e.g. max length).
        unsafe { Bucket::from_str_unchecked(bucket_str) }
    }

    /// Given `[3, f, o, o, OBJECT, 3, b, a, r, FRAGMENT, 3, b, a, z, DATA]`,
    /// extracts `[3, f, o, o, OBJECT, 3, b, a, r]`.
    pub(super) fn extract_object_prefix(key: &[u8], bucket_prefix_len: usize) -> &[u8] {
        // Soundness check.
        assert_eq!(key[bucket_prefix_len], discriminators::bucket::OBJECT);

        let object_len = usize::from(key[bucket_prefix_len + 1]);

        // Soundness check.
        const _: () = assert!(size_of::<usize>() > size_of::<u8>());

        // SAFETY: `object_len` fits in a `u8` so `+1` cannot overflow as a `usize`.
        &key[..(bucket_prefix_len + 1 + object_len + 1)]
    }

    /// Given `[3, f, o, o, OBJECT, 3, b, a, r, FRAGMENT, 3, b, a, z, DATA]`,
    /// extracts `[b, a, r]`.
    pub(crate) fn extract_object_oid(key: &[u8], bucket_prefix_len: usize) -> GenericOid<'_> {
        // Soundness check.
        assert_eq!(key[bucket_prefix_len], discriminators::bucket::OBJECT);

        let object_len = usize::from(key[bucket_prefix_len + 1]);

        let oid_bytes = &key[(bucket_prefix_len + 2)..][..object_len];

        let oid_str =
            str::from_utf8(oid_bytes).expect("Key parts are valid UTF-8 per construction");

        // SAFETY: Conditions already checked before writing to the DB, and some
        //   of them already enforced by construction (e.g. max length).
        unsafe { GenericOid::from_str_unchecked(oid_str) }
    }

    /// Given `[3, f, o, o, OBJECT, 3, b, a, r, FRAGMENT, 3, b, a, z, DATA]`,
    /// extracts `[3, f, o, o, OBJECT, 3, b, a, r, FRAGMENT, 3, b, a, z]`.
    pub(super) fn extract_fragment_prefix(key: &[u8], object_prefix_len: usize) -> &[u8] {
        // Soundness check.
        assert_eq!(key[object_prefix_len], discriminators::object::FRAGMENT);

        let fragment_len = usize::from(key[object_prefix_len + 1]);

        // Soundness check.
        const _: () = assert!(size_of::<usize>() > size_of::<u8>());

        // SAFETY: `fragment_len` fits in a `u8` so `+1` cannot overflow as a `usize`.
        &key[..(object_prefix_len + 1 + fragment_len + 1)]
    }

    /// Given `[3, f, o, o, OBJECT, 3, b, a, r, FRAGMENT, 3, b, a, z, DATA]`,
    /// extracts `[b, a, z]`.
    pub(crate) fn extract_fragment_oid(key: &[u8], object_prefix_len: usize) -> GenericOid<'_> {
        // Soundness check.
        assert_eq!(key[object_prefix_len], discriminators::object::FRAGMENT);

        let fragment_len = usize::from(key[object_prefix_len + 1]);

        let oid_bytes = &key[(object_prefix_len + 2)..][..fragment_len];

        let oid_str =
            str::from_utf8(oid_bytes).expect("Key parts are valid UTF-8 per construction");

        // SAFETY: Conditions already checked before writing to the DB, and some
        //   of them already enforced by construction (e.g. max length).
        unsafe { GenericOid::from_str_unchecked(oid_str) }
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
