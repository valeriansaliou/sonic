// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, atomic};

use sonic_benchmarks::huggingface::download::download_shards;
use sonic_benchmarks::huggingface::load::iter_shard;
use sonic_benchmarks::huggingface::wikipedia::WikipediaArticle;
use sonic_benchmarks::util::client_helpers::trigger_compact;
use sonic_benchmarks::{new_data_path, prelude::*, timed};
use sonic_client::ingest::PipelineSize;

const COLLECTION: &str = "bench";

static NSHARDS: LazyLock<usize> = LazyLock::new(|| {
    use sonic_benchmarks::huggingface::NSHARDS;
    constant!(NSHARDS, default: 4)
});

crate::env_usize!(FRAGMENT_LEN);

crate::env_bool!(INDEX_AS_OBJECTS, default: false);

env_usize!(PIPELINE_SIZE_CMDS, default: 100);
env_usize!(PIPELINE_SIZE_BYTES);

static SHARD_PATHS: LazyLock<Vec<PathBuf>> =
    LazyLock::new(|| download_shards("wikimedia/wikipedia", "20231101.en", Some(*NSHARDS)));

/// Average size of one shard.
///
/// Used to compute a predicted total size without having to iterate all shards
/// beforehand (very costly and usually not doable in production).
///
/// The “bulk load” configuration preset computes heuristics based on
/// approximates and adds a margin. It doesn’t need exact data as input.
/// The only reason we could want exact data is for logging progress, but we
/// chose to keep this benchmark as close to real-world production scenarios.
const AVG_SHARD_SIZE: usize = 400 * 1024 * 1024; // 400MiB. Empirical value (first 16 shards average 375MiB).

fn items_iter(
    fragment_len: Option<usize>,
) -> impl Iterator<Item = (usize, WikipediaArticleFragment)> {
    let limit = if *TELEMETRY_ENABLED { Some(20) } else { None };

    (SHARD_PATHS.iter())
        .flat_map(iter_shard::<WikipediaArticle>)
        // This is just to explore performance in different contexts,
        // you don’t need to do that in production.
        .flat_map(split_article_in_chunks(fragment_len))
        .take(limit.unwrap_or(usize::MAX))
        .enumerate()
}

