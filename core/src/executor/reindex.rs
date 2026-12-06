// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

//! Executor methods to rebuild the Sonic index for an entire Sonic database
//! or a subset of it (collection, bucket…).
//!
//! For now, we focus on high-level implementations (database, collection),
//! but over time we’ll introduce more granularity (bucket, object, fragment).

#![allow(
    clippy::too_many_arguments,
    reason = "Refactor if you find a way, but it’s okay like this."
)]

use std::cell::RefCell;
use std::sync::atomic;

use hashbrown::HashMap;
use indexmap::{IndexMap, IndexSet};
use rayon::iter::{IntoParallelIterator, ParallelBridge, ParallelIterator};
use thread_local::ThreadLocal;

use crate::Context as _;
use crate::lexer::preprocessor::Preprocessor;
use crate::store::fst::{FstStoreId, FstStorePool};
use crate::store::kv::encoding::ToKvKeyPart as _;
use crate::store::kv::raw::SstWriter;
use crate::store::kv::{IidToTermsEntry, KvStore, KvStoreId, TermToIidsEntry, Timestamp};
use crate::store::object::keys::{extract_bucket, extract_fragment_oid, extract_object_oid};
use crate::store::object::{FragmentMetadata, ObjectStore};
use crate::store::{
    Bucket, BucketOwned, CollectionHash, FragmentCount, GenericIid, GenericOid, GenericOidOwned,
    GenericRocksDbStoreExt as _, IidIncr, ObjectCount, StoreItemPart, StoreTermHash,
};
use crate::util::u64_to_i64_lossy;

/// This is an empirical value, which represents the average ratio between the
/// size of the KV store compared to the Object store.
///
/// It highly depends on compression, data structure, etc. so it’s far from
/// being exact, but it’s a good enough estimate for heuristics.
const AVERAGE_KV_SIZE_RATIO: u8 = 2;

const NO_POISONING: &str = "Locks should never get poisoned. If they do, we should abort anyway.";
const STORE_CREATED: &str = "Store should have been created.";

// TODO: Factor all of this with existing KV store code.

impl<'a> super::Executor<'a> {
    /// Sequentially runs [`sonic::Executor::reindexc`] for all collections.
    #[tracing::instrument(level = "info", skip_all)]
    pub fn reindex(&self) -> Result<u64, crate::Error> {
        todo!()
    }

