//! Test fakes for the LlmClient and LearningStore ports.
//! Gated behind `feature = "test-utils"` so production builds never include them.
//!
//! Activate with:
//! ```toml
//! simulator-domain = { path = "...", features = ["test-utils"] }
//! ```
//! in dev-dependencies.

use crate::learning::{ClearOutcome, LearningEntry, Preference, ScoredPreference};
use crate::ports::learning::LearningStore;
use crate::ports::llm::{
    CategorizedModels, ChatMessage, ChatOptions, ChatStream, EmbeddingVector, LlmClient,
};
use anyhow::{anyhow, Result};
use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Mutex,
};

/// An LlmClient that replays canned responses in order. Each call to
/// `chat_stream` consumes one queued chat response. `embed` returns a
/// deterministic vector derived from the input text (hash-based, so the
/// same text yields the same vector across runs). `list_models` returns
/// a fixed stub unless overridden via `enqueue_list_models`.
pub struct FakeLlmClient {
    chat_queue: Mutex<VecDeque<String>>,
    models_queue: Mutex<VecDeque<Result<CategorizedModels, String>>>,
    embedding_dimension: usize,
}

impl FakeLlmClient {
    pub fn new() -> Self {
        Self {
            chat_queue: Mutex::new(VecDeque::new()),
            models_queue: Mutex::new(VecDeque::new()),
            // Default to the workspace-wide embedding dimension so tests
            // produce vectors of the same size as production. Override via
            // `with_embedding_dimension` for tests that need a non-default
            // size (e.g. exercising adapter fallback paths).
            embedding_dimension: crate::EMBEDDING_DIMENSIONS,
        }
    }

    pub fn with_embedding_dimension(dim: usize) -> Self {
        Self {
            chat_queue: Mutex::new(VecDeque::new()),
            models_queue: Mutex::new(VecDeque::new()),
            embedding_dimension: dim,
        }
    }

    pub fn enqueue_chat(&self, response: impl Into<String>) {
        self.chat_queue.lock().unwrap().push_back(response.into());
    }

    pub fn enqueue_list_models(&self, response: Result<CategorizedModels, String>) {
        self.models_queue.lock().unwrap().push_back(response);
    }
}

impl Default for FakeLlmClient {
    fn default() -> Self {
        Self::new()
    }
}

impl LlmClient for FakeLlmClient {
    fn chat_stream(
        &self,
        _messages: Vec<ChatMessage>,
        _options: ChatOptions,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<ChatStream>> + Send + '_>> {
        let next = self.chat_queue.lock().unwrap().pop_front();
        Box::pin(async move {
            let text = next.ok_or_else(|| anyhow!("FakeLlmClient: chat queue is empty"))?;
            let stream = futures::stream::once(async move { Ok(text) });
            Ok(Box::pin(stream) as ChatStream)
        })
    }

