// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2019, Valerian Saliou <valerian@valeriansaliou.name>
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

use crate::store::types::*;

// WARN: Don’t change values here, it would break the index! Only add new cases.
declare_store_keys!(bucket(Bucket<'a>) -> {
    [16]: object_oid(GenericOid<'a>) -> {
        [9]: object_iid -> { ObjectOidToIid: GenericIid },

        [16]: fragment_oid(GenericOid<'a>) -> {
            [13]: fragment_iid -> { FragmentOidToIid: GenericIid },
        },
    },

    [32]: object_iid(GenericIid) -> {
        [17]: object_oid -> { ObjectIidToOid: GenericOidOwned },

        [23]: fragment_iid(GenericIid) -> {
            [23]: fragment_oid -> { FragmentIidToOid: GenericOidOwned },
        },

        [27]: terms -> { ObjectIidToTerms: IidToTermsIter<'db> },

        [32]: term_hash(StoreTermHash) -> {
            [31]: fragment_iids -> { TermToFragments: TermToIidsIter<'db> },
        },

        [40]: meta -> {
            [35]: iid_incr -> { FragmentIidIncr: types::IidIncr },
            [39]: fragment_count -> { ObjectFragmentCount: types::ObjectCount },
        },
    },

    [48]: term_hash(StoreTermHash) -> {
        [43]: object_iids -> { TermToObjects: TermToIidsIter<'db> },
    },

    [64]: meta -> {
        [47]: iid_incr -> { ObjectIidIncr: types::IidIncr },
        [51]: object_count -> { ObjectCount: types::ObjectCount },
    },
});

/// Logically close to [`TypedKvStoreKey`], but broader visibility without
/// forcing type leaks.
pub(crate) trait ToKvStoreKey: std::fmt::Display {
    fn to_bytes(&self) -> Vec<u8>;
}

pub(super) trait TypedKvStoreKey: ToKvStoreKey {
    type Value<'db>;
}

macro_rules! declare_store_keys {
    // Leaf: `{ TypeName }` emits a struct with all accumulated fields.
    (@body key($($key_field:ident: $key_field_ty:path,)+) [$discriminator:expr]: $key_type:ident: $key_value_type:path) => {
        #[doc = concat!("Index: `", stringify!($discriminator), "`")]
        #[derive(Debug, Clone, Copy)]
        pub struct $key_type<'a> {
            $(pub $key_field: $key_field_ty,)+
        }

        impl<'a> $key_type<'a> {
            pub fn parse(bytes: &'a [u8]) -> Result<Self, Box<dyn std::error::Error + 'a>> {
                let ($($key_field,)+ rest) = read(bytes)?;

                if rest.is_empty() {
                    Ok(Self { $($key_field,)+ })
                } else {
                    Err(Box::new(KeyTooLongError))
                }
            }
        }

        impl<'a> std::fmt::Display for $key_type<'a> {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                let Self { $($key_field,)+ } = self;

                fmt(f, $($key_field,)+)
            }
        }

        impl<'a> ToKvStoreKey for $key_type<'a> {
            fn to_bytes(&self) -> Vec<u8> {
                let Self { $($key_field,)+ } = self;

                encode($(*$key_field),+)
            }
        }

        impl<'a> TypedKvStoreKey for $key_type<'a> {
            type Value<'db> = $key_value_type;
        }
    };

    // Branch: a list of child nodes.
    (@body key($($key_fields:tt)*) [$discriminator:expr]: $($nodes:tt)+) => {
        declare_store_keys!(@nodes key($($key_fields)*) $($nodes)+);
    };

    // Node list exhausted (e.g. after a trailing comma).
    (@nodes key($($key_fields:tt)*)) => {};

    // A node followed by `,` and possibly more siblings.
    (@nodes key($($key_fields:tt)*)
        [$discriminator:expr]: $mod:ident$(($ty:ty))? -> { $($body:tt)* },
        $($rest:tt)*
    ) => {
        pub mod $mod {
            #[allow(unused_imports)]
            use super::prelude::{self, *};
            #[allow(unused_imports)]
            use super as parent;

            pub const DISCRIMINATOR: u8 = $discriminator;

            declare_store_keys!(@node_impl key($($key_fields)*) [$discriminator]: $mod $($ty)?);

            declare_store_keys!(@body key($($key_fields)* $($mod: $ty,)?) [$discriminator]: $($body)*);
        }

        declare_store_keys!(@nodes key($($key_fields)*) $($rest)*);
    };

    // Root node, with no trailing comma.
    (@nodes key($($key_fields:tt)*)
        [$discriminator:expr]: $mod:ident$(($ty:ty))? -> { $($body:tt)* }
    ) => {
        declare_store_keys!(@body key($($key_fields)* $($mod: $ty,)?) $($body)*);
    };

    (@replace $_discard:tt $($sub:tt)*) => { $($sub)* };

    (@node_impl key($($key_field:ident: $key_field_ty:path,)+)
        [$discriminator:expr]: $mod:ident $ty:ty
    ) => {
        pub mod prefix {
            #[allow(unused_imports)]
            use super::prelude::{self, *};

            use super::super as parent;

            declare_store_keys!(@node_impl key($($key_field: $key_field_ty,)+)
                [$discriminator]: $mod
            );
        }

        #[inline]
        fn as_bytes<'a>($mod: &'a $ty) -> <$ty as ToKvKeyPart>::Repr {
            $mod.to_kv_key_part()
        }

        #[inline]
        fn capacity<'a>($($key_field: &$key_field_ty,)+ $mod: &$ty) -> usize {
            prefix::capacity($($key_field,)+) + <$ty>::capacity($mod)
        }

        #[inline]
        pub fn write<'a>(res: &mut Vec<u8>, $($key_field: $key_field_ty,)+ $mod: $ty) {
            prefix::write(res, $($key_field,)+);
            res.extend_from_slice(&$mod.to_kv_key_part());
        }

        #[inline]
        pub fn encode<'a>($($key_field: $key_field_ty,)+ $mod: $ty) -> Vec<u8> {
            let mut res = Vec::with_capacity(capacity($(&$key_field,)+ &$mod));
            write(&mut res, $($key_field,)+ $mod);
            res
        }

        #[inline]
        pub fn split<'a>(
            bytes: &'a [u8],
        ) -> Result<($(declare_store_keys!(@replace $key_field &'a [u8]),)+ &'a [u8], &'a [u8]), Box<dyn std::error::Error + 'a>> {
            let ($($key_field,)+ rest) = prefix::split(bytes)?;

            let (object, rest) = <$ty>::split(rest)?;

            Ok(($($key_field,)+ object, rest))
        }

        #[inline]
        pub fn read<'a>(
            bytes: &'a [u8],
        ) -> Result<($($key_field_ty,)+ $ty, &'a [u8]), Box<dyn std::error::Error + 'a>>
        {
            let ($($key_field,)+ rest) = prefix::read(bytes)?;

            let ($mod, rest) = <$ty>::read(rest)?;

            Ok(($($key_field,)+ $mod, rest))
        }

        #[inline]
        fn fmt<'a>(f: &mut std::fmt::Formatter<'_>, $($key_field: &$key_field_ty,)+ $mod: &$ty) -> std::fmt::Result {
            super::fmt(f, $($key_field),+)?;
            write!(f, ":{}:{}", crate::util::ascii_upper!(stringify!($mod)), $mod)
        }
    };

    // Unit node.
    (@node_impl key($($key_field:ident: $key_field_ty:path,)+)
        [$discriminator:expr]: $mod:ident
    ) => {
        #[inline]
        pub fn capacity<'a>($($key_field: &$key_field_ty,)+) -> usize {
            parent::capacity($($key_field,)+) + atoms::discriminator::capacity($discriminator)
        }

        #[inline]
        pub fn write<'a>(res: &mut Vec<u8>, $($key_field: $key_field_ty,)+) {
            parent::write(res, $($key_field,)+);
            atoms::discriminator::write(res, $discriminator);
        }

        #[inline]
        pub fn encode<'a>($($key_field: $key_field_ty,)+) -> Vec<u8> {
            let mut res = Vec::with_capacity(capacity($(&$key_field,)+));
            write(&mut res, $($key_field,)+);
            res
        }

        #[inline]
        pub fn split<'a>(
            bytes: &'a [u8],
        ) -> Result<($(declare_store_keys!(@replace $key_field &'a [u8]),)+ &'a [u8]), Box<dyn std::error::Error + 'a>> {
            let ($($key_field,)+ rest) = parent::split(bytes)?;

            let (discriminator, rest) = atoms::discriminator::split(rest)?;

            if discriminator != $discriminator {
                return Err(Box::new(IncorrectDiscriminatorError));
            }

            Ok(($($key_field,)+ rest))
        }

        #[inline]
        pub fn read<'a>(
            bytes: &'a [u8],
        ) -> Result<($($key_field_ty,)+ &'a [u8]), Box<dyn std::error::Error + 'a>>
        {
            let ($($key_field,)+ rest) = parent::read(bytes)?;

            let (discriminator, rest) = atoms::discriminator::read(rest)?;

            if discriminator != $discriminator {
                return Err(Box::new(IncorrectDiscriminatorError));
            }

            Ok(($($key_field,)+ rest))
        }

        #[inline]
        fn fmt<'a>(f: &mut std::fmt::Formatter<'_>, $($key_field: &$key_field_ty,)+) -> std::fmt::Result {
            parent::fmt(f, $($key_field),+)?;
            write!(f, ":{}", crate::util::ascii_upper!(stringify!($mod)))
        }
    };

    // Leaf: use type.
    (@use_types $($path:ident):+; $key_type:ident : $_key_value_type:path) => {
        pub use $($path::)+$key_type;
    };

    // Node list.
    (@use_types $($path:ident):+;
        [$discriminator:expr]: $mod:ident$(($ty:ty))? -> { $($node:tt)+ },
        $($rest:tt)*
    ) => {
        declare_store_keys!(@use_types $($path:)+$mod; $($node)+);
        declare_store_keys!(@use_types $($path):+; $($rest)*);
    };

    // Node list exhausted.
    (@use_types $($path:ident):+;) => {};

    (@keys_enum [$(($($case_path:ident)::+ > $case:ident))+] [$($path:ident)::+; ]) => {
        /// An enum containing all known key variants.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[repr(u8)]
        pub enum KeyVariant {
            $($case = $($case_path::)+DISCRIMINATOR,)+
        }

        #[derive(Debug, thiserror::Error)]
        pub enum InvalidKey {
            #[error("Key empty")]
            Empty,
            #[error("Unexpected last byte")]
            UnexpectedLastByte,
        }

        impl<'a> TryFrom<&'a [u8]> for KeyVariant {
            type Error = InvalidKey;

            fn try_from(value: &'a [u8]) -> Result<Self, Self::Error> {
                let Some(last) = value.last() else {
                    return Err(InvalidKey::Empty);
                };

                match *last {
                    $($($case_path::)+DISCRIMINATOR => Ok(Self::$case),)+
                    _ => Err(InvalidKey::UnexpectedLastByte),
                }
            }
        }

        impl KeyVariant {
            pub fn debug_print<'a>(
                &self,
                key: &'a [u8],
            ) -> Result<String, Box<dyn std::error::Error + 'a>> {
                #[inline]
                fn to_string(value: impl std::fmt::Display) -> String {
                    value.to_string()
                }

                match self {
                    $(Self::$case => $case::parse(key).map(to_string),)+
                }
            }
        }
    };
    (@keys_enum [$($found:tt)*] [$($path1:ident)::+; $($path2:ident)::+; $($rest:tt)*]) => {
        declare_store_keys!(@keys_enum [$($found)*] [$($path2)::+; $($rest)*]);
    };
    (@keys_enum [$($found:tt)*] [$($path:ident)::+;
        [$discriminator:expr]: $mod:ident$(($ty:ty))? -> { $leaf:ident: $leaf_ty:ty },
        $($rest:tt)*
    ]) => {
        declare_store_keys!(@keys_enum [$($found)* ($($path::)+$mod > $leaf)] [$($path)::+; $($rest)*]);
    };
    (@keys_enum [$($found:tt)*] [$($path:ident)::+;
        [$discriminator:expr]: $mod:ident$(($ty:ty))? -> { $($inner:tt)+ },
        $($rest:tt)*
    ]) => {
        declare_store_keys!(@keys_enum [$($found)*] [$($path::)+$mod; $($inner)+ $($path)::+; $($rest)*]);
    };

    // Public entry point (must stay after the `@` rules).
    ($mod:ident ($type:path) -> { $($node:tt)+ }) => {
        mod __prelude {
            pub(super) use crate::store::kv::encoding::{ReadKvKeyPart, ToKvKeyPart};
            pub(super) use crate::store::kv::keys::{declare_store_keys, atoms, ToKvStoreKey, TypedKvStoreKey, TermToIidsIter, IidToTermsIter};
            pub(super) use crate::store::types::{self, Bucket, GenericIid, GenericOid, GenericOidOwned, StoreTermHash};

            #[derive(Debug, thiserror::Error)]
            #[error("Key too long")]
            pub(super) struct KeyTooLongError;

            #[derive(Debug, thiserror::Error)]
            #[error("Incorrect discriminator")]
            pub(super) struct IncorrectDiscriminatorError;
        }

        // Export key types at root of `keys` module.
        declare_store_keys!(@use_types $mod; $($node)+);

        declare_store_keys!(@keys_enum [] [$mod; $($node)+]);

        #[allow(dead_code, unreachable_pub)]
        #[allow(clippy::type_complexity, clippy::needless_lifetimes)]
        pub(crate) mod $mod {
            #[allow(unused_imports)]
            use super::__prelude::{self as prelude, *};

            #[inline]
            fn as_bytes<'a>($mod: &'a $type) -> &'a [u8] {
                $mod.as_bytes()
            }

            #[inline]
            fn capacity<'a>($mod: &$type) -> usize {
                <$type>::capacity($mod)
            }

            #[inline]
            pub fn write<'a>(res: &mut Vec<u8>, $mod: $type) {
                res.extend_from_slice(&$mod.to_kv_key_part());
            }

            #[inline]
            pub fn encode<'a>($mod: $type) -> Vec<u8> {
                let mut res = Vec::with_capacity(capacity(&$mod));
                write(&mut res, $mod);
                res
            }

            #[inline]
            pub fn split<'a>(bytes: &'a [u8]) -> Result<(&'a [u8], &'a [u8]), Box<dyn std::error::Error + 'a>> {
                <$type>::split(bytes)
            }

            #[inline]
            pub fn read<'a>(bytes: &'a [u8]) -> Result<($type, &'a [u8]), Box<dyn std::error::Error + 'a>> {
                <$type>::read(bytes)
            }

            #[inline]
            fn fmt<'a>(f: &mut std::fmt::Formatter<'_>, $mod: &$type) -> std::fmt::Result {
                write!(f, "{}", $mod)
            }

            declare_store_keys!(@nodes key($mod: $type,) $($node)+);
        }
    };
}
use declare_store_keys;

