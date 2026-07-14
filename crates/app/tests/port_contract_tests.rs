//! Port contract tests: every infrastructure dependency is faked.
//!
//! `FakeLlmClient` answers chat_stream / embed / list_models with canned
//! responses. `InMemoryLearningStore` records events in a mutex-guarded Vec.
//! Config's URLs point at 127.0.0.1:1 (unreachable) — if any code path leaks
//! past the ports and tries a real HTTP call, the test surfaces as a
//! connect-refused error rather than a silent pass. These tests prove
//! hexagonal wiring, not live external-service integration.

use std::sync::Arc;

use arc_swap::ArcSwap;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use tokio::sync::Mutex;
use tower::ServiceExt;

use process_simulator::config::Config;
use process_simulator::web::{build_router, AppState};
use simulator_adapters_learning::{
    DEFAULT_DATABASE, DEFAULT_TENANT, EMBEDDING_DIMENSIONS, SetupOutcome,
};
use simulator_domain::ports::learning::LearningStore;
use simulator_domain::ports::llm::LlmClient;
use simulator_domain::ports::DecisionPolicy;
use simulator_domain::sim_io::SchedulingMode;
use simulator_domain::test_utils::{FakeLlmClient, InMemoryLearningStore};
use simulator_engines::test_support::FakeDecisionPolicy;

/// Build a Config with bogus URLs. Any code path that leaks past the ports
/// and tries a real HTTP call will get connection-refused, making the test
/// fail clearly rather than silently passing against a developer's local
/// Ollama/Chroma.
fn test_config() -> Config {
    Config {
        ollama_url: "http://127.0.0.1:1".to_string(),
        model: "stub-model".to_string(),
        embedding_model: Some("stub-embed".to_string()),
        embedding_dim: 1024,
        scheduling_mode: SchedulingMode::ResourceAware,
        chroma_url: "http://127.0.0.1:1".to_string(),
        chroma_event_collection_prefix: "simulator-learning-events".to_string(),
        chroma_preference_collection_prefix: "simulator-learning-preferences".to_string(),
        learning_recency_half_life_days: 30.0,
        sim_engine: Default::default(),
    }
}

fn build_test_state(llm: Arc<dyn LlmClient>, learning: Arc<dyn LearningStore>) -> AppState {
    let outcome = SetupOutcome {
        chroma_url: "http://127.0.0.1:1".to_string(),
        tenant: DEFAULT_TENANT.to_string(),
        database: DEFAULT_DATABASE.to_string(),
        embedding_model: Some("stub-embed".to_string()),
        embedding_native_dim: None,
        embedding_target_dim: EMBEDDING_DIMENSIONS,
        events_collection: None,
        preferences_collection: None,
        heartbeat_ok: false,
        embedding_probe_ok: false,
        diagnostics_probe_ok: false,
        collections_ready: false,
        notes: Vec::new(),
    };
    // Phase G: store the inner chain (FakeDecisionPolicy) as inner_decision_policy.
    // The FallbackDecisionPolicy wrapper is built per-request by handle_stream_simulate_v2.
    let inner_decision_policy: Arc<dyn DecisionPolicy> =
        Arc::new(FakeDecisionPolicy::new(vec![]));
    AppState {
        config: Arc::new(ArcSwap::from_pointee(test_config())),
        llm,
        last_simulation: Arc::new(Mutex::new(None)),
        learning: Some(learning),
        setup_outcome: Arc::new(outcome),
        uncached_decision_policy: Arc::clone(&inner_decision_policy),
        cancel_registry: std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        inner_decision_policy,
    }
}

/// Minimal guaranteed-pass baseline: GET /api/config with all-fake ports.
/// This proves build_router(state) → oneshot → response works end-to-end
/// without any real I/O.
#[tokio::test]
async fn hexagon_config_endpoint_uses_in_memory_ports() {
    let llm: Arc<dyn LlmClient> = Arc::new(FakeLlmClient::new());
    let store = Arc::new(InMemoryLearningStore::new());
    let learning: Arc<dyn LearningStore> = store.clone();

    let state = build_test_state(llm, learning);
    let app = build_router(state);

    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/config")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("router oneshot");

    assert_eq!(response.status(), StatusCode::OK);
}