    #[tracing::instrument(
        level = "info",
        skip_all, fields(?collection),
    )]
    pub fn reindexc(&self, collection: StoreItemPart) -> Result<u64, crate::Error> {
        let _object_read_guard = self.object_store_pool.lock_read_access();

        let locked_object_store = (self.object_store_pool.acquire(true, collection, None))?
            .context("Object store does not exist, but it should have been created")?;

        // Lock the Object store to prevent concurrent reindexing.
        // FIXME: If another request acquires read locks in a different order,
        //   we might end up in a dead lock situation. Find a way to mitigate this.
        // NOTE: At the moment of writing this it’s probably fine because KV and
        //   FST stores are accessed before the Object store but both guards are
        //   dropped before the latter is accessed.
        let object_store = locked_object_store.write()?;

        let collection_hash = CollectionHash::from_part(collection);

        // Flush the Object store in case some data hasn’t been written to disk yet.
        // It shouldn’t happen during bulk ingestions, but in a real world situation
        // one might run a `PUSH` before `REINDEX` so we better flush to be sure.
        {
            // let start = std::time::Instant::now();
            object_store.flush()?;
            // eprintln!("Object store flush took {:.3?}", start.elapsed());
        }

        // Compact the Object store to iterate and read more efficiently.
        // PERF: Benchmarks show a 30% speed improvement when the Object store is compacted.
        {
            // let start = std::time::Instant::now();
            object_store.compact_range(None, None)?;
            // eprintln!("Object store compaction took {:.3?}", start.elapsed());
        }

        let bucket_count = atomic::AtomicU64::new(0);

        let preprocessor = Preprocessor::new(
            self.app_conf.tokenization,
            self.app_conf.normalization,
            self.app_conf.stopwords.clone(),
            true,
            true,
        );

        let mut kv_pool_lock = self.kv_pool.write().expect(NO_POISONING);

        // Erase previously indexed data, if any.
        (self.kv_pool).erase_collection(collection, Some(&mut kv_pool_lock))?;

        let locked_kv_store = (self.kv_pool)
            .acquire(true, collection, Some(&mut kv_pool_lock))?
            .expect(STORE_CREATED);

        // Lock KV store to ensure no one else can open or read the store while
        // we recreate it.
        let kv_store = locked_kv_store.write()?;

        // Free the KV pool lock so other collections can be used while we reindex this one.
        drop(kv_pool_lock);

        let (cf_options_default, cf_options_incompressible) = KvStore::cf_options(
            &self.app_conf.store.kv,
            &self.kv_pool,
            &KvStoreId::from_part(collection),
        );

        let sst_writers: ThreadLocal<RefCell<PerCollectionContext>> = ThreadLocal::new();

        object_store
            .bucket_prefixes()
            .par_bridge()
            .into_par_iter()
            .try_for_each(|bucket_prefix| {
                let ctx_cell = sst_writers.get_or(|| {
                    let mut sst_writer = {
                        let kv_conf = &self.app_conf.store.kv.database;

                        let target_sst_file_size: u64 =
                            match (kv_conf.max_open_files, kv_conf.target_file_size_base) {
                                (Some(max_open_files), _) => {
                                    let max_open_files: u64 =
                                        u64::try_from(max_open_files.max(u64::MIN as i32)).unwrap();

                                    let approximate_kv_index_size = object_store
                                        .approximate_size()
                                        .saturating_mul(u64::from(AVERAGE_KV_SIZE_RATIO));

                                    approximate_kv_index_size.div_ceil(max_open_files)
                                }
                                (None, Some(target_file_size_base)) => {
                                    target_file_size_base.saturating_mul(4)
                                }
                                (None, None) => 256 * 1024 * 1024, // 256 MiB
                            };

                        // NOTE: `std::thread::ThreadId::as_u64` is unstable.
                        let thread_id = rayon::current_thread_index()
                            .expect("thread should be started by rayon");

                        SstWriter::new(
                            &self.app_conf.store.kv,
                            target_sst_file_size,
                            thread_id,
                            &cf_options_default,
                            &cf_options_incompressible,
                        )
                    };

                    // Initialize empty SSTs.
                    sst_writer.init();

                    RefCell::new(PerCollectionContext {
                        sst_writer,
                        bucket_term_to_objects: Default::default(),
                        bucket_terms: Default::default(),
                        object_terms: Default::default(),
                        fragment_terms: Default::default(),
                    })
                });
                let mut ctx = ctx_cell.borrow_mut();

                let bucket_prefix = bucket_prefix?;
                // println!("{:02x?}", bucket_prefix);

                index_bucket(
                    collection,
                    collection_hash,
                    bucket_prefix,
                    &preprocessor,
                    &object_store,
                    &self.fst_pool,
                    &mut ctx,
                )?;

                ctx.sst_writer.rotate_ssts_if_necessary();

                bucket_count.fetch_add(1, atomic::Ordering::Relaxed);

                Result::<(), crate::Error>::Ok(())
            })?;

        // Rayon is done, and nothing borrows `writers` anymore, so consume it.
        for sst_writer in sst_writers {
            sst_writer.into_inner().sst_writer.finish(&kv_store);
        }

        Ok(bucket_count.into_inner())
    }
}

struct PerCollectionContext<'conf, 'db> {
    sst_writer: SstWriter<'conf, 'db>,

    // PERF: Reuse map across all buckets to allocate less.
    bucket_term_to_objects: IndexMap<StoreTermHash, Vec<TermToIidsEntry>>,

    // PERF: Reuse set across all buckets to allocate less.
    bucket_terms: IndexSet<Box<[u8]>>,

    // PERF: Reuse map across all objects to allocate less.
    object_terms: IndexMap<StoreTermHash, (u8, Timestamp)>,

    // PERF: Reuse map across all fragments to allocate less.
    fragment_terms: HashMap<StoreTermHash, u8>,
}

