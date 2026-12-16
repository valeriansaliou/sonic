// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2019, Valerian Saliou <valerian@valeriansaliou.name>
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

//! Sonic library configuration.
//!
//! It does not include server nor channel configuration, which are specific
//! to the `sonic-server` binary.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use serde::Deserialize;

use crate::util::serde::env_var;

#[cfg(feature = "config-parsing")]
pub use self::parsing::{defaults_toml, read, read_opt};

#[derive(Debug, Deserialize)]
pub struct Config {
    pub normalization: NormalizationConfig,

    pub tokenization: TokenizationConfig,

    pub stopwords: StopwordsConfig,

    pub search: SearchConfig,

    pub store: StoreConfig,
}

impl Config {
    pub fn validate(&self) {
        // Check 'write_buffer' for KV
        if self.store.kv.database.write_buffer_size == Some(0) {
            panic!("write_buffer for kv must not be zero");
        }

        // Check 'flush_after' for KV
        if (self.store.kv.database.flush_after)
            .is_some_and(|n| n >= self.store.kv.pool.inactive_after)
        {
            panic!("flush_after for kv must be strictly lower than inactive_after");
        }

        // Check 'consolidate_after' for FST
        if self.store.fst.graph.consolidate_after >= self.store.fst.pool.inactive_after {
            panic!("consolidate_after for fst must be strictly lower than inactive_after");
        }

        if self.tokenization.__compat_split_special_patterns.is_some() {
            tracing::warn!(
                "You’re still using the `tokenization.compat_split_special_patterns` configuration key. \
                It’s been removed in Sonic v2, it’s useless now."
            );
        }
    }
}

/// Configuration group for normalization options (Unicode normalization,
/// stemming, lemmatization…).
#[derive(Debug, Deserialize, Clone, Copy)]
pub struct NormalizationConfig {
    #[serde(with = "crate::util::serde::none_string_as_none")]
    pub unicode_normalization: Option<UnicodeNormalization>,

    pub diacritic_folding_enabled: bool,

    #[cfg(feature = "stemming")]
    pub stemming_enabled: bool,
}

#[derive(Deserialize, Debug, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum UnicodeNormalization {
    /// Unicode Normalization Form C.
    Nfc,
    /// Unicode Normalization Form KC.
    Nfkc,
}

/// Configuration group for tokenization options.
#[derive(Debug, Deserialize, Clone, Copy)]
pub struct TokenizationConfig {
    pub detect_special_patterns: bool,

    #[serde(default)]
    #[serde(rename = "compat_split_special_patterns")]
    #[serde(alias = "split_special_patterns")]
    pub __compat_split_special_patterns: Option<bool>,
}

#[derive(Debug, Deserialize, Clone, Default)]
pub struct StopwordsConfig {
    #[serde(deserialize_with = "to_stopwords")]
    pub deny: Arc<HashSet<String>>,
}

fn to_stopwords<'de, D>(deserializer: D) -> Result<Arc<HashSet<String>>, D::Error>
where
    D: serde::de::Deserializer<'de>,
{
    use unicode_normalization::UnicodeNormalization as _;

    let vec: Vec<Box<str>> = Deserialize::deserialize(deserializer)?;
    let stopwords_iter = vec.into_iter().map(|s| s.nfkd().to_string());
    Ok(Arc::new(HashSet::from_iter(stopwords_iter)))
}

#[derive(Debug, Deserialize)]
pub struct SearchConfig {
    pub query_limit_default: u16,

    pub query_limit_maximum: u16,

    pub query_alternates_try: usize,

    pub query_retain_word_objects: usize,

    pub query_minimum_term_idf_default: f32,

    pub query_minimum_term_idf_minimum_object_count: u64,

    pub suggest_limit_default: u16,

    pub suggest_limit_maximum: u16,

    pub list_limit_default: u16,

    pub list_limit_maximum: u16,

    /// Word lengths from which one more typo is allowed when correcting words
    /// (e.g. `[4, 7, 10]` allows 1 typo from 4 letters, 2 typos from 7 letters
    /// and 3 typos from 10 letters). Empty means no typo correction.
    pub typo_factor_word_lengths: Vec<usize>,
}

#[derive(Debug, Deserialize)]
pub struct StoreConfig {
    pub kv: Arc<KvStoreConfig>,

