//! ChromaDB-backed learning store.
//!
//! Responsibilities:
//!
//! - Connection + collection setup at startup (with graceful degradation).
//! - A typed record layer for raw learning events and aggregated preference
//!   records. The schema is defined by the record types and CRUD operations in
//!   this module so contributors can inspect and update it in-repo.
//! - Low-level CRUD operations that the web layer and migration CLI use.
//!
//! The store is model-versioned: collection names include a sanitized
//! embedding-model suffix. Changing `embedding_model` in config creates new
//! collections at next startup; old collections remain untouched.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

use anyhow::{anyhow, Result};
use chroma::{
    client::ChromaHttpClientError,
    types::{Include, IncludeList, Metadata, MetadataValue, UpdateMetadata, UpdateMetadataValue},
    ChromaCollection, ChromaHttpClient, ChromaHttpClientOptions,
};
use tokio::sync::RwLock;

use simulator_domain::learning::LearningEntry;
use simulator_domain::ports::llm::LlmClient;

/// Re-export of the workspace-wide embedding dimension. Defined in
/// `simulator_domain` so adapters, app config, and Chroma schema all read
/// the same single source of truth.
pub use simulator_domain::EMBEDDING_DIMENSIONS;

// Backward-compat aliases — chroma_store methods still reference these names.
// Task 4.4 rewrites the signatures to use the domain names directly and
// removes these aliases.
pub type ChromaPreferenceRecord = simulator_domain::learning::Preference;
pub type PreferenceScope = simulator_domain::learning::PreferenceScope;

pub const DEFAULT_TENANT: &str = "default_tenant";
pub const DEFAULT_DATABASE: &str = "default_database";

/// Threshold above which `variance_score` triggers a prompt annotation.
pub const VARIANCE_ANNOTATION_THRESHOLD: f64 = 0.3;

// ─────────────────────────────────────────────────────────────────────────────
// Config snapshot (adapter-private view of what chromadb.rs needs from Config)
// ─────────────────────────────────────────────────────────────────────────────

/// Snapshot of the Chroma-relevant configuration this adapter needs.
/// Built by app/main.rs from the full Config at startup.
#[derive(Debug, Clone)]
pub struct ChromaConfigSnapshot {
    pub url: String,
    pub embedding_model: Option<String>,
    pub events_collection: String,
    pub preferences_collection: String,
    /// Vector dimension the collections are created with. Must match the
    /// dimension embeddings are truncated to (`Config.embedding_dim`).
    pub embedding_dim: usize,
}

// ─────────────────────────────────────────────────────────────────────────────
// Store handle
// ─────────────────────────────────────────────────────────────────────────────

/// Handle to the active Chroma learning store. Holds cached collection handles
/// for the configured embedding model, plus the client so a handle can be
/// reopened on NotFound (see `retry_events` / `retry_preferences`).
pub struct ChromaStore {
    events: RwLock<ChromaCollection>,
    preferences: RwLock<ChromaCollection>,
    client: ChromaHttpClient,
    pub events_collection_name: String,
    pub preferences_collection_name: String,
    pub embedding_model: String,
    /// Current target vector dimension. Stamped into collection metadata on
    /// (re)open. Updated by `rebuild_for_dimension` after a runtime change.
    pub embedding_dim: Arc<AtomicUsize>,
    pub failed_embeddings: Arc<AtomicU64>,
    pub collection_reopens: Arc<AtomicU64>,
}

impl ChromaStore {
    /// Increment the failed-embedding counter.
    pub fn record_failed_embedding(&self) {
        self.failed_embeddings.fetch_add(1, Ordering::Relaxed);
    }

    /// Current number of embedding upserts that failed since startup.
    /// Surfaced via `/api/chroma/status` and the `LearningStore` trait.
    pub fn failed_embeddings_since_start(&self) -> u64 {
        self.failed_embeddings.load(Ordering::Relaxed)
    }

    /// Current number of times a collection handle has been reopened because
    /// of an external collection drop. Surfaced via `/api/chroma/status`.
    pub fn collection_reopens_since_start(&self) -> u64 {
        self.collection_reopens.load(Ordering::Relaxed)
    }

    /// Clone the current events-collection handle. `ChromaCollection` is a
    /// `Clone` handle type, so this is cheap (no network work).
    async fn events_handle(&self) -> ChromaCollection {
        self.events.read().await.clone()
    }

    /// Clone the current preferences-collection handle.
    async fn preferences_handle(&self) -> ChromaCollection {
        self.preferences.read().await.clone()
    }

    /// Reopen the events collection by name via `get_or_create_collection`.
    /// Called when a CRUD op fails with NotFound because the collection was
    /// dropped externally (e.g. admin script or Chroma V2 DELETE). Increments
    /// `collection_reopens` for ops visibility.
    async fn reopen_events(&self) -> Result<()> {
        self.collection_reopens.fetch_add(1, Ordering::Relaxed);
        let dim = self.embedding_dim.load(Ordering::Relaxed);
        let fresh = self
            .client
            .get_or_create_collection(
                &self.events_collection_name,
                None,
                Some(collection_metadata(&self.embedding_model, dim)),
            )
            .await
            .map_err(|e| anyhow!("reopen events collection failed: {e}"))?;
        *self.events.write().await = fresh;
        Ok(())
    }

    /// Reopen the preferences collection by name. Mirror of `reopen_events`.
    async fn reopen_preferences(&self) -> Result<()> {
        self.collection_reopens.fetch_add(1, Ordering::Relaxed);
        let dim = self.embedding_dim.load(Ordering::Relaxed);
        let fresh = self
            .client
            .get_or_create_collection(
                &self.preferences_collection_name,
                None,
                Some(collection_metadata(&self.embedding_model, dim)),
            )
            .await
            .map_err(|e| anyhow!("reopen preferences collection failed: {e}"))?;
        *self.preferences.write().await = fresh;
        Ok(())
    }

    /// Destructively recreate both collections at `target_dim`.
    ///
    /// A Chroma collection's vector dimension is fixed once it holds vectors, so
    /// `delete_collection` + recreate is the only reliable way to change it.
    /// All stored events and preferences are dropped. Updates the cached
    /// dimension so subsequent reopens stamp the new value. On any failure the
    /// store is left pointing at whatever handles were last successfully opened.
    pub async fn rebuild_collections(&self, target_dim: usize) -> Result<()> {
        // Drop both collections. A NotFound here is benign (already gone), so
        // only non-404 errors abort.
        for name in [&self.events_collection_name, &self.preferences_collection_name] {
            if let Err(e) = self.client.delete_collection(name).await {
                if !is_collection_not_found(&e) {
                    return Err(anyhow!("delete collection '{name}' failed: {e}"));
                }
            }
        }

        // Recreate both empty at the new dimension and swap the cached handles.
        let fresh_events = self
            .client
            .get_or_create_collection(
                &self.events_collection_name,
                None,
                Some(collection_metadata(&self.embedding_model, target_dim)),
            )
            .await
            .map_err(|e| anyhow!("recreate events collection failed: {e}"))?;
        let fresh_preferences = self
            .client
            .get_or_create_collection(
                &self.preferences_collection_name,
                None,
                Some(collection_metadata(&self.embedding_model, target_dim)),
            )
            .await
            .map_err(|e| anyhow!("recreate preferences collection failed: {e}"))?;

        *self.events.write().await = fresh_events;
        *self.preferences.write().await = fresh_preferences;
        self.embedding_dim.store(target_dim, Ordering::Relaxed);
        self.collection_reopens.fetch_add(2, Ordering::Relaxed);
        Ok(())
    }

    /// Execute `op` against the events handle. If it fails with NotFound,
    /// reopen the collection once and retry. Any other error is propagated.
    async fn retry_events<F, Fut, T>(&self, op: F) -> Result<T>
    where
        F: Fn(ChromaCollection) -> Fut,
        Fut: std::future::Future<Output = std::result::Result<T, ChromaHttpClientError>>,
    {
        let handle = self.events_handle().await;
        match op(handle).await {
            Ok(v) => Ok(v),
            Err(e) if is_collection_not_found(&e) => {
                self.reopen_events().await?;
                let handle = self.events_handle().await;
                op(handle).await.map_err(anyhow::Error::from)
            }
            Err(e) => Err(anyhow::Error::from(e)),
        }
    }

    /// Execute `op` against the preferences handle. Same retry-on-NotFound
    /// shape as `retry_events`.
    async fn retry_preferences<F, Fut, T>(&self, op: F) -> Result<T>
    where
        F: Fn(ChromaCollection) -> Fut,
        Fut: std::future::Future<Output = std::result::Result<T, ChromaHttpClientError>>,
    {
        let handle = self.preferences_handle().await;
        match op(handle).await {
            Ok(v) => Ok(v),
            Err(e) if is_collection_not_found(&e) => {
                self.reopen_preferences().await?;
                let handle = self.preferences_handle().await;
                op(handle).await.map_err(anyhow::Error::from)
            }
            Err(e) => Err(anyhow::Error::from(e)),
        }
    }

