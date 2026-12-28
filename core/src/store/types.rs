// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2019, Valerian Saliou <valerian@valeriansaliou.name>
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

use zerocopy::little_endian;

use crate::Context as _;

pub(super) type Hash = u32;

// MARK: IID

// WARN: It’s important to use a raw encoding that’s compatible no matter the
//   system’s endianness!

#[cfg(not(feature = "short-iids"))]
mod iid_defs {
    pub(crate) type RawIid = zerocopy::little_endian::U64;
    pub(crate) type RawIidNative = u64;
    pub(crate) type RawIidKey = zerocopy::big_endian::U64;
    pub(crate) const RAW_IID_SIZE: usize = 8;

    pub(crate) type RawObjectCount = zerocopy::little_endian::I64;
    pub(crate) type RawObjectCountNative = i64;
}

#[cfg(feature = "short-iids")]
mod iid_defs {
    pub(crate) type RawIid = zerocopy::little_endian::U32;
    pub(crate) type RawIidNative = u32;
    pub(crate) type RawIidKey = zerocopy::big_endian::U32;
    pub(crate) const RAW_IID_SIZE: usize = 4;

    pub(crate) type RawObjectCount = zerocopy::little_endian::I32;
    pub(crate) type RawObjectCountNative = i32;
}

pub(crate) use iid_defs::*;

#[derive(Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd)]
#[derive(zerocopy::KnownLayout, zerocopy::Unaligned)]
#[derive(zerocopy::Immutable, zerocopy::IntoBytes, zerocopy::FromBytes)]
#[repr(transparent)]
pub struct GenericIid(RawIid);

impl_primitive_wrapper_utils!(GenericIid(RawIid));

impl GenericIid {
    // NOTE: We went for `into_inner` here instead of marking `.0` `pub(super)`
    //   so it’s easier to identify call sites and keep constuction via `From`.
    #[inline]
    pub(super) const fn into_inner(self) -> RawIid {
        self.0
    }
}

impl std::fmt::Display for GenericIid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self(n) = self;

        write!(f, "{n}")
    }
}

impl std::fmt::Debug for GenericIid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self, f)
    }
}

impl From<RawIidNative> for GenericIid {
    #[inline]
    fn from(value: RawIidNative) -> Self {
        Self(RawIid::new(value))
    }
}

// MARK: Object OID

// TODO: Rename “Object OID” to “Object EID”, and use the term “EID” (external ID)
//   to contrast with “IID” (internal ID). I(@RemiBardon) won’t do it for now as
//   I’m not sure Valerian would agree.

/// Generic user-provided (external) identifier.
///
/// Contrasts with internal identifiers (IIDs).
#[derive(zerocopy::FromBytes, zerocopy::Immutable, zerocopy::KnownLayout)]
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct GenericOid<'a>(StoreItemPart<'a>);

crate::util::impl_transparent_wrapper_utils!(Deref for GenericOid<'a>(StoreItemPart<'a>));
crate::util::impl_transparent_wrapper_utils!(From for GenericOid<'a>(StoreItemPart<'a>));
crate::util::impl_transparent_wrapper_utils!(Debug for GenericOid<'a>(StoreItemPart<'a>));
crate::util::impl_transparent_wrapper_utils!(Display for GenericOid<'a>(StoreItemPart<'a>));

impl<'a, T> PartialEq<T> for GenericOid<'a>
where
    str: PartialEq<T>,
{
    fn eq(&self, other: &T) -> bool {
        self.0.0.eq(other)
    }
}

impl<'a> GenericOid<'a> {
    #[allow(
        clippy::should_implement_trait,
        reason = "FromStr doesn’t support lifetimes"
    )]
    pub(crate) fn from_str(part: &'a str) -> Result<Self, crate::LeveledError> {
        StoreItemPart::from_str(part).map(Self)
    }

    #[inline]
    pub(crate) unsafe fn from_str_unchecked(part: &'a str) -> Self {
        Self(StoreItemPart(part))
    }
}

pub type GenericOidOwned = String;

impl<'a> From<GenericOid<'a>> for GenericOidOwned {
    fn from(value: GenericOid<'a>) -> Self {
        Self::from(value.as_str())
    }
}

