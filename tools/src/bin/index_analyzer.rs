// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use rayon::iter::{ParallelBridge as _, ParallelIterator};
use sonic::lexer::lexing::TokenKind;
use sonic::lexer::preprocessor::Preprocessor;
use sonic::rocksdb;
use sonic::store::fst::{self, FstStorePool};
use sonic::store::kv::{self, KvStorePool};
use sonic::store::object::{self, FragmentMetadata, ObjectStorePool};
use sonic::store::rocksdb::GenericRocksDbStoreExt;
use sonic::store::{Bucket, StoreItemPart};
use sonic::zerocopy::FromBytes;
use sonic_server::util::itertools::Itertools;
use sonic_tools::util::formatting::HumanBytes;

struct Args<'a> {
    collection: StoreItemPart<'a>,
    bucket: Option<Bucket<'a>>,
}

struct Context {
    config: sonic::Config,
    kv_pool: KvStorePool,
    object_pool: ObjectStorePool,
    fst_pool: FstStorePool,
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);

    let mut commands = HashSet::new();

    macro_rules! declare_commands {
        ($($cmd:ident: $doc:literal,)+) => {
            const USAGE: &str = concat!(r#"Usage: index_size_analyzer [COMMAND]... [OPTION]...

COMMAND:"#,
$("\n  ", stringify!($cmd), ": ", $doc,)+ r#"

OPTION:
  -p <SONIC_DATA_PATH>: Path to a directory containing `object`, `kv` and `fst`.
  --path-corpus <SONIC_CORPUS_PATH>: Path to a `object` directory.
  --path-index <SONIC_INDEX_PATH>: Path to a `kv` directory.
  --path-graph <SONIC_GRAPH_PATH>: Path to a `fst` directory.
  --path-config <SONIC_CONFIG_PATH>: Path to your Sonic configuration.
  -c <COLLECTION>: Name of a collection (always required for now).
  -b <BUCKET>: Name of a bucket.
"#);

            fn run_enabled<'args>(
                mut commands: HashSet<String>,
                args: &'args Args,
                ctx: &Context,
                errors: &mut Vec<(&'static str, Error<'args>)>,
            ) {
                if commands.is_empty() {
                    $(commands.insert(stringify!($cmd).to_owned());)+
                }

                $(if commands.contains(stringify!($cmd)) {
                    run(stringify!($cmd), $cmd, args, ctx, errors);
                })+
            }
        };
    }

    // TODO: Support analyzing all collections.
    declare_commands!(
        dump_index_levels: "Dumps RocksDB levels for the KV store (index).",
        dump_corpus_levels: "Dumps RocksDB levels for the Object store (corpus).",
        analyze_index_bucket: "Reports the uncompressed size of each type of key.",
        analyze_corpus_bucket: "Reports statsabout the corpus (token count, length, etc.).",
        analyze_graph_bucket: "Reports info about the word graph (FST)",
    );

    let mut data_path = None;
    let mut corpus_path = None;
    let mut index_path = None;
    let mut graph_path = None;
    let mut config_path = None;
    let mut collection = None;
    let mut bucket = None;

    let mut parsing_commands = true;

    while let Some(arg) = args.next() {
        if parsing_commands && !arg.starts_with("-") {
            commands.insert(String::clone(&arg));
            continue;
        }

        parsing_commands = false;

        match arg.as_str() {
            "-p" => data_path = Some(args.next().expect(USAGE)),
            "--path-corpus" => corpus_path = Some(args.next().expect(USAGE)),
            "--path-index" => index_path = Some(args.next().expect(USAGE)),
            "--path-graph" => graph_path = Some(args.next().expect(USAGE)),
            "-c" => collection = Some(args.next().expect(USAGE)),
            "-b" => bucket = Some(args.next().expect(USAGE)),
            "--path-config" => config_path = Some(args.next().expect(USAGE)),
            "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            arg => {
                eprintln!("Unknown argument {arg:?}.\n\n{USAGE}");
                return ExitCode::FAILURE;
            }
        }
    }

    let data_path = data_path.map(PathBuf::from);
    let corpus_path = corpus_path
        .map(PathBuf::from)
        .or(data_path.as_ref().map(|p| p.join("object")))
        .expect(USAGE);
    let index_path = index_path
        .map(PathBuf::from)
        .or(data_path.as_ref().map(|p| p.join("kv")))
        .expect(USAGE);
    let graph_path = graph_path
        .map(PathBuf::from)
        .or(data_path.as_ref().map(|p| p.join("fst")))
        .expect(USAGE);

    let collection = collection.expect(USAGE);
    let collection = to_store_item_part(collection.as_str());

    let bucket = bucket.as_deref().map(to_store_item_part).map(Bucket::from);

    let args = Args { collection, bucket };

    println!("Configuration:");
    println!("  - Corpus path: {corpus_path:?}");
    println!("  - Index path: {index_path:?}");
    println!("  - Graph path: {graph_path:?}");
    match config_path {
        Some(ref config_path) => println!("  - Sonic config: {config_path:?}"),
        None => println!("  - Sonic config: default"),
    }

    let mut sonic_config = sonic::config::read_opt(config_path.as_deref());
    Arc::get_mut(&mut sonic_config.store.object).unwrap().path = corpus_path;
    Arc::get_mut(&mut sonic_config.store.kv).unwrap().path = index_path;
    Arc::get_mut(&mut sonic_config.store.fst).unwrap().path = graph_path;

    let kv_pool = KvStorePool::new(Arc::clone(&sonic_config.store.kv));
    let object_pool = ObjectStorePool::new(Arc::clone(&sonic_config.store.object));
    let fst_pool = FstStorePool::new(
        Arc::clone(&sonic_config.store.fst),
        fst::FstRepositoryConfig {
            prefix_matching_enabled: true,
            fuzzy_matching_enabled: true,
        },
    );

    let ctx = Context {
        config: sonic_config,
        kv_pool,
        object_pool,
        fst_pool,
    };

    fn run<'args>(
        cmd_name: &'static str,
        cmd: impl FnOnce(&'args Args, &Context) -> Result<(), Error<'args>>,
        args: &'args Args,
        ctx: &Context,
        errors: &mut Vec<(&'static str, Error<'args>)>,
    ) {
        let start = std::time::Instant::now();

        println!("\n{}:", cmd_name);
        if let Err(error) = cmd(args, ctx) {
            eprintln!("  Error: {error:?}");
            errors.push((cmd_name, error));
        };

        println!("  Took {:.3?}", start.elapsed());
    }

    let mut errors = Vec::new();

    run_enabled(commands, &args, &ctx, &mut errors);

    if errors.is_empty() {
        println!("\nOK");

        ExitCode::SUCCESS
    } else {
        eprintln!("\nErrors:");

        for (func, error) in errors {
            eprintln!("  - {func}: {error:?}");
        }

        ExitCode::FAILURE
    }
}