mod atoms {
    pub(in crate::store::kv::keys) mod discriminator {
        #[inline]
        pub(in crate::store::kv::keys) const fn split(
            bytes: &[u8],
        ) -> Result<(u8, &[u8]), &'static str> {
            let Some((&discriminator, rest)) = bytes.split_first() else {
                return Err("missing discriminator");
            };

            Ok((discriminator, rest))
        }

        #[inline]
        pub(in crate::store::kv::keys) const fn read(
            bytes: &[u8],
        ) -> Result<(u8, &[u8]), &'static str> {
            split(bytes)
        }

        #[inline]
        pub(in crate::store::kv::keys) const fn capacity(_value: u8) -> usize {
            1
        }

        #[inline]
        pub(in crate::store::kv::keys) fn write(res: &mut Vec<u8>, discriminator: u8) {
            res.push(discriminator);
        }
    }
}

#[repr(transparent)]
pub(super) struct TermToIidsIter<'db>(
    pub(super) crate::store::rocksdb::util::RocksDbPinnableSliceIter<'db, super::TermToIidsEntry>,
);

impl<'db> std::fmt::Debug for TermToIidsIter<'db> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TermToIidsIter").finish_non_exhaustive()
    }
}

#[repr(transparent)]
pub(super) struct IidToTermsIter<'db>(
    pub(super) crate::store::rocksdb::util::RocksDbPinnableSliceIter<'db, super::IidToTermsEntry>,
);