// MARK: Bucket

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Bucket<'a>(StoreItemPart<'a>);

crate::util::impl_transparent_wrapper_utils!(Deref for Bucket<'a>(StoreItemPart<'a>));
crate::util::impl_transparent_wrapper_utils!(From for Bucket<'a>(StoreItemPart<'a>));
crate::util::impl_transparent_wrapper_utils!(Debug for Bucket<'a>(StoreItemPart<'a>));
crate::util::impl_transparent_wrapper_utils!(Display for Bucket<'a>(StoreItemPart<'a>));

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct BucketOwned(String);

crate::util::impl_transparent_wrapper_utils!(Deref for BucketOwned(String));
crate::util::impl_transparent_wrapper_utils!(Debug for BucketOwned(String));
crate::util::impl_transparent_wrapper_utils!(Display for BucketOwned(String));

impl<'a> From<Bucket<'a>> for BucketOwned {
    fn from(value: Bucket<'a>) -> Self {
        Self(value.0.0.to_owned())
    }
}

impl<'a> From<&'a BucketOwned> for Bucket<'a> {
    fn from(value: &'a BucketOwned) -> Self {
        Self(StoreItemPart(value.0.as_str()))
    }
}

impl<'a> Bucket<'a> {
    #[inline]
    pub(crate) unsafe fn from_str_unchecked(part: &'a str) -> Self {
        Self(StoreItemPart(part))
    }
}

impl std::str::FromStr for BucketOwned {
    type Err = crate::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        StoreItemPart::from_str(s)
            .map(|part| Self(part.0.to_owned()))
            .context("Invalid bucket")
    }
}

// MARK: Term hash

/// Remember to use [`crate::util::hash::NoopU32HasherBuilder`], as
/// `StoreTermHash` values are already hashed (by xxHash)!
#[derive(zerocopy::FromBytes, zerocopy::Immutable, zerocopy::KnownLayout)]
#[derive(zerocopy::IntoBytes)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct StoreTermHash(little_endian::U32);

impl_primitive_wrapper_utils!(StoreTermHash(little_endian::U32));

impl StoreTermHash {
    // NOTE: We went for `into_inner` here instead of marking `.0` `pub(super)`
    //   so it’s easier to identify call sites and keep constuction via `From`.
    #[inline]
    pub(super) const fn into_inner(self) -> little_endian::U32 {
        self.0
    }
}

impl From<&str> for StoreTermHash {
    fn from(term: &str) -> Self {
        use std::hash::Hasher as _;
        use twox_hash::XxHash32;

        let mut hasher = XxHash32::with_seed(0);

        hasher.write(term.as_bytes());

        Self((hasher.finish() as u32).into())
    }
}

impl From<u32> for StoreTermHash {
    fn from(hash: u32) -> Self {
        Self(hash.into())
    }
}

impl std::fmt::Display for StoreTermHash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self(n) = self;

        write!(f, "<{n:0>8x}>")
    }
}

impl std::fmt::Debug for StoreTermHash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self, f)
    }
}

#[cfg(test)]
mod tests_store_term_hash {
    use super::*;

    #[test]
    fn it_hashes_term() {
        assert_eq!(StoreTermHash::from("hash:1").0, 3637660813);
        assert_eq!(StoreTermHash::from("hash:2").0, 3577985381);
        assert_eq!(StoreTermHash::from("hash:3").0, 724158430);
        assert_eq!(StoreTermHash::from("hash:4").0, 618576593);
    }
}

// MARK: Item part

#[derive(zerocopy::FromBytes, zerocopy::Immutable, zerocopy::KnownLayout)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct StoreItemPart<'a>(&'a str);

crate::util::impl_transparent_wrapper_utils!(Deref for StoreItemPart<'a>(&'a str));
crate::util::impl_transparent_wrapper_utils!(Debug for StoreItemPart<'a>(&'a str));

