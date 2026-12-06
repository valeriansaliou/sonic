// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2019, Valerian Saliou <valerian@valeriansaliou.name>
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

use std::sync::Arc;

const DEFAULT_CONFIG_FILE_PATHS: &[&str] = &[
    // COMPAT: This has to have a high precedence, for backward compatibility
    //   with previous default value.
    "./config.cfg",
    // COMPAT: This has to have a high precedence, for backward compatibility
    //   with previous package versions.
    "/etc/sonic.cfg",
    "/etc/sonic/config.toml",
    "/etc/sonic/sonic.cfg.toml",
    "/etc/sonic/sonic.cfg",
];

pub fn defaults_toml() -> &'static str {
    r#"
    [server]
    log_level = "info"

    [channel]
    inet = "[::1]:1491"
    tcp_timeout = 300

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

impl Config {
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
            // Merge environment overrides.
            .add_source(
                config::Environment::with_prefix("SONIC")
                    .separator("__")
                    .prefix_separator("_"),
            )
            .build()
            .expect("error reading config");

        // `#[serde(flatten)]` breaks type coercion from the `config` crate,
        // so we can’t have `crate::Config` define
        // `#[serde(flatten)] sonic: sonic::Config`. It’s a bit dirty but at
        // least we don’t have to manually add custom deserialization logic to
        // all non-string fields (in the core!).
        #[derive(serde::Deserialize)]
        pub struct ServerConfigTemp {
            pub channel: ChannelConfig,
            pub server: ServerConfig,
        }

        // Parse configuration.
        let mut server_config = raw_config
            .clone()
            .try_deserialize::<ServerConfigTemp>()
            .expect("syntax error in config");
        let mut core_config = raw_config
            .clone()
            .try_deserialize::<sonic::Config>()
            .expect("syntax error in config");

        back_compat::migrate_channel_search(&mut server_config.channel, &mut core_config);
        back_compat::migrate_retain_word_objects(&raw_config, &mut core_config);

        // Validate configuration.
        core_config.validate();

        Config {
            channel: server_config.channel,
            server: server_config.server,
            sonic: Arc::new(core_config),
        }
    }
}

pub fn read_config(custom_path: Option<&str>) -> Config {
    if let Some(custom_path) = custom_path {
        // Abort if the user specified a config path that does not exist.
        if !std::path::Path::new(custom_path).exists() {
            panic!("Cannot find config file at {custom_path:?}");
        }

        let path = std::path::absolute(custom_path).unwrap();
        tracing::debug!("Reading config file: {path:?}");

        Config::parse(config::File::from(path).format(config::FileFormat::Toml))
    } else {
        for path in DEFAULT_CONFIG_FILE_PATHS {
            let path = std::path::absolute(path).unwrap();
            tracing::debug!("Looking for config file at {path:?}");

            if path.exists() {
                tracing::debug!("Reading config file: {path:?}");

                return Config::parse(config::File::from(path).format(config::FileFormat::Toml));
            }
        }

        tracing::warn!("No config file found in known locations, using defaults only");

        Config::parse(config::File::from_str("", config::FileFormat::Toml))
    }
}

pub struct Config {
    pub channel: ChannelConfig,

    pub server: ServerConfig,

    pub sonic: Arc<sonic::Config>,
}

#[allow(deprecated)]
#[derive(serde::Deserialize)]
pub struct ChannelConfig {
    #[serde(deserialize_with = "sonic::util::serde::env_var::socket_addr")]
    pub inet: std::net::SocketAddr,

    pub tcp_timeout: u64,

    #[serde(default, deserialize_with = "sonic::util::serde::env_var::opt_str")]
    pub auth_password: Option<String>,

    #[deprecated(since = "1.6.0", note = "Use `search` instead of `channel.search`")]
    #[serde(default)]
    pub search: Option<back_compat::ChannelSearchConfig>,
}

#[derive(serde::Deserialize)]
pub struct ServerConfig {
    #[serde(deserialize_with = "sonic::util::serde::env_var::str")]
    pub log_level: String,
}

#[cfg(feature = "experimental-api")]
#[derive(Debug, Default, Clone, Copy)]
pub struct DynamicConfig {
    pub bulk_load_preset_options: Option<BulkLoadPresetOptions>,
    pub sonic: DynamicConfigSonic,
    pub rocksdb: DynamicConfigRocksDb,
}

#[cfg(feature = "experimental-api")]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DynamicConfigSonic {
    pub disable_janitor_tasks: Option<bool>,
    pub disable_fst_consolidate_task: Option<bool>,
    pub disable_kv_flush_task: Option<bool>,
}