    pub fst: Arc<FstStoreConfig>,

    #[serde(alias = "objects", alias = "corpus")]
    pub object: Arc<KvStoreConfig>,
}

#[derive(Debug, Deserialize)]
pub struct KvStoreConfig {
    #[serde(deserialize_with = "env_var::path_buf")]
    pub path: PathBuf,

    pub pool: StorePoolConfig,

    pub database: RocksDbDatabaseConfig,
}

#[derive(Debug, Deserialize)]
pub struct StorePoolConfig {
    pub inactive_after: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RocksDbDatabaseConfig {
    #[serde(default)]
    pub flush_after: Option<u64>,

    #[serde(default)]
    pub write_ahead_log: Option<bool>,

    /// Whether or not to compress.
    ///
    /// Will get overriden if [`compression_type`](Self::compression_type) is
    /// also specified.
    #[serde(default)]
    pub compress: Option<bool>,

    #[serde(default)]
    pub parallelism: Option<i32>,

    #[serde(default)]
    #[serde(alias = "max_files")]
    pub max_open_files: Option<i32>,

    // TODO: Make this MB, as in Kvrocks. For backward compatibility and clarity,
    //   move to a string with unit.
    /// WARN: In KB!
    #[serde(default = "default_write_buffer_size")]
    #[serde(alias = "write_buffer")]
    pub write_buffer_size: Option<usize>,

    #[serde(default)]
    pub max_write_buffer_number: Option<i32>,

    #[serde(default)]
    pub min_write_buffer_number: Option<i32>,

    #[serde(default)]
    pub min_write_buffer_number_to_merge: Option<i32>,

    #[serde(default)]
    pub block_cache_size: Option<u32>,

    #[serde(default)]
    pub cache_index_and_filter_blocks: Option<bool>,

    #[serde(default)]
    #[serde(alias = "compression")]
    #[serde(deserialize_with = "to_rocksdb_compression_type_opt")]
    pub compression_type: Option<rocksdb::DBCompressionType>,

    #[serde(default)]
    #[serde(alias = "wal_compression")]
    #[serde(deserialize_with = "to_rocksdb_compression_type_opt")]
    pub wal_compression_type: Option<rocksdb::DBCompressionType>,

    #[serde(default)]
    #[serde(alias = "blob_compression")]
    #[serde(deserialize_with = "to_rocksdb_compression_type_opt")]
    pub blob_compression_type: Option<rocksdb::DBCompressionType>,

    #[serde(default)]
    pub wal_ttl_seconds: Option<u64>,

    #[serde(default)]
    pub wal_size_limit_mb: Option<u64>,

    #[serde(default)]
    pub wal_bytes_per_sync: Option<u64>,

    #[serde(default)]
    #[serde(deserialize_with = "to_rocksdb_recovery_mode_opt")]
    pub wal_recovery_mode: Option<rocksdb::DBRecoveryMode>,

    #[serde(default)]
    pub compression_level: Option<i32>,

    #[serde(default)]
    #[serde(alias = "compression_start_level")]
    pub min_level_to_compress: Option<std::ffi::c_int>,

    #[serde(default)]
    #[serde(alias = "level0_compression_type")]
    #[serde(deserialize_with = "to_rocksdb_compression_type_opt")]
    pub level_zero_compression_type: Option<rocksdb::DBCompressionType>,

    #[serde(default)]
    #[serde(alias = "level0_file_num_compaction_trigger")]
    pub level_zero_file_num_compaction_trigger: Option<i32>,

    #[serde(default)]
    #[serde(alias = "level0_slowdown_writes_trigger")]
    pub level_zero_slowdown_writes_trigger: Option<i32>,

    #[serde(default)]
    #[serde(alias = "level0_stop_writes_trigger")]
    pub level_zero_stop_writes_trigger: Option<i32>,

    #[serde(default)]
    pub max_bytes_for_level_base: Option<u64>,

    #[serde(default)]
    pub max_bytes_for_level_multiplier: Option<f64>,

    #[serde(default)]
    pub target_file_size_base: Option<u64>,

    #[serde(default)]
    pub max_background_jobs: Option<i32>,

    #[serde(default)]
    #[serde(alias = "max_compactions")]
    pub max_subcompactions: Option<u32>,

    #[serde(default)]
    pub max_flushes: Option<i32>,

    #[serde(default)]
    pub stats_dump_period_sec: Option<u32>,

    #[serde(default)]
    pub enable_blob_files: Option<bool>,

    #[serde(default)]
    pub min_blob_size: Option<u64>,

    #[serde(default)]
    pub blob_file_size: Option<u64>,

    #[serde(default)]
    pub enable_blob_gc: Option<bool>,

    #[serde(default)]
    #[serde(deserialize_with = "to_rocksdb_log_level_opt")]
    pub log_level: Option<rocksdb::LogLevel>,

    #[serde(default)]
    pub db_log_dir: Option<PathBuf>,

    #[serde(default)]
    pub keep_log_file_num: Option<usize>,

    #[serde(default)]
    pub max_log_file_size: Option<usize>,
}

fn default_write_buffer_size() -> Option<usize> {
    Some(16384)
}

fn parse_rocksdb_compression_type<E: serde::de::Error>(
    str: &str,
) -> Result<rocksdb::DBCompressionType, E> {
    // NOTE: Some values are not available because not compiled in rocksdb
    //   (feature flag is off).
    match str.to_ascii_lowercase().as_str() {
        "none" => Ok(rocksdb::DBCompressionType::None),
        // "snappy" => Ok(rocksdb::DBCompressionType::Snappy),
        // "zlib" => Ok(rocksdb::DBCompressionType::Zlib),
        // "bz2" => Ok(rocksdb::DBCompressionType::Bz2),
        "lz4" => Ok(rocksdb::DBCompressionType::Lz4),
        "lz4hc" => Ok(rocksdb::DBCompressionType::Lz4hc),
        "zstd" => Ok(rocksdb::DBCompressionType::Zstd),
        #[rustfmt::skip]
        _ => Err(serde::de::Error::unknown_variant(
            str,
            &[
                "none",
                // "snappy",
                // "zlib",
                // "bz2",
                "lz4",
                "lz4hc",
                "zstd",
            ],
        )),
    }
}

fn to_rocksdb_compression_type_opt<'de, D>(
    deserializer: D,
) -> Result<Option<rocksdb::DBCompressionType>, D::Error>
where
    D: serde::de::Deserializer<'de>,
{
    let str: Option<String> = Deserialize::deserialize(deserializer)?;
    str.map(|s| parse_rocksdb_compression_type(&s)).transpose()
}

