// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

mod parallelism_common;

use std::borrow::Cow;
use std::hint::black_box;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{self, AtomicU64, AtomicUsize};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use indexmap::IndexSet;
use sonic::Executor;
use sonic::executor::PushOptions;
use sonic::lexer::preprocessor::Preprocessor;
use sonic::store::StoreItemBuilder;
use sonic_benchmarks::huggingface::NSHARDS;
use sonic_benchmarks::huggingface::download::download_shards;
use sonic_benchmarks::huggingface::load::iter_shard;
use sonic_benchmarks::huggingface::wikipedia::WikipediaArticle;
use sonic_benchmarks::prelude::*;
use sonic_benchmarks::util::logging::{CompactThousands, HumanBytes};
use sonic_server::config::*;

use crate::parallelism_common::prefetch::spawn_prefetcher;
use crate::parallelism_common::*;

static SHARD_PATHS: LazyLock<Vec<PathBuf>> = LazyLock::new(|| {
    download_shards(
        "wikimedia/wikipedia",
        "20231101.en",
        Some(constant!(NSHARDS, default: 4)),
    )
});

fn articles_iter() -> impl Iterator<Item = WikipediaArticle> {
    SHARD_PATHS.iter().flat_map(iter_shard::<WikipediaArticle>)
}

fn criterion_benchmark(c: &mut Criterion) {
    init_logging(
        Some(concat!(
            env!("CARGO_CRATE_NAME"),
            "=info,rocksdb::statistics=info"
        )),
        LoggingOptions {
            default_log_level: tracing::Level::WARN,
            with_target: true,
            with_file: false,
            with_line_number: false,
            with_level: true,
            with_thread_ids: false,
        },
    );

    let mut group = c.benchmark_group("wikipedia_parallel");

    // No need to warm up for 3 seconds (default).
    group.warm_up_time(Duration::from_secs(1));

    let articles = || {
        articles_iter()
        // .filter(|a| a.text.as_bytes().len() > 2000)
        // .filter(|a| a.text.as_bytes().len() < 8000)
        // .filter(|a| a.text.as_bytes().len() > 20000)
        // .take(20000)
    };

    // Lower sample size as what we’re measuring is quite long to execute.
    group.sample_size(10);
    group.measurement_time(Duration::from_secs(30));

    let total_bytes = articles()
        .map(|article| article.text.len() as u64)
        .sum::<u64>();
    let articles_count = articles().count();
    group.throughput(Throughput::ElementsAndBytes {
        elements: articles_count as u64,
        bytes: total_bytes,
    });

    let nchannels = *NCHANNELS;
    let bench_confs = BENCH_CONFS.iter();
    let sonic_confs = &*SONIC_CONFS;

    let log_file_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("results.md");
    let exists = log_file_path.exists();
    let mut log_file = std::fs::File::options()
        .create(true)
        .append(true)
        .open(&log_file_path)
        .unwrap();
    if !exists {
        writeln!(
            log_file,
            "| data size | bench conf | sonic conf | channels | ingest | compact | consolidate | thrpt | thrpt |\n\
             | ---------:| ---------- | ---------- | --------:| ------:| -------:| -----------:| -----:| -----:|",
        )
        .unwrap();
    }

    for (bench_conf_name, bench_conf_path) in bench_confs {
        for (sonic_conf_name, sonic_conf_path) in sonic_confs.iter() {
            let config = ParallelBenchmarkConfig::from_path(bench_conf_path);

            let bench_name =
                format!("[bench={bench_conf_name}][sonic={sonic_conf_name}][channels={nchannels}]");
            group.bench_function(BenchmarkId::new("push", &bench_name), |b| {
                b.iter_custom(|iters| {
                    let mut elapsed_total = Duration::ZERO;

                    for _i in 0..iters {
                        let stats = ingest_parallel_raw(&bench_name, &config, sonic_conf_path, nchannels, articles(), articles_count, total_bytes, constant!(NBUCKETS, default: 2048));

                        elapsed_total += stats.elapsed_total;

                        writeln!(
                            log_file,
                            "| {size:.2} | `{bench_conf_name}` | `{sonic_conf_name}` | {nchannels} | {ingest_duration:>9.3?} | {compact_duration:>9.3?} | {consolidate_duration:>9.3?} | {thrpt_bytes:>7.3}/s | {thrpt_elem:>7.3}elem/s |",
                            size = HumanBytes::from(stats.ingested_bytes),
                            bench_conf_name = bench_conf_name.replace("-", "` `"),
                            sonic_conf_name = sonic_conf_name.replace("-", "` `"),
                            ingest_duration = stats.ingest_duration,
                            compact_duration = stats.compact_duration,
                            consolidate_duration = stats.consolidate_duration,
                            thrpt_bytes = HumanBytes::from((stats.ingested_bytes as f32 / stats.elapsed_total.as_secs_f32()) as u64),
                            thrpt_elem = CompactThousands::from((stats.ingested_count as f32 / stats.elapsed_total.as_secs_f32()) as u64)
                        ).unwrap();
                    }

                    elapsed_total
                });
            });
        }
    }

    group.finish();

    tracing::info!("Logged results in {log_file_path:?}");
}