    /// Live reachability probe for both collections. Runs a cheap `count()`
    /// against each; returns Err on the first failure. Used by
    /// `/api/chroma/status` to report actual readiness instead of relying on
    /// the cached startup `SetupOutcome.collections_ready`.
    pub async fn collections_alive(&self) -> Result<()> {
        self.events_handle()
            .await
            .count()
            .await
            .map_err(|e| anyhow!("events collection probe failed: {e}"))?;
        self.preferences_handle()
            .await
            .count()
            .await
            .map_err(|e| anyhow!("preferences collection probe failed: {e}"))?;
        Ok(())
    }
}

/// Is this error a 404 NotFound from the Chroma API? Used to decide whether
/// to reopen a collection handle and retry.
fn is_collection_not_found(err: &ChromaHttpClientError) -> bool {
    match err {
        ChromaHttpClientError::ApiError(_, status) => status.as_u16() == 404,
        _ => false,
    }
}

/// Result of the connection-and-setup phase. All fields are surfaced through
/// `/api/chroma/status` so operators can see degraded state without tailing
/// the server log.
#[derive(Debug, Clone)]
pub struct SetupOutcome {
    pub chroma_url: String,
    pub tenant: String,
    pub database: String,
    pub embedding_model: Option<String>,
    pub embedding_native_dim: Option<usize>,
    pub embedding_target_dim: usize,
    pub events_collection: Option<String>,
    pub preferences_collection: Option<String>,
    pub heartbeat_ok: bool,
    pub embedding_probe_ok: bool,
    pub diagnostics_probe_ok: bool,
    pub collections_ready: bool,
    pub notes: Vec<String>,
}

impl SetupOutcome {
    fn new(config: &ChromaConfigSnapshot) -> Self {
        SetupOutcome {
            chroma_url: config.url.clone(),
            tenant: DEFAULT_TENANT.to_string(),
            database: DEFAULT_DATABASE.to_string(),
            embedding_model: config.embedding_model.clone(),
            embedding_native_dim: None,
            embedding_target_dim: config.embedding_dim,
            events_collection: Some(config.events_collection.clone())
                .filter(|s| !s.is_empty()),
            preferences_collection: Some(config.preferences_collection.clone())
                .filter(|s| !s.is_empty()),
            heartbeat_ok: false,
            embedding_probe_ok: false,
            diagnostics_probe_ok: false,
            collections_ready: false,
            notes: Vec::new(),
        }
    }
}

/// Connect to ChromaDB, run the embedding and diagnostics probes, and open
/// (or create) the versioned collections. Returns the store alongside an
/// outcome report even if setup is partially degraded.
pub async fn setup(
    config: &ChromaConfigSnapshot,
    llm: &dyn LlmClient,
) -> (Option<Arc<ChromaStore>>, SetupOutcome) {
    let mut outcome = SetupOutcome::new(config);

    let endpoint = match config.url.parse() {
        Ok(url) => url,
        Err(e) => {
            outcome
                .notes
                .push(format!("invalid chroma_url '{}': {e}", config.url));
            return (None, outcome);
        }
    };

    let options = ChromaHttpClientOptions {
        endpoint,
        tenant_id: Some(DEFAULT_TENANT.to_string()),
        database_name: Some(DEFAULT_DATABASE.to_string()),
        ..Default::default()
    };
    let client = ChromaHttpClient::new(options);

    if let Err(e) = client.heartbeat().await {
        outcome
            .notes
            .push(format!("chroma heartbeat failed: {e}"));
        return (None, outcome);
    }
    outcome.heartbeat_ok = true;

    let Some(embedding_model) = config.embedding_model.clone() else {
        outcome
            .notes
            .push("no embedding_model configured — Chroma learning store disabled".to_string());
        return (None, outcome);
    };

    match llm.embed("embedding startup probe").await {
        Ok(probe_vec) => {
            outcome.embedding_probe_ok = true;
            outcome.embedding_native_dim = Some(probe_vec.len());
            outcome.notes.push(format!(
                "embedding probe ok: {} → {} dims",
                embedding_model,
                probe_vec.len(),
            ));
        }
        Err(e) => {
            outcome.notes.push(format!(
                "embedding probe failed for model '{embedding_model}': {e}"
            ));
            return (None, outcome);
        }
    }

    let events_name = config.events_collection.clone();
    let preferences_name = config.preferences_collection.clone();

    if events_name.is_empty() || preferences_name.is_empty() {
        outcome
            .notes
            .push("collection names are empty — cannot open collections".to_string());
        return (None, outcome);
    }

    let embedding_dim = config.embedding_dim;

    let events = match client
        .get_or_create_collection(
            &events_name,
            None,
            Some(collection_metadata(&embedding_model, embedding_dim)),
        )
        .await
    {
        Ok(c) => c,
        Err(e) => {
            outcome.notes.push(format!(
                "failed to open events collection '{events_name}': {e}"
            ));
            return (None, outcome);
        }
    };

    let preferences = match client
        .get_or_create_collection(
            &preferences_name,
            None,
            Some(collection_metadata(&embedding_model, embedding_dim)),
        )
        .await
    {
        Ok(c) => c,
        Err(e) => {
            outcome.notes.push(format!(
                "failed to open preferences collection '{preferences_name}': {e}"
            ));
            return (None, outcome);
        }
    };

    outcome.collections_ready = true;

    let store = Arc::new(ChromaStore {
        events: RwLock::new(events),
        preferences: RwLock::new(preferences),
        client: client.clone(),
        events_collection_name: events_name.clone(),
        preferences_collection_name: preferences_name.clone(),
        embedding_model,
        embedding_dim: Arc::new(AtomicUsize::new(embedding_dim)),
        failed_embeddings: Arc::new(AtomicU64::new(0)),
        collection_reopens: Arc::new(AtomicU64::new(0)),
    });

    outcome.diagnostics_probe_ok = match run_diagnostics_probe(&store, llm).await {
        Ok(()) => true,
        Err(e) => {
            outcome
                .notes
                .push(format!("chroma diagnostics probe failed: {e}"));
            false
        }
    };

    (Some(store), outcome)
}

fn collection_metadata(embedding_model: &str, embedding_dim: usize) -> Metadata {
    let mut meta: Metadata = HashMap::new();
    meta.insert(
        "embedding_model".to_string(),
        MetadataValue::Str(embedding_model.to_string()),
    );
    meta.insert(
        "embedding_dimensions".to_string(),
        MetadataValue::Int(embedding_dim as i64),
    );
    meta.insert(
        "schema_version".to_string(),
        MetadataValue::Int(1),
    );
    meta
}

async fn run_diagnostics_probe(store: &ChromaStore, llm: &dyn LlmClient) -> Result<()> {
    let probe_id = format!("diagnostics-probe-{}", uuid::Uuid::new_v4());
    let probe_vec = llm
        .embed("chroma diagnostics probe")
        .await
        .map_err(|e| anyhow!("diagnostics embedding failed: {e}"))?;

    let mut meta: UpdateMetadata = HashMap::new();
    meta.insert(
        "record_type".to_string(),
        UpdateMetadataValue::Str("diagnostics_probe".to_string()),
    );

    let handle = store.events_handle().await;
    handle
        .upsert(
            vec![probe_id.clone()],
            vec![probe_vec.clone()],
            Some(vec![Some("diagnostics probe".to_string())]),
            None,
            Some(vec![Some(meta)]),
        )
        .await
        .map_err(|e| anyhow!("diagnostics upsert failed: {e}"))?;

    let _ = handle
        .query(
            vec![probe_vec],
            Some(1),
            None,
            None,
            Some(IncludeList(vec![Include::Distance])),
        )
        .await
        .map_err(|e| anyhow!("diagnostics query failed: {e}"))?;

    handle
        .delete(Some(vec![probe_id]), None, None)
        .await
        .map_err(|e| anyhow!("diagnostics delete failed: {e}"))?;

    Ok(())
}

// ─────────────────────────────────────────────────────────────────────────────
// Record shapes
// ─────────────────────────────────────────────────────────────────────────────

/// Raw learning-event record as it is stored in the events collection.
#[derive(Debug, Clone)]
pub struct ChromaEventRecord {
    pub event_id: String,
    pub process_title: String,
    pub field_key: String,
    pub field_label: String,
    pub entity_type: String,
    pub entity_name: String,
    pub field_kind: String,
    pub match_key: String,
    pub ai_value: String,
    pub user_value: String,
    pub change_kind: String,
    pub change_magnitude: f64,
    pub model_name: String,
    pub confidence: f64,
    pub timestamp: String,
    pub idempotency_key: String,
    pub reasoning: String,
}

impl ChromaEventRecord {
    pub fn from_learning_entry(entry: &LearningEntry) -> Self {
        ChromaEventRecord {
            event_id: if entry.idempotency_key.is_empty() {
                derive_legacy_event_id(entry)
            } else {
                entry.idempotency_key.clone()
            },
            process_title: entry.process_title.clone(),
            field_key: entry.field_key.clone(),
            field_label: entry.field_label.clone(),
            entity_type: entry.entity_type.clone(),
            entity_name: entry.entity_name.clone(),
            field_kind: entry.field_kind.clone(),
            match_key: entry.match_key.clone(),
            ai_value: entry.ai_value.clone(),
            user_value: entry.user_value.clone(),
            change_kind: entry.change_kind.clone(),
            change_magnitude: entry.change_magnitude,
            model_name: entry.model_name.clone(),
            confidence: entry.effective_confidence(),
            timestamp: entry.timestamp.clone(),
            idempotency_key: entry.idempotency_key.clone(),
            reasoning: entry.reasoning.clone(),
        }
    }