#[cfg(feature = "experimental-api")]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DynamicConfigRocksDb {
    pub disable_auto_compactions: Option<bool>,
    pub unordered_write: Option<bool>,
    pub memtable: Option<RocksDbMemtable>,
}

#[cfg(feature = "experimental-api")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RocksDbMemtable {
    Default,
    Vector,
}

#[cfg(feature = "experimental-api")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BulkLoadConstraint {
    DiskSpace,
    CpuTime,
}

#[cfg(feature = "experimental-api")]
pub const MEGA: u8 = 6;
#[cfg(feature = "experimental-api")]
pub const TERA: u8 = 12;

#[cfg(feature = "experimental-api")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[derive(serde::Deserialize)]
pub struct BulkLoadPresetOptions {
    pub cores: u16,

    #[serde(with = "crate::util::serde::byte_amount")]
    pub l2_cache_size: crate::util::serde::byte_amount::ByteAmount<MEGA, u32>,

    pub fd_limit: u64,

    #[serde(with = "crate::util::serde::byte_amount")]
    pub total_bytes: crate::util::serde::byte_amount::ByteAmount<TERA, u64>,

    #[serde(default, with = "sonic::util::serde::none_string_as_none")]
    pub constraint: Option<BulkLoadConstraint>,

    #[serde(default, alias = "wal")]
    pub write_ahead_log: Option<bool>,
}

#[cfg(feature = "experimental-api")]
impl sonic::executor::DynamicConfig for DynamicConfig {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn are_janitor_tasks_enabled(&self) -> bool {
        !matches!(self.sonic.disable_janitor_tasks, Some(true))
    }

    fn is_fst_consolidate_task_enabled(&self) -> bool {
        !matches!(self.sonic.disable_fst_consolidate_task, Some(true))
    }

    fn is_kv_flush_task_enabled(&self) -> bool {
        !matches!(self.sonic.disable_kv_flush_task, Some(true))
    }

    fn update_kv_store_options(
        &self,
        options: &mut sonic::rocksdb::Options,
        config: &sonic::config::RocksDbDatabaseConfig,
    ) {
        use crate::util::u32_to_usize;

        let Self {
            bulk_load_preset_options,
            rocksdb,
            sonic: _,
        } = self;

        if let Some(BulkLoadPresetOptions {
            cores,
            l2_cache_size,
            fd_limit,
            total_bytes,
            constraint,
            write_ahead_log: _,
        }) = bulk_load_preset_options
        {
            options.set_disable_auto_compactions(true);
            options.set_unordered_write(true);

            let write_buffer_size: u32 = l2_cache_size.value() / 2;
            options.set_write_buffer_size(u32_to_usize(write_buffer_size));

            let max_l0_files = (fd_limit - 48)
                // Add room for error. Ideally this would be ~1.5 but we’re
                // working with integers so 2 will do.
                .saturating_div(2)
                .max(1);
            options.set_max_open_files(20);
            let min_write_buffer_number_to_merge: i32 = i32::try_from(
                ((total_bytes.value() / max_l0_files) / u64::from(write_buffer_size))
                    .saturating_mul(sonic::store::kv::AVERAGE_MERGE_RATIO as u64),
            )
            .unwrap_or(i32::MAX);
            options.set_min_write_buffer_number_to_merge(min_write_buffer_number_to_merge);
            options.set_max_write_buffer_number(min_write_buffer_number_to_merge.saturating_mul(2));
            options.increase_parallelism(i32::from(*cores));
            options.set_max_background_jobs(i32::from(*cores) + config.max_flushes.unwrap_or(1));
            options.set_max_subcompactions(u32::from(*cores));
            options.set_compression_options_parallel_threads(i32::from(*cores));

            let compression_type = sonic::store::rocksdb::apply_compress_fallback(
                &config.compression_type,
                &config.compress,
            );
            let default_compression =
                compression_type.unwrap_or(sonic::rocksdb::DBCompressionType::None);

            match constraint {
                Some(BulkLoadConstraint::DiskSpace) => {
                    options.set_compression_per_level(&[
                        sonic::rocksdb::DBCompressionType::Zstd,
                        default_compression,
                        default_compression,
                        default_compression,
                        default_compression,
                    ]);
                }
                Some(BulkLoadConstraint::CpuTime) => {
                    options.set_min_level_to_compress(1);
                }
                None => {
                    options.set_compression_per_level(&[
                        sonic::rocksdb::DBCompressionType::Lz4,
                        default_compression,
                        default_compression,
                        default_compression,
                        default_compression,
                    ]);
                }
            }
        }

        let DynamicConfigRocksDb {
            disable_auto_compactions,
            unordered_write,
            memtable,
        } = rocksdb;

        macro_rules! if_some {
            ($opts:ident.$set_fn:ident($value:expr)) => {
                if let Some(value) = $value {
                    $opts.$set_fn(*value);
                }
            };
        }

        if_some!(options.set_disable_auto_compactions(disable_auto_compactions));

        if_some!(options.set_unordered_write(unordered_write));

        match memtable {
            Some(RocksDbMemtable::Vector) => {
                // Use the vector-based memtable instead of the default skiplist.
                options.set_memtable_factory(sonic::rocksdb::MemtableFactory::Vector);

                // Vector memtables don't support concurrent inserts, so this must be false.
                options.set_allow_concurrent_memtable_write(false);
            }
            None | Some(RocksDbMemtable::Default) => {}
        }
    }