#[derive(Debug)]
#[allow(dead_code, reason = "It’s used by the `Debug` implementation")]
enum Error<'a> {
    MissingCollection(StoreItemPart<'a>),
    NeedBucket,
    MissingBucket(Bucket<'a>),
    MissingDefaultCf,
}

fn dump_index_levels<'args>(args: &'args Args, ctx: &Context) -> Result<(), Error<'args>> {
    let collection = args.collection;

    let Some(kv_store) = ctx.kv_pool.acquire(false, collection, None).unwrap() else {
        return Err(Error::MissingCollection(collection));
    };
    let kv_store = kv_store.read().unwrap();

    kv_store.dump_levels();

    Ok(())
}

fn dump_corpus_levels<'args>(args: &'args Args, ctx: &Context) -> Result<(), Error<'args>> {
    let collection = args.collection;

    let Some(kv_store) = ctx.object_pool.acquire(false, collection, None).unwrap() else {
        return Err(Error::MissingCollection(collection));
    };
    let kv_store = kv_store.read().unwrap();

    kv_store.dump_levels();

    Ok(())
}

fn analyze_index_bucket<'args>(args: &'args Args, ctx: &Context) -> Result<(), Error<'args>> {
    let collection = args.collection;
    let Some(bucket) = args.bucket else {
        return Err(Error::NeedBucket);
    };

    let Some(kv_store) = ctx.kv_pool.acquire(false, collection, None).unwrap() else {
        return Err(Error::MissingCollection(collection));
    };
    let kv_store = kv_store.read().unwrap();

    #[derive(Default)]
    struct VariantStats {
        count: usize,
        keys: NumStats,
        values: NumStats,
    }

    let mut size_per_variant_all_cfs: HashMap<kv::keys::KeyVariant, VariantStats> = HashMap::new();

    // Heap holds (value_len, key); Reverse makes the smallest value_len sit at the top.
    const LARGE_KEY_MAX_COUNT: usize = 10;
    let mut heap: BinaryHeap<Reverse<(usize, Box<[u8]>)>> =
        BinaryHeap::with_capacity(LARGE_KEY_MAX_COUNT + 1);

    #[allow(clippy::type_complexity)]
    let mut compression_ratio_per_cf: Vec<(
        &'static str,
        (f32, Vec<(kv::keys::KeyVariant, u64)>),
    )> = Vec::new();

    for &cf in kv::CF_NAMES {
        let Some(mut kv_iter) = kv_store.iter(Some(cf), kv::keys::bucket_range(&bucket)) else {
            eprintln!("  Column family {cf:?} is missing, ignoring.");
            continue;
        };

        kv_iter.seek_to_first();

        if !kv_iter.valid() {
            return Err(Error::MissingBucket(bucket));
        }

        let mut size_per_variant = [0u64; 11];

        while let Some((key, value)) = kv_iter.item() {
            let key_variant = kv::keys::KeyVariant::try_from(key).unwrap();

            // println!("  - {key:?} ({key_variant:?}): {value:?}");

            let stats = size_per_variant_all_cfs.entry(key_variant).or_default();
            stats.count += 1;
            stats.keys.record(key.len() as u64);
            stats.values.record(value.len() as u64);

            let variant_total_size =
                &mut size_per_variant[kv_key_variant_to_index(key_variant) as usize];
            *variant_total_size += key.len() as u64;
            *variant_total_size += value.len() as u64;

            if heap.len() < LARGE_KEY_MAX_COUNT {
                heap.push(Reverse((value.len(), Box::from(key))));
            } else if let Some(Reverse((min_len, _))) = heap.peek() {
                // Only allocate/push when this entry beats the current smallest.
                if value.len() > *min_len {
                    heap.pop();
                    heap.push(Reverse((value.len(), Box::from(key))));
                }
            }

            kv_iter.next();
        }

        let cf_size: u64 = size_per_variant.iter().sum();
        let size_compressed = kv_store.approximate_size(Some(cf)).unwrap();
        let compression_ratio = ((cf_size as f64) / (size_compressed as f64)) as f32;

        let size_per_variant_flat = size_per_variant
            .into_iter()
            .enumerate()
            .flat_map(|(idx, size)| {
                if size > 0 {
                    Some((kv_key_variant_from_index(idx), size))
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();

        compression_ratio_per_cf.push((cf, (compression_ratio, size_per_variant_flat)));
    }

    let total_size_keys = (size_per_variant_all_cfs.values())
        .map(|stats| stats.keys.total)
        .sum::<u64>();
    let total_size_values = (size_per_variant_all_cfs.values())
        .map(|stats| stats.values.total)
        .sum::<u64>();
    let total_size = total_size_keys + total_size_values;
    println!(
        "  Total size: {size_human:>#.1} ({size_keys_human:>#.1} + {size_values_human:>#.1}) (total: {total_size}, keys: {total_size_keys}, values: {total_size_values})",
        size_human = HumanBytes(total_size),
        size_keys_human = HumanBytes(total_size_keys),
        size_values_human = HumanBytes(total_size_values),
    );

    {
        // Sort entries for stable summaries.
        let mut size_per_key_variant = size_per_variant_all_cfs.into_iter().collect::<Vec<_>>();
        size_per_key_variant.sort_unstable_by_key(|(k, _)| (*k) as u8);

        println!("  Sizes per key type:");
        println!(
            "               Key type     % (values only)          Total      Keys        Values    "
        );
        println!(
            "    ----------------------------------------------------------------------------------"
        );
        for (variant, stats) in size_per_key_variant {
            let VariantStats {
                count,
                keys,
                values,
            } = stats;
            let NumStats {
                min: size_keys_min,
                max: size_keys_max,
                total: size_keys,
            } = keys;
            let NumStats {
                min: size_values_min,
                max: size_values_max,
                total: size_values,
            } = values;
            let size = size_keys + size_values;

            println!(
                "    {variant:>19}: {proportion} {size_human:>#5.1} ({size_keys_human:>#5.1} + {size_values_human:>#5.1})\t(elems: {count}, size: {size}, size_keys: {size_keys} ({size_keys_min}–{size_keys_max}), size_values: {size_values} ({size_values_min}–{size_values_max}))",
                variant = format!("{variant:?}"),
                proportion = progress_bar(size_values, total_size_values, 20, 0),
                size_human = HumanBytes(size),
                size_keys_human = HumanBytes(size_keys),
                size_values_human = HumanBytes(size_values),
            );
        }

        println!("  Largest keys:");
        let large_keys = heap.into_sorted_vec();
        let max_size = large_keys.first().unwrap().0.0 as u64;
        for (size, key) in large_keys.into_iter().map(|v| v.0) {
            let size = size as u64;
            println!(
                "    {proportion} {size_human:>#5.1}: {key_pretty}",
                proportion = progress_bar(size, max_size, 20, 2),
                size_human = HumanBytes(size),
                key_pretty = kv::keys::debug_print(&key).unwrap(),
            );
        }

        println!("  Compression ratios per cf (note that RocksDB always encodes keys as deltas):");
        let cf_width: usize = compression_ratio_per_cf
            .iter()
            .map(|(k, _)| k.len())
            .max()
            .unwrap();
        for (cf, (compression_ratio, size_per_variant)) in compression_ratio_per_cf {
            println!(
                "    {cf:>cf_width$}: {compression_ratio:.1} ({})",
                size_per_variant
                    .into_iter()
                    .map(|(variant, size)| format!("{variant:?} {:.1}", HumanBytes(size)))
                    .join(", ")
            );
        }
    }

    Ok(())
}

fn analyze_corpus_bucket<'args>(args: &'args Args, ctx: &Context) -> Result<(), Error<'args>> {
    let collection = args.collection;
    let Some(bucket) = args.bucket else {
        return Err(Error::NeedBucket);
    };

    let Some(object_store) = ctx.object_pool.acquire(false, collection, None).unwrap() else {
        return Err(Error::MissingCollection(collection));
    };
    let object_store = object_store.read().unwrap();

    let mut read_opts = rocksdb::ReadOptions::default();
    // PERF: Never set `fill_cache` to `false` here: benchmarks show a 3× slowdown!
    read_opts.fill_cache(true);
    // PERF: Auto read-ahead is good enough for our use case.
    read_opts.set_auto_readahead_size(true);
    // PERF: Async I/O is unnecessary: we have a high throughput.
    read_opts.set_async_io(false);

    let bucket_range = object::keys::bucket_range(&bucket);

    let approximate_size = object_store
        .approximate_size_range(
            None,
            rocksdb::Range::new(&bucket_range.start, &bucket_range.end),
        )
        .unwrap();

    println!(
        "  Approximate corpus size (compressed): {approximate_size:.1}",
        approximate_size = HumanBytes(approximate_size),
    );

    #[derive(Default)]
    struct Stats {
        size_stats: NumStats,
        token_count_stats: NumStats,
        token_size_stats: NumStats,
        object_count: u64,
        // TODO: Store total size (bytes) too?
        token_count_per_kind: HashMap<TokenKind, u32>,
    }

    impl Stats {
        fn merge(&mut self, other: Self) {
            let Self {
                size_stats,
                token_count_stats,
                token_size_stats,
                object_count,
                token_count_per_kind,
            } = other;

            self.size_stats.merge(size_stats);
            self.token_count_stats.merge(token_count_stats);
            self.token_size_stats.merge(token_size_stats);
            self.object_count += object_count;

            for (k, v) in token_count_per_kind.into_iter() {
                *self.token_count_per_kind.entry(k).or_default() += v;
            }
        }
    }

    let preprocessor = Preprocessor::from_app_conf(&ctx.config);

    let iter = object_store.object_prefixes(object::keys::bucket_prefix(&bucket));

    /// PERF: Batching improves key locality, resulting in a 3–4× speedup.
    fn batched<I>(mut it: I, size: usize) -> impl Iterator<Item = Vec<I::Item>> + Send
    where
        I: Iterator + Send,
        I::Item: Send,
    {
        // Detach the batch’s lifetime from the source’s.
        std::iter::from_fn(move || {
            // PERF: `Take` iterators don’t always return a good lower size
            //   hint bound. Better make the capacity explicit.
            let mut batch = Vec::with_capacity(size);
            batch.extend(it.by_ref().take(size));
            (!batch.is_empty()).then_some(batch)
        })
    }

    let Stats {
        size_stats,
        token_count_stats,
        token_size_stats,
        object_count,
        token_count_per_kind,
    } = batched(iter, 4096)
        .par_bridge()
        .flat_map_iter(|batch| batch)
        .fold(Stats::default, |mut stats, object_prefix| {
            let object_prefix = object_prefix.unwrap();

            let mut iter = object_store
                .iter(Some("default"), object::keys::object_range(object_prefix))
                .unwrap();
            iter.seek_to_first();

            while iter.valid() {
                let metadata = {
                    let (key, value) = iter.item().unwrap();

                    if matches!(
                        *key.last().unwrap(),
                        object::keys::discriminators::object::METADATA
                            | object::keys::discriminators::fragment::METADATA
                    ) {
                        let meta = FragmentMetadata::read_from_bytes(value).unwrap();

                        iter.next();

                        meta
                    } else {
                        FragmentMetadata::default()
                    }
                };

                let (key, value) = iter.item().unwrap();

                match *key.last().unwrap() {
                    object::keys::discriminators::object::DATA
                    | object::keys::discriminators::fragment::DATA => {
                        let data = std::str::from_utf8(value).unwrap();

                        let tokens = preprocessor.preprocess(data, metadata.lang());

                        for token in tokens.tokens() {
                            (stats.token_size_stats).record(token.as_normalized().len() as u64);
                            *(stats.token_count_per_kind)
                                .entry(token.into_kind())
                                .or_default() += 1;
                        }

                        stats.size_stats.record(data.len() as u64);
                        stats.token_count_stats.record(tokens.token_count() as u64);
                        stats.object_count += 1;
                    }
                    object::keys::discriminators::object::METADATA
                    | object::keys::discriminators::fragment::METADATA => unreachable!(),
                    _ => unreachable!(),
                }

                iter.next();
            }

            stats
        })
        .reduce(Stats::default, move |mut acc, other| {
            acc.merge(other);
            acc
        });

    if size_stats.total == 0 {
        println!("  Corpus is empty.");
        return Ok(());
    }

    let size_mean = mean(size_stats.total, object_count);

    let NumStats {
        min: size_min,
        max: size_max,
        total: size_total,
    } = size_stats;

    let token_count_mean = mean(token_count_stats.total, object_count);

    let NumStats {
        min: token_count_min,
        max: token_count_max,
        total: token_count_total,
    } = token_count_stats;

    let token_size_mean = mean(token_size_stats.total, object_count);

    let NumStats {
        min: token_size_min,
        max: token_size_max,
        total: token_size_total,
    } = token_size_stats;

    println!(
        "  Object sizes (uncompressed): min: {size_min} B, mean: {size_mean:.0} B, max: {size_max} B (total: {size_total:.1})",
        size_total = HumanBytes(size_total),
    );
    println!(
        "  Token counts per object: min: {token_count_min}, mean: {token_count_mean:.1}, max: {token_count_max} (total: {token_count_total})"
    );
    println!(
        "  Token sizes (normalized): min: {token_size_min} B, mean: {token_size_mean:.1} B, max: {token_size_max} B (total: {token_size_total:.1})",
        token_size_total = HumanBytes(token_size_total),
    );
    println!(
        "  Approximate corpus compression ratio (including overhead): {ratio:.2}",
        ratio = (size_total as f64) / (approximate_size as f64),
    );

    {
        // Sort entries for readability.
        let mut token_count_per_kind = token_count_per_kind.into_iter().collect::<Vec<_>>();
        token_count_per_kind.sort_unstable_by(|(_, a), (_, b)| a.cmp(b).reverse());

        println!("  Token count per token kind:");
        println!("      Token kind        %                        Count   ");
        println!("    -----------------------------------------------------");
        for (kind, count) in token_count_per_kind {
            println!(
                "    {kind:>12}: {proportion} {count}",
                kind = format!("{kind:?}"),
                proportion = progress_bar(count as u64, token_count_total, 20, 2),
            );
        }
    }

    Ok(())
}

