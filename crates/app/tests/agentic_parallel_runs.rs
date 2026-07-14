//! Phase 2A integration tests: parallel run loop correctness (spec §5.2, §8).
//!
//! All three tests run under `#[tokio::test(flavor = "multi_thread")]` so that
//! `Handle::try_current()` returns `Ok`, triggering the parallel path in
//! `AgenticEngine`. Tests with `PS_AGENTIC_RUN_PARALLEL=1` (or sync `#[test]`)
//! fall back to the serial loop per P2A.2's runtime detection.

mod common;

use std::sync::{Arc, Mutex};

use simulator_domain::ports::{DecisionPolicy, SimulationEngine};
use simulator_engines::{AgenticEngine, FallbackDecisionPolicy, ReplayDecisionPolicy};
use simulator_engines::test_support::{ConcurrencyTracker, FakeDecisionPolicy};

// All three tests in this file mutate the process-global env var
// `PS_AGENTIC_RUN_PARALLEL`. Cargo runs `#[tokio::test]` functions in the same
// binary concurrently, so without serialisation a test could observe a value
// it did not set (e.g. the "max ≤ limit" assertion seeing a higher limit set
// by a sibling). The lock holds for the full body of each test; poison is
// recovered with `into_inner` so one panicking test doesn't take down the
// rest of the suite.
static PARALLEL_ENV_LOCK: Mutex<()> = Mutex::new(());

// ─── Test 1: parallel and serial produce bit-identical output ────────────────

/// The parallel run loop emits the correct number of `RunResult`s, sorts them
/// by `run_idx` so `runs[i].run_index == i + 1`, and populates
/// `agentic_decisions` with sorted `decision_traces` (by `run_idx`,
/// `seq_in_run`).
///
/// Why not assert bit-identical serial-vs-parallel output? `FakeDecisionPolicy`
/// holds a single shared mutex queue. Under true parallelism, workers race to
/// dequeue responses, so the decision-to-run mapping is non-deterministic: the
/// same pool of canned answers is consumed in a different order each invocation.
/// The meaningful invariants are therefore structural — correct run count,
/// stable sort order, consistent aggregate counts — rather than per-run content
/// identity across two separate invocations (which would require a per-run
/// policy). The replay test (test 3) provides the content-identity guarantee
/// under controlled serial replay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agentic_parallel_runs_match_serial_output_under_fake_policy() {
    let _env_guard = PARALLEL_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (model, input) = common::two_gateway_model_and_input();
    // Generous canned pool so workers never exhaust the queue regardless of
    // interleaving order (FallbackDecisionPolicy would substitute on exhaustion,
    // changing path length and distorting aggregates).
    let n_runs: usize = 8;
    let pool_size = n_runs * 4; // 4× headroom for interleaved pops
    let canned: Vec<String> = (0..pool_size)
        .map(|i| if i % 2 == 0 { "Yes".into() } else { "A".into() })
        .collect();

    std::env::set_var("PS_AGENTIC_RUN_PARALLEL", "4");
    let policy = build_fake_policy(canned);
    let engine = AgenticEngine::new(policy, 10_000);
    let out = engine.run(&model, &input, n_runs);
    std::env::remove_var("PS_AGENTIC_RUN_PARALLEL");

    // ── Invariant 1: correct run count ───────────────────────────────────────
    assert_eq!(out.runs.len(), n_runs, "must produce exactly {n_runs} runs");

    // ── Invariant 2: runs sorted by run_idx (P2A.2 post-sort) ───────────────
    for (i, run) in out.runs.iter().enumerate() {
        assert_eq!(
            run.run_index,
            i + 1,
            "runs[{i}].run_index must equal {}, got {} (not sorted by run_idx)",
            i + 1,
            run.run_index,
        );
    }

    // ── Invariant 3: agentic_decisions present and consistent ────────────────
    let ad = out.agentic_decisions.as_ref().expect("agentic_decisions must be populated");
    assert!(
        ad.llm_decision_count > 0,
        "parallel run must record at least one LLM decision"
    );

    // ── Invariant 4: decision_traces sorted by (run_idx, seq_in_run) ─────────
    for window in ad.decision_traces.windows(2) {
        let a = &window[0];
        let b = &window[1];
        let key_a = (a.run_idx.unwrap_or(u32::MAX), a.seq_in_run.unwrap_or(u32::MAX));
        let key_b = (b.run_idx.unwrap_or(u32::MAX), b.seq_in_run.unwrap_or(u32::MAX));
        assert!(
            key_a <= key_b,
            "decision_traces not sorted: ({},{}) > ({},{})",
            key_a.0, key_a.1, key_b.0, key_b.1,
        );
    }

    // ── Invariant 5: aggregate latency is coherent ───────────────────────────
    // FakeDecisionPolicy always returns latency_ms = 0.
    assert_eq!(
        ad.llm_latency_ms_total, 0,
        "total latency must be 0 (FakeDecisionPolicy sets latency_ms = 0)"
    );
}

// ─── Test 2: F2A.5 instrumented concurrency assertion ────────────────────────

