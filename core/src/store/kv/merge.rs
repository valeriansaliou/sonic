// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

use std::hash::Hash;
use std::ops::AddAssign;

use hashbrown::HashSet;
use indexmap::IndexMap;
use zerocopy::little_endian;

use crate::store::types::*;
use crate::{AttachResult as _, Context};

/// This is an empirical value, which represents the average
/// amount of compression KV merge operations result to.
///
/// Don’t use it; it’s only used by Sonic Server to do some niche experimental
/// computation.
///
/// We just put it here hoping it’ll stay in sync with its related code.
pub const AVERAGE_MERGE_RATIO: u8 = 4;

#[tracing::instrument(
    level = "trace",
    skip_all, fields(?key),
)]
pub(super) fn kv_merge_operator(
    key: &[u8],
    existing_val: Option<&[u8]>,
    operands: &rocksdb::MergeOperands,
) -> Option<Vec<u8>> {
    use super::keys::{KeyVariant, KeyVariant as K};

    let key_variant = KeyVariant::try_from(key)
        .attach(crate::fields!(?key))
        .context("Invalid key")
        .context("kv_merge_operator")
        .inspect_err(|error| crate::log!(error))
        .ok()?;

    match key_variant {
        K::ObjectIidToTerms => unique_int_list::<4>(existing_val, operands),
        K::TermToObjects | K::TermToFragments => {
            merge_map_diffs::<RawIid, Tf>(existing_val, operands.iter())
        }
        K::ObjectFragmentCount => merge_int_counter::<8, FragmentCount>(
            existing_val,
            operands,
            FragmentCount::saturating_add,
        ),
        K::ObjectIidIncr | K::FragmentIidIncr => merge_int_max::<IidIncr>(existing_val, operands),
        K::ObjectCount => {
            merge_int_counter::<8, ObjectCount>(existing_val, operands, ObjectCount::saturating_add)
        }
        K::ObjectOidToIid | K::FragmentOidToIid | K::ObjectIidToOid | K::FragmentIidToOid => {
            tracing::error!(
                ?key,
                ?key_variant,
                "kv_merge_operator: Unexpected merge key"
            );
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

/// This efficiently merges map diffs, adding values together if a key already
/// exists.
fn merge_map_diffs<'op, K, V>(
    existing_val: Option<&'op [u8]>,
    operands: impl Iterator<Item = &'op [u8]>,
) -> Option<Vec<u8>>
where
    K: Copy + Eq + Hash,
    V: Copy + Mergeable + AddAssign,
    MapEntry<K, V>: zerocopy::FromBytes + zerocopy::IntoBytes + zerocopy::Immutable,
{
    let current: &[u8] = existing_val.unwrap_or_default();
    let (_, starting_set) = MapDiff::from_bytes(current).unwrap();

    // NOTE: Chances are very high the final set will be at least `starting_set.len()`
    //   long (unless most diffs are deletions). `IndexMap::with_capacity` is $O(n)$ and
    //   a lot of entries might get de-duplicated so we better not pre-allocate that much.
    let mut map: IndexMap<&K, V> = IndexMap::with_capacity(starting_set.len());

    map.extend(starting_set.iter().map(|e| (&e.key, e.value)));

    for op in operands {
        let (tag, entries) = MapDiff::from_bytes(op).unwrap();

        match tag {
            MAP_DIFF_TAG_ADD => {
                for entry in entries.iter() {
                    map.entry(&entry.key)
                        .and_modify(|current| current.add_assign(entry.value))
                        .or_insert(entry.value);
                }
            }
            MAP_DIFF_TAG_DELETE => {
                for entry in entries.iter() {
                    map.shift_remove(&entry.key);
                }
            }
            _ => unreachable!(),
        }
    }

    // NOTE: We reverse the sort here then reverse the iterator later so we can
    //   have a stable sort that gives higher precedence to latest values.
    map.sort_by(|_k1, v1, _k2, v2| Mergeable::cmp(v1, v2).reverse());

    // PERF: Instead of collecting entries into a `Vec` just so we can construct
    //   a `MapDiff`, we manually write the bytes following the same layout as
    //   `MapDiff`. It could lead to incoherences, but tests would detect them
    //   so we’re fine.
    let res = MapDiffAction::Set(
        map.into_iter()
            .rev()
            .map(|(&k, v)| MapEntry { key: k, value: v }),
    )
    .into_bytes();

    Some(res)
}

/// Checks that tf is used for sorting, and that tombstones work as expected.
#[cfg(test)]
#[test]
fn test_merge_term_to_iids_tf() {
    use zerocopy::IntoBytes as _;

    fn entry(iid: impl Into<GenericIid>, tf: u8) -> TermToIidsEntry {
        TermToIidsEntry::new(iid.into(), tf.into())
    }

    fn set<const LEN: usize>(entries: [TermToIidsEntry; LEN]) -> Vec<u8> {
        MapDiffAction::Set(entries.into_iter()).into_bytes()
    }
    fn add<const LEN: usize>(entries: [TermToIidsEntry; LEN]) -> Vec<u8> {
        MapDiffAction::add(entries).into_bytes()
    }
    fn delete<const LEN: usize>(entries: [TermToIidsEntry; LEN]) -> Vec<u8> {
        MapDiffAction::delete(entries).into_bytes()
    }

    let existing = set([
        entry(0, 11), // IID 0
        entry(1, 12), // IID 1
        entry(2, 13), // IID 2
    ]);

    let op1 = add([
        entry(0, 3),  // PUSH again on IID 0
        entry(3, 14), // PUSH IID 3 (new)
    ]);
    let op2 = delete([
        entry(2, 0), // FLUSHO IID 2
    ]);
    let op3 = add([
        entry(0, 4), // PUSH again on IID 0
        entry(2, 2), // PUSH again on IID 2 (re-index)
        entry(0, 5), // PUSH again on IID 0
        entry(3, 9), // PUSH again on IID 3
    ]);
    let op4 = delete([
        entry(1, 0), // FLUSHO IID 1
    ]);

    let res = merge_map_diffs::<RawIid, Tf>(
        Some(existing.as_slice()),
        [op1, op2, op3, op4].iter().map(Vec::as_slice),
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

// MARK: Generic map diff

pub(crate) trait Mergeable {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering;
}

pub enum MapDiffAction<I: ExactSizeIterator>
where
    I::Item: zerocopy::IntoBytes + zerocopy::Immutable,
{
    Set(I),
    Add(I),
    Delete(I),
}

const MAP_DIFF_TAG_ADD: u8 = 1;
const MAP_DIFF_TAG_DELETE: u8 = 2;

impl<I: ExactSizeIterator> MapDiffAction<I>
where
    I::Item: zerocopy::IntoBytes + zerocopy::Immutable,
{
    pub fn add<T: IntoIterator<IntoIter = I>>(val: T) -> Self {
        Self::Add(val.into_iter())
    }

    pub fn delete<T: IntoIterator<IntoIter = I>>(val: T) -> Self {
        Self::Delete(val.into_iter())
    }

    pub fn into_bytes(self) -> Vec<u8> {
        use zerocopy::IntoBytes;

        let (tag, entries) = match self {
            MapDiffAction::Set(iter) => (None, iter),
            MapDiffAction::Add(iter) => (Some(MAP_DIFF_TAG_ADD), iter),
            MapDiffAction::Delete(iter) => (Some(MAP_DIFF_TAG_DELETE), iter),
        };

        let capacity = tag.as_ref().map_or(0, size_of_val) + entries.len() * size_of::<I::Item>();
        let mut res = Vec::with_capacity(capacity);

        if let Some(tag) = tag {
            res.push(tag);
        }

        for entry in entries {
            res.extend_from_slice(entry.as_bytes());
        }

        debug_assert_eq!(res.len(), capacity);

        res
    }
}

#[derive(zerocopy::KnownLayout, zerocopy::Unaligned)]
#[derive(zerocopy::Immutable, zerocopy::FromBytes)]
#[repr(C)]
struct MapDiff<K, V> {
    tag: u8,
    entries: [MapEntry<K, V>],
}

impl<K, V> MapDiff<K, V> {
    /// This wrapper makes it so we can store map diffs without a leading byte.
    /// It makes it so much easier to read values from the database, as we
    /// don’t have to ignore the first byte (cumbersome and bug-prone).
    #[allow(clippy::type_complexity, reason = "It’s just internal piping code")]
    fn from_bytes(source: &[u8]) -> Result<(u8, &[MapEntry<K, V>]), Box<dyn std::error::Error + '_>>
    where
        MapEntry<K, V>: zerocopy::FromBytes + zerocopy::Immutable,
    {
        use zerocopy::FromBytes as _;

        if source.len().is_multiple_of(size_of::<MapEntry<K, V>>()) {
            <[MapEntry<K, V>]>::ref_from_bytes(source)
                .map(|entries| (MAP_DIFF_TAG_ADD, entries))
                .map_err(Box::from)
        } else {
            Self::ref_from_bytes(source)
                .map(|diff| (diff.tag, &diff.entries))
                .map_err(Box::from)
        }
    }
}

#[derive(Clone, Copy)]
#[derive(zerocopy::KnownLayout, zerocopy::Unaligned)]
#[derive(zerocopy::Immutable, zerocopy::IntoBytes, zerocopy::FromBytes)]
#[repr(C)]
pub struct MapEntry<K, V> {
    pub key: K,
    pub value: V,
}

impl<K, V> MapEntry<K, V> {
    #[inline]
    pub const fn new(key: K, value: V) -> Self {
        MapEntry { key, value }
    }
}

impl<K, V: Mergeable> Mergeable for MapEntry<K, V> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        Mergeable::cmp(&self.value, &other.value)
    }
}

// MARK: Term-To-IIDs

pub type TermToIidsEntry = MapEntry<GenericIid, Tf>;

impl Mergeable for TermFrequency {
    #[inline]
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        Ord::cmp(self, other).reverse()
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