fn analyze_graph_bucket<'args>(args: &'args Args, ctx: &Context) -> Result<(), Error<'args>> {
    let collection = args.collection;
    let Some(bucket) = args.bucket else {
        return Err(Error::NeedBucket);
    };

    let Some(fst_store) = ctx.fst_pool.acquire(collection, bucket, None).unwrap() else {
        return Err(Error::MissingCollection(collection));
    };
    let fst_store = fst_store.read().unwrap();
    let fst_repo = fst_store.to_repository();

    let graph_file_len = fst_repo.size_on_disk().unwrap();
    println!("  Graph size on disk: {:.1}", HumanBytes(graph_file_len));

    let word_count = fst_repo.count_words();
    println!("  Word count: {word_count}");

    let words = fst_repo.list_words(word_count, 0).unwrap();
    let mut word_len_stats = NumStats::default();
    for word in words {
        word_len_stats.record(word.len() as u64);
    }
    let mean_word_len = mean(word_len_stats.total, word_count as u64);
    println!(
        "  Word lengths: min: {min}, mean: {mean_word_len:.1}, max: {max} (total = {total:.1})",
        min = word_len_stats.min,
        max = word_len_stats.max,
        total = HumanBytes(word_len_stats.total),
    );

    Ok(())
}

// MARK: Utilities

