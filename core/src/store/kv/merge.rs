// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

use std::hash::Hash;

use hashbrown::HashSet;
use indexmap::IndexMap;
use zerocopy::little_endian;

use crate::store::{kv::keys::ObjectMetaKeyParts, types::*};

use super::encoding::*;

/// This is an empirical value, which represents the average
/// amount of compression KV merge operations result to.
///
/// Don’t use it; it’s only used by Sonic Server to do some niche experimental
/// computation.
///
/// We just put it here hoping it’ll stay in sync with its related code.
pub const AVERAGE_MERGE_RATIO: u8 = 4;

/// Magic number used to indicate a `TermToIidsEntry` should be deleted.
///
/// `TermToIidsEntry` merge operations need to be able to remove entries, but
/// because we want merge operations to be associative (more efficient) we must
/// keep the same layout for operands and storage. Instead of adding a whole
/// byte to indicate “to delete”, which would be wasted in the index, we
/// leverage the immense value space of `timestamp` (`u64`) and indicate
/// deletion by using the following magic number.
///
/// This way, we can update the timestamp or the tf of an entry without reading
/// the database, by simply setting the other value to `0` (a `tf` of `0` is a
/// no-op in an addition, and a timestamp of `0` can be ignored as it makes no
/// sense in practice).
pub(crate) const TS_TOMBSTONE: Timestamp = Timestamp {
    micros: little_endian::I64::new(i64::MAX - 42),
};

/// See [`TS_TOMBSTONE`].
const TS_DEFAULT: little_endian::I64 = little_endian::I64::new(i64::MIN);

#[tracing::instrument(
    level = "trace",
    skip_all, fields(?key),
)]
pub(super) fn kv_merge_operator(
    key: &[u8],
    existing_val: Option<&[u8]>,
    operands: &rocksdb::MergeOperands,
) -> Option<Vec<u8>> {
    use super::keys::KvStoreKeyDiscriminator as D;
    use super::keys::KvStoreKeyParts;
    use super::keys::bucket_meta::BucketMetaKeyDiscriminator as BucketMetaD;
    use super::keys::object_meta::ObjectMetaKeyDiscriminator as ObjectMetaD;

    let KvStoreKeyParts {
        bucket: _,
        discriminator,
        route,
    } = KvStoreKeyParts::try_from(key).ok()?;

    let discriminator = match D::try_from(discriminator) {
        Ok(d) => d,
        Err(error) => {
            tracing::error!(?key, ?error, "kv_merge_operator: Invalid discriminator");
            return None;
        }
    };

    match discriminator {
        D::BucketMetaToValue => match BucketMetaD::try_from_kv_key_part(route) {
            Ok(BucketMetaD::IidIncr) => merge_int_max::<IidIncr>(existing_val, operands),
            Ok(BucketMetaD::ObjectCount) => merge_int_counter::<8, ObjectCount>(
                existing_val,
                operands,
                ObjectCount::saturating_add,
            ),
            Err(error) => {
                tracing::error!(?key, ?error, "kv_merge_operator: Unrecognized meta key");
                None
            }
        },
        D::TermToIids | D::TermToFragmentIids => {
            merge_int_set_diffs::<TermToIidsEntry>(existing_val, operands.iter())
        }
        D::IidToTerms => unique_int_list::<4>(existing_val, operands),
        D::ObjectMetaToValue => {
            let meta_key_parts = match ObjectMetaKeyParts::try_from(route) {
                Ok(parts) => parts,
                Err(error) => {
                    tracing::error!(?key, ?error, "kv_merge_operator: Invalid object meta key");
                    return None;
                }
            };

            match ObjectMetaD::try_from(meta_key_parts.discriminator) {
                Ok(ObjectMetaD::IidIncr) => merge_int_max::<IidIncr>(existing_val, operands),
                Ok(ObjectMetaD::FragmentCount) => merge_int_counter::<8, FragmentCount>(
                    existing_val,
                    operands,
                    FragmentCount::saturating_add,
                ),
                Err(error) => {
                    tracing::error!(
                        ?key,
                        ?error,
                        "kv_merge_operator: Unrecognized object meta key"
                    );
                    None
                }
            }
        }
        _ => {
            tracing::error!(?key, "kv_merge_operator: Unexpected merge key");
            None
        }
    }
}

