// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2019, Valerian Saliou <valerian@valeriansaliou.name>
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

use super::types::QuerySearchLimit;
use crate::lexer::preprocessor::PreprocessorOutput;
use crate::store::fst::typo_factor;
use crate::store::{Bucket, StoreItemPart};

impl<'a> super::Executor<'a> {
    #[tracing::instrument(
        level = "info",
        skip_all, fields(?collection, ?bucket, input_len = input.original_text().len()),
    )]
    pub fn suggest(
        &self,
        collection: StoreItemPart,
        bucket: Bucket,
        input: PreprocessorOutput,
        limit: QuerySearchLimit,
    ) -> Result<Option<impl ExactSizeIterator<Item = String> + DoubleEndedIterator>, crate::Error>
    {
        let Some(locked_fst_store) = self.fst_pool.acquire(collection, bucket, None)? else {
            tracing::debug!("FST store does not exist, cannot suggest words.");
            return Ok(None);
        };

        // Acquire a read lock to prevent concurrent store erasure.
        let fst_store = locked_fst_store.read()?;

        let fst_repo = fst_store.to_repository();

        let mut tokens = input.tokens();

        let (Some(token), None) = (tokens.next(), tokens.next()) else {
            return Err(crate::warning!("SUGGEST accepts exactly one token").into());
        };

        let len = token.as_original().len();
        let term = token.into_normalized();
        let max_typo_factor = typo_factor(len, &self.app_conf.search.typo_factor_word_lengths);

        tracing::debug!(word = %term, "Running SUGGEST");

        match fst_repo.suggest_words(term, limit as usize, max_typo_factor) {
            Some(words) => Ok(Some(words.map(|(k, _)| k))),
            None => Ok(None),
        }
    }
}