struct NumStats {
    min: u64,
    max: u64,
    total: u64,
}

impl Default for NumStats {
    fn default() -> Self {
        Self {
            min: u64::MAX,
            max: u64::MIN,
            total: 0u64,
        }
    }
}

impl NumStats {
    fn record(&mut self, value: u64) {
        match (value, &mut self.min, &mut self.max) {
            (value, min, _) if value.lt(min) => *min = value,
            (value, _, max) if value.gt(max) => *max = value,
            _ => {}
        }

        self.total += value;
    }

    fn merge(&mut self, other: Self) {
        let Self { min, max, total } = other;

        self.min = self.min.min(min);
        self.max = self.max.max(max);
        self.total += total;
    }
}

fn to_store_item_part(str: &str) -> StoreItemPart<'_> {
    sonic::store::StoreItemBuilder::from_depth_1(str).unwrap()
}

/// Renders a progress bar of `n` cells for `x` out of `y` completed,
/// preceded by the percentage (shown with `precision` decimals).
/// Both are rounded to nearest (halves round up).
/// Example: progress_bar(5, 10, 10, 0) -> " 50% [#####-----]"
fn progress_bar(x: u64, y: u64, n: usize, precision: usize) -> String {
    // Treat y == 0 as "nothing to do", which we show as complete.
    let (filled, percent) = if y == 0 {
        (n, 100.)
    } else {
        // Use u128 so intermediate values can't overflow, and clamp x to y.
        let x = x.min(y) as u128;
        let y = y as u128;
        let filled = ((x * n as u128 + y / 2) / y) as usize;

        // Exact ratio, then round explicitly to `precision` decimals.
        let scale = 10f64.powi(precision as i32);
        let percent = ((x as f64) * 100.0 / (y as f64) * scale).round() / scale;
        (filled, percent)
    };

    let mut s = String::with_capacity(n + 7);
    let width = 3 + if precision > 0 { precision + 1 } else { 0 };
    s.push_str(&format!("{:>width$.precision$}% ", percent));
    s.push('[');
    s.extend(std::iter::repeat_n('#', filled));
    s.extend(std::iter::repeat_n('-', n - filled));
    s.push(']');
    s
}