/// This efficiently adds new values to an existing slice, removing duplicates
/// along the way.
fn unique_int_list<const WORD_LEN: usize>(
    existing_val: Option<&[u8]>,
    operands: &rocksdb::MergeOperands,
) -> Option<Vec<u8>> {
    let current: &[u8] = existing_val.unwrap_or_default();

    let operands_total_len = operands.iter().fold(0, |acc, op| acc + op.len());

    if current.is_empty() && operands_total_len == 0 {
        return Some(vec![]);
    }

    let mut res: Vec<u8> = Vec::with_capacity(current.len() + operands_total_len);

    // PERF: Assume values are already unique, to `memcpy` only once.
    res.extend_from_slice(current);

    let mut seen: HashSet<&[u8]> = HashSet::with_capacity(operands_total_len / WORD_LEN);

    for chunk in current.as_chunks::<WORD_LEN>().0 {
        seen.insert(chunk);
    }

    for op in operands {
        for chunk in op.as_chunks::<WORD_LEN>().0 {
            // Filter duplicate operands.
            if seen.insert(chunk) {
                res.extend_from_slice(chunk);
            }
        }
    }

    assert!(
        !res.is_empty(),
        "{existing_val:?}, {operands:?}",
        operands = operands.iter().collect::<Vec<_>>()
    );

    Some(res)
}

trait Mergeable {
    type Key: Eq + Hash;
    type Value;

    fn merge_in(&self, map: &mut IndexMap<Self::Key, Self::Value>);

    fn cmp(
        k1: &Self::Key,
        v1: &Self::Value,
        k2: &Self::Key,
        v2: &Self::Value,
    ) -> std::cmp::Ordering;

    fn should_keep(&self) -> bool;

    fn as_bytes(&self) -> &[u8];
}

/// This efficiently adds **and removes** new values to an existing slice,
/// removing duplicates along the way.
fn merge_int_set_diffs<'op, T>(
    existing_val: Option<&[u8]>,
    operands: impl Iterator<Item = &'op [u8]>,
) -> Option<Vec<u8>>
where
    T: Mergeable,
    T: Sized + zerocopy::FromBytes + zerocopy::Immutable,
    T: From<(T::Key, T::Value)>,
{
    use zerocopy::FromBytes as _;

    // SAFETY: Diffs are encoded and decoded by `zerocopy`, which ensures layout stays coherent.

    let current: &[u8] = existing_val.unwrap_or_default();
    let current_states: &[T] = <[T]>::ref_from_bytes(current).unwrap();

    // NOTE: Chances are very high the final set will be at least `current_states.len()`
    //   long (unless most diffs are deletions). `IndexMap::with_capacity` is $O(n)$ and
    //   a lot of entries might get de-duplicated so we better not pre-allocate that much.
    let mut map: IndexMap<T::Key, T::Value> = IndexMap::with_capacity(current_states.len());

    for state in current_states {
        state.merge_in(&mut map);
    }

    for op in operands {
        let diffs: &[T] = <[T]>::ref_from_bytes(op).unwrap();

        for diff in diffs {
            diff.merge_in(&mut map);
        }
    }

    // NOTE: We reverse the sort here then reverse the iterator later so we can
    //   have a stable sort that gives higher precedence to latest values.
    map.sort_by(|k1, v1, k2, v2| T::cmp(k1, v1, k2, v2).reverse());

    let mut res = Vec::with_capacity(map.len());

    for diff in map.into_iter().rev().map(T::from).filter(T::should_keep) {
        res.extend_from_slice(diff.as_bytes());
    }

    Some(res)
}

/// Checks that tf is used for sorting, and that tombstones work as expected.
#[cfg(test)]
#[test]
fn test_merge_term_to_iids_tf() {
    use zerocopy::IntoBytes as _;

    fn entry(iid: impl Into<GenericIid>, tf: u8) -> TermToIidsEntry {
        TermToIidsEntry::new(iid.into(), tf, Timestamp::from(time::Timestamp::UNIX_EPOCH))
    }

    fn tombstone(iid: impl Into<GenericIid>) -> TermToIidsEntry {
        TermToIidsEntry::new(iid.into(), 0, TS_TOMBSTONE)
    }

    let existing = [
        entry(0, 11), // IID 0
        entry(1, 12), // IID 1
        entry(2, 13), // IID 2
    ];

    let op1 = [
        entry(0, 3),  // PUSH again on IID 0
        entry(3, 14), // PUSH IID 3 (new)
        tombstone(2), // FLUSHO IID 2
    ];
    let op2 = [
        entry(0, 4),  // PUSH again on IID 0
        tombstone(1), // FLUSHO IID 1
        entry(2, 2),  // PUSH again on IID 2 (re-index)
        entry(0, 5),  // PUSH again on IID 0
        entry(3, 9),  // PUSH again on IID 3
    ];

    let res = merge_int_set_diffs::<TermToIidsEntry>(
        Some(existing.as_bytes()),
        [op1.as_bytes(), op2.as_bytes()].into_iter(),
    )
    .unwrap();

    let expected = [
        // IID 1 should be gone
        entry(3, 23), // IID 3 should be the first (highest tf + most recent)
        entry(0, 23),
        entry(2, 2), // IID 2 should be last (lowest tf)
    ];

    assert_eq!(res, expected.as_bytes());
}