    fn update_kv_store_cf_options(
        &self,
        _cf_name: &'static str,
        options: &mut sonic::rocksdb::Options,
        config: &sonic::config::RocksDbDatabaseConfig,
    ) {
        self.update_kv_store_options(options, config);
    }

    fn update_object_store_options(
        &self,
        options: &mut sonic::rocksdb::Options,
        config: &sonic::config::RocksDbDatabaseConfig,
    ) {
        let Self {
            bulk_load_preset_options,
            sonic: _,
            rocksdb,
        } = self;

        if let Some(BulkLoadPresetOptions {
            cores,
            l2_cache_size: _,
            fd_limit: _,
            total_bytes: _,
            constraint: _,
            write_ahead_log: _,
        }) = bulk_load_preset_options
        {
            options.set_disable_auto_compactions(true);
            options.set_unordered_write(true);

            options.set_max_open_files(20);
            options.set_write_buffer_size(64 * 1024 * 1024); // 64MiB
            options.set_min_write_buffer_number_to_merge(4); // L0 SST ⪅ 256MiB
            options.set_max_write_buffer_number(8); // Do not stop writes while a flush is in progress (max 512MiB RAM usage).
            options.increase_parallelism(i32::from(*cores));
            options.set_max_background_jobs(i32::from(*cores) + config.max_flushes.unwrap_or(1));
            options.set_max_subcompactions(u32::from(*cores));
            options.set_compression_options_parallel_threads(i32::from(*cores));

            // options.enable_statistics();
        }

        let DynamicConfigRocksDb {
            disable_auto_compactions,
            unordered_write,
            memtable,
        } = rocksdb;

        macro_rules! if_some {
            ($opts:ident.$set_fn:ident($value:expr)) => {
                if let Some(value) = $value {
                    $opts.$set_fn(*value);
                }
            };
        }

        if_some!(options.set_disable_auto_compactions(disable_auto_compactions));

        if_some!(options.set_unordered_write(unordered_write));

        match memtable {
            Some(RocksDbMemtable::Vector) => {
                // Use the vector-based memtable instead of the default skiplist.
                options.set_memtable_factory(sonic::rocksdb::MemtableFactory::Vector);

                // Vector memtables don't support concurrent inserts, so this must be false.
                options.set_allow_concurrent_memtable_write(false);
            }
            None | Some(RocksDbMemtable::Default) => {}
        }
    }

    fn update_write_options_builder(
        &self,
        builder: &mut sonic::store::rocksdb::RocksDbWriteOptionsBuilder,
    ) {
        if let Some(opts) = self.bulk_load_preset_options
            && let Some(write_ahead_log) = opts.write_ahead_log
        {
            builder.is_wal_enabled = write_ahead_log;
        }
    }
}

#[allow(deprecated)]
mod back_compat {
    #[deprecated(since = "1.6.0", note = "Use `search` instead of `channel.search`")]
    #[derive(serde::Deserialize)]
    pub struct ChannelSearchConfig {
        #[serde(default)]
        pub query_limit_default: Option<u16>,

        #[serde(default)]
        pub query_limit_maximum: Option<u16>,

        #[serde(default)]
        pub query_alternates_try: Option<usize>,

        #[serde(default)]
        pub suggest_limit_default: Option<u16>,

        #[serde(default)]
        pub suggest_limit_maximum: Option<u16>,

        #[serde(default)]
        pub list_limit_default: Option<u16>,

        #[serde(default)]
        pub list_limit_maximum: Option<u16>,
    }