fn kv_key_variant_to_index(value: kv::keys::KeyVariant) -> u8 {
    use kv::keys::KeyVariant;
    match value {
        KeyVariant::ObjectOidToIid => 0,
        KeyVariant::FragmentOidToIid => 1,
        KeyVariant::ObjectIidToOid => 2,
        KeyVariant::FragmentIidToOid => 3,
        KeyVariant::ObjectIidToTerms => 4,
        KeyVariant::TermToFragments => 5,
        KeyVariant::FragmentIidIncr => 6,
        KeyVariant::ObjectFragmentCount => 7,
        KeyVariant::TermToObjects => 8,
        KeyVariant::ObjectIidIncr => 9,
        KeyVariant::ObjectCount => 10,
    }
}

fn kv_key_variant_from_index(index: usize) -> kv::keys::KeyVariant {
    use kv::keys::KeyVariant;
    match index {
        0 => KeyVariant::ObjectOidToIid,
        1 => KeyVariant::FragmentOidToIid,
        2 => KeyVariant::ObjectIidToOid,
        3 => KeyVariant::FragmentIidToOid,
        4 => KeyVariant::ObjectIidToTerms,
        5 => KeyVariant::TermToFragments,
        6 => KeyVariant::FragmentIidIncr,
        7 => KeyVariant::ObjectFragmentCount,
        8 => KeyVariant::TermToObjects,
        9 => KeyVariant::ObjectIidIncr,
        10 => KeyVariant::ObjectCount,
        _ => unreachable!(),
    }
}

fn mean(total: u64, count: u64) -> f64 {
    (total as f64) / (count as f64)
}
