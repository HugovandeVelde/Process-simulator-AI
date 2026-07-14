//! LearningStore port — persistent storage for learning events and aggregated
//! preferences.
//!
//! **Graceful absence:** AppState holds `Option<Arc<dyn LearningStore>>`.
//! Callers must handle `None` (return 503 / empty preamble). There is no
//! no-op LearningStore impl on purpose — explicit `Option` handling is what
//! makes the degradation visible.
//!
//! **Embedding ownership:** the caller produces embeddings (via the
//! `LlmClient` port) and passes them in. The store does not embed; it only
//! persists vectors that were computed elsewhere. This is what keeps the
//! adapters acyclic — `simulator-adapters-learning` never depends on
//! `simulator-adapters-llm`.

use anyhow::Result;
use std::pin::Pin;

use super::llm::EmbeddingVector;
use crate::learning::{ClearOutcome, LearningEntry, Preference, ScoredPreference};

pub trait LearningStore: Send + Sync {
    fn upsert_event(
        &self,
        entry: LearningEntry,
        embedding: EmbeddingVector,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>>;

    fn upsert_preference(
        &self,
        preference: Preference,
        document_text: String,
        embedding: EmbeddingVector,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>>;

    fn events_for_match_key(
        &self,
        match_key: &str,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<Vec<LearningEntry>>> + Send + '_>>;

    fn preference_for_match_key(
        &self,
        match_key: &str,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<Option<Preference>>> + Send + '_>>;

    fn query_preferences(
        &self,
        query_embedding: EmbeddingVector,
        n_candidates: usize,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<Vec<ScoredPreference>>> + Send + '_>>;

    fn list_all_events(
        &self,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<Vec<LearningEntry>>> + Send + '_>>;

    fn list_all_preferences(
        &self,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<Vec<Preference>>> + Send + '_>>;

    fn increment_retrieval_count(
        &self,
        match_key: &str,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>>;

    fn clear_all(
        &self,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<ClearOutcome>> + Send + '_>>;

    /// Destructively recreate the backing collections at `target_dim`.
    ///
    /// Changing the embedding dimension invalidates every stored vector (a
    /// collection's vector dimension is fixed once populated), so the only
    /// correct response is to drop and recreate the collections empty. Callers
    /// invoke this after updating the runtime embedding dimension. Stores with
    /// no fixed-dimension backend (e.g. the in-memory test store) implement
    /// this as a no-op.
    fn rebuild_for_dimension(
        &self,
        target_dim: usize,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>>;

    /// Live probe: returns Ok if both events and preferences collections
    /// respond within the adapter's configured timeout.
    fn collections_alive(
        &self,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>>;

    /// Counter: how many times cached collection handles have been reopened
    /// after detection of an external drop. Surfaced via `/api/chroma/status`.
    fn collection_reopens_since_start(&self) -> u64;

    /// Counter: how many embedding upserts failed (non-fatal).
    fn failed_embeddings_since_start(&self) -> u64;

    /// Increment the failed-embedding counter (paired with
    /// `failed_embeddings_since_start`). Synchronous because it just touches
    /// an atomic; called from inside async fns without await.
    fn record_failed_embedding(&self);
}
