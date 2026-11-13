// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

#![allow(dead_code)]

use std::sync::LazyLock;

pub mod download;
pub mod load;
pub mod wikipedia;
pub mod wikipedia_common;

crate::env_usize!(pub NSHARDS);
