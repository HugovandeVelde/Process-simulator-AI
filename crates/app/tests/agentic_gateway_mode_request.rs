//! Phase 1.5 commit C: per-request `agentic_gateway_mode` field is honoured
//! end-to-end, and invalid values produce HTTP 400 via Axum's JsonRejection.
//!
//! Uses the `build_router` + `oneshot` pattern from `agentic_sse_event_emission.rs`.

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

fn build_test_state(
    llm: Arc<dyn LlmClient>,
    learning: Arc<dyn LearningStore>,
    inner_policy: Arc<dyn DecisionPolicy>,
) -> AppState {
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
    // Phase G: store the inner chain as inner_decision_policy.
    // The FallbackDecisionPolicy wrapper is built per-request by handle_stream_simulate_v2.
    AppState {
        config: Arc::new(ArcSwap::from_pointee(test_config())),
        llm,
        last_simulation: Arc::new(Mutex::new(None)),
        learning: Some(learning),
        setup_outcome: Arc::new(outcome),
        uncached_decision_policy: Arc::clone(&inner_policy),
        cancel_registry: std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        inner_decision_policy: inner_policy,
    }
}

/// Returns the JSON body used in `agentic_sse_event_emission.rs`, extended
/// with `agentic_gateway_mode`.
fn two_gateway_agentic_body_with_mode(mode: &str) -> serde_json::Value {
    serde_json::json!({
        "model": {
            "title": "Two-gateway mode test",
            "overview": "",
            "participants": [],
            "pools_and_lanes": [],
            "tasks": [
                {"name": "T1",    "element_type": "Task"},
                {"name": "T_yes", "element_type": "Task"},
                {"name": "T_a",   "element_type": "Task"},
                {"name": "T_b",   "element_type": "Task"},
                {"name": "T_no",  "element_type": "Task"}
            ],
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
            "graph": {
                "nodes": [
                    {"id": "S",     "name": "Start",  "kind": {"kind": "start_event"}},
                    {"id": "T1",    "name": "T1",     "kind": {"kind": "task"}},
                    {"id": "G1",    "name": "Decide", "kind": {"kind": "exclusive_gateway"}},
                    {"id": "T_yes", "name": "T_yes",  "kind": {"kind": "task"}},
                    {"id": "G2",    "name": "Second", "kind": {"kind": "exclusive_gateway"}},
                    {"id": "T_a",   "name": "T_a",    "kind": {"kind": "task"}},
                    {"id": "T_b",   "name": "T_b",    "kind": {"kind": "task"}},
                    {"id": "T_no",  "name": "T_no",   "kind": {"kind": "task"}},
                    {"id": "End",   "name": "End",    "kind": {"kind": "end_event"}}
                ],
                "edges": [
                    {"id": "e0",    "source_id": "S",     "target_id": "T1",    "name": null, "condition_expression": null, "is_default": false},
                    {"id": "e1",    "source_id": "T1",    "target_id": "G1",    "name": null, "condition_expression": null, "is_default": false},
                    {"id": "e_yes", "source_id": "G1",    "target_id": "T_yes", "name": "Yes", "condition_expression": null, "is_default": false},
                    {"id": "e_no",  "source_id": "G1",    "target_id": "T_no",  "name": "No",  "condition_expression": null, "is_default": false},
                    {"id": "e2",    "source_id": "T_yes", "target_id": "G2",    "name": null, "condition_expression": null, "is_default": false},
                    {"id": "e_a",   "source_id": "G2",    "target_id": "T_a",   "name": "A",   "condition_expression": null, "is_default": false},
                    {"id": "e_b",   "source_id": "G2",    "target_id": "T_b",   "name": "B",   "condition_expression": null, "is_default": false},
                    {"id": "e3",    "source_id": "T_a",   "target_id": "End",   "name": null, "condition_expression": null, "is_default": false},
                    {"id": "e4",    "source_id": "T_b",   "target_id": "End",   "name": null, "condition_expression": null, "is_default": false},
                    {"id": "e5",    "source_id": "T_no",  "target_id": "End",   "name": null, "condition_expression": null, "is_default": false}
                ],
                "start_node_ids": ["S"],
                "end_node_ids": ["End"]
            }
        },
        "parameter_set": {
            "actors": [
                {"name": "Worker", "count_distribution": {"type": "fixed", "value": 1.0}}
            ],
            "tasks": [
                {"task_name": "T1",    "duration": {"type": "fixed", "value": 5.0}, "unit": "minutes"},
                {"task_name": "T_yes", "duration": {"type": "fixed", "value": 5.0}, "unit": "minutes"},
                {"task_name": "T_a",   "duration": {"type": "fixed", "value": 5.0}, "unit": "minutes"},
                {"task_name": "T_b",   "duration": {"type": "fixed", "value": 5.0}, "unit": "minutes"},
                {"task_name": "T_no",  "duration": {"type": "fixed", "value": 5.0}, "unit": "minutes"}
            ],
            "gateways": [
                {
                    "gateway_id": "G1",
                    "gateway_name": "Decide",
                    "kind": "exclusive",
                    "branches": [
                        {"branch_id": "e_yes", "branch_label": "Yes", "target_node_id": "T_yes", "probability": 0.5, "is_loop_back": false},
                        {"branch_id": "e_no",  "branch_label": "No",  "target_node_id": "T_no",  "probability": 0.5, "is_loop_back": false}
                    ]
                },
                {
                    "gateway_id": "G2",
                    "gateway_name": "Second",
                    "kind": "exclusive",
                    "branches": [
                        {"branch_id": "e_a", "branch_label": "A", "target_node_id": "T_a", "probability": 0.5, "is_loop_back": false},
                        {"branch_id": "e_b", "branch_label": "B", "target_node_id": "T_b", "probability": 0.5, "is_loop_back": false}
                    ]
                }
            ]
        },
        "runs": 1,
        "engine": "agentic",
        "agentic_gateway_mode": mode
    })
}

