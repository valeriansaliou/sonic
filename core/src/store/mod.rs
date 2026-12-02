// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2019, Valerian Saliou <valerian@valeriansaliou.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

mod generic;

pub mod fst;
pub mod kv;
pub mod object;
pub mod rocksdb;
mod types;

pub use self::generic::{LockedStore, UnwrappedReadGuard, UnwrappedWriteGuard};
pub(crate) use self::rocksdb::GenericRocksDbStoreExt;
pub use self::types::*;
