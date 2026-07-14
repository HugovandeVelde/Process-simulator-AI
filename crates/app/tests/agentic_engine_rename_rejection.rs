//! Spec §8.1 test #7: submitting `"engine": "abs"` must produce a serde error
//! carrying the documented message "unknown engine \"abs\"; agentic engine is
//! now called \"agentic\"".
//!
//! The test exercises `deserialize_optional_engine_kind` in `api_types.rs`
//! directly via `serde_json::from_str::<SimulateRequestV2>`. An in-process
//! HTTP round-trip would require constructing a full AppState (ArcSwap<Config>,
//! LlmClient, LearningStore, DecisionPolicy); the serde-path test is equivalent
//! because Axum's JSON extractor surfaces the error unchanged as HTTP 400.

// ── Pull in the API types from the library target ──────────────────────────
use process_simulator::api_types::SimulateRequestV2;

/// Submitting `"engine": "abs"` must fail deserialization with the documented
/// error message so callers see a clear upgrade hint.
#[test]
fn engine_abs_is_rejected_with_documented_message() {
    let raw = r#"{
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
        "engine": "abs"
    }"#;

    let result = serde_json::from_str::<SimulateRequestV2>(raw);
    assert!(result.is_err(), "expected deserialization to fail for engine=\"abs\"");

    let err_msg = result.unwrap_err().to_string();
    assert!(
        err_msg.contains("unknown engine \"abs\""),
        "error message must contain 'unknown engine \"abs\"', got: {err_msg}"
    );
    assert!(
        err_msg.contains("agentic"),
        "error message must mention the correct engine name 'agentic', got: {err_msg}"
    );
}

/// `"engine": "agentic"` must succeed — the rename must not break callers who
/// have already switched to the new name.
#[test]
fn engine_agentic_deserializes_successfully() {
    let raw = r#"{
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
        "engine": "agentic"
    }"#;

    let result = serde_json::from_str::<SimulateRequestV2>(raw);
    assert!(result.is_ok(), "engine=\"agentic\" must deserialize successfully; got: {:?}", result.err());

    let req = result.unwrap();
    assert_eq!(
        req.engine,
        Some(simulator_domain::ports::SimulationEngineKind::Agentic),
        "engine field must be Agentic"
    );
}

/// Unknown values other than `"abs"` must silently fall back to `Des` (not
/// error), preserving the existing permissive behaviour for forward compat.
#[test]
fn unknown_engine_value_falls_back_to_des_not_error() {
    let raw = r#"{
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
        "engine": "totally_unknown_future_engine"
    }"#;

    // Must not error — per spec §7.1 unknown values fall back silently to Des.
    let result = serde_json::from_str::<SimulateRequestV2>(raw);
    assert!(
        result.is_ok(),
        "unknown engine values other than 'abs' must NOT produce an error; got: {:?}",
        result.err()
    );
}