const STORE_ITEM_PART_LEN_MIN: usize = 1;
// NOTE: Because of how keys are constructed, this cannot go higher than `u8::MAX` (255).
const STORE_ITEM_PART_LEN_MAX: usize = 128;
const STORE_ITEM_PART_LEN_RANGE: std::ops::RangeInclusive<usize> =
    STORE_ITEM_PART_LEN_MIN..=STORE_ITEM_PART_LEN_MAX;

pub(super) const ITEM_PART_MAX_LEN_ERROR: &str =
    "Item part lengths should always be <= 128 (STORE_ITEM_PART_LEN_MAX).";

impl<'a> StoreItemPart<'a> {
    #[allow(
        clippy::should_implement_trait,
        reason = "FromStr doesn’t support lifetimes"
    )]
    fn from_str(part: &'a str) -> Result<Self, crate::LeveledError> {
        let len = part.len();

        if !STORE_ITEM_PART_LEN_RANGE.contains(&len) {
            return Err(crate::warning!(
                "Invalid length (allowed: {STORE_ITEM_PART_LEN_RANGE:?})"
            ));
        }

        if !part.is_ascii() {
            return Err(crate::warning!("Only ASCII is allowed"));
        }

        Ok(StoreItemPart(part))
    }

    pub fn to_compact(&self) -> Hash {
        use std::hash::Hasher as _;
        use twox_hash::XxHash32;

        let mut hasher = XxHash32::with_seed(0);

        hasher.write(self.0.as_bytes());
        hasher.finish() as u32
    }

    #[inline]
    pub const fn as_str(self) -> &'a str {
        self.0
    }
}

impl<'a> std::fmt::Display for StoreItemPart<'a> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&self, f)
    }
}

impl StoreItemPart<'static> {
    #[inline]
    pub const fn from_static(value: &'static str) -> Self {
        Self(value)
    }
}

impl From<&'static str> for StoreItemPart<'static> {
    fn from(value: &'static str) -> Self {
        Self(value)
    }
}

pub enum StoreItemBuilder {}

#[derive(Debug, thiserror::Error)]
pub enum StoreItemError {
    #[error("Invalid collection ID")]
    InvalidCollection(#[source] crate::LeveledError),
    #[error("Invalid bucket ID")]
    InvalidBucket(#[source] crate::LeveledError),
    #[error("Invalid object ID")]
    InvalidObject(#[source] crate::LeveledError),
    #[error("Invalid fragment ID")]
    InvalidFragment(#[source] crate::LeveledError),
}

use StoreItemError::*;

impl StoreItemBuilder {
    /// Validate & box collection.
    pub fn from_depth_1<'a>(collection: &'a str) -> Result<StoreItemPart<'a>, StoreItemError> {
        StoreItemPart::from_str(collection).map_err(InvalidCollection)
    }

    /// Validate & box collection + bucket.
    pub fn from_depth_2<'a>(
        collection: &'a str,
        bucket: &'a str,
    ) -> Result<(StoreItemPart<'a>, Bucket<'a>), StoreItemError> {
        let collection_item = StoreItemPart::from_str(collection).map_err(InvalidCollection)?;
        let bucket_item = StoreItemPart::from_str(bucket).map_err(InvalidBucket)?;

        Ok((collection_item, Bucket::from(bucket_item)))
    }

    /// Validate & box collection + bucket + object.
    pub fn from_depth_3<'a>(
        collection: &'a str,
        bucket: &'a str,
        object: &'a str,
    ) -> Result<(StoreItemPart<'a>, Bucket<'a>, GenericOid<'a>), StoreItemError> {
        let collection_item = StoreItemPart::from_str(collection).map_err(InvalidCollection)?;
        let bucket_item = StoreItemPart::from_str(bucket).map_err(InvalidBucket)?;
        let object_item = StoreItemPart::from_str(object).map_err(InvalidObject)?;

        Ok((
            collection_item,
            Bucket::from(bucket_item),
            GenericOid::from(object_item),
        ))
    }

