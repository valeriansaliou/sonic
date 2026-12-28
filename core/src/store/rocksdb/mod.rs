// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2019, Valerian Saliou <valerian@valeriansaliou.name>
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

mod backup;
pub(crate) mod pool;
pub(super) mod util;

use std::ops::Range;
use std::sync::{Arc, RwLock};
use std::time::Instant;

use crate::Leveled;
use crate::config::RocksDbDatabaseConfig;
use crate::store::Bucket;
use crate::store::generic::GenericStore;
use crate::{AttachResult as _, Context as _};

pub(crate) use self::util::Direction;

pub const DEFAULT_CF_NAME: &str = "default";
pub(super) const CF_CREATED_ON_OPEN: &str = "Column families should be created on database open";

pub struct RocksDbHandle {
    pub conn: rocksdb::DB,
    pub opts: rocksdb::Options,
}

impl Drop for RocksDbHandle {
    fn drop(&mut self) {
        if let Some(stats) = self.opts.get_statistics() {
            tracing::info!(target: "rocksdb::statistics", path = ?self.conn.path(), "RocksDB statistics:\n{stats}");
        }
    }
}

pub trait GenericRocksDbStorePub {
    type PoolStats: Default;
}

pub(super) trait GenericRocksDbStore: GenericStore + GenericRocksDbStorePub {
    fn open(
        store_id: &pool::KvStoreId,
        config: &crate::config::KvStoreConfig,
        dyn_config: Option<&dyn crate::DynamicConfig>,
    ) -> Result<RocksDbHandle, crate::Error>;

    fn new(
        db: RocksDbHandle,
        write_options_builder: RocksDbWriteOptionsBuilder,
        pool_stats: Arc<Self::PoolStats>,
    ) -> Self;

    fn bucket_key_ranges(bucket: &Bucket) -> Vec<(Option<&'static str>, Range<Vec<u8>>)>;

    #[allow(
        unused_variables,
        reason = "Underscoring would affect what’s generated when implementing"
    )]
    fn on_batch_erase_bucket(&self, bucket: &Bucket) {}

    fn database(&self) -> &rocksdb::DB;

    fn write_options_builder(&self) -> &RocksDbWriteOptionsBuilder;

    fn last_flushed(&self) -> &RwLock<Instant>;

    fn lock(&self) -> &RwLock<()>;

    fn write(&self, batch: rocksdb::WriteBatch, options: WriteOptions) -> Result<(), crate::Error> {
        //         struct LogHandler;
        //
        //         static COUNTER: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
        //         static COUNTER_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        //
        //         impl rocksdb::WriteBatchIteratorCf for LogHandler {
        //             fn put_cf(&mut self, _cf_id: u32, key: &[u8], value: &[u8]) {
        //                 if COUNTER.load(std::sync::atomic::Ordering::Relaxed) < 3 {
        //                     println!("p: key={key:?} value={value:?}");
        //                 }
        //             }
        //
        //             fn delete_cf(&mut self, _cf_id: u32, key: &[u8]) {
        //                 if COUNTER.load(std::sync::atomic::Ordering::Relaxed) < 3 {
        //                     println!("d: key={key:?}");
        //                 }
        //             }
        //
        //             fn merge_cf(&mut self, _cf_id: u32, key: &[u8], value: &[u8]) {
        //                 if COUNTER.load(std::sync::atomic::Ordering::Relaxed) < 3 {
        //                     println!("m: key={key:?} value={value:?}");
        //                 }
        //             }
        //         }
        //
        //         let lock = COUNTER_LOCK.lock().unwrap();
        //         if COUNTER.load(std::sync::atomic::Ordering::Relaxed) < 3 {
        //             println!("=== batch ===");
        //         }
        //         batch.iterate_cf(&mut LogHandler);
        //         COUNTER.update(
        //             std::sync::atomic::Ordering::SeqCst,
        //             std::sync::atomic::Ordering::SeqCst,
        //             |ct| ct.saturating_add(1),
        //         );
        //         drop(lock);

        // Configure this write
        let write_options = self.write_options_builder().build(options);

        // Commit this write
        self.database().write_opt(batch, &write_options).as_error()
    }

    #[tracing::instrument(
        level = "debug",
        skip_all, fields(store = %Self::kind(), ?bucket),
    )]
    fn batch_erase_bucket(&self, bucket: &Bucket) -> Result<u32, crate::Error> {
        tracing::trace!("Batch erasing bucket");

        // Generate start and end prefix for batch delete (in other words,
        // the minimum key value possible, and the highest key value possible).
        let key_ranges = Self::bucket_key_ranges(&bucket);

        let mut batch = rocksdb::WriteBatch::default();

        // Batch-delete keys matching range.
        // NOTE: RocksDB excludes end key, but Rust ranges are exclusive too
        //   ([as they should](https://devblog.remibardon.name/til/dijkstra-ranges/))
        //   so all keys will be deleted.
        for (cf_opt, key_range) in key_ranges {
            if let Some(cf_name) = cf_opt {
                let cf_handle = (self.database())
                    .cf_handle(cf_name)
                    .expect(CF_CREATED_ON_OPEN);

                batch.delete_range_cf(cf_handle, &key_range.start, &key_range.end);
            } else {
                batch.delete_range(&key_range.start, &key_range.end);
            }
        }

        // Commit operation to database.
        self.write(batch, WriteOptions { is_ordered: false })
            .context("Bucket erasure failed")?;

        self.on_batch_erase_bucket(bucket);

        tracing::debug!("Bucket erasure succeeded");

        Ok(1)
    }

    #[tracing::instrument(
        level = "debug",
        skip_all, fields(store = %Self::kind()),
    )]
    fn flush(&self) -> Result<(), crate::Error> {
        // Generate flush options
        let mut flush_options = rocksdb::FlushOptions::default();

        flush_options.set_wait(true);

        // Perform flush (in blocking mode)
        self.database().flush_opt(&flush_options).as_error()
    }
}

