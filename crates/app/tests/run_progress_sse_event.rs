//! Verifies that POSTing a DES simulate request to /api/stream/simulate/v2
//! produces SSE `run_progress` events in the response stream — the same event
//! the frontend consumes to update its progress bar.
//!
//! Confirms the end-to-end wiring across the trait change, DES engine throttle,
//! and the SSE handler's progress-callback adapter. The agentic path uses the
//! same callback mechanism through a different loop; the agentic-specific
//! event emission is exercised by `agentic_sse_event_emission.rs`.

mod common;

use std::sync::Arc;

use arc_swap::ArcSwap;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt as _;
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

fn build_state() -> AppState {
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
    let llm: Arc<dyn LlmClient> = Arc::new(FakeLlmClient::new());
    let learning: Arc<dyn LearningStore> = Arc::new(InMemoryLearningStore::new());
    // Phase G: store the inner chain as inner_decision_policy.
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

/// Minimal single-task DES body. No graph, no gateways — the engine takes the
/// legacy topo-sort path (`run_des_engine` → `run_monte_carlo_with_progress`).
fn one_task_des_body(runs: usize) -> serde_json::Value {
    serde_json::json!({
        "model": {
            "title": "run-progress smoke",
            "overview": "",
            "participants": [],
            "pools_and_lanes": [],
            "tasks": [{"name": "Bake", "element_type": "Task"}],
            "events": [],
            "gateways": [],
            "flows": [],
            "message_flows": [],
            "data_objects": [],
            "process_logic": "",
            "summary": "",
            "raw_xml": null,
            "changes": null,
            "n_runs": runs,
            "expected_actor_names": [],
            "graph": null
        },
        "parameter_set": {
            "actors": [
                {"name": "Worker", "count_distribution": {"type": "fixed", "value": 1.0}}
            ],
            "tasks": [
                {"task_name": "Bake", "duration": {"type": "fixed", "value": 5.0}, "unit": "minutes"}
            ],
            "gateways": []
        },
        "runs": runs,
        "engine": "des"
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn des_simulate_emits_run_progress_sse_events() {
    let app = build_router(build_state());
    let body = one_task_des_body(15);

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

    assert_eq!(response.status(), StatusCode::OK);

    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("collect body bytes")
        .to_bytes();
    let body_str = std::str::from_utf8(&bytes).expect("body is UTF-8");

    // At runs=15, throttle step = max(1, 15/100) = 1, so a run_progress event
    // fires after every run. Final payload must be "15/15".
    let progress_event_count = body_str.matches("event: run_progress").count();
    assert!(
        progress_event_count >= 1,
        "expected at least one run_progress SSE event, got none. Body:\n{body_str}"
    );

    assert!(
        body_str.contains("data: 15/15"),
        "expected final run_progress payload '15/15' (the always-on-final tick); got:\n{body_str}"
    );
}