impl<'db> std::fmt::Debug for IidToTermsIter<'db> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IidToTermsIter").finish_non_exhaustive()
    }
}

pub fn bucket_range(bucket: &Bucket) -> std::ops::Range<Vec<u8>> {
    let start = bucket::encode(*bucket);

    let mut end = Vec::clone(&start);
    // SAFETY: We’ve already pushed at least one byte.
    *end.last_mut().unwrap() += 1;

    start..end
}

pub fn debug_print<'a>(key: &'a [u8]) -> Result<String, Box<dyn std::error::Error + 'a>> {
    KeyVariant::try_from(key)?.debug_print(key)
}

// MARK: - Tests

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*;

    #[test]
    fn it_keys_meta_to_value() {
        assert_eq!(
            ObjectIidIncr { bucket: "b:1".into() }.to_bytes(),
            [3, b'b', b':', b'1', 64, 47]
        );
    }

    #[test]
    fn it_keys_term_to_iids() {
        assert_eq!(
            TermToObjects { bucket: "b:2".into(), term_hash: 772137347u32.into() }.to_bytes(),
            [3, b'b', b':', b'2', 48, 131, 225, 5, 46, 43]
        );
        assert_eq!(
            TermToObjects { bucket: "b:2".into(), term_hash: 3582484684u32.into() }.to_bytes(),
            [3, b'b', b':', b'2', 48, 204, 96, 136, 213, 43]
        );
    }

    #[test]
    fn it_keys_oid_to_iid() {
        assert_eq!(
            ObjectOidToIid { bucket: "b:3".into(), object_oid: "conv:6501e83a".into() }.to_bytes(),
            [3, b'b', b':', b'3', 16, 13, b'c', b'o', b'n', b'v', b':', b'6', b'5', b'0', b'1', b'e', b'8', b'3', b'a', 9]
        );
    }

    #[test]
    fn it_keys_iid_to_oid() {
        assert_eq!(
            ObjectIidToOid { bucket: "b:4".into(), object_iid: 10292198.into() }.to_bytes(),
            [3, b'b', b':', b'4', 32, 0, 0, 0, 0, 0, 157, 11, 230, 17]
        );
    }

    #[test]
    fn iid_to_oid_is_lexicographically_sorted() {
        assert!(
              ObjectIidToOid { bucket: "b:4".into(), object_iid: 1.into() }.to_bytes()
              < ObjectIidToOid { bucket: "b:4".into(), object_iid: 2.into() }.to_bytes()
        );
    }

    #[test]
    fn it_keys_iid_to_terms() {
        assert_eq!(
            ObjectIidToTerms { bucket: "b:5".into(), object_iid: 1.into() }.to_bytes(),
            [3, b'b', b':', b'5', 32, 0, 0, 0, 0, 0, 0, 0, 1, 27]
        );
        assert_eq!(
            ObjectIidToTerms { bucket: "b:5".into(), object_iid: 20.into() }.to_bytes(),
            [3, b'b', b':', b'5', 32, 0, 0, 0, 0, 0, 0, 0, 20, 27]
        );
    }

    #[test]
    fn it_hashes_compact() {
        assert_eq!(GenericOid::from("key:1").to_compact(), 3370353088);
        assert_eq!(GenericOid::from("key:2").to_compact(), 1042559698);
    }

    #[test]
    fn it_formats_key() {
        assert_eq!(
            format!("{}", TermToObjects { bucket: "b:6".into(), term_hash: 72137347u32.into() }),
            r#""b:6":TERM_HASH:<44cba83>:OBJECT_IIDS"#
        );
        assert_eq!(
            format!("{}", ObjectIidIncr { bucket: "b:6".into() }),
            r#""b:6":META:IID_INCR"#
        );
    }

    #[test]
    fn it_computes_key_ranges() {
        let range = bucket_range(&Bucket::from("ABC"));
        assert_eq!(range.start, &[3, b'A', b'B', b'C']);
        assert_eq!(range.end, &[3, b'A', b'B', b'C' + 1]);
    }
}