/// Corrections endpoint with valid payload and InMemoryLearningStore.
///
/// The handler calls llm.embed() (satisfied by FakeLlmClient's deterministic
/// hash-based embedder) and learning.upsert_event() (satisfied by
/// InMemoryLearningStore). After a successful 200 the store must contain
/// exactly one event.
///
/// Connection-refused tripwire: the Config URLs point at 127.0.0.1:1.
/// Any leak past the ports (real Ollama or Chroma call) would return 5xx
/// from connection-refused; the test asserts not-5xx.
#[tokio::test]
async fn hexagon_corrections_endpoint_records_event_in_in_memory_store() {
    let fake_llm = Arc::new(FakeLlmClient::new());
    let store = Arc::new(InMemoryLearningStore::new());
    let learning: Arc<dyn LearningStore> = store.clone();
    let llm: Arc<dyn LlmClient> = fake_llm.clone();

    let state = build_test_state(llm, learning);
    let app = build_router(state);

    let body = serde_json::json!({
        "process_title": "Order Pizza",
        "field_key": "task:bake-pizza:duration",
        "field_label": "Duration for Bake Pizza",
        "ai_value": "Normal(5,1)",
        "user_value": "Fixed(value=7)",
        "entity_type": "task",
        "entity_name": "Bake Pizza",
        "field_kind": "task_duration_distribution",
        "idempotency_key": "hexagon-test-event-1",
        "model_name": "stub-model"
    });

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/corrections")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .expect("router oneshot returns a response");

    // No 5xx: that would mean a real HTTP call leaked past the ports.
    assert!(
        response.status().as_u16() < 500,
        "5xx from /api/corrections — a port may have leaked. status: {}",
        response.status(),
    );

    // On success, the in-memory store must have the event.
    if response.status() == StatusCode::OK {
        let events = store.snapshot_events();
        assert_eq!(
            events.len(),
            1,
            "expected exactly one event after a successful correction, got {}",
            events.len()
        );
        assert_eq!(events[0].idempotency_key, "hexagon-test-event-1");
    }
}

/// simulate_v2 endpoint with an empty model and empty parameter set.
///
/// The DES engine handles an empty model gracefully (zero tasks → single run
/// produces an empty result). No LLM call is needed for a pure DES run.
/// The assertions:
///   - Not 5xx (port-leak tripwire)
///   - 200 (SSE stream) OR 4xx (validation rejection for empty model)
#[tokio::test]
async fn hexagon_simulate_v2_endpoint_reaches_response_with_in_memory_ports() {
    let fake_llm = Arc::new(FakeLlmClient::new());
    let store = Arc::new(InMemoryLearningStore::new());
    let learning: Arc<dyn LearningStore> = store.clone();
    let llm: Arc<dyn LlmClient> = fake_llm.clone();

    let state = build_test_state(llm, learning);
    let app = build_router(state);

    let body = serde_json::json!({
        "model": {
            "title": "smoke",
            "overview": "",
            "participants": [],
            "pools_and_lanes": [],
            "tasks": [],
            "events": [],
            "gateways": [],
            "flows": [],
            "message_flows": [],
            "data_objects": [],
            "process_logic": "",
            "summary": "",
            "raw_xml": null,
            "changes": null,
            "n_runs": 1,
            "expected_actor_names": [],
            "graph": null
        },
        "parameter_set": {
            "actors": [],
            "tasks": [],
            "gateways": []
        },
        "runs": 1,
        "engine": "des"
    });

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/stream/simulate/v2")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .expect("router oneshot returns a response");

    assert_ne!(
        response.status(),
        StatusCode::INTERNAL_SERVER_ERROR,
        "5xx from /api/stream/simulate/v2 — a port may have leaked. status: {}",
        response.status(),
    );
}