    fn embed(
        &self,
        text: &str,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<EmbeddingVector>> + Send + '_>> {
        // Deterministic pseudo-random vector seeded by FNV-1a hash of the input.
        // Tests only need stability across runs, not "realistic" embeddings.
        let mut hash: u64 = 0xcbf29ce484222325;
        for b in text.bytes() {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
        let dim = self.embedding_dimension;
        Box::pin(async move {
            let mut v = Vec::with_capacity(dim);
            let mut state = hash;
            for _ in 0..dim {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                let bits = (state >> 32) as u32;
                v.push((bits as f32) / (u32::MAX as f32));
            }
            Ok(v)
        })
    }

    fn list_models(
        &self,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<CategorizedModels>> + Send + '_>> {
        let next = self.models_queue.lock().unwrap().pop_front();
        Box::pin(async move {
            match next {
                Some(Ok(models)) => Ok(models),
                Some(Err(msg)) => Err(anyhow!(msg)),
                None => Ok(CategorizedModels {
                    inference: vec!["fake-inference-model".to_string()],
                    embedding: vec!["fake-embedding-model".to_string()],
                }),
            }
        })
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// InMemoryLearningStore
// ─────────────────────────────────────────────────────────────────────────────

/// In-memory LearningStore for tests. All events and preferences live in
/// mutex-guarded Vecs. Similarity search uses brute-force cosine distance.
///
/// Test-only: gated behind the `test-utils` feature.
pub struct InMemoryLearningStore {
    events: Mutex<Vec<(LearningEntry, EmbeddingVector)>>,
    preferences: Mutex<Vec<(Preference, String, EmbeddingVector)>>,
    collection_reopens: AtomicU64,
    failed_embeddings: AtomicU64,
}

impl InMemoryLearningStore {
    pub fn new() -> Self {
        Self {
            events: Mutex::new(Vec::new()),
            preferences: Mutex::new(Vec::new()),
            collection_reopens: AtomicU64::new(0),
            failed_embeddings: AtomicU64::new(0),
        }
    }

    /// Test helper: peek at the stored events without going through the
    /// async trait surface. Useful in assertions.
    pub fn snapshot_events(&self) -> Vec<LearningEntry> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .map(|(e, _)| e.clone())
            .collect()
    }

    /// Test helper: peek at the stored preferences.
    pub fn snapshot_preferences(&self) -> Vec<Preference> {
        self.preferences
            .lock()
            .unwrap()
            .iter()
            .map(|(p, _, _)| p.clone())
            .collect()
    }
}

impl Default for InMemoryLearningStore {
    fn default() -> Self {
        Self::new()
    }
}

impl LearningStore for InMemoryLearningStore {
    fn upsert_event(
        &self,
        entry: LearningEntry,
        embedding: EmbeddingVector,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>> {
        Box::pin(async move {
            let mut events = self.events.lock().unwrap();
            // Idempotency by idempotency_key — replace if exists, else append.
            if let Some(existing) = events
                .iter_mut()
                .find(|(e, _)| e.idempotency_key == entry.idempotency_key)
            {
                *existing = (entry, embedding);
            } else {
                events.push((entry, embedding));
            }
            Ok(())
        })
    }

    fn upsert_preference(
        &self,
        preference: Preference,
        document_text: String,
        embedding: EmbeddingVector,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>> {
        Box::pin(async move {
            let mut prefs = self.preferences.lock().unwrap();
            // Idempotency by match_key.
            if let Some(existing) = prefs
                .iter_mut()
                .find(|(p, _, _)| p.match_key == preference.match_key)
            {
                *existing = (preference, document_text, embedding);
            } else {
                prefs.push((preference, document_text, embedding));
            }
            Ok(())
        })
    }

    fn events_for_match_key(
        &self,
        match_key: &str,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<Vec<LearningEntry>>> + Send + '_>> {
        let match_key = match_key.to_owned();
        Box::pin(async move {
            Ok(self
                .events
                .lock()
                .unwrap()
                .iter()
                .filter(|(e, _)| e.match_key == match_key)
                .map(|(e, _)| e.clone())
                .collect())
        })
    }

    fn preference_for_match_key(
        &self,
        match_key: &str,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<Option<Preference>>> + Send + '_>> {
        let match_key = match_key.to_owned();
        Box::pin(async move {
            Ok(self
                .preferences
                .lock()
                .unwrap()
                .iter()
                .find(|(p, _, _)| p.match_key == match_key)
                .map(|(p, _, _)| p.clone()))
        })
    }

    fn query_preferences(
        &self,
        query_embedding: EmbeddingVector,
        n_candidates: usize,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<Vec<ScoredPreference>>> + Send + '_>> {
        Box::pin(async move {
            let prefs = self.preferences.lock().unwrap();
            let mut scored: Vec<ScoredPreference> = prefs
                .iter()
                .map(|(p, _, vec)| {
                    let sim =
                        crate::scoring::cosine_similarity(vec, &query_embedding) as f32;
                    ScoredPreference {
                        preference: p.clone(),
                        distance: 1.0 - sim,
                    }
                })
                .collect();
            scored.sort_by(|a, b| {
                a.distance
                    .partial_cmp(&b.distance)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            scored.truncate(n_candidates);
            Ok(scored)
        })
    }

    fn list_all_events(
        &self,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<Vec<LearningEntry>>> + Send + '_>> {
        Box::pin(async move {
            Ok(self
                .events
                .lock()
                .unwrap()
                .iter()
                .map(|(e, _)| e.clone())
                .collect())
        })
    }

    fn list_all_preferences(
        &self,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<Vec<Preference>>> + Send + '_>> {
        Box::pin(async move {
            Ok(self
                .preferences
                .lock()
                .unwrap()
                .iter()
                .map(|(p, _, _)| p.clone())
                .collect())
        })
    }

    fn increment_retrieval_count(
        &self,
        match_key: &str,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>> {
        let match_key = match_key.to_owned();
        Box::pin(async move {
            let mut prefs = self.preferences.lock().unwrap();
            if let Some((p, _, _)) = prefs
                .iter_mut()
                .find(|(p, _, _)| p.match_key == match_key)
            {
                p.retrieval_count = p.retrieval_count.saturating_add(1);
            }
            Ok(())
        })
    }

    fn clear_all(
        &self,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<ClearOutcome>> + Send + '_>> {
        Box::pin(async move {
            let mut events = self.events.lock().unwrap();
            let mut prefs = self.preferences.lock().unwrap();
            let events_deleted = events.len() as u64;
            let preferences_deleted = prefs.len() as u64;
            events.clear();
            prefs.clear();
            Ok(ClearOutcome {
                events_deleted,
                preferences_deleted,
            })
        })
    }

    fn rebuild_for_dimension(
        &self,
        _target_dim: usize,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>> {
        // The in-memory store has no fixed-dimension backend; clear instead so
        // tests that exercise the rebuild path observe an emptied store.
        Box::pin(async move {
            self.events.lock().unwrap().clear();
            self.preferences.lock().unwrap().clear();
            Ok(())
        })
    }

    fn collections_alive(
        &self,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>> {
        Box::pin(async { Ok(()) })
    }

    fn collection_reopens_since_start(&self) -> u64 {
        self.collection_reopens.load(Ordering::Relaxed)
    }

    fn failed_embeddings_since_start(&self) -> u64 {
        self.failed_embeddings.load(Ordering::Relaxed)
    }

    fn record_failed_embedding(&self) {
        self.failed_embeddings.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_entry(idempotency_key: &str, match_key: &str) -> LearningEntry {
        LearningEntry {
            process_title: "test".into(),
            field_key: "duration".into(),
            field_label: "Duration".into(),
            ai_value: "5".into(),
            user_value: "10".into(),
            entity_type: "task".into(),
            entity_name: "frob".into(),
            field_kind: "duration".into(),
            match_key: match_key.into(),
            reasoning: String::new(),
            timestamp: "2026-01-01T00:00:00Z".into(),
            idempotency_key: idempotency_key.into(),
            change_kind: "increase".into(),
            change_magnitude: 5.0,
            model_name: String::new(),
            confidence: 0.8,
            version: 2,
        }
    }

    #[tokio::test]
    async fn upsert_and_list_events_roundtrip() {
        let store = InMemoryLearningStore::new();
        let entry = sample_entry("k1", "task::frob/duration");

        store
            .upsert_event(entry.clone(), vec![0.1_f32; 4])
            .await
            .unwrap();

        let events = store.list_all_events().await.unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].idempotency_key, "k1");
    }

    #[tokio::test]
    async fn idempotent_upsert_does_not_duplicate() {
        let store = InMemoryLearningStore::new();
        let entry = sample_entry("k1", "task::frob/duration");

        store
            .upsert_event(entry.clone(), vec![0.1_f32; 4])
            .await
            .unwrap();
        // Second upsert with same idempotency_key must replace, not append.
        store
            .upsert_event(entry, vec![0.2_f32; 4])
            .await
            .unwrap();

        let events = store.list_all_events().await.unwrap();
        assert_eq!(events.len(), 1, "duplicate idempotency_key should not be stored twice");
    }

    #[tokio::test]
    async fn clear_all_returns_counts() {
        let store = InMemoryLearningStore::new();

        store
            .upsert_event(sample_entry("k1", "mk1"), vec![0.1_f32; 4])
            .await
            .unwrap();
        store
            .upsert_event(sample_entry("k2", "mk2"), vec![0.2_f32; 4])
            .await
            .unwrap();

        let outcome = store.clear_all().await.unwrap();
        assert_eq!(outcome.events_deleted, 2);
        assert_eq!(outcome.preferences_deleted, 0);

        let remaining = store.list_all_events().await.unwrap();
        assert!(remaining.is_empty());
    }
}