// MARK: - Benchmarks

#[cfg(all(feature = "benchmark", test))]
mod benches {
    extern crate test;

    use super::*;
    use test::Bencher;

    #[bench]
    fn bench_hash_compact_short(b: &mut Bencher) {
        b.iter(|| StoreKeyerHasher::to_compact("key:bench:1"));
    }

    #[bench]
    fn bench_hash_compact_long(b: &mut Bencher) {
        b.iter(|| {
            StoreKeyerHasher::to_compact(
                "key:bench:2:long:long:long:long:long:long:long:long:long:long:long:long:long:long",
            )
        });
    }

    #[bench]
    fn bench_key_meta_to_value(b: &mut Bencher) {
        b.iter(|| KvStoreKey::meta_to_value("bucket:bench:1", &StoreMetaKey::IIDIncr));
    }

    #[bench]
    fn bench_key_term_to_iids(b: &mut Bencher) {
        b.iter(|| KvStoreKey::term_to_iids("bucket:bench:2", 772137347));
    }

    #[bench]
    fn bench_key_oid_to_iid(b: &mut Bencher) {
        let key = "conversation:6501e83a".to_string();

        b.iter(|| KvStoreKey::oid_to_iid("bucket:bench:3", &key));
    }

    #[bench]
    fn bench_key_iid_to_oid(b: &mut Bencher) {
        b.iter(|| KvStoreKey::iid_to_oid("bucket:bench:4", 10292198));
    }

    #[bench]
    fn bench_key_iid_to_terms(b: &mut Bencher) {
        b.iter(|| KvStoreKey::iid_to_terms("bucket:bench:5", 1));
    }
}
