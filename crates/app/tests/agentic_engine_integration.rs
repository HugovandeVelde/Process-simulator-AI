//! End-to-end integration test for the agentic engine (spec §8.1 #6).
//!
//! Runs a small two-gateway model through AgenticEngine with a
//! FakeDecisionPolicy, asserts all the AgenticDecisions invariants hold,
//! including the F1 cap invariant from pass-7 codex review.

mod common;

use std::sync::Arc;

use simulator_domain::ports::{DecisionPolicy, SimulationEngine};
use simulator_engines::{AgenticEngine, FallbackDecisionPolicy};
use simulator_engines::test_support::FakeDecisionPolicy;

#[test]
fn agentic_engine_populates_all_decision_telemetry_fields() {
    let (model, input) = common::two_gateway_model_and_input();

    let fake = Arc::new(FakeDecisionPolicy::new(common::two_gateway_canned_decisions()));
    let policy: Arc<dyn DecisionPolicy> =
        Arc::new(FallbackDecisionPolicy::new(fake.clone()));
    let engine = AgenticEngine::new(policy, /* trace_limit */ 100);
    let out = engine.run(&model, &input, /* n_runs */ 1);

    let dec = out.agentic_decisions.expect("agentic_decisions populated");

    // At least 2 LLM calls (one per gateway on the "Yes" → "A" path).
    assert!(
        dec.llm_decision_count >= 2,
        "expected at least 2 LLM calls (one per gateway); got {}",
        dec.llm_decision_count
    );

    // Phase 1: all decisions are Mode B (ThinkOn); Mode A is reserved for Phase 2.
    assert_eq!(
        dec.mode_b_count, dec.llm_decision_count,
        "Phase 1 has no Mode A decisions"
    );

    // F1 invariant: llm_decision_count == decision_traces.len() + decision_traces_dropped.
    assert_eq!(
        dec.llm_decision_count as usize,
        dec.decision_traces.len() + dec.decision_traces_dropped as usize,
        "F1 invariant: llm_decision_count == decision_traces.len() + decision_traces_dropped"
    );

    // FakeDecisionPolicy returned valid responses — no fallback should occur.
    assert!(
        !dec.fallback_to_static_gateway_probs,
        "FakeDecisionPolicy returned valid responses; no fallback should be set"
    );

    // Traces should be non-empty and all non-fallback.
    assert!(!dec.decision_traces.is_empty(), "decision_traces should contain at least one trace");
    for trace in &dec.decision_traces {
        assert!(!trace.fallback_used, "trace should not be a fallback trace");
    }
}
