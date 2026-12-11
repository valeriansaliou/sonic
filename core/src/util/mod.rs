// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

//! Utility functions.
//!
//! Most are internal, but some can be public if it makes the library easier to
//! use.

pub(crate) mod fmt;
pub(crate) mod hash;
pub mod serde;

macro_rules! impl_transparent_wrapper_utils {
    (Deref for $wrapper:ident$(<$($l1:lifetime),+>)?($(&$l2:lifetime)?$wrapped:path)) => {
        impl$(<$($l1),+>)? std::ops::Deref for $wrapper$(<$($l1),+>)? {
            type Target = $wrapped;

            #[inline(always)]
            fn deref(&self) -> &Self::Target {
                &self.0
            }
        }
    };

    (From for $wrapper:ident$(<$($l1:lifetime),+>)?($(&$l2:lifetime)?$wrapped:path)) => {
        impl<$($($l1),+,)? T> From<T> for $wrapper$(<$($l1),+>)?
        where
            $wrapped: From<T>,
        {
            #[inline]
            fn from(value: T) -> Self {
                Self(value.into())
            }
        }
    };

    (Debug for $wrapper:ident$(<$($l1:lifetime),+>)?($(&$l2:lifetime)?$wrapped:path)) => {
        impl$(<$($l1),+>)? std::fmt::Debug for $wrapper$(<$($l1),+>)? {
            #[inline(always)]
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                std::fmt::Debug::fmt(&self.0, f)
            }
        }
    };

    (Display for $wrapper:ident$(<$($l1:lifetime),+>)?($(&$l2:lifetime)?$wrapped:path)) => {
        impl$(<$($l1),+>)? std::fmt::Display for $wrapper$(<$($l1),+>)? {
            #[inline(always)]
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                std::fmt::Display::fmt(&self.0, f)
            }
        }
    };

    (FromStr for $wrapper:ident$(<$($l1:lifetime),+>)?($(&$l2:lifetime)?$wrapped:path)) => {
        impl$(<$($l1),+>)? std::str::FromStr for $wrapper$(<$($l1),+>)? {
            type Err = <$(&$l2)?$wrapped as std::str::FromStr>::Err;

            #[inline(always)]
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                std::str::FromStr::from_str(s).map(Self)
            }
        }
    };

    (AddAssign for $wrapper:ident$(<$($l1:lifetime),+>)?($(&$l2:lifetime)?$wrapped:path)) => {
        impl$(<$($l1),+>)? std::ops::AddAssign for $wrapper$(<$($l1),+>)? {
            #[inline(always)]
            fn add_assign(&mut self, rhs: Self) {
                self.0 += rhs.0
            }
        }
    };
}
pub(crate) use impl_transparent_wrapper_utils;

macro_rules! impl_int_enum {
    (
        $vis:vis $t:ident($const_vis:vis $repr:ty):
        $($case:ident ($const:ident) = $value:expr),+ $(,)?
    ) => {
        $($const_vis const $const: $repr = $value;)+

        #[derive(PartialEq, Eq)]
        #[repr($repr)]
        $vis enum $t {
            $($case = $const,)+
        }

        impl std::fmt::Display for $t {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                match self {
                    $(Self::$case => f.write_str(stringify!($const)),)+
                }
            }
        }

        impl std::fmt::Debug for $t {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                std::fmt::Display::fmt(self, f)
            }
        }

        impl TryFrom<$repr> for $t {
            type Error = String;

            fn try_from(value: $repr) -> Result<Self, Self::Error> {
                match value {
                    $($const => Ok(Self::$case),)+
                    n => Err(format!("Invalid `{ty}`: {n}", ty = std::any::type_name::<$t>())),
                }
            }
        }
    };
}
pub(crate) use impl_int_enum;

pub(crate) fn usize_to_u64(value: usize) -> u64 {
    // SAFETY: This ensures the following `as u64` cast is lossless.
    const _: () = assert!(usize::BITS <= u64::BITS);

    value as u64
}

pub(crate) fn u32_to_usize(value: u32) -> usize {
    // SAFETY: This ensures the following `as usize` cast is lossless.
    const _: () = assert!(u32::BITS <= usize::BITS);

    value as usize
}

#[cfg(feature = "short-iids")]
pub(crate) fn u32_to_i32_lossy(value: u32) -> i32 {
    value.min(i32::MAX as u32) as i32
}

#[cfg(not(feature = "short-iids"))]
pub(crate) fn u64_to_i64_lossy(value: u64) -> i64 {
    value.min(i64::MAX as u64) as i64
}

pub(crate) fn u128_to_i128_lossy(value: u128) -> i128 {
    value.min(i128::MAX as u128) as i128
}

pub(crate) fn i128_to_i64_lossy(value: i128) -> i64 {
    value.clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

/// Smallest byte string greater than every string starting with `prefix`.
///
/// Returns `None` if there is none (empty prefix, or all `0xFF` bytes).
pub(crate) fn key_successor(key: &[u8]) -> Option<Vec<u8>> {
    // Note that in practice this cannot return `None`, as `StoreItemPart`s
    // must be valid ASCII (max `0x7F`).
    let pivot_idx = key.iter().rposition(|&b| b != u8::MAX)?;

    let mut successor = key[..=pivot_idx].to_vec();

    // Soundness check.
    debug_assert!(successor[pivot_idx] < u8::MAX);

    // SAFETY: Cannot overflow as `s[end] < u8::MAX` (proven by `rposition`).
    successor[pivot_idx] += 1;

    Some(successor)
}

// /// Byte string range containing all values starting with `prefix`.
// ///
// /// Returns `None` if `prefix` has no successor (empty, or all `0xFF` bytes).
// pub(crate) fn key_range(prefix: Vec<u8>) -> Option<std::ops::Range<Vec<u8>>> {
//     key_successor(&prefix).map(|end| prefix..end)
// }

pub(crate) const fn ascii_upper_bytes<const N: usize>(s: &str) -> [u8; N] {
    let bytes = s.as_bytes();
    assert!(bytes.len() == N);
    let mut out = [0u8; N];
    let mut i = 0;
    while i < N {
        out[i] = bytes[i].to_ascii_uppercase();
        i += 1;
    }
    out
}

macro_rules! ascii_upper {
    ($s:expr) => {{
        const INPUT: &str = $s;
        const BYTES: [u8; INPUT.len()] = crate::util::ascii_upper_bytes::<{ INPUT.len() }>(INPUT);
        const OUT: &str = match core::str::from_utf8(&BYTES) {
            Ok(s) => s,
            Err(_) => panic!("invalid UTF-8"),
        };
        OUT
    }};
}
pub(crate) use ascii_upper;
