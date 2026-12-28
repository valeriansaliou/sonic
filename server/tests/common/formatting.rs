// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

pub struct HumanBytes(pub u64);

impl std::fmt::Display for HumanBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        #[rustfmt::skip]
        enum Unit {
            B, KiB, MiB, GiB, TiB,
        }

        impl std::fmt::Display for Unit {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                match self {
                    Unit::B => {
                        let res = write!(f, "B");
                        if f.alternate() {
                            res?;
                            write!(f, "  ")
                        } else {
                            res
                        }
                    }
                    Unit::KiB => write!(f, "KiB"),
                    Unit::MiB => write!(f, "MiB"),
                    Unit::GiB => write!(f, "GiB"),
                    Unit::TiB => write!(f, "TiB"),
                }
            }
        }

        #[rustfmt::skip]
        const UNITS: &[Unit] = &[Unit::B, Unit::KiB, Unit::MiB, Unit::GiB, Unit::TiB];

        let mut size = self.0 as f64;
        let mut unit = 0;

        while size >= 1024.0 && unit < UNITS.len() - 1 {
            size /= 1024.0;
            unit += 1;
        }

        let unit = &UNITS[unit];

        match unit {
            Unit::B => {
                let size = size as u64;

                if let Some(precision) = f.precision()
                    && precision != 0
                {
                    let width = (f.width())
                        .unwrap_or_default()
                        .saturating_sub(precision + 1);

                    let res = write!(f, "{size:width$}");
                    if f.alternate() {
                        res?;
                        write!(f, " {}", " ".repeat(precision))
                    } else {
                        res
                    }
                } else {
                    std::fmt::Display::fmt(&size, f)
                }
            }
            _ => std::fmt::Display::fmt(&size, f),
        }?;
        write!(f, " ")?;
        std::fmt::Display::fmt(unit, f)
    }
}

impl<T: Into<u64>> From<T> for HumanBytes {
    fn from(value: T) -> Self {
        Self(value.into())
    }
}

pub struct CompactThousands(pub u64);

impl std::fmt::Display for CompactThousands {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const UNITS: &[&str] = &["", "K", "M", "B", "T"];

        let mut number = self.0 as f64;
        let mut unit = 0;

        while number >= 1000.0 && unit < UNITS.len() - 1 {
            number /= 1000.0;
            unit += 1;
        }

        std::fmt::Display::fmt(&number, f)?;
        write!(f, "{}", UNITS[unit])
    }
}

impl<T: Into<u64>> From<T> for CompactThousands {
    fn from(value: T) -> Self {
        Self(value.into())
    }
}
