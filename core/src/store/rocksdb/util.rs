// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// Copyright: 2026, Claude Sonnet 5.5
// License: Mozilla Public License v2.0 (MPL v2.0)

use rocksdb::DBPinnableSlice;
use zerocopy::{FromBytes, Immutable};

use crate::Context as _;

#[allow(dead_code)]
#[derive(Clone, Copy)]
pub(crate) enum Direction {
    Forward,
    Reverse,
}

#[derive(Debug, thiserror::Error)]
#[error("Too many bytes")]
pub(crate) struct BadLength(#[source] std::io::Error);

pub(crate) struct RocksDbPinnableSliceIter<'db, T> {
    // Owns the pinned memory. Never read directly after construction.
    _pinned: DBPinnableSlice<'db>,
    ptr: *const T,
    len: usize,   // total number of elements, validated in `new`
    front: usize, // next index from the front
    back: usize,  // one past the next index from the back
    pub(crate) dir: Direction,
}

impl<'db, T> RocksDbPinnableSliceIter<'db, T>
where
    T: FromBytes + Immutable + Copy,
{
    pub(crate) fn forward(pinned: DBPinnableSlice<'db>) -> Result<Self, BadLength> {
        Self::new(pinned, Direction::Forward)
    }

    #[allow(dead_code)]
    pub(crate) fn reverse(pinned: DBPinnableSlice<'db>) -> Result<Self, BadLength> {
        Self::new(pinned, Direction::Reverse)
    }

    fn new(pinned: DBPinnableSlice<'db>, dir: Direction) -> Result<Self, BadLength> {
        let slice = <[T]>::ref_from_bytes(&pinned)
            .map_err(|e| BadLength(std::io::Error::other(e.to_string())))?;
        let (ptr, len) = (slice.as_ptr(), slice.len());
        Ok(Self {
            _pinned: pinned,
            ptr,
            len,
            front: 0,
            back: len,
            dir,
        })
    }

    #[inline]
    fn take_front(&mut self) -> Option<T> {
        if self.front == self.back {
            return None;
        }
        let i = self.front;
        self.front += 1;
        Some(self.read(i))
    }

    #[inline]
    fn take_back(&mut self) -> Option<T> {
        if self.front == self.back {
            return None;
        }
        self.back -= 1;
        Some(self.read(self.back))
    }

    #[inline]
    fn read(&self, i: usize) -> T {
        debug_assert!(i < self.len);
        // SAFETY: `i < self.len`, the length validated in `new`; `ptr` points into
        // memory owned by `_pinned` (alive as long as `self`); and `ref_from_bytes`
        // already checked size and alignment for `T`, with `T: FromBytes + Copy`
        // guaranteeing any bit pattern is a valid value.
        unsafe { *self.ptr.add(i) }
    }
}

impl<T> Iterator for RocksDbPinnableSliceIter<'_, T>
where
    T: FromBytes + Immutable + Copy,
{
    type Item = T;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match self.dir {
            Direction::Forward => self.take_front(),
            Direction::Reverse => self.take_back(),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.back - self.front;
        (n, Some(n))
    }
}

impl<T> DoubleEndedIterator for RocksDbPinnableSliceIter<'_, T>
where
    T: FromBytes + Immutable + Copy,
{
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        match self.dir {
            Direction::Forward => self.take_back(),
            Direction::Reverse => self.take_front(),
        }
    }
}

impl<T> ExactSizeIterator for RocksDbPinnableSliceIter<'_, T> where T: FromBytes + Immutable + Copy {}

// MARK: - Key prefix iterator

pub(crate) struct RocksDbKeyPrefixIter<'a, F> {
    iter: rocksdb::DBRawIterator<'a>,
    extract_prefix: F,
    started: bool,
    next_seek: Option<Vec<u8>>,
    done: bool,
}

impl<'a, F> RocksDbKeyPrefixIter<'a, F>
where
    F: for<'k> Fn(&'k [u8]) -> &'k [u8],
{
    /// `extract_prefix` must return a prefix (sub-slice starting at `0`) of its input.
    pub(crate) fn new(
        db: &'a rocksdb::DB,
        range: rocksdb::PrefixRange<Vec<u8>>,
        extract_prefix: F,
    ) -> Self {
        let mut readopts = rocksdb::ReadOptions::default();
        readopts.fill_cache(false);
        // Required: arbitrary seeks must not be affected by any
        // configured prefix extractor / prefix bloom filters.
        readopts.set_total_order_seek(true);

        readopts.set_iterate_range(range);

        Self {
            iter: db.raw_iterator_opt(readopts),
            extract_prefix,
            started: false,
            next_seek: None,
            done: false,
        }
    }
}

impl<'a, F> Iterator for RocksDbKeyPrefixIter<'a, F>
where
    F: for<'k> Fn(&'k [u8]) -> &'k [u8],
{
    type Item = Result<Vec<u8>, crate::Error>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }

        if !self.started {
            self.started = true;
            self.iter.seek_to_first();
        } else if let Some(target) = self.next_seek.take() {
            // Jump over every remaining key of the last prefix.
            self.iter.seek(&target);
        } else {
            // Last prefix had no successor (e.g. all 0xFF): nothing can follow.
            // Note that this cannot happen in practice.
            self.done = true;
            return None;
        }

        match self.iter.key() {
            Some(key) => {
                let prefix = (self.extract_prefix)(key);

                // Soundness check.
                debug_assert!(key.starts_with(&prefix));

                self.next_seek = crate::util::key_successor(&prefix);

                Some(Ok(prefix.to_vec()))
            }
            None => {
                self.done = true;

                match self.iter.status() {
                    // End of DB.
                    Ok(()) => None,
                    // Internal error.
                    Err(error) => Some(Err(error).context("Failed iterating RocksDB keys")),
                }
            }
        }
    }
}
