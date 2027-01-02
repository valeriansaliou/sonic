// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

#[macro_export]
macro_rules! options {
    ($($opt:expr ),+) => {
        &[$(&$opt,)+]
    };
}

#[derive(Debug, Clone, Copy)]
pub struct Limit(pub usize);

impl std::fmt::Display for Limit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "LIMIT({})", self.0)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Lang<'a>(pub &'a str);

impl<'a> std::fmt::Display for Lang<'a> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "LANG({})", self.0)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Offset(pub usize);

impl std::fmt::Display for Offset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "OFFSET({})", self.0)
    }
}

#[cfg(feature = "experimental-api")]
#[derive(Debug, Clone, Copy)]
pub struct New;

#[cfg(feature = "experimental-api")]
impl std::fmt::Display for New {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "NEW")
    }
}

#[cfg(feature = "experimental-api")]
#[derive(Debug, Clone, Copy)]
pub struct Incomplete;

#[cfg(feature = "experimental-api")]
impl std::fmt::Display for Incomplete {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "INCOMPLETE")
    }
}

#[cfg(feature = "experimental-api")]
#[derive(Debug, Clone, Copy)]
pub struct Capacity(pub usize);

#[cfg(feature = "experimental-api")]
impl std::fmt::Display for Capacity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self(capacity) = self;
        write!(f, "CAPACITY({capacity})")
    }
}

#[cfg(feature = "experimental-api")]
#[derive(Debug, Clone, Copy)]
pub struct NoIndex;

#[cfg(feature = "experimental-api")]
impl std::fmt::Display for NoIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "NO_INDEX")
    }
}

#[cfg(feature = "experimental-api")]
#[derive(Debug, Clone, Copy)]
pub struct Timestamp(pub time::OffsetDateTime);

#[cfg(feature = "experimental-api")]
impl std::fmt::Display for Timestamp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self(timestamp) = self;
        write!(
            f,
            "TS({})",
            timestamp
                .format(&time::format_description::well_known::Rfc3339)
                .map_err(|_e| std::fmt::Error)?
        )
    }
}

#[cfg(feature = "experimental-api")]
#[derive(Debug, Clone, Copy)]
pub struct Parallelism(pub usize);

#[cfg(feature = "experimental-api")]
impl std::fmt::Display for Parallelism {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PARALLELISM({})", self.0)
    }
}
