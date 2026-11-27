// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

use std::ops::Deref;

use crate::Leveled as _;
use crate::store::types::*;

pub(crate) trait ToKvKeyPart {
    type Repr: AsRef<[u8]>;

    fn capacity(this: &Self) -> usize;

    fn to_kv_key_part(self) -> Self::Repr;
}

pub(super) trait FromKvKeyPart: ToKvKeyPart {
    fn from_kv_key_part(repr: Self::Repr) -> Self;
}

type AnyError<'a> = Box<dyn std::error::Error + 'a>;

pub(super) trait ReadKvKeyPart<'a>: Sized {
    type Slice;

    fn split(bytes: &'a [u8]) -> Result<(Self::Slice, &'a [u8]), AnyError<'a>>;

    fn read(bytes: &'a [u8]) -> Result<(Self, &'a [u8]), AnyError<'a>>;
}

impl<T: ToKvKeyPart + Copy> ToKvKeyPart for &T {
    type Repr = T::Repr;

    #[inline]
    fn capacity(this: &Self) -> usize {
        T::capacity(this)
    }

    #[inline]
    fn to_kv_key_part(self) -> Self::Repr {
        T::to_kv_key_part(*self)
    }
}

pub(super) trait TryFromKvValue<Value>: Sized + std::fmt::Debug {
    fn try_from_kv_value(value: Value) -> Result<Self, crate::Error>;
}

impl<'db, T> TryFromKvValue<rocksdb::DBPinnableSlice<'db>> for T
where
    T: for<'a> TryFromKvValue<&'a [u8]>,
{
    fn try_from_kv_value(value: rocksdb::DBPinnableSlice<'db>) -> Result<Self, crate::Error> {
        <Self as TryFromKvValue<&[u8]>>::try_from_kv_value(value.deref())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum BadLength {
    #[error("Missing bytes")]
    TooShort,

    #[error("Too many bytes")]
    TooLong,
}

/// A wrapper around `zerocopy::SizeError` that’s not tied to a lifetime.
#[derive(Debug, thiserror::Error)]
#[repr(transparent)]
#[error("{0}")]
pub struct SizeError(String);

impl<'a, T> From<zerocopy::SizeError<&'a [u8], T>> for SizeError
where
    zerocopy::SizeError<&'a [u8], T>: std::fmt::Display,
{
    fn from(value: zerocopy::SizeError<&'a [u8], T>) -> Self {
        Self(value.to_string())
    }
}

// MARK: Generic string

mod string {
    use crate::store::types::ITEM_PART_MAX_LEN_ERROR;

    #[derive(Debug, thiserror::Error)]
    #[error("Missing string len")]
    struct MissingStringLenError;

    #[derive(Debug, thiserror::Error)]
    #[error("Invalid string len")]
    struct InvalidStringLenError;

    #[inline]
    pub(super) fn split(bytes: &[u8]) -> Result<(&[u8], &[u8]), super::AnyError<'_>> {
        let Some((&string_len, rest)) = bytes.split_first() else {
            return Err(Box::new(MissingStringLenError));
        };

        let Some((string, rest)) = rest.split_at_checked(usize::from(string_len)) else {
            return Err(Box::new(InvalidStringLenError));
        };

        Ok((string, rest))
    }

    #[inline]
    pub(super) fn read(bytes: &[u8]) -> Result<(&str, &[u8]), super::AnyError<'_>> {
        let (bytes, rest) = split(bytes)?;

        let string = unsafe { str::from_utf8_unchecked(bytes) };

        Ok((string, rest))
    }

    #[inline]
    pub(super) const fn capacity(value: &[u8]) -> usize {
        // SAFETY: `value.len()` will get rejected if `> 128` before any
        //   byte is written anyway.
        value.len().wrapping_add(1)
    }

    #[inline]
    pub(super) fn write(res: &mut Vec<u8>, value: &[u8]) {
        res.push(u8::try_from(value.len()).expect(ITEM_PART_MAX_LEN_ERROR));
        res.extend_from_slice(value);
    }
}

// MARK: IID

impl ToKvKeyPart for GenericIid {
    type Repr = [u8; RAW_IID_SIZE];

    #[inline]
    fn capacity(_this: &Self) -> usize {
        RAW_IID_SIZE
    }

    #[inline]
    fn to_kv_key_part(self) -> Self::Repr {
        RawIidKey::from(self.into_inner().get()).to_bytes()
    }
}

impl FromKvKeyPart for GenericIid {
    #[inline]
    fn from_kv_key_part(repr: Self::Repr) -> Self {
        Self::new(RawIidKey::from_bytes(repr).get().into())
    }
}

impl<'a> ReadKvKeyPart<'a> for GenericIid {
    type Slice = &'a <Self as ToKvKeyPart>::Repr;

    #[inline]
    fn split(bytes: &'a [u8]) -> Result<(Self::Slice, &'a [u8]), AnyError<'a>> {
        let Some((head, rest)) = bytes.split_first_chunk() else {
            return Err(Box::new(BadLength::TooShort));
        };

        Ok((head, rest))
    }

    #[inline]
    fn read(bytes: &'a [u8]) -> Result<(Self, &'a [u8]), AnyError<'a>> {
        let (bytes, rest) = Self::split(bytes)?;

        let iid = GenericIid::from_kv_key_part(*bytes);

        Ok((iid, rest))
    }
}

impl<'a> TryFromKvValue<&'a [u8]> for GenericIid {
    fn try_from_kv_value(bytes: &'a [u8]) -> Result<Self, crate::Error> {
        zerocopy::FromBytes::read_from_bytes(bytes)
            .map_err(SizeError::from)
            .as_error()
    }
}