/// Checks that timestamp is used for sorting, and that it has a lower
/// precedence than tf.
#[cfg(test)]
#[test]
fn test_merge_term_to_iids_ts() {
    use zerocopy::IntoBytes as _;

    fn entry(iid: impl Into<GenericIid>, tf: u8, ts: i64) -> TermToIidsEntry {
        TermToIidsEntry::new(iid.into(), tf, Timestamp { micros: ts.into() })
    }

    let existing = [
        entry(0, 11, 1000), // IID 0
        entry(1, 12, 1001), // IID 1
        entry(2, 12, 1002), // IID 2
    ];

    let op1 = [
        entry(0, 0, 1005), // Update IID 0 timestamp
        entry(3, 12, 995), // PUSH IID 3 (new)
        entry(2, 0, 990),  // Update IID 2 timestamp
    ];
    let op2 = [
        entry(0, 0, 1006), // Update IID 0 timestamp
        entry(0, 0, 1007), // Update IID 0 timestamp
    ];

    let res = merge_int_set_diffs::<TermToIidsEntry>(
        Some(existing.as_bytes()),
        [op1.as_bytes(), op2.as_bytes()].into_iter(),
    )
    .unwrap();

    let expected = [
        entry(1, 12, 1001), // IID 1 should be first (highest tf + most recent)
        entry(3, 12, 995),  // IID 3 should be second (highest tf + not most recent)
        entry(2, 12, 990),  // IID 2 should be second (highest tf + least recent)
        entry(0, 11, 1007), // IID 0 should be last (lowest tf)
    ];

    assert_eq!(res, expected.as_bytes());
}

/// This keeps only the maximum integer.
///
/// It’s used for `IIDIncr`, where we can’t guarantee the order in which
/// incremental values will effectively be written.
fn merge_int_max<'a, T>(
    existing_val: Option<&'a [u8]>,
    operands: &'a rocksdb::MergeOperands,
) -> Option<Vec<u8>>
where
    T: zerocopy::FromBytes + zerocopy::Immutable + zerocopy::KnownLayout,
    T: Default,
    T: zerocopy::IntoBytes,
    T: PartialOrd,
{
    let mut res = match existing_val {
        Some(bytes) => match T::read_from_bytes(bytes) {
            Ok(initial_value) => initial_value,
            Err(error) => panic!("merge_int_max: Invalid initial value: {error}"),
        },
        None if operands.is_empty() => return None,
        None => T::default(),
    };

    for op in operands {
        match T::read_from_bytes(op) {
            Ok(new_val) => {
                if new_val > res {
                    res = new_val;
                }
            }
            Err(error) => {
                debug_assert!(false, "{error}");

                tracing::error!("merge_int_max received an incorrect operand: {error}. Ignoring.");

                continue;
            }
        }
    }

    Some(res.as_bytes().to_vec())
}

/// This implements a counter (as `i64`).
///
/// It’s used for `ObjectCount`, where we have to add **and remove** `1`.
///
/// We can’t keep `u64` as value space, because of how operands are merged
/// together. If we used a `u64` accumulator and `i64` operands, the last merge
/// operation would yield incorrect results. On `n` iterations, `existing_val`
/// would be `None` and `operands` filled with `i64` values. Those values would
/// be merged into `0u64` and returned as a `u64` counter. On last iteration,
/// all `n` intermediate counters would be passed as operands, and we’d have no
/// way to know that they’re now encoded as `u64`. In addition, if one merge
/// operation gets `(None, [-1, -1])` and another `(None, [1, 1, 1])`, the
/// final counter value would be `3`; which is incorrect (expected: `1`).
fn merge_int_counter<'a, const WORD_LEN: usize, T>(
    existing_val: Option<&'a [u8]>,
    operands: &'a rocksdb::MergeOperands,
    saturating_add: fn(T, &T) -> T,
) -> Option<Vec<u8>>
where
    T: zerocopy::FromBytes + zerocopy::Immutable + zerocopy::KnownLayout,
    T: Default,
    T: zerocopy::IntoBytes,
{
    let mut res = match existing_val {
        Some(bytes) => match T::read_from_bytes(bytes) {
            Ok(initial_value) => initial_value,
            Err(error) => panic!("merge_int_counter: Invalid initial value: {error}"),
        },
        None if operands.is_empty() => return None,
        None => T::default(),
    };

    for op in operands {
        match T::ref_from_bytes(op) {
            Ok(diff) => {
                res = saturating_add(res, diff);
            }
            Err(error) => {
                debug_assert!(false, "{error}");

                tracing::error!("merge_int_counter received incorrect operand: {error}. Ignoring.");

                continue;
            }
        }
    }

    Some(res.as_bytes().to_vec())
}

