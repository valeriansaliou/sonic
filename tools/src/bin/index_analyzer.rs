// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use rayon::iter::{ParallelBridge as _, ParallelIterator};
use sonic::lexer::preprocessor::Preprocessor;
use sonic::rocksdb;
use sonic::store::kv::{self, KvStorePool};
use sonic::store::object::{self, ObjectStorePool};
use sonic::store::rocksdb::GenericRocksDbStoreExt;
use sonic::store::{Bucket, StoreItemPart};
use sonic_tools::util::formatting::HumanBytes;

// TODO: Support analyzing all collections.
const USAGE: &str = r#"Usage: index_size_analyzer [COMMAND]... [OPTION]...

COMMAND:
  bucket_key_sizes: Report the uncompressed size of each type of key.

OPTION:
  -p <SONIC_DATA_PATH>: Path to a directory containing `object`, `kv` and `fst`.
  --path-corpus <SONIC_CORPUS_PATH>: Path to a `object` directory.
  --path-index <SONIC_INDEX_PATH>: Path to a `kv` directory.
  --path-graph <SONIC_GRAPH_PATH>: Path to a `fst` directory.
  --path-config <SONIC_CONFIG_PATH>: Path to your Sonic configuration.
  -c <COLLECTION>: Name of a collection (always required for now).
  -b <BUCKET>: Name of a bucket.
"#;

struct Args<'a> {
    collection: StoreItemPart<'a>,
    bucket: Option<Bucket<'a>>,
}

struct Context {
    config: sonic::Config,
    kv_pool: KvStorePool,
    object_pool: ObjectStorePool,
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);

    let mut commands = HashSet::new();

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

    let kv_pool = kv::KvStorePool::new(Arc::clone(&sonic_config.store.kv));
    let object_pool = object::ObjectStorePool::new(Arc::clone(&sonic_config.store.object));

    let ctx = Context {
        config: sonic_config,
        kv_pool,
        object_pool,
    };

    let mut errors = Vec::new();

    macro_rules! run {
        ($fn:ident) => {
            if commands.contains(stringify!($fn)) {
                let start = std::time::Instant::now();

                println!("\n{}:", stringify!($fn));
                if let Err(error) = $fn(&args, &ctx) {
                    eprintln!("  Error: {error:?}");
                    errors.push((stringify!($fn), error));
                };

                println!("  Took {:.3?}", start.elapsed());
            }
        };
    }

    macro_rules! run_enabled {
        ($($fn:ident),+) => {
            if commands.is_empty() {
                $(commands.insert(stringify!($fn).to_owned());)+
            }

            $(run!($fn);)+
        };
    }

    run_enabled!(
        dump_index_levels,
        analyze_index_bucket,
        analyze_corpus_bucket,
        analyze_graph_bucket
    );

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