    // This is dirty, but AFAIK (@RemiBardon) the `config` crate doesn’t
    // provide a better API and hopefully we won’t have to do this again.
    pub fn migrate_channel_search(channel: &mut super::ChannelConfig, sonic: &mut sonic::Config) {
        if let Some(search) = channel.search.take() {
            tracing::warn!(
                "You’re still using the deprecated `channel.search` key. \
                Please use `search` instead. \
                For this run, we will override `search` with `channel.search`."
            );

            let ChannelSearchConfig {
                query_limit_default,
                query_limit_maximum,
                query_alternates_try,
                suggest_limit_default,
                suggest_limit_maximum,
                list_limit_default,
                list_limit_maximum,
            } = search;

            if let Some(query_limit_default) = query_limit_default {
                sonic.search.query_limit_default = query_limit_default;
            }
            if let Some(query_limit_maximum) = query_limit_maximum {
                sonic.search.query_limit_maximum = query_limit_maximum;
            }
            if let Some(query_alternates_try) = query_alternates_try {
                sonic.search.query_alternates_try = query_alternates_try;
            }
            if let Some(suggest_limit_default) = suggest_limit_default {
                sonic.search.suggest_limit_default = suggest_limit_default;
            }
            if let Some(suggest_limit_maximum) = suggest_limit_maximum {
                sonic.search.suggest_limit_maximum = suggest_limit_maximum;
            }
            if let Some(list_limit_default) = list_limit_default {
                sonic.search.list_limit_default = list_limit_default;
            }
            if let Some(list_limit_maximum) = list_limit_maximum {
                sonic.search.list_limit_maximum = list_limit_maximum;
            }
        }
    }

    #[deprecated(
        since = "2.0.0",
        note = "Use `search.query_retain_word_objects` instead of `store.kv.retain_word_objects`"
    )]
    #[derive(serde::Deserialize)]
    pub struct ChannelStoreKvConfig {
        #[serde(default)]
        pub retain_word_objects: Option<usize>,
    }

    // This is dirty, but AFAIK (@RemiBardon) the `config` crate doesn’t
    // provide a better API and hopefully we won’t have to do this again.
    pub fn migrate_retain_word_objects(raw_config: &config::Config, sonic: &mut sonic::Config) {
        if let Ok(deprecated) = raw_config.get::<ChannelStoreKvConfig>("store.kv") {
            let ChannelStoreKvConfig {
                retain_word_objects,
            } = deprecated;

            if let Some(retain_word_objects) = retain_word_objects {
                tracing::warn!(
                    "You’re still using the deprecated `store.kv.retain_word_objects` key. \
                    Please use `search.query_retain_word_objects` instead."
                );
                sonic.search.query_retain_word_objects = retain_word_objects;
            }
        }
    }

    #[cfg(test)]
    #[test]
    fn test_channel_search_migration() {
        let old_config_toml = r#"
        [channel]
        search.query_limit_default = 42
        search.query_alternates_try = 42
        search.query_minimum_term_idf_default = 42
        search.query_minimum_term_idf_minimum_object_count = 42
        search.suggest_limit_default = 42
        search.suggest_limit_maximum = 42
        search.list_limit_default = 42
        search.list_limit_maximum = 42
        "#;

        let config = crate::Config::parse(config::File::from_str(
            old_config_toml,
            config::FileFormat::Toml,
        ));

        assert!(
            config.channel.search.is_none(),
            "`channel.search` not emptied"
        );
        assert_eq!(
            config.sonic.search.list_limit_default, 42,
            "should be overriden"
        );
        assert_ne!(
            config.sonic.search.query_limit_maximum, 42,
            "should not be overriden"
        );
    }

    #[cfg(test)]
    #[test]
    fn test_channel_search_migration_mixed() {
        let old_config_toml = r#"
        [channel.search]
        query_limit_default = 42
        # query_limit_maximum = 42
        query_alternates_try = 42
        query_minimum_term_idf_default = 42
        query_minimum_term_idf_minimum_object_count = 42
        suggest_limit_default = 42
        suggest_limit_maximum = 42
        list_limit_default = 42
        list_limit_maximum = 42

        [search]
        query_limit_default = 8
        query_limit_maximum = 8
        "#;

        let config = crate::Config::parse(config::File::from_str(
            old_config_toml,
            config::FileFormat::Toml,
        ));

        assert!(
            config.channel.search.is_none(),
            "`channel.search` not emptied"
        );
        assert_eq!(
            config.sonic.search.list_limit_default, 42,
            "should be overriden"
        );
        assert_eq!(
            config.sonic.search.query_limit_maximum, 8,
            "should not be overriden"
        );
    }
}