pub trait GenericRocksDbStoreExt {
    fn flush(&self) -> Result<(), crate::Error>;

    fn compact_range(&self, start: Option<&[u8]>, end: Option<&[u8]>) -> Result<(), crate::Error>;

    fn dump_levels(&self);

    fn approximate_size(&self, cf: Option<&str>) -> Result<u64, crate::Error>;

    fn approximate_size_range(
        &self,
        cf: Option<&str>,
        range: rocksdb::Range,
    ) -> Result<u64, crate::Error>;

    fn iter(
        &self,
        cf: Option<&str>,
        range: impl rocksdb::IterateBounds,
    ) -> Option<rocksdb::DBRawIterator<'_>>;
}

impl<Store: GenericRocksDbStore> GenericRocksDbStoreExt for Store {
    #[inline]
    fn flush(&self) -> Result<(), crate::Error> {
        GenericRocksDbStore::flush(self)
    }

    #[warn(dead_code)]
    fn compact_range(&self, start: Option<&[u8]>, end: Option<&[u8]>) -> Result<(), crate::Error> {
        self.database().compact_range(start, end);

        let wait_opts = rocksdb::WaitForCompactOptions::default();

        self.database()
            .wait_for_compact(&wait_opts)
            .attach(crate::fields!(?start, ?end))
            .context("Failed compaction")
    }

    fn dump_levels(&self) {
        let db = self.database();

        // TODO: Move this to store implementations.
        if Self::kind() == "KV" {
            for &cf in crate::store::kv::CF_NAMES {
                let Some(cf_handle) = db.cf_handle(cf) else {
                    continue;
                };

                println!("cf: {cf}");

                // Per-level file counts and sizes
                if let Ok(Some(stats)) = db.property_value_cf(cf_handle, "rocksdb.levelstats") {
                    let stats = stats.replace("\n", "\n  ");
                    println!("  {stats}");
                }

                // Full stats, including compaction stats
                if let Ok(Some(stats)) = db.property_value_cf(cf_handle, "rocksdb.stats") {
                    let stats = stats.replace("\n", "\n  ");
                    println!("  {stats}");
                }
            }
        } else if Self::kind() == "Object" {
            println!("default:");

            // Per-level file counts and sizes
            if let Ok(Some(stats)) = db.property_value("rocksdb.levelstats") {
                let stats = stats.replace("\n", "\n  ");
                println!("  {stats}");
            }

            // Full stats, including compaction stats
            if let Ok(Some(stats)) = db.property_value("rocksdb.stats") {
                let stats = stats.replace("\n", "\n  ");
                println!("  {stats}");
            }
        }

        println!("global:");

        // Per-file level / size / key range
        for f in db.live_files().unwrap() {
            println!(
                "  L{} {} {} B (cf: {})",
                f.level, f.name, f.size, f.column_family_name
            );
        }
    }

    fn approximate_size(&self, cf: Option<&str>) -> Result<u64, crate::Error> {
        let start_key = &[u8::MIN];
        // NOTE: Second byte is the first byte of a bucket ID, which cannot
        //   contain `u8::MAX`, so we’re fine.
        let end_key = &[u8::MAX, u8::MAX];

        self.approximate_size_range(cf, rocksdb::Range::new(start_key, end_key))
    }