    fn event_document(&self) -> String {
        format!(
            "Learning event: process '{}', slot '{}', entity '{}', AI suggested '{}' → user set '{}'",
            self.process_title, self.field_kind, self.entity_name, self.ai_value, self.user_value
        )
    }

    fn event_metadata(&self) -> UpdateMetadata {
        let mut meta: UpdateMetadata = HashMap::new();
        meta.insert(
            "record_type".into(),
            UpdateMetadataValue::Str("event".into()),
        );
        meta.insert(
            "process_title".into(),
            UpdateMetadataValue::Str(self.process_title.clone()),
        );
        meta.insert(
            "match_key".into(),
            UpdateMetadataValue::Str(self.match_key.clone()),
        );
        meta.insert(
            "entity_type".into(),
            UpdateMetadataValue::Str(self.entity_type.clone()),
        );
        meta.insert(
            "entity_name".into(),
            UpdateMetadataValue::Str(self.entity_name.clone()),
        );
        meta.insert(
            "field_kind".into(),
            UpdateMetadataValue::Str(self.field_kind.clone()),
        );
        meta.insert(
            "field_key".into(),
            UpdateMetadataValue::Str(self.field_key.clone()),
        );
        meta.insert(
            "ai_value".into(),
            UpdateMetadataValue::Str(self.ai_value.clone()),
        );
        meta.insert(
            "user_value".into(),
            UpdateMetadataValue::Str(self.user_value.clone()),
        );
        meta.insert(
            "change_kind".into(),
            UpdateMetadataValue::Str(self.change_kind.clone()),
        );
        meta.insert(
            "change_magnitude".into(),
            UpdateMetadataValue::Float(self.change_magnitude),
        );
        meta.insert(
            "confidence".into(),
            UpdateMetadataValue::Float(self.confidence),
        );
        meta.insert(
            "timestamp".into(),
            UpdateMetadataValue::Str(self.timestamp.clone()),
        );
        meta.insert(
            "idempotency_key".into(),
            UpdateMetadataValue::Str(self.idempotency_key.clone()),
        );
        meta.insert(
            "model_name".into(),
            UpdateMetadataValue::Str(self.model_name.clone()),
        );
        meta.insert(
            "field_label".into(),
            UpdateMetadataValue::Str(self.field_label.clone()),
        );
        if !self.reasoning.is_empty() {
            meta.insert(
                "reasoning".into(),
                UpdateMetadataValue::Str(self.reasoning.clone()),
            );
        }
        meta
    }
}

fn preference_metadata(p: &ChromaPreferenceRecord) -> UpdateMetadata {
    let mut meta: UpdateMetadata = HashMap::new();
    meta.insert(
        "record_type".into(),
        UpdateMetadataValue::Str("preference".into()),
    );
    meta.insert(
        "match_key".into(),
        UpdateMetadataValue::Str(p.match_key.clone()),
    );
    meta.insert(
        "process_title".into(),
        UpdateMetadataValue::Str(p.process_title.clone()),
    );
    meta.insert(
        "entity_type".into(),
        UpdateMetadataValue::Str(p.entity_type.clone()),
    );
    meta.insert(
        "entity_name".into(),
        UpdateMetadataValue::Str(p.entity_name.clone()),
    );
    meta.insert(
        "field_kind".into(),
        UpdateMetadataValue::Str(p.field_kind.clone()),
    );
    meta.insert(
        "preferred_value".into(),
        UpdateMetadataValue::Str(p.preferred_value.clone()),
    );
    meta.insert(
        "correction_count".into(),
        UpdateMetadataValue::Int(p.correction_count as i64),
    );
    meta.insert(
        "retrieval_count".into(),
        UpdateMetadataValue::Int(p.retrieval_count as i64),
    );
    meta.insert(
        "avg_confidence".into(),
        UpdateMetadataValue::Float(p.avg_confidence),
    );
    meta.insert(
        "variance_score".into(),
        UpdateMetadataValue::Float(p.variance_score),
    );
    meta.insert(
        "scope".into(),
        UpdateMetadataValue::Str(p.scope.as_str().to_string()),
    );
    meta.insert(
        "scope_confidence".into(),
        UpdateMetadataValue::Float(p.scope_confidence),
    );
    meta.insert(
        "source_process_titles_json".into(),
        UpdateMetadataValue::Str(
            serde_json::to_string(&p.source_process_titles).unwrap_or_else(|_| "[]".into()),
        ),
    );
    meta.insert(
        "source_process_titles_text".into(),
        UpdateMetadataValue::Str(p.source_process_titles.join(" | ")),
    );
    meta.insert(
        "last_seen_at".into(),
        UpdateMetadataValue::Str(p.last_seen_at.clone()),
    );
    meta
}

/// Derive a stable event ID for a legacy entry that has no `idempotency_key`.
pub fn derive_legacy_event_id(entry: &LearningEntry) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(entry.process_title.as_bytes());
    hasher.update(b"|");
    hasher.update(entry.field_key.as_bytes());
    hasher.update(b"|");
    hasher.update(entry.ai_value.as_bytes());
    hasher.update(b"|");
    hasher.update(entry.user_value.as_bytes());
    hasher.update(b"|");
    hasher.update(entry.timestamp.as_bytes());
    hasher.update(b"|");
    hasher.update(entry.model_name.as_bytes());
    let digest = hasher.finalize();
    format!("legacy-{:x}", digest)
}