    /// Validate & box collection + bucket + object + optional fragment.
    pub fn from_depth_3_or_4<'a>(
        collection: &'a str,
        bucket: &'a str,
        object: &'a str,
        fragment: Option<&'a str>,
    ) -> Result<
        (
            StoreItemPart<'a>,
            Bucket<'a>,
            GenericOid<'a>,
            Option<GenericOid<'a>>,
        ),
        StoreItemError,
    > {
        let (collection, bucket, object) = Self::from_depth_3(collection, bucket, object)?;

        let fragment = fragment
            .map(GenericOid::from_str)
            .transpose()
            .map_err(InvalidFragment)?;

        Ok((collection, bucket, object, fragment))
    }

    /// Validate & box collection + bucket + object + fragment.
    pub fn from_depth_4<'a>(
        collection: &'a str,
        bucket: &'a str,
        object: &'a str,
        fragment: &'a str,
    ) -> Result<
        (
            StoreItemPart<'a>,
            Bucket<'a>,
            GenericOid<'a>,
            GenericOid<'a>,
        ),
        StoreItemError,
    > {
        let (collection, bucket, object) = Self::from_depth_3(collection, bucket, object)?;

        let fragment = GenericOid::from_str(fragment).map_err(InvalidFragment)?;

        Ok((collection, bucket, object, fragment))
    }
}

// MARK: Term frequency

pub type Tf = TermFrequency;

// NOTE: It’s okay to use a u8 here, as BM25 saturation causes tf values > 256
//   to have almost the same score. Saving one byte here is a huge win in terms
//   of index size so it’s a worth it trade-off.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[derive(zerocopy::KnownLayout, zerocopy::Unaligned)]
#[derive(zerocopy::Immutable, zerocopy::IntoBytes, zerocopy::FromBytes)]
#[repr(transparent)]
pub struct TermFrequency(u8);

impl TermFrequency {
    pub fn increment(&mut self, value: u8) {
        *self = Self(self.0.saturating_add(value));
    }
}

impl_primitive_wrapper_utils!(TermFrequency(u8));
crate::util::impl_transparent_wrapper_utils!(Debug for TermFrequency(u8));
crate::util::impl_transparent_wrapper_utils!(AddAssign for TermFrequency(u8));

// MARK: IIDIncr counter

#[derive(zerocopy::FromBytes, zerocopy::Immutable, zerocopy::KnownLayout)]
#[derive(zerocopy::IntoBytes)]
#[derive(Clone, Copy, Default, PartialEq, PartialOrd)]
#[repr(transparent)]
pub struct IidIncr(pub(super) GenericIid);

impl IidIncr {
    #[inline]
    pub(crate) const fn increment(&mut self) {
        self.0.0 = RawIid::new(self.0.0.get().saturating_add(1));
    }

    #[inline]
    pub(crate) const fn into_inner(self) -> GenericIid {
        self.0
    }
}

crate::util::impl_transparent_wrapper_utils!(Debug for IidIncr(StoreObjectIid));
crate::util::impl_transparent_wrapper_utils!(From for IidIncr(GenericIid));

// MARK: ObjectCount counter

#[derive(zerocopy::FromBytes, zerocopy::Immutable, zerocopy::KnownLayout)]
#[derive(zerocopy::IntoBytes)]
#[derive(Default)]
#[repr(transparent)]
pub struct ObjectCount(pub(super) RawObjectCount);

impl ObjectCount {
    #[inline]
    pub(super) const fn saturating_add(self, rhs: &Self) -> Self {
        Self(RawObjectCount::new(
            self.0.get().saturating_add(rhs.0.get()),
        ))
    }
}

crate::util::impl_transparent_wrapper_utils!(Debug for ObjectCount(RawObjectCountNative));

impl ObjectCount {
    #[allow(dead_code)]
    #[inline]
    pub(crate) const fn new(value: RawObjectCountNative) -> Self {
        Self(RawObjectCount::new(value))
    }

    #[cfg(not(feature = "short-iids"))]
    #[inline]
    pub(crate) fn from_lossy(value: RawIidNative) -> Self {
        Self(RawObjectCount::new(crate::util::u64_to_i64_lossy(value)))
    }

    #[cfg(feature = "short-iids")]
    #[inline]
    pub(crate) fn from_lossy(value: RawIidNative) -> Self {
        Self(RawObjectCount::new(crate::util::u32_to_i32_lossy(value)))
    }
}