    fn approximate_size_range(
        &self,
        cf: Option<&str>,
        range: rocksdb::Range,
    ) -> Result<u64, crate::Error> {
        let db = self.database();

        let cf_handle = cf
            .map(|cf| {
                db.cf_handle(cf).ok_or_else(|| {
                    crate::Error::from(crate::error!("Column family {cf:?} not found."))
                })
            })
            .transpose()?;

        let iter = if let Some(cf_handle) = cf_handle {
            db.get_approximate_sizes_cf(cf_handle, &[range])
        } else {
            db.get_approximate_sizes(&[range])
        };

        let size = iter.into_iter().sum();

        Ok(size)
    }

    fn iter(
        &self,
        cf: Option<&str>,
        range: impl rocksdb::IterateBounds,
    ) -> Option<rocksdb::DBRawIterator<'_>> {
        let mut readopts = rocksdb::ReadOptions::default();
        readopts.fill_cache(false);
        // Required: arbitrary seeks must not be affected by any
        // configured prefix extractor / prefix bloom filters.
        readopts.set_total_order_seek(true);

        readopts.set_iterate_range(range);

        let db = self.database();

        let cf_handle = cf.map(|cf| db.cf_handle(cf))?;

        if let Some(cf_handle) = cf_handle {
            Some(db.raw_iterator_cf_opt(cf_handle, readopts))
        } else {
            Some(db.raw_iterator_opt(readopts))
        }
    }
}

#[derive(Debug, Clone)]
pub struct RocksDbWriteOptionsBuilder {
    pub is_wal_enabled: bool,
}

impl RocksDbWriteOptionsBuilder {
    pub fn new(config: &RocksDbDatabaseConfig) -> Self {
        Self {
            is_wal_enabled: config.write_ahead_log.unwrap_or(true),
        }
    }

    fn build(&self, options: WriteOptions) -> rocksdb::WriteOptions {
        let WriteOptions { is_ordered } = options;

        let mut write_options = rocksdb::WriteOptions::default();

        write_options.set_memtable_insert_hint_per_batch(is_ordered);

        // WAL enabled?
        if self.is_wal_enabled {
            tracing::trace!("Using WAL");

            write_options.disable_wal(false);
        } else {
            tracing::trace!("Ignoring WAL");

            write_options.disable_wal(true);
        }

        write_options
    }
}

#[derive(Debug, Default)]
pub struct WriteOptions {
    pub is_ordered: bool,
}

pub fn apply_compress_fallback(
    compression_type: &Option<rocksdb::DBCompressionType>,
    compress: &Option<bool>,
) -> Option<rocksdb::DBCompressionType> {
    // NOTE: `compress` is a legacy shorthand for `compression_type`, it
    //   gets overriden if `compression_type` is also specified.
    if compression_type.is_none()
        && let Some(compress) = compress
    {
        Some(if *compress {
            rocksdb::DBCompressionType::Zstd
        } else {
            rocksdb::DBCompressionType::None
        })
    } else {
        *compression_type
    }
}