fn index_bucket(
    collection: StoreItemPart,
    collection_hash: CollectionHash,
    bucket_prefix: Vec<u8>,
    preprocessor: &Preprocessor,
    object_store: &ObjectStore,
    fst_pool: &FstStorePool,
    ctx: &mut PerCollectionContext,
) -> Result<(), crate::Error> {
    assert!(ctx.bucket_term_to_objects.is_empty());
    assert!(ctx.bucket_terms.is_empty());

    let bucket = BucketOwned::from(extract_bucket(&bucket_prefix));
    let bucket = Bucket::from(&bucket);

    let bucket_prefix_len = bucket_prefix.len();

    let mut new_object_iid = {
        let mut object_iid_incr = IidIncr::default();

        move || {
            let iid = object_iid_incr.into_inner();
            object_iid_incr.increment();
            iid
        }
    };

    let mut object_count: u64 = 0;
    // let mut start = std::time::Instant::now();

    for object_prefix in object_store.object_prefixes(bucket_prefix) {
        // If value is an error, it means the database is corrupted. Bail out.
        let object_prefix: Vec<u8> = object_prefix?;
        // println!("{:02x?}", object_prefix);

        index_object(
            bucket,
            object_prefix,
            bucket_prefix_len,
            &mut new_object_iid,
            preprocessor,
            &mut ctx.sst_writer,
            object_store,
            &mut ctx.bucket_term_to_objects,
            &mut ctx.bucket_terms,
            &mut ctx.object_terms,
            &mut ctx.fragment_terms,
        )?;

        object_count += 1;
        // const PAGE_SIZE: u32 = 10_000;
        // if object_count.is_multiple_of(crate::util::u32_to_usize(PAGE_SIZE)) {
        //     let elapsed = std::mem::replace(&mut start, std::time::Instant::now()).elapsed();
        //     eprintln!(
        //         "Indexing {PAGE_SIZE} took {elapsed:.3?} ({:.1} elem/s)",
        //         f64::from(PAGE_SIZE) / elapsed.as_secs_f64()
        //     );
        // }
    }

    // Store bucket-level Term-To-IIDs.
    {
        // Sort entries.
        for entries in ctx.bucket_term_to_objects.values_mut() {
            entries.sort_by(|a, b| {
                (a.tf().cmp(&b.tf()).reverse())
                    .then_with(|| a.timestamp().cmp(b.timestamp()).reverse())
            });
        }

        // Sort terms.
        ctx.bucket_term_to_objects
            .sort_unstable_by_key(|term_hash, _| term_hash.to_kv_key_part());

        // Write entries.
        ctx.sst_writer
            .set_bucket_term_to_objects(bucket, &mut ctx.bucket_term_to_objects);
    }

    ctx.sst_writer.set_bucket_metas(
        bucket,
        ObjectCount::new(u64_to_i64_lossy(object_count)),
        IidIncr::from(object_count),
    );

    let mut fst_pool_lock = fst_pool.write().expect(NO_POISONING);

    // Erase previously indexed data, if any.
    fst_pool
        .erase_bucket(collection, bucket, Some(&mut fst_pool_lock))
        .unwrap_or_else(|error| {
            crate::log!(error);
            // Ignore the error. The FST will get overwritten or we’ll abort
            // if there’s a real issue at the filesystem level.
            0
        });

    // Create bucket word graph.
    if let Some(locked_fst_store) =
        fst_pool.acquire(collection_hash, bucket, Some(&mut fst_pool_lock))?
    {
        let fst_store = locked_fst_store.write()?;
        let fst_repo = fst_store.to_repository();

        fst_repo.set_pending(ctx.bucket_terms.drain(..));

        // Close FST store.
        // NOTE: FST is consolidated on drop.
        drop(fst_store);
        fst_pool.close(
            &FstStoreId::new(collection_hash, bucket),
            Some(&mut fst_pool_lock),
        );
    }

    Ok(())
}

