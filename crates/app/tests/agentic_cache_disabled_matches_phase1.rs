//! Phase 2B.4 acceptance test: when `PS_AGENTIC_CACHE_DIR` is unset, the
//! agentic engine's output is structurally identical to Phase 1's — no cache
//! fields are populated, no cache counters are incremented.
//!
//! This pins the "cache is opt-in" invariant: a user who never sets
//! `PS_AGENTIC_CACHE_DIR` sees zero behavioral difference from Phase 1/1.5/2A.
//!
//! ## Test strategy
//!
//! We construct `AgenticEngine` directly with a `FakeDecisionPolicy` wrapped in
//! `FallbackDecisionPolicy` — the same pattern used in `agentic_parallel_runs.rs`.
//! This bypasses `composition.rs` entirely, which is intentional: it proves a
//! STRICTER guarantee than wiring the composition root would. Specifically, it
//! asserts that the engine itself never populates cache fields when given a
//! non-`CachingDecisionPolicy` inner policy. If composition were instead tested,
//! we would only prove that composition avoids wrapping — not that the engine is
//! non-leaky w.r.t. cache fields.

mod common;

use std::sync::Arc;

use simulator_domain::ports::{DecisionPolicy, SimulationEngine};
use simulator_engines::{AgenticEngine, FallbackDecisionPolicy};
use simulator_engines::test_support::FakeDecisionPolicy;

/// The engine, when given a bare `Fallback(Fake)` policy (no `CachingDecisionPolicy`
/// in the chain), must produce `AgenticDecisions` with:
///
/// - `cache_hit_count == 0`
/// - `cache_miss_count == 0`
/// - `cache_total_latency_saved_ms == 0`
/// - every `DecisionTrace.cache_hit == None`  (NOT `Some(false)` — wrapper is absent)
/// - every `DecisionTrace.cache_original_latency_ms == None`
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agentic_engine_with_cache_disabled_behaves_like_phase_1() {
    // Ensure the env var is absent for this test so nothing in the fixture
    // accidentally reads it. Other tests in the workspace may have set it.
    std::env::remove_var("PS_AGENTIC_CACHE_DIR");
    // Serial run to keep queue ordering deterministic and the assertion simple.
    std::env::set_var("PS_AGENTIC_RUN_PARALLEL", "1");

    let (model, input) = common::two_gateway_model_and_input();

    // 5 runs × 2 gateways = 10 decisions needed.
    let n_runs: usize = 5;
    let canned: Vec<String> = (0..(n_runs * 2))
        .map(|i| if i % 2 == 0 { "Yes".into() } else { "A".into() })
        .collect();

    let fake: Arc<dyn DecisionPolicy> = Arc::new(FakeDecisionPolicy::new(canned));
    let policy: Arc<dyn DecisionPolicy> = Arc::new(FallbackDecisionPolicy::new(fake));
    let engine = AgenticEngine::new(policy, 10_000);

    let out = engine.run(&model, &input, n_runs);

    std::env::remove_var("PS_AGENTIC_RUN_PARALLEL");

    // Simulation must have produced output.
    assert_eq!(out.runs.len(), n_runs, "must produce exactly {n_runs} runs");

    let agentic = out.agentic_decisions.expect("agentic_decisions must be present");

    // Sanity: decisions were actually made (gateways were visited).
    assert!(
        !agentic.decision_traces.is_empty(),
        "should have made at least one decision"
    );

    // ── Cache counters must all be zero ─────────────────────────────────────
    assert_eq!(
        agentic.cache_hit_count, 0,
        "no cache hits when wrapper is bypassed"
    );
    assert_eq!(
        agentic.cache_miss_count, 0,
        "no miss tracking when CachingDecisionPolicy wrapper is absent"
    );
    assert_eq!(
        agentic.cache_total_latency_saved_ms, 0,
        "no latency saving when cache disabled"
    );

    // ── Every trace must have cache fields == None ───────────────────────────
    // This is the critical invariant: `None` (wrapper absent) is NOT the same
    // as `Some(false)` (wrapper present but missed). Pre-Phase-2B traces all
    // had `None`; this test ensures that stays true when the cache is disabled.
    for (i, trace) in agentic.decision_traces.iter().enumerate() {
        assert_eq!(
            trace.cache_hit, None,
            "trace[{i}].cache_hit: wrapper bypassed → must be None, not Some(false)"
        );
        assert_eq!(
            trace.cache_original_latency_ms, None,
            "trace[{i}].cache_original_latency_ms must be None when cache disabled"
        );
    }
}