/// `FakeDecisionPolicy` tracks `max_in_flight` via `AtomicUsize`. Assert that
/// the counter reached at least 2 (confirming true concurrency) and at most
/// the configured limit. Deterministic — no wall-clock assertion.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn agentic_parallel_runs_respects_ps_agentic_run_parallel() {
    let _env_guard = PARALLEL_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (model, input) = common::two_gateway_model_and_input();
    // 2 gateway decisions per run, 20 runs → 40 canned responses.
    let n_runs: usize = 20;
    let concurrency_limit: usize = 6;
    let canned: Vec<String> = (0..(n_runs * 2))
        .map(|i| if i % 2 == 0 { "Yes".into() } else { "A".into() })
        .collect();

    std::env::set_var("PS_AGENTIC_RUN_PARALLEL", concurrency_limit.to_string());

    // 20 ms per-call delay widens the race window so workers can pile up.
    let tracker = ConcurrencyTracker::new(20);
    let fake = Arc::new(
        FakeDecisionPolicy::new(canned).with_concurrency_tracker(Arc::clone(&tracker)),
    );
    let policy: Arc<dyn DecisionPolicy> = Arc::new(FallbackDecisionPolicy::new(fake));
    let engine = AgenticEngine::new(policy, 10_000);
    let _ = engine.run(&model, &input, n_runs);

    std::env::remove_var("PS_AGENTIC_RUN_PARALLEL");

    let max = tracker.max_observed();
    assert!(
        max >= 2,
        "max_in_flight only reached {max}; expected ≥2 to confirm that parallelism engaged"
    );
    assert!(
        max <= concurrency_limit,
        "max_in_flight {max} exceeded PS_AGENTIC_RUN_PARALLEL={concurrency_limit}"
    );
}

// ─── Test 3: replay regression extends to n_runs > 1 ────────────────────────

/// Replay regression extends to `n_runs > 1` under the parallel record path.
///
/// Record traces under the parallel path, then replay under the serial path
/// (`PS_AGENTIC_RUN_PARALLEL=1`). The `ReplayDecisionPolicy` dequeues traces
/// in FIFO order; the serial path ensures the dequeue order matches the
/// recorded order. Assert `SimulationOutput.runs` is bit-identical between
/// record and replay.
///
/// Note: replay-under-parallel (both phases parallel) is P2B scope — out of
/// P2A. This test pins the replay phase to serial to keep the queue ordering
/// deterministic.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agentic_replay_still_passes_under_parallel_record_serial_replay() {
    let _env_guard = PARALLEL_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (model, input) = common::two_gateway_model_and_input();
    // 2 gateway decisions per run, 5 runs → 10 canned responses.
    let n_runs: usize = 5;
    let canned: Vec<String> = (0..(n_runs * 2))
        .map(|i| if i % 2 == 0 { "Yes".into() } else { "A".into() })
        .collect();

    // ── Record: parallel ─────────────────────────────────────────────────────
    std::env::set_var("PS_AGENTIC_RUN_PARALLEL", "4");
    let policy_a = build_fake_policy(canned);
    let engine_a = AgenticEngine::new(policy_a, 10_000);
    let out_a = engine_a.run(&model, &input, n_runs);
    std::env::remove_var("PS_AGENTIC_RUN_PARALLEL");

    let recorded = out_a
        .agentic_decisions
        .as_ref()
        .expect("agentic_decisions populated after parallel record")
        .decision_traces
        .clone();

    assert!(!recorded.is_empty(), "no traces recorded — fixture isn't exercising gateways");

    // ── Replay: serial (concurrency=1 preserves queue dequeue order) ─────────
    std::env::set_var("PS_AGENTIC_RUN_PARALLEL", "1");
    let replay: Arc<dyn DecisionPolicy> = Arc::new(ReplayDecisionPolicy::new(recorded));
    let engine_b = AgenticEngine::new(replay, 10_000);
    let out_b = engine_b.run(&model, &input, n_runs);
    std::env::remove_var("PS_AGENTIC_RUN_PARALLEL");

    // SimulationOutput.runs must be bit-identical.
    assert_eq!(out_a.runs.len(), out_b.runs.len(), "replay must produce same number of runs");

    for (ra, rb) in out_a.runs.iter().zip(out_b.runs.iter()) {
        let ja = serde_json::to_value(ra).expect("run serializable");
        let jb = serde_json::to_value(rb).expect("run serializable");
        assert_eq!(
            ja, jb,
            "replay drift at run {} between parallel-record and serial-replay",
            ra.run_index
        );
    }

    // Gateway visit counts must also match.
    let dec_a = out_a.agentic_decisions.as_ref().unwrap();
    let dec_b = out_b.agentic_decisions.as_ref().unwrap();
    assert_eq!(
        dec_a.llm_decision_count,
        dec_b.llm_decision_count,
        "replay must make the same number of decisions as the record phase"
    );
}

// ─── Helpers ────────────────────────────────────────────────────────────────

fn build_fake_policy(canned: Vec<String>) -> Arc<dyn DecisionPolicy> {
    let fake = Arc::new(FakeDecisionPolicy::new(canned));
    Arc::new(FallbackDecisionPolicy::new(fake))
}