fn index_object(
    bucket: Bucket<'_>,
    object_prefix: Vec<u8>,
    bucket_prefix_len: usize,
    new_object_iid: &mut impl FnMut() -> GenericIid,
    preprocessor: &Preprocessor,
    sst_writer: &mut SstWriter,
    object_store: &ObjectStore,
    bucket_term_to_objects: &mut IndexMap<StoreTermHash, Vec<TermToIidsEntry>>,
    bucket_terms: &mut IndexSet<Box<[u8]>>,
    object_terms: &mut IndexMap<StoreTermHash, (u8, Timestamp)>,
    fragment_terms: &mut HashMap<StoreTermHash, u8>,
) -> Result<(), crate::Error> {
    assert!(object_terms.is_empty());

    let object_oid: GenericOid<'_> = extract_object_oid(&object_prefix, bucket_prefix_len);

    let object_iid = new_object_iid();

    sst_writer.assign_object_iid(bucket, object_oid, object_iid);

    let mut read_opts = rocksdb::ReadOptions::default();
    // PERF: Never set `fill_cache` to `false` here: benchmarks show a 3× slowdown!
    read_opts.fill_cache(true);
    // PERF: Auto read-ahead is good enough for our use case.
    read_opts.set_auto_readahead_size(true);
    // PERF: Async I/O is unnecessary: we have a high throughput.
    read_opts.set_async_io(false);

    // Index object text if it exists.
    if let Some(object_data) = object_store
        .get_object_data(&object_prefix, &read_opts)
        .unwrap_or_else(|error| {
            crate::log!(crate::Error::from(error));

            // Ignore the error. Act as if the object text didn’t exist.
            None
        })
    {
        let object_metadata = object_store
            .get_object_metadata(&object_prefix, &read_opts)
            .unwrap_or_else(|error| {
                crate::log!(error);
                // Ignore the error. It’s not that important if we don’t find the metadata.
                None
            })
            .unwrap_or_default();
        // println!(
        //     "{:02x?} -> {:?} ({:?})",
        //     object_prefix,
        //     str::from_utf8(object_data.as_ref()).unwrap(),
        //     object_metadata.lang(),
        // );

        let todo = "Don’t index per-object";
        process_fragment(
            object_data,
            &object_metadata,
            &preprocessor,
            bucket_terms,
            fragment_terms,
        );

        let object_timestamp = object_metadata.into_timestamp();

        for (term_hash, tf) in fragment_terms.drain() {
            merge_object_terms(object_terms, term_hash, tf, object_timestamp);
        }
    }

    let mut new_fragment_iid = {
        let mut fragment_iid_incr = IidIncr::default();

        move || {
            let iid = fragment_iid_incr.into_inner();
            fragment_iid_incr.increment();
            iid
        }
    };

    let object_prefix_len = object_prefix.len();

    // Index fragments.
    let fragment_count: u64 = {
        let mut term_to_fragment_iids: IndexMap<StoreTermHash, Vec<TermToIidsEntry>> =
            IndexMap::new();

        // Clone `object_oid` to untie lifetime from `object_prefix`.
        // PERF: `object_oid` is always shorter than `object_prefix` (as it’s
        //   contained in it), so cloning `object_oid` is always cheaper than
        //   cloning `object_prefix`.
        let object_oid = GenericOidOwned::from(object_oid.as_str());

        let mut fragment_count = 0u64;

        'fragments: for fragment_prefix in object_store.fragment_prefixes(object_prefix) {
            // If value is an error, it means the database is corrupted. Bail out.
            let fragment_prefix: Vec<u8> = fragment_prefix?;
            // println!("{:02x?}", fragment_prefix);

            let data = match object_store.get_object_data(&fragment_prefix, &read_opts) {
                Ok(Some(data)) => data,
                Ok(None) => {
                    tracing::warn!("Fragment has no data: {fragment_prefix:02x?}");
                    continue 'fragments;
                }
                Err(error) => {
                    crate::log!(crate::Error::from(error));

                    // Ignore the error. Act as if the fragment didn’t exist.
                    continue 'fragments;
                }
            };

            // SAFETY: It was validated before, we just did an ownership dance.
            let object_oid = unsafe { GenericOid::from_str_unchecked(object_oid.as_str()) };

            index_fragment(
                bucket,
                object_oid,
                object_iid,
                &fragment_prefix,
                object_prefix_len,
                &mut new_fragment_iid,
                data,
                preprocessor,
                sst_writer,
                object_store,
                bucket_terms,
                object_terms,
                fragment_terms,
                &mut term_to_fragment_iids,
                &read_opts,
            )?;

            fragment_count += 1;
        }

        // Store object-level Term-To-IIDs.
        {
            // Sort entries.
            for entries in term_to_fragment_iids.values_mut() {
                entries.sort_by(|a, b| {
                    (a.tf().cmp(&b.tf()).reverse())
                        .then_with(|| a.timestamp().cmp(b.timestamp()).reverse())
                });
            }

            // Sort terms.
            term_to_fragment_iids.sort_unstable_by_key(|term_hash, _| term_hash.to_kv_key_part());

            // Write entries.
            sst_writer.set_object_term_to_fragments(bucket, object_iid, &mut term_to_fragment_iids);
        }

        fragment_count
    };

    // Link object -> terms.
    sst_writer.set_iid_to_terms(
        bucket,
        object_iid,
        (object_terms.keys().copied())
            .map(IidToTermsEntry::new)
            .collect::<Vec<_>>(),
    );

    // Link terms -> object.
    merge_bucket_terms(bucket_term_to_objects, object_iid, object_terms);

    if fragment_count > 0 {
        sst_writer.set_object_metas(
            bucket,
            object_iid,
            FragmentCount::new(u64_to_i64_lossy(fragment_count)),
            IidIncr::from(fragment_count),
        );
    }

    Ok(())
}