criterion_group!(benches, criterion_benchmark);
criterion_main!(benches);

#[allow(clippy::too_many_arguments, reason = "It’s benchmark code")]
pub fn ingest_parallel_raw<T: Ingestable>(
    _bench_name: &str,
    config: &ParallelBenchmarkConfig,
    sonic_conf_path: &Path,
    nchannels: usize,
    articles_iter: impl Iterator<Item = T> + Send + 'static,
    articles_count: usize,
    total_bytes: u64,
    bucket_count: usize,
) -> IngestStats {
    const COLLECTION: &str = "wikipedia";

    let show_progress = *SHOW_PROGRESS;
    let show_progress_summary = *SHOW_PROGRESS_SUMMARY;
    let push_use_new = *PUSH_USE_NEW;
    let push_no_index = *PUSH_NO_INDEX;

    let mut elapsed_total = Duration::ZERO;

    let (_run_id, data_guard) = new_raw_run_context();

    unsafe {
        std::env::set_var("SONIC_STORE__KV__PATH", data_guard.join("kv").as_os_str());
        std::env::set_var("SONIC_STORE__FST__PATH", data_guard.join("fst").as_os_str());
    }
    let sonic_conf = read_config(Some(sonic_conf_path.to_str().unwrap())).sonic;

    let kv_pool = Arc::new(sonic::store::kv::KvStorePool::new(Arc::clone(
        &sonic_conf.store.kv,
    )));
    let fst_pool = Arc::new(sonic::store::fst::FstStorePool::new(
        Arc::clone(&sonic_conf.store.fst),
        sonic::store::fst::FstRepositoryConfig {
            prefix_matching_enabled: true,
            fuzzy_matching_enabled: true,
        },
    ));
    let object_store_pool = Arc::new(sonic::store::object::ObjectStorePool::new(Arc::clone(
        &sonic_conf.store.object,
    )));
    let dynamic_conf_store = Arc::default();

    let global_executor = Executor::new(
        &sonic_conf,
        &kv_pool,
        &fst_pool,
        &object_store_pool,
        &dynamic_conf_store,
    );

    {
        tracing::info!("Setting dynamic configuration…");

        let mut new_conf = DynamicConfig::default();

        // Temporarily disable background tasks so they don’t interfere with the batch ingestion.
        new_conf.sonic.disable_janitor_tasks = Some(true);
        new_conf.sonic.disable_fst_consolidate_task = Some(true);
        new_conf.sonic.disable_kv_flush_task = Some(true);

        new_conf.rocksdb.disable_auto_compactions = config.defer_compaction;
        new_conf.rocksdb.unordered_write = config.rocksdb_unordered_write;
        if let Some(ref memtable) = config.rocksdb_memtable {
            new_conf.rocksdb.memtable = Some(match memtable.as_str() {
                "default" => RocksDbMemtable::Default,
                "vector" => RocksDbMemtable::Vector,
                _ => unreachable!(),
            });
        };
        if let Some(mut json) = config.preset_bulk_load.clone() {
            let dyn_config = serde_json::json!({ "total_bytes": total_bytes });

            (json.as_object_mut().unwrap()).extend(dyn_config.as_object().unwrap().clone());

            new_conf.bulk_load_preset_options =
                Some(serde_json::from_value::<BulkLoadPresetOptions>(json).unwrap());
        }

        global_executor
            .set_dynamic_conf(COLLECTION.into(), Arc::new(new_conf))
            .unwrap();
    }

    tracing::info!("Ingesting…");

    let prefetch_limit = 100_000.min(articles_count);

    let (articles, loader) = spawn_prefetcher(prefetch_limit, || {
        let mut src = articles_iter.enumerate();
        move || src.next()
    });

    // Optional warm-up so the benchmark never starts on an empty buffer.
    while articles.buffered() < prefetch_limit {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    let ingested_count: Arc<AtomicUsize> = Arc::new(AtomicUsize::new(0));
    let ingested_bytes: Arc<AtomicU64> = Arc::new(AtomicU64::new(0));

    let used_buckets: Arc<Mutex<IndexSet<Cow<'static, str>>>> = Arc::default();

    let mut ingest_duration = (0..nchannels)
        .map(|i| {
            std::thread::Builder::new().name(format!("thread-{i}")).spawn({
                let mut articles = articles.clone();
                let sonic_conf = Arc::clone(&sonic_conf);
                let kv_pool = Arc::clone(&kv_pool);
                let fst_pool = Arc::clone(&fst_pool);
                let object_store_pool = Arc::clone(&object_store_pool);
                let dynamic_conf_store = Arc::clone(&dynamic_conf_store);
                let preprocessor = Preprocessor::new(sonic_conf.tokenization, sonic_conf.normalization, sonic_conf.stopwords.clone(), true, true);
                let ingested_count = Arc::clone(&ingested_count);
                let ingested_bytes = Arc::clone(&ingested_bytes);
                let used_buckets = Arc::clone(&used_buckets);

                move || {
                    let mut executor = Executor::new(&sonic_conf, &kv_pool, &fst_pool, &object_store_pool, &dynamic_conf_store);

                    let lang = Some(sonic::whatlang::Lang::Eng);
                    let push_options=  PushOptions { assume_new: push_use_new, no_index: push_no_index, ..Default::default() };

                    // let slow = Duration::from_millis(5);
                    // let mut take;

                    let start = Instant::now();
                    while let Some((object_index, object)) = {
                        // let t = Instant::now();
                        let next = articles.next();
                        // take = t.elapsed();
                        next
                    } {
                        let len = object.data().len();

                        // let t = Instant::now();

                        let bucket_raw = bucket(object_index, articles_count, bucket_count);

                        let (collection, bucket, oid) = StoreItemBuilder::from_depth_3(COLLECTION, &bucket_raw, object.id()).unwrap();

                        // Push title in addition to article body.
                        black_box(executor.push(collection, bucket, oid, Some("title".into()), object.title(), &preprocessor, lang, push_options)).unwrap();

                        match black_box(executor.push(collection, bucket, oid, Some("text".into()), object.data(), &preprocessor, lang, push_options)) {
                            Ok(()) => {
                                if show_progress {
                                    eprint!("{}", T::size_char(len));
                                }

                                let ingested_count = ingested_count.fetch_add(1, atomic::Ordering::Relaxed);
                                let ingested_bytes = ingested_bytes.fetch_add(len as u64, atomic::Ordering::Relaxed);

                                used_buckets.lock().unwrap().insert(bucket_raw);

                                if show_progress_summary && ingested_count.is_multiple_of(10_000) {
                                    tracing::info!(
                                        "{elapsed:.3?}: {ingested_count}/{articles_count} ({ingested_bytes:.2})",
                                        elapsed = start.elapsed(),
                                        ingested_bytes = HumanBytes::from(ingested_bytes),
                                    );
                                }
                            }
                            Err(err) => panic!(
                                "Failed ingesting {title:?} (id={id:?}, len={len:.2}, text={text:?}) after {ingested_count} success(es) ({ingested_bytes:.2}): {err}",
                                title = object.title(),
                                id = object.id(),
                                len = HumanBytes::from(len as u64),
                                ingested_count = ingested_count.load(atomic::Ordering::Relaxed),
                                ingested_bytes = HumanBytes::from(ingested_bytes.load(atomic::Ordering::Relaxed)),
                                text = {
                                    let mut snippet = String::with_capacity(2 * 30 + 2);
                                    snippet.push_str(&object.data()[..30]);
                                    snippet.push_str("..");
                                    snippet.push_str(&object.data()[(object.data().len() - 30)..]);
                                    snippet
                                }
                            ),
                        };
//                         let work = t.elapsed();
//
//                             let t = Instant::now();
//                             drop(object);
//                             let free = t.elapsed();

                            // if take > slow || work > slow || free > slow {
                            //     eprintln!("take={take:?} work={work:?} free={free:?}");
                            // }
                    }

                    start.elapsed()
                }
            }).unwrap()
        })
        // WARN: This `collect` is important, as it is what spawns the threads!
        .collect::<Vec<_>>()
        .into_iter()
        .map(|h| h.join().expect("thread panicked"))
        .fold(Duration::ZERO, |a, b| a + b);

    drop(articles);
    loader.join().unwrap();

    let ingested_count = Arc::into_inner(ingested_count).unwrap().into_inner();
    let ingested_bytes = Arc::into_inner(ingested_bytes).unwrap().into_inner();

    ingest_duration /= nchannels as u32;

    elapsed_total += ingest_duration;

    tracing::info!(
        "Ingested {ingested_count} articles ({size:.2}) in {ingest_duration:.3?}.",
        size = HumanBytes::from(ingested_bytes)
    );

    let (compact_duration, consolidate_duration) = {
        let kv_pool = Arc::clone(&kv_pool);
        let object_store_pool = Arc::clone(&object_store_pool);

        let compact_handle = std::thread::spawn({
            move || {
                tracing::info!("Compacting KV…");

                let start = Instant::now();

                let compact_kv = std::thread::spawn(move || {
                    black_box(kv_pool.compact(Some(&[COLLECTION.into()])))
                });
                let compact_object = std::thread::spawn(move || {
                    black_box(object_store_pool.compact(Some(&[COLLECTION.into()])))
                });

                compact_kv.join().unwrap().unwrap();
                compact_object.join().unwrap().unwrap();

                let compact_duration = start.elapsed();

                tracing::info!("Compacted KV in {compact_duration:.3?}.");

                compact_duration
            }
        });

        let consolidate_handle = std::thread::spawn({
            let fst_pool = global_executor.fst_pool.clone();

            move || {
                if push_no_index {
                    return Duration::ZERO;
                }

                tracing::info!("Consolidating FST…");

                let start = Instant::now();

                #[allow(clippy::unit_arg)]
                black_box(fst_pool.consolidate(true, |_store_id| true));

                let consolidate_duration = start.elapsed();

                tracing::info!("Consolidated FST in {consolidate_duration:.3?}.");

                consolidate_duration
            }
        });

        (
            compact_handle.join().unwrap(),
            consolidate_handle.join().unwrap(),
        )
    };

    elapsed_total += compact_duration.max(consolidate_duration);

    if *config != ParallelBenchmarkConfig::default() {
        tracing::info!("Resetting dynamic configuration…");

        global_executor
            .set_dynamic_conf(COLLECTION.into(), Arc::new(DynamicConfig::default()))
            .unwrap();
    }

    drop(global_executor);

    IngestStats {
        ingest_duration,
        compact_duration,
        consolidate_duration,
        elapsed_total,
        ingested_count,
        ingested_bytes,
    }
}