fn parse_rocksdb_recovery_mode<E: serde::de::Error>(
    str: &str,
) -> Result<rocksdb::DBRecoveryMode, E> {
    match str.to_ascii_lowercase().as_str() {
        "tolerate_corrupted_tail_records" | "TolerateCorruptedTailRecords" => {
            Ok(rocksdb::DBRecoveryMode::TolerateCorruptedTailRecords)
        }
        "absolute_consistency" | "AbsoluteConsistency" => {
            Ok(rocksdb::DBRecoveryMode::AbsoluteConsistency)
        }
        "point_in_time" | "PointInTime" => Ok(rocksdb::DBRecoveryMode::PointInTime),
        "skip_any_corrupted_record" | "SkipAnyCorruptedRecord" => {
            Ok(rocksdb::DBRecoveryMode::SkipAnyCorruptedRecord)
        }
        _ => Err(serde::de::Error::unknown_variant(
            str,
            &[
                "tolerate_corrupted_tail_records",
                "absolute_consistency",
                "point_in_time",
                "skip_any_corrupted_record",
            ],
        )),
    }
}

fn to_rocksdb_recovery_mode_opt<'de, D>(
    deserializer: D,
) -> Result<Option<rocksdb::DBRecoveryMode>, D::Error>
where
    D: serde::de::Deserializer<'de>,
{
    let str: Option<String> = Deserialize::deserialize(deserializer)?;
    str.map(|s| parse_rocksdb_recovery_mode(&s)).transpose()
}

fn parse_rocksdb_log_level<E: serde::de::Error>(str: &str) -> Result<rocksdb::LogLevel, E> {
    match str.to_ascii_lowercase().as_str() {
        "debug" => Ok(rocksdb::LogLevel::Debug),
        "info" => Ok(rocksdb::LogLevel::Info),
        "warn" => Ok(rocksdb::LogLevel::Warn),
        "error" => Ok(rocksdb::LogLevel::Error),
        "fatal" => Ok(rocksdb::LogLevel::Fatal),
        "header" => Ok(rocksdb::LogLevel::Header),
        _ => Err(serde::de::Error::unknown_variant(
            str,
            &["debug", "info", "warn", "error", "fatal", "header"],
        )),
    }
}