/// Inverse of `ChromaEventRecord::from_learning_entry`.
///
/// Maps an adapter-private `ChromaEventRecord` back to a `LearningEntry` for
/// the `LearningStore` trait methods that return `Vec<LearningEntry>`. Fields
/// that exist on `ChromaEventRecord` but not on `LearningEntry` (e.g.
/// `event_id`) are dropped. `confidence` round-trips to the stored value
/// rather than being re-derived, so repeated store→domain→store cycles are
/// stable.
pub(crate) fn entry_from_chroma(r: &ChromaEventRecord) -> LearningEntry {
    LearningEntry {
        process_title: r.process_title.clone(),
        field_key: r.field_key.clone(),
        field_label: r.field_label.clone(),
        ai_value: r.ai_value.clone(),
        user_value: r.user_value.clone(),
        entity_type: r.entity_type.clone(),
        entity_name: r.entity_name.clone(),
        field_kind: r.field_kind.clone(),
        match_key: r.match_key.clone(),
        reasoning: r.reasoning.clone(),
        timestamp: r.timestamp.clone(),
        idempotency_key: r.idempotency_key.clone(),
        change_kind: r.change_kind.clone(),
        change_magnitude: r.change_magnitude,
        model_name: r.model_name.clone(),
        confidence: r.confidence,
        version: 2,
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// CRUD helpers
// ─────────────────────────────────────────────────────────────────────────────

impl ChromaStore {
    /// Upsert a raw event record. The provided embedding is used as-is.
    pub async fn upsert_event(
        &self,
        event: &ChromaEventRecord,
        embedding: Vec<f32>,
    ) -> Result<()> {
        let event_id = event.event_id.clone();
        let document = event.event_document();
        let metadata = event.event_metadata();
        self.retry_events(|handle| {
            let event_id = event_id.clone();
            let document = document.clone();
            let metadata = metadata.clone();
            let embedding = embedding.clone();
            async move {
                handle
                    .upsert(
                        vec![event_id],
                        vec![embedding],
                        Some(vec![Some(document)]),
                        None,
                        Some(vec![Some(metadata)]),
                    )
                    .await
                    .map(|_| ())
            }
        })
        .await
        .map_err(|e| anyhow!("events upsert failed: {e}"))
    }

    /// Upsert an aggregated preference record. The caller supplies the
    /// embedding computed from the preference card text.
    pub async fn upsert_preference(
        &self,
        preference: &ChromaPreferenceRecord,
        document_text: &str,
        embedding: Vec<f32>,
    ) -> Result<()> {
        let match_key = preference.match_key.clone();
        let document = document_text.to_string();
        let metadata = preference_metadata(preference);
        self.retry_preferences(|handle| {
            let match_key = match_key.clone();
            let document = document.clone();
            let metadata = metadata.clone();
            let embedding = embedding.clone();
            async move {
                handle
                    .upsert(
                        vec![match_key],
                        vec![embedding],
                        Some(vec![Some(document)]),
                        None,
                        Some(vec![Some(metadata)]),
                    )
                    .await
                    .map(|_| ())
            }
        })
        .await
        .map_err(|e| anyhow!("preferences upsert failed: {e}"))
    }

    /// Fetch all raw events with the given `match_key`. Used for variance
    /// scoring and scope inference when rebuilding a preference record.
    pub async fn events_for_match_key(&self, match_key: &str) -> Result<Vec<ChromaEventRecord>> {
        use chroma::types::Key;
        let match_key = match_key.to_string();
        let response = self
            .retry_events(|handle| {
                let match_key = match_key.clone();
                async move {
                    let where_expr = Key::field("match_key").eq(match_key.as_str());
                    let include = IncludeList(vec![Include::Metadata, Include::Document]);
                    handle
                        .get(None, Some(where_expr), None, None, Some(include))
                        .await
                }
            })
            .await
            .map_err(|e| anyhow!("events get by match_key failed: {e}"))?;
        Ok(build_event_records(&response))
    }

    /// Fetch the current preference record for a `match_key`, if present.
    pub async fn preference_for_match_key(
        &self,
        match_key: &str,
    ) -> Result<Option<ChromaPreferenceRecord>> {
        let match_key = match_key.to_string();
        let response = self
            .retry_preferences(|handle| {
                let match_key = match_key.clone();
                async move {
                    let include = IncludeList(vec![Include::Metadata]);
                    handle
                        .get(Some(vec![match_key]), None, None, None, Some(include))
                        .await
                }
            })
            .await
            .map_err(|e| anyhow!("preferences get by id failed: {e}"))?;
        Ok(first_preference_from_get(&response))
    }

    /// Nearest-neighbour preference query. Returns `(record, distance)` pairs,
    /// unfiltered by scope. Callers apply the scope/process-title filter in
    /// Rust after retrieval (Chroma array filtering cannot be trusted for
    /// source-title membership as noted in the plan).
    pub async fn query_preferences(
        &self,
        query_embedding: Vec<f32>,
        n_candidates: usize,
    ) -> Result<Vec<(ChromaPreferenceRecord, f32)>> {
        let response = self
            .retry_preferences(|handle| {
                let query_embedding = query_embedding.clone();
                async move {
                    let include = IncludeList(vec![
                        Include::Metadata,
                        Include::Distance,
                        Include::Document,
                    ]);
                    handle
                        .query(
                            vec![query_embedding],
                            Some(n_candidates as u32),
                            None,
                            None,
                            Some(include),
                        )
                        .await
                }
            })
            .await
            .map_err(|e| anyhow!("preferences query failed: {e}"))?;
        Ok(build_query_hits(&response))
    }

    /// Fetch every preference record in the collection. Used only for the
    /// retrieval parity report and manual inspection; callers should prefer
    /// `query_preferences` for normal retrieval.
    pub async fn list_all_preferences(&self) -> Result<Vec<ChromaPreferenceRecord>> {
        let response = self
            .retry_preferences(|handle| async move {
                let include = IncludeList(vec![Include::Metadata]);
                handle.get(None, None, None, None, Some(include)).await
            })
            .await
            .map_err(|e| anyhow!("preferences list failed: {e}"))?;
        Ok(build_preference_records(&response))
    }

    /// Fetch every raw event. Used by `--export-learnings`.
    pub async fn list_all_events(&self) -> Result<Vec<ChromaEventRecord>> {
        let response = self
            .retry_events(|handle| async move {
                let include = IncludeList(vec![Include::Metadata, Include::Document]);
                handle.get(None, None, None, None, Some(include)).await
            })
            .await
            .map_err(|e| anyhow!("events list failed: {e}"))?;
        Ok(build_event_records(&response))
    }

    /// Best-effort bump of `retrieval_count` on a preference record.
    /// Implemented as read-current, write `current + 1` via UpdateMetadata —
    /// Chroma has no atomic-increment primitive, so two concurrent calls
    /// that both read the same value will both write the same `+1` and one
    /// update is lost. This is acceptable because the counter is
    /// analytics-only (used for scoring, not correctness) and is always
    /// called fire-and-forget from `build_chroma_preamble` in web.rs.
    pub async fn increment_retrieval_count(&self, match_key: &str) -> Result<()> {
        let current = self.preference_for_match_key(match_key).await?;
        let next = current.map_or(1, |p| p.retrieval_count.saturating_add(1));
        let match_key = match_key.to_string();
        self.retry_preferences(|handle| {
            let match_key = match_key.clone();
            async move {
                let mut meta: UpdateMetadata = HashMap::new();
                meta.insert(
                    "retrieval_count".into(),
                    UpdateMetadataValue::Int(next as i64),
                );
                handle
                    .update(
                        vec![match_key],
                        None,
                        None,
                        None,
                        Some(vec![Some(meta)]),
                    )
                    .await
                    .map(|_| ())
            }
        })
        .await
        .map_err(|e| anyhow!("retrieval_count update failed: {e}"))
    }

    /// Delete every record in both collections. Two-phase per collection:
    /// fetch all IDs (no embeddings/metadata), then delete by ID list. An
    /// empty collection is a no-op. Returns the counts that were removed.
    /// Both phases use the retry-on-NotFound wrappers so a mid-operation
    /// external collection drop is self-healed rather than user-visible.
    pub async fn clear_all(&self) -> Result<ClearOutcome> {
        let events_ids = self
            .retry_events(|handle| async move {
                handle
                    .get(None, None, None, None, Some(IncludeList(vec![])))
                    .await
            })
            .await
            .map_err(|e| anyhow!("events list-ids failed: {e}"))?
            .ids;
        let events_deleted: u64 = if events_ids.is_empty() {
            0
        } else {
            let count = events_ids.len() as u64;
            self.retry_events(|handle| {
                let ids = events_ids.clone();
                async move { handle.delete(Some(ids), None, None).await }
            })
            .await
            .map_err(|e| anyhow!("events delete-all failed: {e}"))?;
            count
        };

        let preferences_ids = self
            .retry_preferences(|handle| async move {
                handle
                    .get(None, None, None, None, Some(IncludeList(vec![])))
                    .await
            })
            .await
            .map_err(|e| anyhow!("preferences list-ids failed: {e}"))?
            .ids;
        let preferences_deleted: u64 = if preferences_ids.is_empty() {
            0
        } else {
            let count = preferences_ids.len() as u64;
            self.retry_preferences(|handle| {
                let ids = preferences_ids.clone();
                async move { handle.delete(Some(ids), None, None).await }
            })
            .await
            .map_err(|e| anyhow!("preferences delete-all failed: {e}"))?;
            count
        };

        Ok(ClearOutcome {
            events_deleted,
            preferences_deleted,
        })
    }
}

/// Report from `ChromaStore::clear_all`. Type alias to the domain type so
/// the inherent `clear_all` return type matches the `LearningStore` trait.
pub type ClearOutcome = simulator_domain::learning::ClearOutcome;

// Legacy shim kept for compatibility; callers are now using the retry-wrapped
// helpers on `ChromaStore` directly. Left as `#[allow(dead_code)]` because the
// trivial helper might still be convenient for future one-off tests.
#[allow(dead_code)]
async fn delete_all_in_collection(
    collection: &ChromaCollection,
    name: &'static str,
) -> Result<usize> {
    let response = collection
        .get(None, None, None, None, Some(IncludeList(vec![])))
        .await
        .map_err(|e| anyhow!("{name} list-ids failed: {e}"))?;
    let ids = response.ids;
    if ids.is_empty() {
        return Ok(0);
    }
    let count = ids.len();
    collection
        .delete(Some(ids), None, None)
        .await
        .map_err(|e| anyhow!("{name} delete-all failed: {e}"))?;
    Ok(count)
}

// ─────────────────────────────────────────────────────────────────────────────
// Response parsing helpers
// ─────────────────────────────────────────────────────────────────────────────

fn meta_str(meta: &Metadata, key: &str) -> Option<String> {
    match meta.get(key)? {
        MetadataValue::Str(s) => Some(s.clone()),
        _ => None,
    }
}

fn meta_f64(meta: &Metadata, key: &str) -> Option<f64> {
    match meta.get(key)? {
        MetadataValue::Float(v) => Some(*v),
        MetadataValue::Int(v) => Some(*v as f64),
        _ => None,
    }
}

fn meta_i64(meta: &Metadata, key: &str) -> Option<i64> {
    match meta.get(key)? {
        MetadataValue::Int(v) => Some(*v),
        MetadataValue::Float(v) => Some(*v as i64),
        _ => None,
    }
}

fn build_event_records(response: &chroma::types::GetResponse) -> Vec<ChromaEventRecord> {
    let mut out = Vec::with_capacity(response.ids.len());
    for (idx, id) in response.ids.iter().enumerate() {
        let Some(meta) = response
            .metadatas
            .as_ref()
            .and_then(|m| m.get(idx))
            .and_then(|m| m.as_ref())
        else {
            continue;
        };
        if meta_str(meta, "record_type").as_deref() != Some("event") {
            continue;
        }
        out.push(ChromaEventRecord {
            event_id: id.clone(),
            process_title: meta_str(meta, "process_title").unwrap_or_default(),
            field_key: meta_str(meta, "field_key").unwrap_or_default(),
            field_label: meta_str(meta, "field_label").unwrap_or_default(),
            entity_type: meta_str(meta, "entity_type").unwrap_or_default(),
            entity_name: meta_str(meta, "entity_name").unwrap_or_default(),
            field_kind: meta_str(meta, "field_kind").unwrap_or_default(),
            match_key: meta_str(meta, "match_key").unwrap_or_default(),
            ai_value: meta_str(meta, "ai_value").unwrap_or_default(),
            user_value: meta_str(meta, "user_value").unwrap_or_default(),
            change_kind: meta_str(meta, "change_kind").unwrap_or_default(),
            change_magnitude: meta_f64(meta, "change_magnitude").unwrap_or(0.0),
            model_name: meta_str(meta, "model_name").unwrap_or_default(),
            confidence: meta_f64(meta, "confidence").unwrap_or(0.5),
            timestamp: meta_str(meta, "timestamp").unwrap_or_default(),
            idempotency_key: meta_str(meta, "idempotency_key").unwrap_or_default(),
            reasoning: meta_str(meta, "reasoning").unwrap_or_default(),
        });
    }
    out
}

fn build_preference_records(response: &chroma::types::GetResponse) -> Vec<ChromaPreferenceRecord> {
    let mut out = Vec::with_capacity(response.ids.len());
    for (idx, _id) in response.ids.iter().enumerate() {
        let Some(meta) = response
            .metadatas
            .as_ref()
            .and_then(|m| m.get(idx))
            .and_then(|m| m.as_ref())
        else {
            continue;
        };
        if let Some(record) = preference_from_metadata(meta) {
            out.push(record);
        }
    }
    out
}

fn first_preference_from_get(
    response: &chroma::types::GetResponse,
) -> Option<ChromaPreferenceRecord> {
    let meta = response
        .metadatas
        .as_ref()
        .and_then(|m| m.first())
        .and_then(|m| m.as_ref())?;
    preference_from_metadata(meta)
}

fn preference_from_metadata(meta: &Metadata) -> Option<ChromaPreferenceRecord> {
    let source_json = meta_str(meta, "source_process_titles_json").unwrap_or_else(|| "[]".into());
    let source_process_titles: Vec<String> =
        serde_json::from_str(&source_json).unwrap_or_default();
    let scope = PreferenceScope::parse(&meta_str(meta, "scope").unwrap_or_default());

    Some(ChromaPreferenceRecord {
        match_key: meta_str(meta, "match_key")?,
        process_title: meta_str(meta, "process_title").unwrap_or_default(),
        entity_type: meta_str(meta, "entity_type").unwrap_or_default(),
        entity_name: meta_str(meta, "entity_name").unwrap_or_default(),
        field_kind: meta_str(meta, "field_kind").unwrap_or_default(),
        preferred_value: meta_str(meta, "preferred_value").unwrap_or_default(),
        correction_count: meta_i64(meta, "correction_count").unwrap_or(0).max(0) as u32,
        retrieval_count: meta_i64(meta, "retrieval_count").unwrap_or(0).max(0) as u64,
        avg_confidence: meta_f64(meta, "avg_confidence").unwrap_or(0.5),
        variance_score: meta_f64(meta, "variance_score").unwrap_or(0.0),
        scope,
        scope_confidence: meta_f64(meta, "scope_confidence").unwrap_or(0.5),
        source_process_titles,
        last_seen_at: meta_str(meta, "last_seen_at").unwrap_or_default(),
    })
}

fn build_query_hits(
    response: &chroma::types::QueryResponse,
) -> Vec<(ChromaPreferenceRecord, f32)> {
    let mut hits = Vec::new();
    let Some(first_ids) = response.ids.first() else {
        return hits;
    };
    for (idx, _id) in first_ids.iter().enumerate() {
        let meta = response
            .metadatas
            .as_ref()
            .and_then(|rows| rows.first())
            .and_then(|row| row.get(idx))
            .and_then(|m| m.as_ref());
        let Some(meta) = meta else { continue };
        let Some(record) = preference_from_metadata(meta) else {
            continue;
        };
        let distance = response
            .distances
            .as_ref()
            .and_then(|rows| rows.first())
            .and_then(|row| row.get(idx))
            .and_then(|d| d.as_ref())
            .copied()
            .unwrap_or(f32::MAX);
        hits.push((record, distance));
    }
    hits
}

// ─────────────────────────────────────────────────────────────────────────────
// Preference rebuilding (used by both the dual-write path and migration)
// ─────────────────────────────────────────────────────────────────────────────

/// Build a fresh `ChromaPreferenceRecord` from an event history for a single
/// `match_key`, applying the latest-wins rule and computing `variance_score`,
/// `scope`, and `scope_confidence`.
pub fn rebuild_preference_record(
    events: &[ChromaEventRecord],
    previous_retrieval_count: u64,
) -> Option<ChromaPreferenceRecord> {
    if events.is_empty() {
        return None;
    }
    let latest = events
        .iter()
        .max_by(|a, b| a.timestamp.cmp(&b.timestamp))?;

    let correction_count = events.len() as u32;
    let avg_confidence = if correction_count == 0 {
        0.5
    } else {
        events.iter().map(|e| e.confidence).sum::<f64>() / correction_count as f64
    };

    let variance_score = compute_variance_score(events, &latest.user_value);

    let mut source_titles: Vec<String> = events
        .iter()
        .map(|e| e.process_title.clone())
        .filter(|s| !s.is_empty())
        .collect();
    source_titles.sort();
    source_titles.dedup();

    let (scope, scope_confidence) = infer_scope(events, &latest.user_value);

    Some(ChromaPreferenceRecord {
        match_key: latest.match_key.clone(),
        process_title: latest.process_title.clone(),
        entity_type: latest.entity_type.clone(),
        entity_name: latest.entity_name.clone(),
        field_kind: latest.field_kind.clone(),
        preferred_value: latest.user_value.clone(),
        correction_count,
        retrieval_count: previous_retrieval_count,
        avg_confidence,
        variance_score,
        scope,
        scope_confidence,
        source_process_titles: source_titles,
        last_seen_at: latest.timestamp.clone(),
    })
}

fn compute_variance_score(events: &[ChromaEventRecord], preferred: &str) -> f64 {
    if events.len() <= 1 {
        return 0.0;
    }
    let numeric: Vec<f64> = events
        .iter()
        .filter_map(|e| e.user_value.trim().parse::<f64>().ok())
        .collect();
    if numeric.len() == events.len() {
        let mean = numeric.iter().sum::<f64>() / numeric.len() as f64;
        if mean.abs() < f64::EPSILON {
            return 0.0;
        }
        let variance = numeric.iter().map(|v| (v - mean).powi(2)).sum::<f64>()
            / numeric.len() as f64;
        let cv = variance.sqrt() / mean.abs();
        return cv.clamp(0.0, 1.0);
    }
    let disagreements = events
        .iter()
        .filter(|e| !e.user_value.eq_ignore_ascii_case(preferred))
        .count();
    disagreements as f64 / events.len() as f64
}

fn infer_scope(events: &[ChromaEventRecord], preferred: &str) -> (PreferenceScope, f64) {
    let mut per_process: HashMap<String, Vec<&ChromaEventRecord>> = HashMap::new();
    for event in events {
        if event.process_title.is_empty() {
            continue;
        }
        per_process.entry(event.process_title.clone()).or_default().push(event);
    }
    let process_count = per_process.len();
    let conflict = per_process.values().any(|process_events| {
        if let Some(latest) = process_events.iter().max_by(|a, b| a.timestamp.cmp(&b.timestamp)) {
            !values_agree(&latest.user_value, preferred)
        } else {
            false
        }
    });
    if conflict {
        let confidence = (1.0 / (process_count as f64).max(1.0)).clamp(0.1, 0.5);
        (PreferenceScope::Local, confidence)
    } else {
        let confidence = match process_count {
            0 | 1 => 0.4,
            2 => 0.65,
            _ => (0.65 + 0.1 * (process_count as f64 - 2.0)).min(0.95),
        };
        (PreferenceScope::Global, confidence)
    }
}

fn values_agree(a: &str, b: &str) -> bool {
    if a.trim().eq_ignore_ascii_case(b.trim()) {
        return true;
    }
    match (a.trim().parse::<f64>(), b.trim().parse::<f64>()) {
        (Ok(x), Ok(y)) => {
            let scale = x.abs().max(y.abs()).max(1.0);
            (x - y).abs() / scale < 0.05
        }
        _ => false,
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// LearningStore trait impl
// ─────────────────────────────────────────────────────────────────────────────

use simulator_domain::ports::learning::LearningStore;
use simulator_domain::learning::{ScoredPreference as DomainScoredPreference};
use simulator_domain::ports::llm::EmbeddingVector;
use std::pin::Pin;

impl LearningStore for ChromaStore {
    fn upsert_event(
        &self,
        entry: simulator_domain::learning::LearningEntry,
        embedding: EmbeddingVector,
    ) -> Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + '_>> {
        Box::pin(async move {
            let record = ChromaEventRecord::from_learning_entry(&entry);
            ChromaStore::upsert_event(self, &record, embedding).await
        })
    }

    fn upsert_preference(
        &self,
        preference: simulator_domain::learning::Preference,
        document_text: String,
        embedding: EmbeddingVector,
    ) -> Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + '_>> {
        Box::pin(async move {
            ChromaStore::upsert_preference(self, &preference, &document_text, embedding).await
        })
    }

    fn events_for_match_key(
        &self,
        match_key: &str,
    ) -> Pin<Box<dyn std::future::Future<Output = anyhow::Result<Vec<simulator_domain::learning::LearningEntry>>> + Send + '_>> {
        let match_key = match_key.to_owned();
        Box::pin(async move {
            let chroma_events = ChromaStore::events_for_match_key(self, &match_key).await?;
            Ok(chroma_events.iter().map(entry_from_chroma).collect())
        })
    }

    fn preference_for_match_key(
        &self,
        match_key: &str,
    ) -> Pin<Box<dyn std::future::Future<Output = anyhow::Result<Option<simulator_domain::learning::Preference>>> + Send + '_>> {
        let match_key = match_key.to_owned();
        Box::pin(async move {
            ChromaStore::preference_for_match_key(self, &match_key).await
        })
    }

    fn query_preferences(
        &self,
        query_embedding: EmbeddingVector,
        n_candidates: usize,
    ) -> Pin<Box<dyn std::future::Future<Output = anyhow::Result<Vec<DomainScoredPreference>>> + Send + '_>> {
        Box::pin(async move {
            let hits = ChromaStore::query_preferences(self, query_embedding, n_candidates).await?;
            Ok(hits
                .into_iter()
                .map(|(preference, distance)| DomainScoredPreference { preference, distance })
                .collect())
        })
    }

    fn list_all_events(
        &self,
    ) -> Pin<Box<dyn std::future::Future<Output = anyhow::Result<Vec<simulator_domain::learning::LearningEntry>>> + Send + '_>> {
        Box::pin(async move {
            let chroma_events = ChromaStore::list_all_events(self).await?;
            Ok(chroma_events.iter().map(entry_from_chroma).collect())
        })
    }

    fn list_all_preferences(
        &self,
    ) -> Pin<Box<dyn std::future::Future<Output = anyhow::Result<Vec<simulator_domain::learning::Preference>>> + Send + '_>> {
        Box::pin(async move {
            ChromaStore::list_all_preferences(self).await
        })
    }

    fn increment_retrieval_count(
        &self,
        match_key: &str,
    ) -> Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + '_>> {
        let match_key = match_key.to_owned();
        Box::pin(async move {
            ChromaStore::increment_retrieval_count(self, &match_key).await
        })
    }

    fn clear_all(
        &self,
    ) -> Pin<Box<dyn std::future::Future<Output = anyhow::Result<ClearOutcome>> + Send + '_>> {
        Box::pin(async move {
            ChromaStore::clear_all(self).await
        })
    }

    fn rebuild_for_dimension(
        &self,
        target_dim: usize,
    ) -> Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + '_>> {
        Box::pin(async move {
            ChromaStore::rebuild_collections(self, target_dim).await
        })
    }

    fn collections_alive(
        &self,
    ) -> Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + '_>> {
        Box::pin(async move {
            ChromaStore::collections_alive(self).await
        })
    }

    fn collection_reopens_since_start(&self) -> u64 {
        ChromaStore::collection_reopens_since_start(self)
    }

    fn failed_embeddings_since_start(&self) -> u64 {
        ChromaStore::failed_embeddings_since_start(self)
    }

    fn record_failed_embedding(&self) {
        ChromaStore::record_failed_embedding(self)
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Integration-test helper
// ─────────────────────────────────────────────────────────────────────────────

/// Build a `ChromaStore` against a live Chroma server with caller-supplied
/// collection names. Skips the embedding probe and other production setup
/// concerns so live integration tests can spin up disposable collections.
///
/// **Test use only.** Production callers go through `setup`. The
/// `#[doc(hidden)]` keeps this out of generated rustdocs; the deliberately
/// verbose name flags any accidental production use during code review.
#[doc(hidden)]
pub async fn build_integration_test_store(
    chroma_url: &str,
    events_collection_name: String,
    preferences_collection_name: String,
) -> Result<Arc<ChromaStore>> {
    let endpoint = chroma_url
        .parse()
        .map_err(|e| anyhow!("parse chroma url {chroma_url:?}: {e}"))?;
    let options = ChromaHttpClientOptions {
        endpoint,
        tenant_id: Some(DEFAULT_TENANT.to_string()),
        database_name: Some(DEFAULT_DATABASE.to_string()),
        ..Default::default()
    };
    let client = ChromaHttpClient::new(options);
    let events = client
        .get_or_create_collection(&events_collection_name, None, None)
        .await
        .map_err(|e| anyhow!("create test events collection: {e}"))?;
    let preferences = client
        .get_or_create_collection(&preferences_collection_name, None, None)
        .await
        .map_err(|e| anyhow!("create test preferences collection: {e}"))?;
    Ok(Arc::new(ChromaStore {
        events: RwLock::new(events),
        preferences: RwLock::new(preferences),
        client,
        events_collection_name,
        preferences_collection_name,
        embedding_model: "test-embedding-model".to_string(),
        embedding_dim: Arc::new(AtomicUsize::new(EMBEDDING_DIMENSIONS)),
        failed_embeddings: Arc::new(AtomicU64::new(0)),
        collection_reopens: Arc::new(AtomicU64::new(0)),
    }))
}

// ─────────────────────────────────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use simulator_domain::learning::LearningEntry;
    use simulator_domain::learning_helpers::build_match_key;

    /// Compile-time check: ChromaStore satisfies the LearningStore bound.
    /// We never construct an instance (requires a live Chroma); this just
    /// verifies the trait impl compiles.
    #[test]
    fn chroma_store_impls_learning_store() {
        fn _assert<T: LearningStore>() {}
        _assert::<ChromaStore>();
    }

    fn sample_event(process: &str, user_value: &str, ts: &str) -> ChromaEventRecord {
        ChromaEventRecord {
            event_id: format!("{process}-{ts}"),
            process_title: process.into(),
            field_key: "task:take-order:task_duration_distribution".into(),
            field_label: "duration for Take Order".into(),
            entity_type: "task".into(),
            entity_name: "Take Order".into(),
            field_kind: "task_duration_distribution".into(),
            match_key: build_match_key("task", "Take Order", "task_duration_distribution"),
            ai_value: "Normal(mean=5,stddev=1)".into(),
            user_value: user_value.into(),
            change_kind: "type_change".into(),
            change_magnitude: 0.0,
            model_name: "qwen3:14b".into(),
            confidence: 0.8,
            timestamp: ts.into(),
            idempotency_key: "".into(),
            reasoning: "".into(),
        }
    }

    #[test]
    fn rebuild_uses_latest_value_and_counts_events() {
        let events = vec![
            sample_event("Order", "Fixed(value=4)", "2026-04-01T00:00:00Z"),
            sample_event("Order", "Fixed(value=6)", "2026-04-10T00:00:00Z"),
        ];
        let record = rebuild_preference_record(&events, 3).unwrap();
        assert_eq!(record.preferred_value, "Fixed(value=6)");
        assert_eq!(record.correction_count, 2);
        assert_eq!(record.retrieval_count, 3);
        assert_eq!(record.scope, PreferenceScope::Global);
    }

    #[test]
    fn rebuild_infers_local_scope_when_processes_conflict() {
        let events = vec![
            sample_event("Pizza", "Fixed(value=3)", "2026-04-01T00:00:00Z"),
            sample_event("Burger", "Fixed(value=10)", "2026-04-02T00:00:00Z"),
        ];
        let record = rebuild_preference_record(&events, 0).unwrap();
        assert_eq!(record.scope, PreferenceScope::Local);
        assert_eq!(record.preferred_value, "Fixed(value=10)");
        assert_eq!(record.source_process_titles.len(), 2);
    }

    #[test]
    fn variance_score_is_zero_for_single_event() {
        let events = vec![sample_event("Order", "5", "2026-04-01T00:00:00Z")];
        let record = rebuild_preference_record(&events, 0).unwrap();
        assert_eq!(record.variance_score, 0.0);
    }

    #[test]
    fn variance_score_tracks_numeric_cv() {
        let events = vec![
            sample_event("Order", "10", "2026-04-01T00:00:00Z"),
            sample_event("Order", "20", "2026-04-02T00:00:00Z"),
            sample_event("Order", "30", "2026-04-03T00:00:00Z"),
        ];
        let record = rebuild_preference_record(&events, 0).unwrap();
        assert!(record.variance_score > 0.3);
        assert!(record.variance_score <= 1.0);
    }

    #[test]
    fn values_agree_respects_numeric_tolerance() {
        assert!(values_agree("5", "5.001"));
        assert!(values_agree("fixed", "FIXED"));
        assert!(!values_agree("5", "6"));
    }

    #[test]
    fn legacy_event_id_is_deterministic_and_distinct() {
        let entry = LearningEntry {
            process_title: "Order".into(),
            field_key: "task:take-order:dist".into(),
            field_label: "duration".into(),
            ai_value: "Normal".into(),
            user_value: "Uniform".into(),
            entity_type: "task".into(),
            entity_name: "Take Order".into(),
            field_kind: "task_duration_distribution".into(),
            match_key: build_match_key("task", "Take Order", "task_duration_distribution"),
            reasoning: "".into(),
            timestamp: "2026-03-15T00:00:00Z".into(),
            idempotency_key: "".into(),
            change_kind: "type_change".into(),
            change_magnitude: 0.0,
            model_name: "qwen3:14b".into(),
            confidence: 0.5,
            version: 2,
        };
        let a = derive_legacy_event_id(&entry);
        let b = derive_legacy_event_id(&entry);
        assert_eq!(a, b);
        let mut mutated = entry.clone();
        mutated.user_value = "Fixed".into();
        let c = derive_legacy_event_id(&mutated);
        assert_ne!(a, c);
    }

    // ── meta_* extractors ────────────────────────────────────────────────────

    fn meta_with(pairs: &[(&str, MetadataValue)]) -> Metadata {
        let mut m: Metadata = HashMap::new();
        for (k, v) in pairs {
            m.insert((*k).to_string(), v.clone());
        }
        m
    }

    #[test]
    fn meta_str_returns_value_only_for_str_variant() {
        let meta = meta_with(&[
            ("name", MetadataValue::Str("Alice".into())),
            ("age", MetadataValue::Int(42)),
        ]);
        assert_eq!(meta_str(&meta, "name").as_deref(), Some("Alice"));
        // Wrong variant → None (the `_ => None` arm).
        assert!(meta_str(&meta, "age").is_none());
        // Missing key → None (the `?` shortcircuit on get).
        assert!(meta_str(&meta, "missing").is_none());
    }

    #[test]
    fn meta_f64_coerces_int_and_rejects_string() {
        let meta = meta_with(&[
            ("ratio", MetadataValue::Float(0.75)),
            ("count", MetadataValue::Int(7)),
            ("label", MetadataValue::Str("seven".into())),
        ]);
        assert_eq!(meta_f64(&meta, "ratio"), Some(0.75));
        // Int → coerced to f64.
        assert_eq!(meta_f64(&meta, "count"), Some(7.0));
        // Str → rejected by the `_ → None` arm, NOT parsed.
        assert!(meta_f64(&meta, "label").is_none());
        assert!(meta_f64(&meta, "missing").is_none());
    }

    #[test]
    fn meta_i64_coerces_float_truncating_toward_zero() {
        let meta = meta_with(&[
            ("count", MetadataValue::Int(5)),
            ("ratio", MetadataValue::Float(3.9)),
            ("label", MetadataValue::Str("nope".into())),
        ]);
        assert_eq!(meta_i64(&meta, "count"), Some(5));
        // Float → `as i64` truncates toward zero.
        assert_eq!(meta_i64(&meta, "ratio"), Some(3));
        assert!(meta_i64(&meta, "label").is_none());
        assert!(meta_i64(&meta, "missing").is_none());
    }

    // ── PreferenceScope helpers ──────────────────────────────────────────────

    #[test]
    fn preference_scope_parse_is_case_insensitive_and_defaults_to_global() {
        assert_eq!(PreferenceScope::parse("local"), PreferenceScope::Local);
        assert_eq!(PreferenceScope::parse("LOCAL"), PreferenceScope::Local);
        assert_eq!(PreferenceScope::parse("Local"), PreferenceScope::Local);
        assert_eq!(PreferenceScope::parse("global"), PreferenceScope::Global);
        // Empty string and unknown values fall through to Global (the else arm).
        assert_eq!(PreferenceScope::parse(""), PreferenceScope::Global);
        assert_eq!(PreferenceScope::parse("garbage"), PreferenceScope::Global);
    }

    #[test]
    fn preference_scope_as_str_round_trips_through_parse() {
        assert_eq!(PreferenceScope::Local.as_str(), "local");
        assert_eq!(PreferenceScope::Global.as_str(), "global");
        assert_eq!(
            PreferenceScope::parse(PreferenceScope::Local.as_str()),
            PreferenceScope::Local
        );
    }

    // ── compute_variance_score: uncovered branches ──────────────────────────

    #[test]
    fn variance_score_is_zero_when_numeric_mean_is_zero() {
        // Hits the `mean.abs() < f64::EPSILON` early return.
        // Two values that average to zero — symmetric around 0.
        let events = vec![
            sample_event("Order", "-5", "2026-04-01T00:00:00Z"),
            sample_event("Order", "5", "2026-04-02T00:00:00Z"),
        ];
        let record = rebuild_preference_record(&events, 0).unwrap();
        assert_eq!(record.variance_score, 0.0);
    }

    #[test]
    fn variance_score_uses_disagreement_ratio_for_non_numeric_values() {
        // Hits the disagreement-count branch — when not all values
        // are parseable as numbers, it counts string disagreements with the latest.
        let events = vec![
            sample_event("Order", "Normal", "2026-04-01T00:00:00Z"),
            sample_event("Order", "Uniform", "2026-04-02T00:00:00Z"),
            sample_event("Order", "Normal", "2026-04-03T00:00:00Z"),
        ];
        let record = rebuild_preference_record(&events, 0).unwrap();
        // latest = "Normal"; "Uniform" disagrees → 1/3 ≈ 0.333.
        assert!((record.variance_score - (1.0 / 3.0)).abs() < 1e-6);
    }

    #[test]
    fn variance_score_is_zero_when_all_non_numeric_values_agree() {
        let events = vec![
            sample_event("Order", "Normal", "2026-04-01T00:00:00Z"),
            sample_event("Order", "NORMAL", "2026-04-02T00:00:00Z"),
        ];
        let record = rebuild_preference_record(&events, 0).unwrap();
        // Case-insensitive comparison → 0 disagreements → 0.0.
        assert_eq!(record.variance_score, 0.0);
    }

    // ── infer_scope: scope_confidence boundaries ────────────────────────────

    #[test]
    fn infer_scope_two_processes_no_conflict_uses_two_process_confidence() {
        // Same preferred value across two distinct processes → Global, conf=0.65.
        let events = vec![
            sample_event("Pizza", "Fixed(value=5)", "2026-04-01T00:00:00Z"),
            sample_event("Burger", "Fixed(value=5)", "2026-04-02T00:00:00Z"),
        ];
        let record = rebuild_preference_record(&events, 0).unwrap();
        assert_eq!(record.scope, PreferenceScope::Global);
        assert!((record.scope_confidence - 0.65).abs() < 1e-6);
    }

    #[test]
    fn infer_scope_caps_global_confidence_at_ceiling() {
        // 10 distinct processes all agreeing → 0.65 + 0.1*(10-2) = 1.45 → clamped to 0.95.
        let events: Vec<ChromaEventRecord> = (0..10)
            .map(|i| sample_event(&format!("Process{i}"), "Fixed(value=5)", &format!("2026-04-{:02}T00:00:00Z", i + 1)))
            .collect();
        let record = rebuild_preference_record(&events, 0).unwrap();
        assert_eq!(record.scope, PreferenceScope::Global);
        assert!((record.scope_confidence - 0.95).abs() < 1e-6);
    }

    #[test]
    fn infer_scope_skips_events_with_empty_process_title() {
        // The non-empty event drives the scope; the empty-title event is ignored.
        let events = vec![
            sample_event("", "Fixed(value=5)", "2026-04-01T00:00:00Z"),
            sample_event("RealProcess", "Fixed(value=5)", "2026-04-02T00:00:00Z"),
        ];
        let record = rebuild_preference_record(&events, 0).unwrap();
        // Only one effective process → falls into the `0 | 1 => 0.4` arm.
        assert_eq!(record.scope, PreferenceScope::Global);
        assert!((record.scope_confidence - 0.4).abs() < 1e-6);
    }

    #[test]
    fn infer_scope_local_confidence_clamps_into_quarter_range() {
        // Conflict path: per-process latest disagrees with overall latest.
        // Local confidence = (1 / process_count).clamp(0.1, 0.5).
        let events = vec![
            sample_event("Pizza", "Fixed(value=5)", "2026-04-01T00:00:00Z"),
            sample_event("Burger", "Fixed(value=99)", "2026-04-02T00:00:00Z"),
        ];
        let record = rebuild_preference_record(&events, 0).unwrap();
        assert_eq!(record.scope, PreferenceScope::Local);
        // 1/2 = 0.5, clamped at the upper bound exactly.
        assert!((record.scope_confidence - 0.5).abs() < 1e-6);
    }

    // ── values_agree: numeric scale + string-only fallback ──────────────────

    #[test]
    fn values_agree_returns_false_when_neither_string_nor_number_match() {
        // Hits the `_ => false` arm in the parse-pair match — both fail to parse
        // and the strings don't match either.
        assert!(!values_agree("Normal", "Uniform"));
    }

    #[test]
    fn values_agree_uses_relative_tolerance_with_unit_floor() {
        // The scale = max(|x|, |y|, 1.0) floor matters when both numbers are tiny:
        // (0.04 - 0.0).abs() / 1.0 = 0.04 < 5%  → agree.
        // Without the .max(1.0), this would be 0.04/0.04 = 1.0 → would falsely disagree.
        assert!(values_agree("0.0", "0.04"));
        // Larger numbers still respect 5% relative tolerance.
        assert!(values_agree("100", "104")); // 4% delta
        assert!(!values_agree("100", "110")); // 10% delta — outside tolerance
    }

    // ── ChromaEventRecord::event_metadata + from_learning_entry ─────────────

    #[test]
    fn event_metadata_omits_reasoning_when_empty_and_includes_when_present() {
        let mut event = sample_event("Order", "Fixed(5)", "2026-04-01T00:00:00Z");
        // Empty reasoning → key absent (the `if !self.reasoning.is_empty()` branch).
        event.reasoning = String::new();
        let meta = event.event_metadata();
        assert!(!meta.contains_key("reasoning"));
        assert!(matches!(
            meta.get("record_type"),
            Some(UpdateMetadataValue::Str(s)) if s == "event"
        ));

        event.reasoning = "user explained".into();
        let meta = event.event_metadata();
        assert!(matches!(
            meta.get("reasoning"),
            Some(UpdateMetadataValue::Str(s)) if s == "user explained"
        ));
    }

    #[test]
    fn event_record_from_learning_entry_chooses_id_source() {
        let mut entry = LearningEntry {
            process_title: "Order".into(),
            field_key: "task:take-order:dist".into(),
            field_label: "duration".into(),
            ai_value: "Normal".into(),
            user_value: "Uniform".into(),
            entity_type: "task".into(),
            entity_name: "Take Order".into(),
            field_kind: "task_duration_distribution".into(),
            match_key: build_match_key("task", "Take Order", "task_duration_distribution"),
            reasoning: "".into(),
            timestamp: "2026-03-15T00:00:00Z".into(),
            idempotency_key: "".into(),
            change_kind: "type_change".into(),
            change_magnitude: 0.0,
            model_name: "qwen3:14b".into(),
            confidence: 0.5,
            version: 2,
        };
        // Empty idempotency_key → derived legacy ID is used.
        let derived = ChromaEventRecord::from_learning_entry(&entry);
        assert_eq!(derived.event_id, derive_legacy_event_id(&entry));

        // Non-empty idempotency_key → that value is used verbatim.
        entry.idempotency_key = "explicit-key".into();
        let with_key = ChromaEventRecord::from_learning_entry(&entry);
        assert_eq!(with_key.event_id, "explicit-key");
    }

    // ── preference_from_metadata: required vs optional fields ───────────────

    #[test]
    fn preference_from_metadata_returns_none_when_match_key_missing() {
        // The `?` on meta_str("match_key") short-circuits to None.
        let meta = meta_with(&[
            ("process_title", MetadataValue::Str("Order".into())),
        ]);
        assert!(preference_from_metadata(&meta).is_none());
    }

    #[test]
    fn preference_from_metadata_falls_back_when_source_titles_json_invalid() {
        // Bad JSON in source_process_titles_json should not blow up — the
        // unwrap_or_default() arm produces an empty Vec.
        let meta = meta_with(&[
            ("match_key", MetadataValue::Str("task:foo:bar".into())),
            ("source_process_titles_json", MetadataValue::Str("not json".into())),
        ]);
        let record = preference_from_metadata(&meta).expect("match_key present");
        assert!(record.source_process_titles.is_empty());
        assert_eq!(record.match_key, "task:foo:bar");
        // Default scope when the field is missing.
        assert_eq!(record.scope, PreferenceScope::Global);
    }

    // ── SetupOutcome::new + setup() invalid URL early return ────────────────

    fn make_test_snapshot() -> ChromaConfigSnapshot {
        ChromaConfigSnapshot {
            url: "http://localhost:8080".to_string(),
            embedding_model: Some("qwen3-embedding:4b".to_string()),
            events_collection: "simulator-learning-events-qwen3-embedding-4b".to_string(),
            preferences_collection: "simulator-learning-preferences-qwen3-embedding-4b".to_string(),
            embedding_dim: EMBEDDING_DIMENSIONS,
        }
    }

    #[test]
    fn setup_outcome_new_initializes_fields_from_snapshot() {
        let snapshot = make_test_snapshot();
        let outcome = SetupOutcome::new(&snapshot);
        assert_eq!(outcome.chroma_url, snapshot.url);
        assert_eq!(outcome.tenant, DEFAULT_TENANT);
        assert_eq!(outcome.database, DEFAULT_DATABASE);
        assert_eq!(outcome.embedding_model.as_deref(), Some("qwen3-embedding:4b"));
        assert_eq!(outcome.embedding_native_dim, None);
        assert_eq!(outcome.embedding_target_dim, EMBEDDING_DIMENSIONS);
        // Probes haven't run yet → all flags false, notes empty.
        assert!(!outcome.heartbeat_ok);
        assert!(!outcome.embedding_probe_ok);
        assert!(!outcome.diagnostics_probe_ok);
        assert!(!outcome.collections_ready);
        assert!(outcome.notes.is_empty());
    }

    #[tokio::test]
    async fn setup_returns_none_for_unparseable_chroma_url() {
        use simulator_domain::test_utils::FakeLlmClient;
        // Hits the `Err(e) => { ... return (None, outcome); }` arm of the URL
        // parse without contacting any network — `not a url`
        // fails the `url.parse()` step.
        let mut snapshot = make_test_snapshot();
        snapshot.url = "not a url".to_string();
        let llm = FakeLlmClient::new();
        let (store, outcome) = setup(&snapshot, &llm).await;
        assert!(store.is_none());
        assert!(!outcome.heartbeat_ok);
        assert!(outcome.notes.iter().any(|n| n.contains("invalid chroma_url")));
    }

    // ── ChromaPreferenceRecord::metadata() — UpdateMetadata serialization ───

    #[test]
    fn preference_metadata_serializes_scope_and_source_titles() {
        let record = ChromaPreferenceRecord {
            match_key: "k".into(),
            process_title: "Pizza".into(),
            entity_type: "task".into(),
            entity_name: "Bake".into(),
            field_kind: "task_duration_distribution".into(),
            preferred_value: "Fixed(5)".into(),
            correction_count: 3,
            retrieval_count: 7,
            avg_confidence: 0.7,
            variance_score: 0.1,
            scope: PreferenceScope::Local,
            scope_confidence: 0.5,
            source_process_titles: vec!["Pizza".into(), "Burger".into()],
            last_seen_at: "2026-04-30T00:00:00Z".into(),
        };
        let meta = preference_metadata(&record);
        // record_type sentinel.
        assert!(matches!(
            meta.get("record_type"),
            Some(UpdateMetadataValue::Str(s)) if s == "preference"
        ));
        // Scope is stored as the lowercase string form ("local").
        assert!(matches!(
            meta.get("scope"),
            Some(UpdateMetadataValue::Str(s)) if s == "local"
        ));
        // Counts are emitted as Int, not Float.
        assert!(matches!(
            meta.get("correction_count"),
            Some(UpdateMetadataValue::Int(3))
        ));
        // Source titles round-trip through JSON encoding.
        let json = match meta.get("source_process_titles_json") {
            Some(UpdateMetadataValue::Str(s)) => s.clone(),
            _ => panic!("source_process_titles_json missing or wrong variant"),
        };
        let parsed: Vec<String> = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, vec!["Pizza", "Burger"]);
        // The pipe-joined text variant exists for full-text search visibility.
        assert!(matches!(
            meta.get("source_process_titles_text"),
            Some(UpdateMetadataValue::Str(s)) if s == "Pizza | Burger"
        ));
    }

    #[test]
    fn embedding_text_uses_singular_time_for_one_correction() {
        let record = ChromaPreferenceRecord {
            match_key: "k".into(),
            process_title: "P".into(),
            entity_type: "task".into(),
            entity_name: "".into(), // empty → no entity_name line
            field_kind: "fk".into(),
            preferred_value: "v".into(),
            correction_count: 1, // hits the `if self.correction_count == 1` branch
            retrieval_count: 0,
            avg_confidence: 0.5,
            variance_score: 0.0,
            scope: PreferenceScope::Global,
            scope_confidence: 0.4,
            source_process_titles: vec![],
            last_seen_at: "2026-04-01T00:00:00Z".into(),
        };
        let text = record.embedding_text(&[], &[]);
        // Singular form, no "s" suffix.
        assert!(text.contains("corrected 1 time;"));
        assert!(!text.contains("corrected 1 times"));
        // Empty entity_name → that line is omitted.
        assert!(!text.contains("Entity name:"));
        // Empty nearby_tasks/resources → no extra context suffixes.
        assert!(!text.contains("nearby tasks:"));
        assert!(!text.contains("resources:"));
    }

    #[test]
    fn preference_embedding_text_includes_slot_and_evidence() {
        let record = ChromaPreferenceRecord {
            match_key: "task:take order:task_duration_distribution".into(),
            process_title: "Pizza Ordering".into(),
            entity_type: "task".into(),
            entity_name: "Take Order".into(),
            field_kind: "task_duration_distribution".into(),
            preferred_value: "Fixed(value=5)".into(),
            correction_count: 3,
            retrieval_count: 7,
            avg_confidence: 0.7,
            variance_score: 0.1,
            scope: PreferenceScope::Global,
            scope_confidence: 0.8,
            source_process_titles: vec!["Pizza Ordering".into()],
            last_seen_at: "2026-04-10T00:00:00Z".into(),
        };
        let text = record.embedding_text(
            &["Receive Customer".into(), "Confirm Order".into()],
            &["Cashier".into()],
        );
        assert!(text.contains("task_duration_distribution"));
        assert!(text.contains("Fixed(value=5)"));
        assert!(text.contains("Receive Customer"));
        assert!(text.contains("Evidence: corrected 3 times"));
        // Retrieval count must not leak into embedding text.
        assert!(!text.contains("retrieval_count"));
        assert!(!text.contains('7'));
    }

    // B1 / B2 live-Chroma integration tests moved to
    // crates/adapters-learning/tests/chroma_live.rs so Cargo classifies them
    // as integration tests (separate binary, public-API only) rather than
    // unit tests. See `build_integration_test_store` for the constructor.
}