// MARK: FragmentCount counter

#[derive(zerocopy::FromBytes, zerocopy::Immutable, zerocopy::KnownLayout)]
#[derive(zerocopy::IntoBytes)]
#[derive(Default)]
#[repr(transparent)]
pub struct FragmentCount(pub(super) RawObjectCount);

impl FragmentCount {
    #[inline]
    pub(super) const fn saturating_add(self, rhs: &Self) -> Self {
        Self(RawObjectCount::new(
            self.0.get().saturating_add(rhs.0.get()),
        ))
    }
}

crate::util::impl_transparent_wrapper_utils!(Debug for FragmentCount(RawObjectCountNative));

impl FragmentCount {
    #[allow(dead_code)]
    #[inline]
    pub(crate) const fn new(value: RawObjectCountNative) -> Self {
        Self(RawObjectCount::new(value))
    }

    #[cfg(not(feature = "short-iids"))]
    #[inline]
    pub(crate) fn from_lossy(value: RawIidNative) -> Self {
        Self(RawObjectCount::new(crate::util::u64_to_i64_lossy(value)))
    }

    #[cfg(feature = "short-iids")]
    #[inline]
    pub(crate) fn from_lossy(value: RawIidNative) -> Self {
        Self(RawObjectCount::new(crate::util::u32_to_i32_lossy(value)))
    }
}

// MARK: - Timestamp

const TS_DEFAULT: little_endian::I64 = little_endian::I64::new(i64::MIN);

// WARN: It’s important to use an encoding that’s compatible no matter the
//   system endianness!
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[derive(zerocopy::FromBytes, zerocopy::Immutable, zerocopy::KnownLayout)]
#[derive(zerocopy::IntoBytes)]
#[repr(transparent)]
pub struct Timestamp {
    micros: little_endian::I64,
}

impl Timestamp {
    #[inline]
    pub const fn new(micros: i64) -> Self {
        Self {
            micros: little_endian::I64::new(micros),
        }
    }
}

impl From<std::time::SystemTime> for Timestamp {
    #[inline]
    fn from(time: std::time::SystemTime) -> Self {
        let mut micros = crate::util::i128_to_i64_lossy({
            use crate::util::u128_to_i128_lossy;
            use std::time::UNIX_EPOCH;

            match time.duration_since(UNIX_EPOCH) {
                Ok(duration) => u128_to_i128_lossy(duration.as_micros()),
                Err(error) => -u128_to_i128_lossy(error.duration().as_micros()),
            }
        });

        // `TS_DEFAULT` is a reserved value. Because timestamps have
        // microsecond precision, and a 1 microsecond difference makes no
        // difference in a real world Sonic index, we can just add one µs
        // instead of refusing the value later or misinterpreting it.
        if micros == TS_DEFAULT.get() {
            const _: () = debug_assert!(TS_DEFAULT.get() < i64::MAX);

            // SAFETY: `micros < i64::MAX`
            micros = unsafe { micros.unchecked_add(1) };
        }

        Self {
            micros: little_endian::I64::from(micros),
        }
    }
}

#[cfg(feature = "time")]
impl From<time::Timestamp> for Timestamp {
    #[inline]
    fn from(time: time::Timestamp) -> Self {
        Self::from(std::time::SystemTime::from(time))
    }
}

impl Default for Timestamp {
    #[inline]
    fn default() -> Self {
        Self { micros: TS_DEFAULT }
    }
}

impl std::fmt::Debug for Timestamp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self { micros } = self;

        write!(f, "{micros}µs")
    }
}

// MARK: - Tests

#[cfg(test)]
mod tests_store_item_builder {
    use super::*;

    #[test]
    fn it_builds_store_item_depth_1() {
        assert_eq!(
            StoreItemBuilder::from_depth_1("c:test:1").map_err(|e| format!("{e:#}")),
            Ok(StoreItemPart("c:test:1"))
        );
        assert_eq!(
            StoreItemBuilder::from_depth_1("").map_err(|e| format!("{e:#}")),
            Err("Invalid collection ID".to_owned())
        );
    }

