// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

#[macro_export]
macro_rules! constant {
    ($var:ident, default: $default:expr) => {
        $var.unwrap_or_else(|| {
            let default = $default;
            tracing::info!(
                "`{}` not configured, using {default:?} as default.",
                stringify!($var),
            );
            default
        })
    };
}

#[macro_export]
macro_rules! env_bool {
    ($vis:vis $var:ident, default: $default:expr) => {
        $vis static $var: LazyLock<bool> = LazyLock::new(|| {
            std::env::var(stringify!($var)).map_or_else(
                |_err| {
                    let default = $default;
                    tracing::info!("`{var}` not configured, using {default:?} as default.", var = stringify!($var));
                    default
                },
                |s| matches!(s.as_str(), "1" | "true"),
            )
        });
    };
}

#[macro_export]
macro_rules! env_usize {
    ($vis:vis $var:ident) => {
        $crate::env_int!($vis $var: usize);
    };

    ($vis:vis $var:ident, default: $default:expr) => {
        $crate::env_int!($vis $var: usize, default: $default);
    };
}

#[macro_export]
macro_rules! env_int {
    ($vis:vis $var:ident: $t:ty) => {
        $vis static $var: LazyLock<Option<$t>> = LazyLock::new(|| {
            std::env::var(stringify!($var))
                .map(|s| s.parse::<$t>().unwrap())
                .ok()
        });
    };

    ($vis:vis $var:ident: $t:ty, default: $default:expr) => {
        $vis static $var: LazyLock<$t> = LazyLock::new(|| {
            std::env::var(stringify!($var)).map_or_else(
                |_err| {
                    let default = $default;
                    tracing::info!("`{var}` not configured, using {default:?} as default.", var = stringify!($var));
                    default
                },
                |s| s.parse::<$t>().unwrap(),
            )
        });
    };
}

// NOTE: We initialize `SONIC_BIN_PATH` lazily to avoid logging the
//   “Environment variable "SONIC_BIN" not found” warning on
//   `--load-baseline`.
pub static SONIC_BIN_PATH: LazyLock<PathBuf> = LazyLock::new(|| {
    std::env::var("SONIC_BIN")
        .map(PathBuf::from)
        .or_else(|_| {
            std::env::var("CARGO_PROFILE")
                .map(|profile| {
                    if profile == "dev" {
                        "debug".to_owned()
                    } else {
                        profile
                    }
                })
                .map(|profile| {
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .parent()
                        .unwrap()
                        .join("target")
                        .join(profile)
                        .join("sonic")
                })
        })
        .unwrap_or_else(|_| {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap()
                .join("target/release/sonic");
            tracing::warn!("Environment variable \"SONIC_BIN\" not found, using local build");
            path
        })
});

pub const SONIC_BENCH_PASSWORD: &str = "SecretPassword";

pub const BENCH_DATA_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../target/tmp/bench-data/",
    env!("CARGO_CRATE_NAME")
);

env_bool!(pub SHOW_PROGRESS, default: false);
env_bool!(pub SHOW_PROGRESS_SUMMARY, default: true);
env_bool!(pub SHOW_STATS, default: true);
env_bool!(pub PUSH_USE_NEW, default: true);
env_bool!(pub PUSH_NO_INDEX, default: false);
env_bool!(pub AUTO_CLEANUP, default: true);
env_bool!(pub TELEMETRY_ENABLED, default: false);

pub static BENCH_CONF: LazyLock<String> = LazyLock::new(|| {
    std::env::var("BENCH_CONF").unwrap_or_else(|_err| {
        let default = "preset_bulk_load";
        tracing::info!("`BENCH_CONF` not configured, using {default:?} as default.");
        default.to_owned()
    })
});

pub static BENCH_CONFS: LazyLock<Vec<(&str, PathBuf)>> = LazyLock::new(|| {
    BENCH_CONF
        .split(",")
        .map(|name| {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("configs/bench")
                .join(name)
                .with_extension("toml");
            if !path.exists() {
                panic!("{path:?} doesn’t exist.")
            };
            (name, path)
        })
        .collect()
});

pub static SONIC_CONF: LazyLock<String> = LazyLock::new(|| {
    std::env::var("SONIC_CONF").unwrap_or_else(|_err| {
        let default = "frequent_tasks";
        tracing::info!("`SONIC_CONF` not configured, using {default:?} as default.");
        default.to_owned()
    })
});

pub static SONIC_CONFS: LazyLock<Vec<(&str, PathBuf)>> = LazyLock::new(|| {
    SONIC_CONF
        .split(",")
        .map(|name| {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("configs/sonic")
                .join(name)
                .with_extension("toml");
            if !path.exists() {
                panic!("{path:?} doesn’t exist.")
            };
            (name, path)
        })
        .collect::<Vec<_>>()
});

pub static NBUCKETS: LazyLock<Option<usize>> = LazyLock::new(|| {
    std::env::var("NBUCKETS")
        .map(|s| s.parse::<usize>().unwrap())
        .ok()
});