fn main() {
    // assert!(
    //     SONIC_CONFS.is_empty(),
    //     "This benchmark doesn’t support custom Sonic configurations (yet)."
    // );

    init_logging(
        Some(concat!(
            env!("CARGO_CRATE_NAME"),
            "=info,sonic_benchmarks::util::logging_transport=debug"
        )),
        LoggingOptions {
            default_log_level: tracing::Level::WARN,
            with_target: false,
            with_file: false,
            with_line_number: false,
            with_level: true,
            with_thread_ids: false,
        },
    );

    let (bench_conf_name, bench_conf) = {
        let (bench_conf_name, bench_conf_path) = {
            let bench_confs = BENCH_CONFS.as_slice();
            assert_eq!(
                bench_confs.len(),
                1,
                "This benchmark supports only one bench configuration"
            );
            bench_confs.first().unwrap()
        };

        (bench_conf_name, BenchConfig::from_path(bench_conf_path))
    };

    let mut ctx = RunContext::new(*AUTO_CLEANUP);

    let data_path = new_data_path(BENCH_DATA_PATH, ctx.id);
    // NOTE: We must check before starting Sonic as opening RocksDB connections
    //   creates some files.
    let already_ingested =
        std::fs::read_dir(&data_path).is_ok_and(|mut entries| entries.next().is_some());

    ctx.run_name = Some(format!("[bench={bench_conf_name}]"));
    ctx.start_sonic(
        Some(&data_path),
        SONIC_BENCH_PASSWORD.to_owned(),
        |command| command,
    );
    ctx.wait_until_ready();

    let multiplexer = SonicMultiplexer::new().unwrap();

    // Apply dynamic configuration.
    {
        let control =
            SonicChannelControlBlocking::connect(ctx.addr, SONIC_BENCH_PASSWORD, &multiplexer)
                .unwrap();

        let mut args = Vec::with_capacity(1);

        assert!((control.channel_info().caps).contains(&Box::from("preset-bulk-load")));

        // NOTE: Even if we ingest only very few items when telemetry is enabled,
        //   we keep considering all of `NSHARDS` so the dynamic configuration stays
        //   the same as if telemetry wasn’t enabled (to not affect measurements).
        let total_bytes_estimate = AVG_SHARD_SIZE * (*NSHARDS);

        let mut bulk_load_preset_config = bench_conf.preset_bulk_load.clone().unwrap();

        let dyn_config = serde_json::json!({ "total_bytes": total_bytes_estimate });

        (bulk_load_preset_config.as_object_mut().unwrap())
            .extend(dyn_config.as_object().unwrap().clone());

        args.push(format!(
            "preset.bulk_load({})",
            serde_json::to_string(&bulk_load_preset_config).unwrap()
        ));

        control.config_set(COLLECTION, &args).unwrap();

        drop(control);
    }

    let mut object_counter: u32 = 0;
    let total_bytes = atomic::AtomicU64::new(0);

    let nbuckets = constant!(NBUCKETS, default: 128);

    let pipeline_size = PIPELINE_SIZE_BYTES
        .map(|usize| usize as u64)
        .map(PipelineSize::Bytes)
        .unwrap_or_else(|| PipelineSize::Commands(*PIPELINE_SIZE_CMDS));

    // Ingest corpus.
    let ((), ingest_duration) = timed!('ingest: {
        if already_ingested {
            break 'ingest;
        };

        let mut ingest =
            SonicChannelIngestBlocking::connect(ctx.addr, SONIC_BENCH_PASSWORD, &multiplexer)
                .unwrap();

        let index_as_objects = *INDEX_AS_OBJECTS;

        ingest
            .pipeline(
                items_iter(*FRAGMENT_LEN),
                sonic_client::ingest::PipeliningOptions {
                    pipeline_size,
                    ..Default::default()
                },
                |sonic, item| {
                    let (idx, item) = item;

                    // if item.id() == "5940150" {
                    //     dbg!(item.text);
                    // }

                    let text_len = item.text.len();
                    let bucket = bucket(idx, nbuckets);

                    let res = if index_as_objects {
                        sonic.push_with_options(
                            COLLECTION,
                            bucket,
                            format!("{}:{}", item.id, item.fragment_id),
                            item.text,
                            &[&Lang("eng"), &NoIndex],
                        )
                    } else {
                        sonic.pushf_with_options(
                            COLLECTION,
                            bucket,
                            item.id.as_str(),
                            item.fragment_id.to_string(),
                            item.text,
                            &[&Lang("eng"), &NoIndex],
                        )
                    };

                    (res, item.id, text_len)
                },
                |_id, res, text_len| {
                    object_counter += 1;

                    total_bytes
                        .fetch_add(u64::try_from(text_len).unwrap(), atomic::Ordering::Relaxed);

                    res.map_err(Box::from)
                },
            )
            .unwrap();
    });

    let total_bytes = total_bytes.into_inner();
    tracing::info!(
        "Ingested {:.1} ({object_counter} elems in {nbuckets} buckets) in {ingest_duration:.3?}.",
        HumanBytes::from(total_bytes)
    );
    tracing::info!(
        "Ingestion thrpt.: {:.1} Kelem/s ; {:.1} MiB/s",
        f64::from(object_counter) / ingest_duration.as_secs_f64() / 1000.,
        (total_bytes as f64) / ingest_duration.as_secs_f64() / (1024. * 1024.),
    );

    // Build index.
    let (bucket_count, index_duration) = timed!({
        let control =
            SonicChannelControlBlocking::connect(ctx.addr, SONIC_BENCH_PASSWORD, &multiplexer)
                .unwrap();

        control.set_recv_timeout(std::time::Duration::from_hours(1));
        control.reindexc(COLLECTION).unwrap()
    });

    tracing::info!(
        "Indexed {:.1} ({object_counter} elems in {bucket_count} buckets) in {index_duration:.3?}.",
        HumanBytes::from(total_bytes)
    );
    tracing::info!(
        "Indexing thrpt.: {:.1} Kelem/s ; {:.1} MiB/s",
        f64::from(object_counter) / index_duration.as_secs_f64() / 1000.,
        (total_bytes as f64) / index_duration.as_secs_f64() / (1024. * 1024.),
    );

    ctx.print_index_size_if_enabled(Some("kv"));

    // Compact index.
    let ((), compact_duration) = timed!({
        let control =
            SonicChannelControlBlocking::connect(ctx.addr, SONIC_BENCH_PASSWORD, &multiplexer)
                .unwrap();

        control.set_recv_timeout(std::time::Duration::from_hours(1));
        trigger_compact(&control, &[COLLECTION]).unwrap();
    });

    ctx.print_index_size_if_enabled(Some("kv"));

    tracing::info!(
        "Compacted {:.1} ({object_counter} elems in {bucket_count} buckets) in {compact_duration:.3?}.",
        HumanBytes::from(total_bytes)
    );
    tracing::info!(
        "Compacting thrpt.: {:.1} Kelem/s ; {:.1} MiB/s",
        f64::from(object_counter) / compact_duration.as_secs_f64() / 1000.,
        (total_bytes as f64) / compact_duration.as_secs_f64() / (1024. * 1024.),
    );

    let total_duration = ingest_duration + index_duration + compact_duration;

    #[rustfmt::skip]
    tracing::info!(
        "Total thrpt.: {:.1} Kelem/s ; {:.1} MiB/s ({total_duration:.3?})",
        f64::from(object_counter) / total_duration.as_secs_f64() / 1000.,
        (total_bytes as f64) / total_duration.as_secs_f64() / (1024. * 1024.),
    );

    tracing::info!("Done.");
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BenchConfig {
    #[serde(default)]
    pub preset_bulk_load: Option<serde_json::Value>,
}

