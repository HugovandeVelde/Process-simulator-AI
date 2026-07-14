//! Frozen-trace replay regression test (spec §4.6, §8.1 #5).
//!
//! Records DecisionTraces from a FakeDecisionPolicy run, then replays them
//! via ReplayDecisionPolicy and asserts bit-identical output. This is the
//! agentic engine's primary regression net: it catches drift in graph-executor
//! ordering, RNG seeding, output formatting, and engine-internal logic —
//! without requiring Ollama in CI.
//!
//! Does NOT catch LLM-prompt regressions (by design — see spec §4.6).

mod common;

use std::sync::Arc;

use simulator_domain::ports::{DecisionPolicy, SimulationEngine};
use simulator_engines::{AgenticEngine, FallbackDecisionPolicy, ReplayDecisionPolicy};
use simulator_engines::test_support::FakeDecisionPolicy;

#[test]
fn agentic_replay_produces_bit_identical_output() {
    let (model, input) = common::two_gateway_model_and_input();

    // ── Phase 1: record ──────────────────────────────────────────────────────
    let fake = Arc::new(FakeDecisionPolicy::new(common::two_gateway_canned_decisions()));
    let policy_record: Arc<dyn DecisionPolicy> =
        Arc::new(FallbackDecisionPolicy::new(fake.clone()));
    let engine_record = AgenticEngine::new(policy_record, 10_000);
    let out_a = engine_record.run(&model, &input, 1);

    let recorded_traces = out_a
        .agentic_decisions
        .as_ref()
        .expect("agentic_decisions populated after agentic run")
        .decision_traces
        .clone();

    assert!(
        !recorded_traces.is_empty(),
        "no traces recorded — fixture isn't exercising any gateway"
    );

    // ── Phase 2: replay ──────────────────────────────────────────────────────
    let replay = Arc::new(ReplayDecisionPolicy::new(recorded_traces));
    let engine_replay = AgenticEngine::new(replay, 10_000);
    let out_b = engine_replay.run(&model, &input, 1);

    // Compare via JSON roundtrip to expose any subtle Eq/Ord differences.
    // SimulationOutput doesn't derive Serialize, but RunResult and
    // AgenticDecisions both do.
    assert_eq!(
        out_a.runs.len(),
        out_b.runs.len(),
        "replay produced different number of runs"
    );

    for (ra, rb) in out_a.runs.iter().zip(out_b.runs.iter()) {
        let ja = serde_json::to_value(ra).expect("run serializable");
        let jb = serde_json::to_value(rb).expect("run serializable");
        assert_eq!(ja, jb, "replay drift between record and replay (run {})", ra.run_index);
    }

    // Also compare gateway visit counts: replay must traverse the same branches.
    let dec_a = out_a.agentic_decisions.as_ref().unwrap();
    let dec_b = out_b.agentic_decisions.as_ref().unwrap();
    assert_eq!(
        dec_a.llm_decision_count,
        dec_b.llm_decision_count,
        "replay must make the same number of decisions as record"
    );
}
