// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

use std::collections::HashMap;
use std::process::ExitCode;
use std::{path::Path, sync::Arc};

use sonic::store::kv::{self, KvStorePool};
use sonic::store::rocksdb::GenericRocksDbStoreExt;
use sonic::store::{Bucket, StoreItemPart};
use sonic_tools::util::formatting::HumanBytes;

// TODO: Support analyzing all collections.
const USAGE: &str = r#"Usage: index_size_analyzer <SONIC_INDEX_PATH> [COMMAND]... [OPTION]...

COMMAND:
  bucket_key_sizes: Report the uncompressed size of each type of key.

OPTION:
  -c <COLLECTION>: Name of a collection (always required for now).
  -b <BUCKET>: Name of a bucket.
  --config <SONIC_CONFIG_PATH>: Path to your Sonic configuration.
"#;

struct Args<'a> {
    collection: StoreItemPart<'a>,
    bucket: Option<Bucket<'a>>,
}

struct Context {
    kv_pool: KvStorePool,
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);

    let index_path = args.next().expect(USAGE);
    let mut config_path = None;
    let mut collection = None;
    let mut bucket = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-c" => collection = Some(args.next().expect(USAGE)),
            "-b" => bucket = Some(args.next().expect(USAGE)),
            "--config" => config_path = Some(args.next().expect(USAGE)),
            arg => {
                eprintln!("Unknown argument {arg:?}.\n\n{USAGE}");
                return ExitCode::FAILURE;
            }
        }
    }

    let collection = collection.expect(USAGE);
    let collection = to_store_item_part(collection.as_str());

    let bucket = bucket.as_deref().map(to_store_item_part).map(Bucket::from);

    let args = Args { collection, bucket };

    println!("Configuration:");
    println!("  - Index path: {index_path:?}");
    match config_path {
        Some(ref config_path) => println!("  - Sonic config: {config_path:?}"),
        None => println!("  - Sonic config: default"),
    }

    let sonic_config = sonic::config::read_opt(config_path.as_deref());
    let mut kv_store_config = Arc::into_inner(sonic_config.store.kv).unwrap();
    kv_store_config.path = Path::new(&index_path).to_path_buf();

    let kv_pool = kv::KvStorePool::new(Arc::new(kv_store_config));

    let ctx = Context { kv_pool };

    let mut errors = Vec::new();

    macro_rules! run {
        ($fn:ident) => {{
            let start = std::time::Instant::now();

            println!("\n{}:", stringify!($fn));
            if let Err(error) = $fn(&args, &ctx) {
                eprintln!("  Error: {error:?}");
                errors.push((stringify!($fn), error));
            };

            println!("  Took {:.3?}", start.elapsed());
        }};
    }

    run!(dump_levels);
    run!(analyze_bucket);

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
}

fn dump_levels<'args>(args: &'args Args, ctx: &Context) -> Result<(), Error<'args>> {
    let collection = args.collection;

    let Some(kv_store) = ctx.kv_pool.acquire(false, collection, None).unwrap() else {
        return Err(Error::MissingCollection(collection));
    };
    let kv_store = kv_store.read().unwrap();

    kv_store.dump_levels();

    Ok(())
}

fn analyze_bucket<'args>(args: &'args Args, ctx: &Context) -> Result<(), Error<'args>> {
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
        let Some(mut kv_iter) = kv_store.keys(cf, kv::keys::prefix_range(&bucket)) else {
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
            "                Variant  %                           Total      Key         Value     "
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