impl From<&RocksDbDatabaseConfig> for rocksdb::Options {
    #[rustfmt::skip]
    fn from(config: &RocksDbDatabaseConfig) -> Self {
        // NOTE: Deconstruct to avoid forgetting configuration keys.
        let RocksDbDatabaseConfig {
            flush_after: _,
            compress,
            parallelism,
            max_open_files,
            max_flushes,
            write_ahead_log: _,
            write_buffer_size,
            max_write_buffer_number,
            min_write_buffer_number,
            min_write_buffer_number_to_merge,
            block_cache_size,
            cache_index_and_filter_blocks,
            compression_type,
            wal_compression_type,
            wal_ttl_seconds,
            wal_size_limit_mb,
            wal_bytes_per_sync,
            wal_recovery_mode,
            compression_level,
            min_level_to_compress,
            level_zero_compression_type,
            level_zero_file_num_compaction_trigger,
            level_zero_slowdown_writes_trigger,
            level_zero_stop_writes_trigger,
            max_bytes_for_level_base,
            max_bytes_for_level_multiplier,
            target_file_size_base,
            max_background_jobs,
            max_subcompactions,
            stats_dump_period_sec,
            enable_blob_files,
            min_blob_size,
            blob_file_size,
            enable_blob_gc,
            blob_compression_type,
            log_level,
            db_log_dir,
            keep_log_file_num,
            max_log_file_size,
        } = config;

        // Make database options
        let mut db_options = rocksdb::Options::default();
        let mut env = rocksdb::Env::new().unwrap();

        macro_rules! if_some {
            ($(#[$($meta:meta),+])? $opts:ident.$set_fn:ident($value:expr)) => {
                if let Some(value) = $value {
                    $(#[$($meta),+])?
                    $opts.$set_fn(*value);
                }
            };
        }

        // Set static options
        db_options.create_if_missing(true);
        db_options.set_use_fsync(false);
        db_options.set_compaction_style(rocksdb::DBCompactionStyle::Level);
        db_options.create_missing_column_families(true);

        // Set dynamic options
        if_some!(db_options.set_write_buffer_size(write_buffer_size.map(|n| n * 1024).as_ref()));
        if_some!(db_options.set_min_write_buffer_number(min_write_buffer_number));
        if_some!(db_options.set_min_write_buffer_number_to_merge(min_write_buffer_number_to_merge));
        if_some!(db_options.set_max_write_buffer_number(max_write_buffer_number));

        if_some!(db_options.set_max_open_files(max_open_files));

        // Configure block-based file storage.
        {
            let mut block_opts = rocksdb::BlockBasedOptions::default();

            // block_opts.set_block_size(16 * 1024); // 16 KiB instead of the 4 KiB default

            if let Some(block_cache_size) = block_cache_size {
                let cache = rocksdb::Cache::new_lru_cache((*block_cache_size as usize) * 1024 * 1024);
                block_opts.set_block_cache(&cache);
            }

            if_some!(block_opts.set_cache_index_and_filter_blocks(cache_index_and_filter_blocks));

            db_options.set_block_based_table_factory(&block_opts);
        }

        let compression_type = apply_compress_fallback(compression_type, compress);

        if let Some(l0_compression) = level_zero_compression_type {
            let default_compression = compression_type.unwrap_or(rocksdb::DBCompressionType::None);
            db_options.set_compression_per_level(&[
                *l0_compression,
                default_compression,
                default_compression,
                default_compression,
                default_compression,
            ]);
        } else {
            if_some!(db_options.set_compression_type(compression_type.as_ref()));
        }

        if let Some(compression_level) = compression_level {
            db_options.set_compression_options(
                -14,
                *compression_level,
                0,
                0,
            );
        }

        if_some!(db_options.set_wal_compression_type(wal_compression_type));
        if_some!(db_options.set_wal_ttl_seconds(wal_ttl_seconds));
        if_some!(db_options.set_wal_size_limit_mb(wal_size_limit_mb));
        if_some!(db_options.set_wal_bytes_per_sync(wal_bytes_per_sync));
        if_some!(db_options.set_wal_recovery_mode(wal_recovery_mode));

        if_some!(db_options.set_min_level_to_compress(min_level_to_compress));

        if_some!(db_options.set_level_zero_file_num_compaction_trigger(level_zero_file_num_compaction_trigger));
        if_some!(db_options.set_level_zero_slowdown_writes_trigger(level_zero_slowdown_writes_trigger));
        if_some!(db_options.set_level_zero_stop_writes_trigger(level_zero_stop_writes_trigger));

        if_some!(db_options.set_max_bytes_for_level_base(max_bytes_for_level_base));
        if_some!(db_options.set_max_bytes_for_level_multiplier(max_bytes_for_level_multiplier));
        if_some!(db_options.set_target_file_size_base(target_file_size_base));

        if_some!(db_options.set_enable_blob_files(enable_blob_files));
        if_some!(db_options.set_min_blob_size(min_blob_size));
        if_some!(db_options.set_blob_file_size(blob_file_size));
        if_some!(db_options.set_enable_blob_gc(enable_blob_gc));
        if_some!(db_options.set_blob_compression_type(blob_compression_type));

        let mut max_background_jobs = *max_background_jobs;

        if let Some(max_flushes) = max_flushes {
            if max_background_jobs.is_none() {
                max_background_jobs = Some(max_subcompactions.unwrap_or(1) as i32 + max_flushes);
            }

            // Update threads configuration otherwise RocksDB only uses 1/4 for flushes by default.
            env.set_high_priority_background_threads(*max_flushes); // HIGH pool = flushes (default)
            env.set_low_priority_background_threads(max_background_jobs.map_or(1i32, |n| (n - max_flushes).max(1i32))); // LOW pool = compactions (default)
        }

        if_some!(db_options.set_max_background_jobs(max_background_jobs.as_ref()));
        if_some!(db_options.set_max_subcompactions(max_subcompactions));

        if_some!(db_options.set_log_level(log_level));
        if_some!(db_options.set_db_log_dir(db_log_dir.as_ref().as_ref()));
        if_some!(db_options.set_keep_log_file_num(keep_log_file_num));
        if_some!(db_options.set_max_log_file_size(max_log_file_size));
        if_some!(db_options.set_stats_dump_period_sec(stats_dump_period_sec));

        if_some!(db_options.increase_parallelism(parallelism));

        db_options.set_env(&env);

        db_options
    }
}

// MARK: - Boilerplate

impl std::fmt::Debug for RocksDbHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RocksDbHandle")
            .field("conn", &self.conn)
            .finish_non_exhaustive()
    }
}