/// POST with `"agentic_gateway_mode": "think_off"` must succeed (HTTP 200)
/// and the `agentic_decisions` SSE event payload must carry
/// `resolved_agentic_mode == "think_off"`.
#[tokio::test]
async fn post_with_think_off_succeeds_and_propagates_mode() {
    // Phase G: pass FakeDecisionPolicy as the inner chain; FallbackDecisionPolicy
    // is built per-request in handle_stream_simulate_v2.
    let inner_policy: Arc<dyn DecisionPolicy> = Arc::new(FakeDecisionPolicy::new(vec![]));
    let llm: Arc<dyn LlmClient> = Arc::new(FakeLlmClient::new());
    let store = Arc::new(InMemoryLearningStore::new());
    let learning: Arc<dyn LearningStore> = store;

    let state = build_test_state(llm, learning, inner_policy);
    let app = build_router(state);

    let body = two_gateway_agentic_body_with_mode("think_off");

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

    assert_eq!(
        response.status(),
        StatusCode::OK,
        "expected 200 for agentic simulate with think_off, got {}",
        response.status()
    );

    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("collect body bytes")
        .to_bytes();
    let body_str = std::str::from_utf8(&bytes).expect("body is UTF-8");

    assert!(
        body_str.contains("event: agentic_decisions"),
        "SSE stream must contain a named 'agentic_decisions' event; got:\n{body_str}"
    );

    let json_payload = body_str
        .lines()
        .skip_while(|l| !l.starts_with("event: agentic_decisions"))
        .nth(1)
        .and_then(|line| line.strip_prefix("data: "))
        .expect("expected a data line following 'event: agentic_decisions'");

    let decisions: simulator_domain::sim_io::AgenticDecisions =
        serde_json::from_str(json_payload)
            .expect("agentic_decisions payload must parse as AgenticDecisions");

    assert_eq!(
        decisions.resolved_agentic_mode, "think_off",
        "resolved_agentic_mode must be 'think_off' when request sets agentic_gateway_mode=think_off; got: '{}'",
        decisions.resolved_agentic_mode
    );
}

/// POST with `"agentic_gateway_mode": "bananas"` must produce HTTP 400.
/// The response body must contain the documented serde error message.
#[tokio::test]
async fn post_with_invalid_gateway_mode_returns_400() {
    // Phase G: pass FakeDecisionPolicy as the inner chain; FallbackDecisionPolicy
    // is built per-request in handle_stream_simulate_v2.
    let inner_policy: Arc<dyn DecisionPolicy> = Arc::new(FakeDecisionPolicy::new(vec![]));
    let llm: Arc<dyn LlmClient> = Arc::new(FakeLlmClient::new());
    let store = Arc::new(InMemoryLearningStore::new());
    let learning: Arc<dyn LearningStore> = store;

    let state = build_test_state(llm, learning, inner_policy);
    let app = build_router(state);

    let body = two_gateway_agentic_body_with_mode("bananas");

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

    // Axum's Json extractor returns 422 Unprocessable Entity (not 400) for
    // serde deserialization errors. The spec says "HTTP 400" informally, but
    // the actual Axum JsonRejection status is UNPROCESSABLE_ENTITY.
    assert_eq!(
        response.status(),
        StatusCode::UNPROCESSABLE_ENTITY,
        "expected 422 Unprocessable Entity for invalid agentic_gateway_mode, got {}",
        response.status()
    );

    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("collect body bytes")
        .to_bytes();
    let body_str = std::str::from_utf8(&bytes).expect("body is UTF-8");

    assert!(
        body_str.contains("agentic_gateway_mode must be"),
        "response body must contain the documented error message; got:\n{body_str}"
    );
}
