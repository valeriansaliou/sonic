// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2019, Valerian Saliou <valerian@valeriansaliou.name>
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

use std::ops::DerefMut as _;

use indexmap::IndexMap;
use rocksdb::WriteBatch;
use whatlang::Lang;

use crate::lexer::preprocessor::Preprocessor;
use crate::store::kv::Timestamp;
use crate::store::kv::encoding::ToKvKeyPart;
use crate::store::object::FragmentMetadata;
use crate::store::rocksdb::WriteOptions;
use crate::store::{Bucket, GenericOid, StoreItemPart, StoreTermHash};
use crate::{Attachable as _, Context as _, fields};

#[derive(Debug, Default, Clone, Copy)]
pub struct PushOptions {
    pub assume_new: bool,
    pub is_incomplete: bool,
    pub capacity: Option<usize>,
    pub no_index: bool,
    pub timestamp: Option<Timestamp>,
}

impl<'a> super::Executor<'a> {
    #[allow(clippy::too_many_arguments, reason = "We’ll refactor this someday")]
    #[tracing::instrument(
        level = "info",
        skip_all, fields(?collection, ?bucket, object = ?object_oid, fragment = ?fragment_oid, input_len = tracing::field::Empty),
    )]
    pub fn push(
        &mut self,
        collection: StoreItemPart,
        bucket: Bucket,
        object_oid: GenericOid,
        fragment_oid: Option<GenericOid>,
        text_ref: impl AsRef<str> + Into<String>,
        preprocessor: &Preprocessor,
        lang: Option<Lang>,
        options: PushOptions,
    ) -> Result<(), crate::Error> {
        let text = text_ref.as_ref();

        tracing::Span::current().record("input_len", text.len());

        let (text, assume_new, timestamp) = match self.multipart_push_context.deref_mut() {
            // Received first chunk: initiate multipart context.
            None if options.is_incomplete => {
                self.multipart_push_context.init(
                    object_oid.into(),
                    fragment_oid.map(|oid| oid.into()),
                    // `NEW` in any multipart chunk is considered `NEW` on commit.
                    options.assume_new,
                    options.timestamp,
                    options.capacity,
                    &text,
                );

                return Ok(());
            }

            // Normal `PUSH`.
            None => {
                // Proceed with the rest of the code
                (text, options.assume_new, options.timestamp)
            }

            // Received multipart chunk: update multipart context.
            Some(ctx) if ctx.has_matching_ids(object_oid, fragment_oid) => {
                // `NEW` in any multipart chunk is considered `NEW` on commit.
                ctx.assume_new |= options.assume_new;

                // If `TIMESTAMP` is present, override any existing value.
                if let Some(ts) = options.timestamp {
                    ctx.timestamp = Some(ts);
                }

                ctx.original_text.push_str(text);

                if options.is_incomplete {
                    return Ok(());
                } else {
                    // Received last multipart chunk.

                    // Clear multipart context.
                    // NOTE: Doing it now is very important, otherwise a multipart push of
                    //   an object/fragment containing only ignored Unicode chars or stopwords
                    //   would cause the next request to fail (it has been observed)!
                    let (text, assume_new, timestamp) = self.multipart_push_context.clear();

                    // Proceed with the rest of the code.
                    (text, assume_new, timestamp)
                }
            }

            // Received wrong multipart chunk.
            // NOTE: Because we store a single piece of context, we should
            //   not commit intermediate data.
            Some(ctx) => {
                let expected = match (&ctx.object, &ctx.fragment) {
                    (object, None) => format!("object {object:?}"),
                    (object, Some(fragment)) => format!("fragment {object:?}:{fragment:?}"),
                };
                let ctx_text = &ctx.original_text;

                #[derive(Debug, thiserror::Error)]
                #[error("{0}")]
                struct WrongMultipartChunkReceived(String);

                let error: crate::Error = WrongMultipartChunkReceived(format!(
                    "Last multipart chunk never received for {expected}. \
                    This should not happen, something’s wrong in your code."
                ))
                .attach(fields!(
                    ?object_oid,
                    ?fragment_oid,
                    ctx_text_len = ctx_text.len(),
                    input_len = text.len(),
                    ?ctx_text,
                    input = ?text,
                ))
                .into();

                // Clear multipart context.
                self.multipart_push_context.clear();

                return Err(error);
            }
        };

        // Use “now” as fallback if no timestamp was provided.
        // Note that Sonic uses microsecond precision for timestamps so even on
        // bulk ingestions we shouldn’t get too many conflicts (raw Sonic
        // operations are in the 4–6µs range).
        let timestamp = timestamp.unwrap_or_else(|| std::time::SystemTime::now().into());

        // Store originals.
        {
            let _object_read_guard = self.object_store_pool.lock_read_access();

            let locked_object_store = (self.object_store_pool.acquire(true, collection, None))?
                .context("Object store does not exist, but it should have been created")?;

            // Acquire a read lock to prevent concurrent store erasure.
            let object_store = locked_object_store.read()?;

            let object_repo = object_store.to_repository(bucket);

            let mut batch = WriteBatch::default();

            let meta = FragmentMetadata::new(lang, timestamp);

            // Store original text
            if assume_new {
                object_repo.put_object_original(object_oid, fragment_oid, text, meta, &mut batch);
            } else {
                object_repo.push_object_original(object_oid, fragment_oid, text, meta, &mut batch);
            }

            object_repo.write(batch)?;
        }

        if options.no_index {
            return Ok(());
        }

        let input = preprocessor.preprocess(text, lang);

        let mut terms = Vec::with_capacity(input.tokens().len());

        let mut terms_sorted: IndexMap<StoreTermHash, u8> =
            IndexMap::with_capacity(input.tokens().len());

        for token in input.tokens() {
            match terms_sorted.entry(token.hash()) {
                indexmap::map::Entry::Occupied(mut entry) => {
                    let tf = entry.get_mut();
                    *tf = tf.saturating_add(1);
                }
                indexmap::map::Entry::Vacant(entry) => {
                    terms.push(token.into_normalized());
                    entry.insert_entry(1);
                }
            }
        }

        // Sometimes, a system might try to parse data that ends up containing
        // no valid token (e.g. an empty string, just punctuation or whatever).
        // To avoid writing empty values in RocksDB, let’s just abort early and
        // not lock anything at all.
        if terms_sorted.is_empty() {
            return Ok(());
        }

        // Important: acquire database access read lock, and reference it in context. This \
        //   prevents the database from being erased while using it in this block.
        let _kv_read_guard = self.kv_pool.lock_read_access();
        let _fst_read_guard = self.fst_pool.lock_read_access();

        let locked_kv_store = (self.kv_pool.acquire(true, collection, None))?
            .context("KV store does not exist, but it should have been created")?;
        let locked_fst_store = (self.fst_pool.acquire(collection, bucket, None))?
            .context("FST store does not exist, but it should have been created")?;

        // Acquire read locks to prevent concurrent store erasure.
        // NOTE: Locks must be acquired in the same order in all code paths,
        //   otherwise dead locks could happen.
        let kv_store = locked_kv_store.read()?;
        let fst_store = locked_fst_store.read()?;

        let kv_repo = kv_store.to_repository_read_write(bucket);
        let fst_repo = fst_store.to_repository();

        // Update KV store
        {
            let (object_iid, object_is_new) =
                (kv_repo.get_or_assign_iid(object_oid, assume_new)).context("Error getting IID")?;

            let (fragment_iid, _fragment_is_new) = match fragment_oid {
                Some(fragment_oid) => kv_repo
                    .get_or_assign_fragment_iid(object_oid, object_iid, fragment_oid, assume_new)
                    .map(|(a, b)| (Some(a), Some(b)))
                    .context("Error getting IID")?,
                None => (None, None),
            };

            let mut batch = WriteBatch::default();

            // PERF: Sort terms by hash so they’re already sorted in the
            //   `WriteBatch`. By leveraging `memtable_insert_hint_per_batch`,
            //   we can reduce the skiplist load by ~1/3, and the total
            //   amount of computation per channel by ~14%.
            terms_sorted.sort_unstable_by_key(|term_hash, _| term_hash.to_kv_key_part());

            // Link object to term
            for (term_hash, &tf) in terms_sorted.iter() {
                kv_repo.update_term_to_iid(
                    &mut batch,
                    *term_hash,
                    object_iid,
                    Some(tf),
                    Some(timestamp),
                );
            }

            // Link fragment to term
            if let Some(fragment_iid) = fragment_iid {
                for (term_hash, &tf) in terms_sorted.iter() {
                    kv_repo.update_term_to_fragment_iid(
                        &mut batch,
                        object_iid,
                        *term_hash,
                        fragment_iid,
                        Some(tf),
                        Some(timestamp),
                    );
                }
            }

            // Link terms to object
            if object_is_new {
                kv_repo.set_iid_to_terms(&mut batch, object_iid, terms_sorted.into_keys());
            } else {
                kv_repo.update_iid_to_terms(&mut batch, object_iid, terms_sorted.into_keys());
            }

            kv_repo.write_opt(batch, WriteOptions { is_ordered: true })?;
        };

        // Update FST store
        {
            // Push to FST graph
            fst_repo.push_words(terms.into_iter());
        }

        Ok(())
    }
}