fn analyze_index_bucket<'args>(args: &'args Args, ctx: &Context) -> Result<(), Error<'args>> {
    let collection = args.collection;
    let Some(bucket) = args.bucket else {
        return Err(Error::NeedBucket);
    };

    let Some(kv_store) = ctx.kv_pool.acquire(false, collection, None).unwrap() else {
        return Err(Error::MissingCollection(collection));
    };
    let kv_store = kv_store.read().unwrap();

    let mut size_per_key_variant: HashMap<kv::keys::KeyVariant, (usize, u64, u64)> = HashMap::new();

    for &cf in kv::CF_NAMES {
        let Some(mut kv_iter) = kv_store.keys(cf, kv::keys::bucket_range(&bucket)) else {
            eprintln!("  Column family {cf:?} is missing, ignoring.");
            continue;
        };

        kv_iter.seek_to_first();

        if !kv_iter.valid() {
            return Err(Error::MissingBucket(bucket));
        }

        while let Some((key, value)) = kv_iter.item() {
            let key_variant = kv::keys::KeyVariant::try_from(key).unwrap();

            // println!("  - {key:?} ({key_variant:?}): {value:?}");

            let (count, keys_size, value_size) =
                size_per_key_variant.entry(key_variant).or_default();
            *count += 1;
            *keys_size += key.len() as u64;
            *value_size += value.len() as u64;

            kv_iter.next();
        }
    }

    let total_size_keys = (size_per_key_variant.values())
        .map(|(_, size, _)| size)
        .sum::<u64>();
    let total_size_values = (size_per_key_variant.values())
        .map(|(_, _, size)| size)
        .sum::<u64>();
    let total_size = total_size_keys + total_size_values;
    println!(
        "  Total size: {size_human:.1} ({size_keys_human:.1} + {size_values_human:.1}) (total: {total_size}, keys: {total_size_keys}, values: {total_size_values})",
        size_human = HumanBytes(total_size),
        size_keys_human = HumanBytes(total_size_keys),
        size_values_human = HumanBytes(total_size_values),
    );

    {
        // Sort entries for stable summaries.
        let mut size_per_key_variant = size_per_key_variant.into_iter().collect::<Vec<_>>();
        size_per_key_variant.sort_unstable_by_key(|(k, _)| (*k) as u8);

        println!("  Value sizes per key type:");
        println!(
            "               Key type  %                           Total      Keys        Values    "
        );
        println!(
            "    ----------------------------------------------------------------------------------"
        );
        for (variant, (count, size_keys, size_values)) in size_per_key_variant {
            let size = size_keys + size_values;

            println!(
                "    {variant:>19}: {proportion} {size_human:>5.1} ({size_keys_human:>5.1} + {size_values_human:>5.1})\t(elems: {count}, size: {size}, size_keys: {size_keys}, size_values: {size_values})",
                variant = format!("{variant:?}"),
                proportion = progress_bar(size, total_size, 20),
                size_human = HumanBytes(size),
                size_keys_human = HumanBytes(size_keys),
                size_values_human = HumanBytes(size_values),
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

    eprintln!("  Note that the current implementation ignores fragments.");

    let bucket_range = object::keys::bucket_range(&bucket);

    let approximate_size = object_store
        .approximate_size_range(rocksdb::Range::new(&bucket_range.start, &bucket_range.end));

    println!(
        "  Approximate corpus size (compressed): {approximate_size:.1}",
        approximate_size = HumanBytes(approximate_size),
    );

    #[derive(Debug, Default)]
    pub struct Stats {
        pub min: u64,
        pub max: u64,
        pub total: u64,
    }

    impl Stats {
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

    let (size_stats, token_count_stats, object_count) = batched(iter, 4096)
        .par_bridge()
        .flat_map_iter(|batch| batch)
        .flat_map(|object_prefix| {
            let object_prefix = object_prefix.unwrap();

            let object_metadata = object_store
                .get_object_metadata(&object_prefix, &read_opts)
                .unwrap()
                .unwrap_or_default();

            let object_data = object_store
                .get_object_data(&object_prefix, &read_opts)
                .unwrap()?;

            let object_data = std::str::from_utf8(object_data.as_ref()).unwrap();

            let tokens = preprocessor.preprocess(object_data, object_metadata.lang());

            Some((object_data.len() as u64, tokens.token_count() as u64))
        })
        .fold(
            move || (Stats::default(), Stats::default(), 0u64),
            move |(mut size_stats, mut token_count_stats, mut object_count),
                  (object_len, token_count)| {
                size_stats.record(object_len);
                token_count_stats.record(token_count);
                object_count += 1;

                (size_stats, token_count_stats, object_count)
            },
        )
        .reduce(
            move || (Stats::default(), Stats::default(), 0u64),
            move |(mut lhs1, mut lhs2, mut lhs3), (rhs1, rhs2, rhs3)| {
                lhs1.merge(rhs1);
                lhs2.merge(rhs2);
                lhs3 += rhs3;
                (lhs1, lhs2, lhs3)
            },
        );

    let size_mean = (size_stats.total as f64) / (object_count as f64);

    let Stats {
        min: size_min,
        max: size_max,
        total: size_total,
    } = size_stats;

    let token_count_mean = (token_count_stats.total as f64) / (object_count as f64);

    let Stats {
        min: token_count_min,
        max: token_count_max,
        total: token_count_total,
    } = token_count_stats;

    println!(
        "  Object sizes (uncompressed): min: {size_min} B, mean: {size_mean:.0} B, max: {size_max} B (total: {size_total:.1})",
        size_total = HumanBytes(size_total),
    );
    println!(
        "  Token counts: min: {token_count_min}, mean: {token_count_mean:.1}, max: {token_count_max} (total: {token_count_total})"
    );
    println!(
        "  Approximate corpus compression ratio (including overhead): {ratio:.2}",
        ratio = (size_total as f64) / (approximate_size as f64),
    );

    Ok(())
}

fn analyze_graph_bucket<'args>(args: &'args Args, ctx: &Context) -> Result<(), Error<'args>> {
    todo!()
}

// MARK: Utilities

fn to_store_item_part(str: &str) -> StoreItemPart<'_> {
    sonic::store::StoreItemBuilder::from_depth_1(str).unwrap()
}

/// Renders a progress bar of `n` cells for `x` out of `y` completed,
/// followed by the percentage. Both are rounded to nearest (halves round up).
/// Example: progress_bar(5, 10, 10) -> "[#####-----]  50%"
fn progress_bar(x: u64, y: u64, n: usize) -> String {
    // Treat y == 0 as "nothing to do", which we show as complete.
    let (filled, percent) = if y == 0 {
        (n, 100)
    } else {
        // Use u128 so intermediate values can't overflow, and clamp x to y.
        let x = x.min(y) as u128;
        let y = y as u128;
        let filled = ((x * n as u128 + y / 2) / y) as usize;
        let percent = ((x * 100 + y / 2) / y) as u32;
        (filled, percent)
    };

    let mut s = String::with_capacity(n + 7);
    s.push_str(&format!("{:>3}% ", percent));
    s.push('[');
    s.extend(std::iter::repeat_n('#', filled));
    s.extend(std::iter::repeat_n('-', n - filled));
    s.push(']');
    s
}