// MARK: Term-To-IIDs

// WARN: It’s important to use an encoding that’s compatible no matter the
//   system endianness!
#[derive(Clone, Copy, PartialEq, Eq)]
#[derive(
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::Immutable,
    zerocopy::Unaligned
)]
#[repr(C, packed)]
pub struct TermToIidsEntry {
    iid: RawIid,

    // NOTE: It’s okay to use a u8 here, as BM25 saturation causes tf values > 256
    //   to have almost the same score. Saving one byte here is a huge win in terms
    //   of index size so it’s a worth it trade-off.
    tf: u8,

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

        // `TS_TOMBSTONE` and `0` are reserved values. Because timestamps have
        // microsecond precision, and a 1 microsecond difference makes no
        // difference in a real world Sonic index, we can just add one µs
        // instead of refusing the value later or misinterpreting it.
        if micros == TS_DEFAULT.get() || micros == TS_TOMBSTONE.micros.get() {
            const _: () = debug_assert!(TS_DEFAULT.get() < i64::MAX);
            const _: () = debug_assert!(TS_TOMBSTONE.micros.get() < i64::MAX);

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

impl Mergeable for TermToIidsEntry {
    type Key = RawIid;
    type Value = (u8, Timestamp);

    fn merge_in(&self, map: &mut IndexMap<Self::Key, Self::Value>) {
        map.entry(self.iid)
            .and_modify(|acc| {
                if self.timestamp == TS_TOMBSTONE {
                    acc.1 = TS_TOMBSTONE;
                    acc.0 = 0;
                } else {
                    acc.0 = acc.0.saturating_add(self.tf);
                    if self.timestamp.micros != TS_DEFAULT {
                        acc.1 = self.timestamp;
                    }
                }
            })
            .or_insert((self.tf, self.timestamp));
    }

    fn cmp(
        _k1: &RawIid,
        v1: &(u8, Timestamp),
        _k2: &RawIid,
        v2: &(u8, Timestamp),
    ) -> std::cmp::Ordering {
        v1.0.cmp(&v2.0)
            .reverse()
            .then_with(|| v1.1.cmp(&v2.1).reverse())
    }

    #[inline]
    fn should_keep(&self) -> bool {
        // NOTE: This is where tombstones are taken into account.
        self.timestamp != TS_TOMBSTONE
    }

    #[inline]
    fn as_bytes(&self) -> &[u8] {
        zerocopy::IntoBytes::as_bytes(self)
    }
}

impl TermToIidsEntry {
    #[inline]
    pub const fn new(iid: GenericIid, tf: u8, timestamp: Timestamp) -> Self {
        Self {
            iid: iid.into_inner(),
            tf,
            timestamp,
        }
    }

    #[inline]
    pub const fn iid(&self) -> GenericIid {
        GenericIid::new(self.iid)
    }

    #[inline]
    pub const fn tf(&self) -> u8 {
        self.tf
    }

    #[inline]
    pub const fn timestamp(&self) -> &Timestamp {
        &self.timestamp
    }
}

impl From<(RawIid, (u8, Timestamp))> for TermToIidsEntry {
    #[inline]
    fn from((iid, (tf, timestamp)): (RawIid, (u8, Timestamp))) -> Self {
        Self { iid, tf, timestamp }
    }
}

// MARK: IID-To-Terms

// WARN: It’s important to use an encoding that’s compatible no matter the
//   system endianness!
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[derive(
    zerocopy::FromBytes,
    zerocopy::IntoBytes,
    zerocopy::Immutable,
    zerocopy::Unaligned
)]
#[repr(C, packed)]
pub struct IidToTermsEntry {
    term_hash: little_endian::U32,
}

impl IidToTermsEntry {
    #[inline]
    pub const fn new(term_hash: StoreTermHash) -> Self {
        Self {
            term_hash: term_hash.into_inner(),
        }
    }

    #[inline]
    pub const fn into_term_hash(self) -> StoreTermHash {
        let Self { term_hash, .. } = self;
        StoreTermHash::new(term_hash)
    }

    #[inline]
    pub const fn term_hash(&self) -> StoreTermHash {
        StoreTermHash::new(self.term_hash)
    }
}