fn merge_bucket_terms(
    bucket_term_to_objects: &mut IndexMap<StoreTermHash, Vec<TermToIidsEntry>>,
    object_iid: GenericIid,
    object_terms: &mut IndexMap<StoreTermHash, (u8, Timestamp)>,
) {
    use indexmap::map::Entry;

    for (term_hash, (tf, timestamp)) in object_terms.drain(..) {
        let fragment_term_entry = TermToIidsEntry::new(object_iid, tf, timestamp);

        match bucket_term_to_objects.entry(term_hash) {
            Entry::Occupied(mut entry) => {
                let entries = entry.get_mut();
                entries.push(fragment_term_entry);
            }
            Entry::Vacant(entry) => {
                let entries = vec![fragment_term_entry];
                entry.insert(entries);
            }
        }
    }
}

fn index_fragment(
    bucket: Bucket<'_>,
    object_oid: GenericOid<'_>,
    object_iid: GenericIid,
    fragment_prefix: &[u8],
    object_prefix_len: usize,
    new_fragment_iid: &mut impl FnMut() -> GenericIid,
    data: impl AsRef<[u8]>,
    preprocessor: &Preprocessor,
    sst_writer: &mut SstWriter,
    object_store: &ObjectStore,
    bucket_terms: &mut IndexSet<Box<[u8]>>,
    object_terms: &mut IndexMap<StoreTermHash, (u8, Timestamp)>,
    fragment_terms: &mut HashMap<StoreTermHash, u8>,
    term_to_fragment_iids: &mut IndexMap<StoreTermHash, Vec<TermToIidsEntry>>,
    read_opts: &rocksdb::ReadOptions,
) -> Result<(), crate::Error> {
    let fragment_oid = extract_fragment_oid(&fragment_prefix, object_prefix_len);

    let fragment_iid = new_fragment_iid();

    sst_writer.assign_fragment_iid(bucket, object_oid, object_iid, fragment_oid, fragment_iid);

    let metadata = object_store
        .get_object_metadata(&fragment_prefix, read_opts)
        .unwrap_or_else(|error| {
            crate::log!(error);
            // Ignore the error. It’s not that important if we don’t find the metadata.
            None
        })
        .unwrap_or_default();
    // println!(
    //     "{:02x?} -> {:?} ({:?})",
    //     fragment_prefix,
    //     str::from_utf8(data.as_ref()).unwrap(),
    //     metadata.lang(),
    // );

    process_fragment(data, &metadata, preprocessor, bucket_terms, fragment_terms);

    let fragment_timestamp = *metadata.timestamp();

    for (term_hash, tf) in fragment_terms.drain() {
        use indexmap::map::Entry;

        merge_object_terms(object_terms, term_hash, tf, fragment_timestamp);

        let fragment_term_entry = TermToIidsEntry::new(fragment_iid, tf, fragment_timestamp);

        match term_to_fragment_iids.entry(term_hash) {
            Entry::Occupied(mut entry) => {
                let entries = entry.get_mut();
                entries.push(fragment_term_entry);
            }
            Entry::Vacant(entry) => {
                let entries = vec![fragment_term_entry];
                entry.insert(entries);
            }
        }
    }

    Ok(())
}

fn merge_object_terms(
    object_terms: &mut IndexMap<StoreTermHash, (u8, Timestamp)>,
    term_hash: StoreTermHash,
    tf: u8,
    timestamp: Timestamp,
) {
    use indexmap::map::Entry;

    match object_terms.entry(term_hash) {
        Entry::Occupied(mut entry) => {
            let (total_tf, max_timestamp) = entry.get_mut();
            *total_tf = total_tf.saturating_add(tf);
            *max_timestamp = (*max_timestamp).max(timestamp);
        }
        Entry::Vacant(entry) => {
            entry.insert((tf, timestamp));
        }
    }
}

fn process_fragment(
    data: impl AsRef<[u8]>,
    metadata: &FragmentMetadata,
    preprocessor: &Preprocessor,
    bucket_terms: &mut IndexSet<Box<[u8]>>,
    fragment_terms: &mut HashMap<StoreTermHash, u8>,
) {
    assert!(fragment_terms.is_empty());

    let text = &String::from_utf8_lossy(data.as_ref());
    let input = preprocessor.preprocess(text, metadata.lang());

    for token in input.tokens() {
        use hashbrown::hash_map::Entry;

        match fragment_terms.entry(token.hash()) {
            Entry::Occupied(mut entry) => {
                let tf = entry.get_mut();
                *tf = tf.saturating_add(1);
            }
            Entry::Vacant(entry) => {
                bucket_terms.insert(Box::from(token.as_original().as_bytes()));

                entry.insert(1);
            }
        }
    }
}