fn to_rocksdb_log_level_opt<'de, D>(deserializer: D) -> Result<Option<rocksdb::LogLevel>, D::Error>
where
    D: serde::de::Deserializer<'de>,
{
    let str: Option<String> = Deserialize::deserialize(deserializer)?;
    str.map(|s| parse_rocksdb_log_level(&s)).transpose()
}

#[derive(Debug, Deserialize)]
pub struct FstStoreConfig {
    #[serde(deserialize_with = "env_var::path_buf")]
    pub path: PathBuf,

    pub pool: StorePoolConfig,

    pub graph: FstStoreGraphConfig,
}

#[derive(Debug, Deserialize)]
pub struct FstStoreGraphConfig {
    pub consolidate_after: u64,

    #[serde(default)]
    pub max_size: Option<usize>,

    #[serde(default)]
    pub max_words: Option<usize>,
}

#[cfg(feature = "config-parsing")]
mod parsing {
    impl super::Config {
        pub fn parse(source: impl ::config::Source + Send + Sync + 'static) -> Self {
            // Read configuration.
            let raw_config: config::Config = config::Config::builder()
                // Start from defaults.
                .add_source(config::File::from_str(
                    defaults_toml(),
                    config::FileFormat::Toml,
                ))
                // Merge static configuration (from file).
                .add_source(source)
                .build()
                .expect("error reading config");

            // Parse configuration.
            let config = raw_config
                .try_deserialize::<Self>()
                .expect("syntax error in config");

            // Validate configuration.
            config.validate();

            config
        }
    }

    pub fn read(path: impl AsRef<std::path::Path>) -> super::Config {
        let path = path.as_ref();

        // Abort if the user specified a config path that does not exist.
        if !path.exists() {
            panic!("Cannot find config file at {path:?}");
        }

        let path = std::path::absolute(path).unwrap();
        tracing::debug!("Reading config file: {path:?}");

        super::Config::parse(config::File::from(path).format(config::FileFormat::Toml))
    }

    pub fn read_opt(path: Option<impl AsRef<std::path::Path>>) -> super::Config {
        path.map_or_else(super::Config::default, read)
    }

    impl Default for super::Config {
        fn default() -> Self {
            super::Config::parse(config::File::from_str("", config::FileFormat::Toml))
        }
    }

    pub fn defaults_toml() -> &'static str {
        r#"
        [normalization]
        unicode_normalization = "nfkc"
        diacritic_folding_enabled = false
        stemming_enabled = false

        [tokenization]
        detect_special_patterns = true

        [stopwords]
        deny = []

        [search]
        query_limit_default = 10
        query_limit_maximum = 100
        query_alternates_try = 4
        query_retain_word_objects = 1000
        query_minimum_term_idf_default = 0.1
        query_minimum_term_idf_minimum_object_count = 100
        suggest_limit_default = 5
        suggest_limit_maximum = 20
        list_limit_default = 100
        list_limit_maximum = 500
        typo_factor_word_lengths = [4, 7, 10]

        [store.kv]
        path = "./data/store/kv/"
        pool.inactive_after = 1800
        database.flush_after = 900
        database.compression_type = "zstd"
        database.parallelism = 2
        # database.write_buffer_size = 16384 # Default handled via serde
        database.write_ahead_log = true

        [store.fst]
        path = "./data/store/fst/"
        pool.inactive_after = 300
        graph.consolidate_after = 180

        [store.object]
        path = "./data/store/corpus/"
        pool.inactive_after = 1800
        database.flush_after = 900
        database.compression_type = "zstd"
        database.parallelism = 2
        # database.write_buffer_size = 16384 # Default handled via serde
        database.write_ahead_log = true
        database.enable_blob_files = true
        database.min_blob_size = 4096 # 4KiB
        database.blob_file_size = 134_217_728 # 128MiB
        database.enable_blob_gc = true
        database.blob_compression_type = "zstd"
        "#
    }
}
