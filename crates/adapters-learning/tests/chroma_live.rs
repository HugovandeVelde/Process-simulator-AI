//! Live-ChromaDB integration tests.
//!
//! Talks to a real Chroma server at `http://localhost:8080`, creates
//! uuid-suffixed disposable collections, exercises the adapter, and cleans up
//! after itself. Gated behind `CHROMA_INTEGRATION_TESTS=1` so default
//! `cargo test` invocations don't fail on machines without Chroma.
//!
//! Run with:
//!
//! ```bash
//! CHROMA_INTEGRATION_TESTS=1 cargo test --test chroma_live -- --nocapture
//! ```

use std::sync::Arc;

use simulator_adapters_learning::{
    build_integration_test_store, ChromaEventRecord, ChromaStore, DEFAULT_DATABASE,
    DEFAULT_TENANT, EMBEDDING_DIMENSIONS,
};

const CHROMA_URL: &str = "http://localhost:8080";

fn integration_enabled() -> bool {
    std::env::var("CHROMA_INTEGRATION_TESTS").is_ok()
}

async fn build_store(suffix: &str) -> Arc<ChromaStore> {
    let events_name = format!("simulator-b-test-events-{}", suffix);
    let preferences_name = format!("simulator-b-test-preferences-{}", suffix);
    build_integration_test_store(CHROMA_URL, events_name, preferences_name)
        .await
        .expect("build_integration_test_store")
}

/// Mirrors an external admin DELETE against Chroma V2 — how cached handles
/// get orphaned in production.
async fn drop_collection_externally(name: &str) {
    let url = format!(
        "{}/api/v2/tenants/{}/databases/{}/collections/{}",
        CHROMA_URL, DEFAULT_TENANT, DEFAULT_DATABASE, name,
    );
    let client = reqwest::Client::new();
    let _ = client.delete(&url).send().await;
}

async fn cleanup(store: &ChromaStore) {
    drop_collection_externally(&store.events_collection_name).await;
    drop_collection_externally(&store.preferences_collection_name).await;
}

fn sample_event(id_suffix: &str) -> ChromaEventRecord {
    ChromaEventRecord {
        event_id: format!("b-test-event-{}", id_suffix),
        process_title: "B-TEST".into(),
        field_key: "task:b_test_entity:b_test_field".into(),
        field_label: "B test field".into(),
        entity_type: "task".into(),
        entity_name: "b_test_entity".into(),
        field_kind: "b_test_field".into(),
        match_key: "task:b_test_entity:b_test_field".into(),
        ai_value: "ai-v".into(),
        user_value: "user-v".into(),
        change_kind: "type_change".into(),
        change_magnitude: 0.0,
        model_name: "test-model".into(),
        confidence: 0.5,
        timestamp: "2026-04-22T00:00:00Z".into(),
        idempotency_key: format!("b-test-event-{}", id_suffix),
        reasoning: String::new(),
    }
}

/// B1 — after an external collection drop, the next CRUD op reopens the
/// handle and succeeds transparently, and the reopen counter ticks exactly
/// once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b1_retry_on_not_found_reopens_and_succeeds() {
    if !integration_enabled() {
        return;
    }

    let suffix = uuid::Uuid::new_v4().to_string();
    let store = build_store(&suffix).await;

    let event = sample_event(&format!("{}-a", suffix));
    let embedding = vec![0.0_f32; EMBEDDING_DIMENSIONS];
    store
        .upsert_event(&event, embedding.clone())
        .await
        .expect("first upsert succeeds");

    assert_eq!(store.collection_reopens_since_start(), 0);

    drop_collection_externally(&store.events_collection_name).await;

    let event2 = sample_event(&format!("{}-b", suffix));
    store
        .upsert_event(&event2, embedding)
        .await
        .expect("second upsert succeeds after reopen");

    assert_eq!(
        store.collection_reopens_since_start(),
        1,
        "reopen counter should increment exactly once for one external drop",
    );

    cleanup(&store).await;
}

/// B2 — `collections_alive` returns Ok when both collections exist and Err
/// after one is dropped externally. This is the probe `/api/chroma/status`
/// uses to override the cached `collections_ready` flag.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b2_collections_alive_detects_external_drop() {
    if !integration_enabled() {
        return;
    }

    let suffix = uuid::Uuid::new_v4().to_string();
    let store = build_store(&suffix).await;

    store
        .collections_alive()
        .await
        .expect("both collections alive immediately after build");

    drop_collection_externally(&store.events_collection_name).await;

    let result = store.collections_alive().await;
    assert!(
        result.is_err(),
        "collections_alive must return Err when events collection is gone",
    );

    drop_collection_externally(&store.preferences_collection_name).await;
}