    #[test]
    fn it_builds_store_item_depth_2() {
        assert_eq!(
            StoreItemBuilder::from_depth_2("c:test:2", "b:test:2").map_err(|e| format!("{e:#}")),
            Ok((StoreItemPart("c:test:2"), StoreItemPart("b:test:2").into()))
        );
        assert_eq!(
            StoreItemBuilder::from_depth_2("", "b:test:2").map_err(|e| format!("{e:#}")),
            Err("Invalid collection ID".to_owned())
        );
        assert_eq!(
            StoreItemBuilder::from_depth_2("c:test:2", "").map_err(|e| format!("{e:#}")),
            Err("Invalid bucket ID".to_owned())
        );
    }

    #[test]
    fn it_builds_store_item_depth_3() {
        assert_eq!(
            StoreItemBuilder::from_depth_3("c:test:3", "b:test:3", "o:test:3")
                .map_err(|e| format!("{e:#}")),
            Ok((
                StoreItemPart("c:test:3"),
                StoreItemPart("b:test:3").into(),
                StoreItemPart("o:test:3").into()
            ))
        );
        assert_eq!(
            StoreItemBuilder::from_depth_3("", "b:test:3", "o:test:3")
                .map_err(|e| format!("{e:#}")),
            Err("Invalid collection ID".to_owned())
        );
        assert_eq!(
            StoreItemBuilder::from_depth_3("c:test:3", "", "o:test:3")
                .map_err(|e| format!("{e:#}")),
            Err("Invalid bucket ID".to_owned())
        );
        assert_eq!(
            StoreItemBuilder::from_depth_3("c:test:3", "b:test:3", "")
                .map_err(|e| format!("{e:#}")),
            Err("Invalid object ID".to_owned())
        );
    }
}

// MARK: - Collection hash

#[derive(PartialEq, Eq, Hash, Clone, Copy)]
pub struct CollectionHash(Hash);

impl CollectionHash {
    pub fn from_hash(collection_hash: Hash) -> CollectionHash {
        CollectionHash(collection_hash)
    }

    pub fn from_part(collection: StoreItemPart) -> CollectionHash {
        CollectionHash(collection.to_compact())
    }

    /// Filesystem path components are hex-encoded (via `format!("{:x}")`), we
    /// must convert it back into proper `u32` otherwise roundtrips will fail.
    #[inline]
    pub fn try_from_hex(collection_hash: &str) -> Result<CollectionHash, crate::Error> {
        let collection_hash = super::generic::u32_from_hex(collection_hash).map(u32::from_le)?;

        Ok(Self::from_hash(collection_hash))
    }

    #[inline]
    pub fn to_hex(&self) -> String {
        format!("{:x}", self.0.to_le())
    }
}

pub trait AsCollectionHash {
    fn as_collection_hash(&self) -> &Hash;
}

impl<T: AsCollectionHash> AsCollectionHash for &T {
    fn as_collection_hash(&self) -> &Hash {
        (*self).as_collection_hash()
    }
}

impl AsCollectionHash for CollectionHash {
    fn as_collection_hash(&self) -> &Hash {
        &self.0
    }
}

impl<'a> From<StoreItemPart<'a>> for CollectionHash {
    #[inline]
    fn from(collection: StoreItemPart<'a>) -> Self {
        Self::from_part(collection)
    }
}

impl std::fmt::Display for CollectionHash {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let Self(collection_hash) = self;

        write!(f, "<{collection_hash:x}>")
    }
}

impl std::fmt::Debug for CollectionHash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self, f)
    }
}

// MARK: - Helpers

macro_rules! impl_primitive_wrapper_utils {
    ($t:ident($wrapped:path)) => {
        impl $t {
            pub const fn new(value: $wrapped) -> Self {
                Self(value)
            }
        }

        impl From<$wrapped> for $t {
            fn from(value: $wrapped) -> Self {
                Self(value)
            }
        }

        impl From<&$t> for $wrapped {
            fn from(value: &$t) -> Self {
                value.0
            }
        }

        crate::util::impl_transparent_wrapper_utils!(Deref for $t($wrapped));
    };
}
use impl_primitive_wrapper_utils;