// MARK: OID

impl<'this> ToKvKeyPart for GenericOid<'this> {
    type Repr = Vec<u8>;

    #[inline]
    fn capacity(this: &Self) -> usize {
        string::capacity(this.as_bytes())
    }

    #[inline]
    fn to_kv_key_part(self) -> Self::Repr {
        let mut res = Vec::with_capacity(Self::capacity(&self));

        string::write(&mut res, self.as_bytes());

        res
    }
}

impl<'a> ReadKvKeyPart<'a> for GenericOid<'a> {
    type Slice = &'a [u8];

    #[inline]
    fn split(bytes: &'a [u8]) -> Result<(Self::Slice, &'a [u8]), AnyError<'a>> {
        string::split(bytes)
    }

    #[inline]
    fn read(bytes: &'a [u8]) -> Result<(Self, &'a [u8]), AnyError<'a>> {
        let (string, rest) = string::read(bytes)?;

        let this = unsafe { Self::from_str_unchecked(string) };

        Ok((this, rest))
    }
}

impl TryFromKvValue<&[u8]> for String {
    fn try_from_kv_value(bytes: &[u8]) -> Result<Self, crate::Error> {
        str::from_utf8(bytes).map(str::to_string).as_error()
    }
}

// MARK: Term hash

impl ToKvKeyPart for StoreTermHash {
    type Repr = [u8; 4];

    #[inline]
    fn capacity(_this: &Self) -> usize {
        4
    }

    #[inline]
    fn to_kv_key_part(self) -> Self::Repr {
        zerocopy::little_endian::U32::from(self.into_inner().get()).to_bytes()
    }
}

impl FromKvKeyPart for StoreTermHash {
    #[inline]
    fn from_kv_key_part(repr: Self::Repr) -> Self {
        Self::new(zerocopy::little_endian::U32::from_bytes(repr).get().into())
    }
}

impl<'a> ReadKvKeyPart<'a> for StoreTermHash {
    type Slice = &'a <Self as ToKvKeyPart>::Repr;

    #[inline]
    fn split(bytes: &'a [u8]) -> Result<(Self::Slice, &'a [u8]), AnyError<'a>> {
        let Some((head, rest)) = bytes.split_first_chunk() else {
            return Err(Box::new(BadLength::TooShort));
        };

        Ok((head, rest))
    }

    #[inline]
    fn read(bytes: &'a [u8]) -> Result<(Self, &'a [u8]), AnyError<'a>> {
        let (bytes, rest) = Self::split(bytes)?;

        let term = Self::from_kv_key_part(*bytes);

        Ok((term, rest))
    }
}

// MARK: Bucket

impl<'this> ToKvKeyPart for Bucket<'this> {
    type Repr = Vec<u8>;

    #[inline]
    fn capacity(this: &Self) -> usize {
        string::capacity(this.as_bytes())
    }

    fn to_kv_key_part(self) -> Self::Repr {
        let bytes = self.as_bytes();

        let mut res = Vec::with_capacity(string::capacity(bytes));

        string::write(&mut res, bytes);

        res
    }
}

impl<'a> ReadKvKeyPart<'a> for Bucket<'a> {
    type Slice = &'a [u8];

    #[inline]
    fn split(bytes: &'a [u8]) -> Result<(Self::Slice, &'a [u8]), AnyError<'a>> {
        string::split(bytes)
    }

    #[inline]
    fn read(bytes: &'a [u8]) -> Result<(Self, &'a [u8]), AnyError<'a>> {
        let (string, rest) = string::read(bytes)?;

        let this = unsafe { Self::from_str_unchecked(string) };

        Ok((this, rest))
    }
}

// MARK: IIDIncr counter

impl<'a> TryFromKvValue<&'a [u8]> for IidIncr {
    fn try_from_kv_value(bytes: &'a [u8]) -> Result<Self, crate::Error> {
        zerocopy::FromBytes::read_from_bytes(bytes)
            .map_err(SizeError::from)
            .as_error()
    }
}

// MARK: ObjectCount counter

impl<'a> TryFromKvValue<&'a [u8]> for ObjectCount {
    fn try_from_kv_value(bytes: &'a [u8]) -> Result<Self, crate::Error> {
        zerocopy::FromBytes::read_from_bytes(bytes)
            .map_err(SizeError::from)
            .as_error()
    }
}

// MARK: FragmentCount counter

impl<'a> TryFromKvValue<&'a [u8]> for FragmentCount {
    fn try_from_kv_value(bytes: &'a [u8]) -> Result<Self, crate::Error> {
        zerocopy::FromBytes::read_from_bytes(bytes)
            .map_err(SizeError::from)
            .as_error()
    }
}

// Iterators

impl<'db> TryFromKvValue<rocksdb::DBPinnableSlice<'db>> for super::keys::IidToTermsIter<'db> {
    fn try_from_kv_value(slice: rocksdb::DBPinnableSlice<'db>) -> Result<Self, crate::Error> {
        crate::store::rocksdb::util::RocksDbPinnableSliceIter::<super::IidToTermsEntry>::forward(
            slice,
        )
        .map(Self)
        .as_error()
    }
}

impl<'db> TryFromKvValue<rocksdb::DBPinnableSlice<'db>> for super::keys::TermToIidsIter<'db> {
    fn try_from_kv_value(slice: rocksdb::DBPinnableSlice<'db>) -> Result<Self, crate::Error> {
        crate::store::rocksdb::util::RocksDbPinnableSliceIter::<super::TermToIidsEntry>::forward(
            slice,
        )
        .map(Self)
        .as_error()
    }
}