impl BenchConfig {
    pub fn from_path(bench_conf_path: &Path) -> Self {
        config::Config::builder()
            .add_source(config::File::new(
                bench_conf_path.to_str().unwrap(),
                config::FileFormat::Toml,
            ))
            .build()
            .unwrap()
            .try_deserialize::<BenchConfig>()
            .unwrap()
    }
}

/// Pretend data is split across multiple buckets. It’s just for realism.
pub fn bucket(index: usize, bucket_count: usize) -> Cow<'static, str> {
    if bucket_count < 2 {
        Cow::Borrowed("default")
    } else {
        let bucket_id = index % bucket_count;
        Cow::Owned(format!("bucket:{bucket_id}"))
    }
}

struct WikipediaArticleFragment {
    id: String,
    fragment_id: usize,
    text: String,
}

fn split_article_in_chunks(
    fragment_len: Option<usize>,
) -> Box<dyn Fn(WikipediaArticle) -> Vec<WikipediaArticleFragment>> {
    if let Some(fragment_len) = fragment_len {
        Box::new(move |mut article: WikipediaArticle| {
            let mut res: Vec<WikipediaArticleFragment> =
                Vec::with_capacity(article.text.len().div_ceil(fragment_len));

            let mut fragment_id = 0;

            while article.text.len() > fragment_len {
                let split_idx = article.text.floor_char_boundary(fragment_len);
                let mut rest = article.text.split_off(split_idx);

                // Keep rest in the allocated article.
                std::mem::swap(&mut article.text, &mut rest);
                let chunk = rest;

                res.push(WikipediaArticleFragment {
                    id: String::clone(&article.id),
                    fragment_id,
                    text: chunk,
                });

                fragment_id += 1;
            }

            res.push(WikipediaArticleFragment {
                id: article.id,
                fragment_id,
                text: article.text,
            });

            res
        })
    } else {
        Box::from(|article: WikipediaArticle| {
            vec![WikipediaArticleFragment {
                id: article.id,
                fragment_id: 0,
                text: article.text,
            }]
        })
    }
}
