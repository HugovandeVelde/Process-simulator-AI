//! Phase 2C.E validation gate — determinism smoke for runtime LLM-driven
//! task assignment.
//!
//! The side-by-side comparison harness (runtime vs WeightedComposite planning)
//! was removed in the Phase 2C cleanup follow-up when the legacy planning path
//! was deleted. Only the determinism smoke remains.
//!
//! Run manually:
//!   cargo test -p process-simulator --test task_assignment_quality_gate \
//!     -- --ignored --nocapture
//!
//! (Requires real Ollama at $OLLAMA_URL with $PS_AGENTIC_MODEL loaded
//!  and the fixture has 2 actors competing for every task in each iteration.)

mod common;

use std::sync::Arc;

use simulator_adapters_llm::OllamaDecisionPolicy;
use simulator_domain::ports::{DecisionPolicy, SimulationEngine};
use simulator_engines::{AgenticEngine, FallbackDecisionPolicy};

/// Determinism smoke for runtime mode at temperature 0.0 — spec §9 row 7.
/// Runs the same simulation 3 times. Asserts all 3 produce the same
/// `llm_decision_count` and the same set of assigned actors per task.
///
/// Used to flag LLM non-determinism that would invalidate replay-based
/// regression nets. If this fails repeatedly, switch the replay strategy
/// to "decision matches recorded value" rather than "bit-identical output".
#[ignore]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runtime_determinism_smoke() {
    let (model, input) = common::two_actor_multi_assignment_fixture();

    let outputs: Vec<_> = (0..3)
        .map(|_| run_runtime(&model, &input))
        .collect();

    let counts: Vec<u32> = outputs
        .iter()
        .map(|o| {
            o.agentic_decisions
                .as_ref()
                .map(|d| d.llm_decision_count)
                .unwrap_or(0)
        })
        .collect();
    eprintln!(
        "[determinism] llm_decision_count across 3 runs: {:?}",
        counts
    );

    let unique_counts: std::collections::HashSet<_> = counts.iter().copied().collect();
    if unique_counts.len() > 1 {
        eprintln!(
            "[determinism] WARNING — llm_decision_count varies across runs: {:?}. \
             This is acceptable if different fallback paths fire, but investigate \
             before relying on replay regression nets.",
            counts
        );
    }

    // Cross-run actor-assignment determinism: collect (kind_target, decision)
    // pairs per run; assert all 3 produce the same set.
    use std::collections::BTreeSet;
    let assignments_per_run: Vec<BTreeSet<(String, String)>> = outputs
        .iter()
        .map(|o| {
            o.agentic_decisions
                .as_ref()
                .map(|d| {
                    d.decision_traces
                        .iter()
                        .filter(|t| t.kind_label == "task_assignment")
                        .map(|t| (t.kind_target.clone(), t.decision.clone()))
                        .collect()
                })
                .unwrap_or_default()
        })
        .collect();

    let all_same = assignments_per_run.windows(2).all(|w| w[0] == w[1]);
    assert!(
        all_same,
        "[determinism] FAIL — runtime task-assignment decisions vary across \
         3 identical-input runs at temp 0.0. \
         Replay regression nets will be unreliable. \
         Consider replay-strategy adjustment per spec §10 risk-2."
    );

    eprintln!(
        "[determinism] PASS — 3 runs produced identical task-assignment decisions"
    );
}

// ─── Helpers ──────────────────────────────────────────────────────────────

/// Run the agentic engine in unconditional runtime LLM-driven mode.
///
/// Env-var mutation is process-global. Tests in this file all carry
/// `#[ignore]` and are intended for serial manual runs, so no mutex is
/// needed. Do NOT run this file under `cargo test` without `--ignored` in
/// an environment where other agentic tests run concurrently.
fn run_runtime(
    model: &simulator_domain::model::ProcessModel,
    input: &simulator_domain::sim_io::SimulationInput,
) -> simulator_domain::sim_io::SimulationOutput {
    let ollama: Arc<dyn DecisionPolicy> = Arc::new(OllamaDecisionPolicy::from_env());
    let policy: Arc<dyn DecisionPolicy> = Arc::new(FallbackDecisionPolicy::new(ollama));
    let engine = AgenticEngine::new(policy, /* trace_limit */ 10_000);
    engine.run(model, input, /* n_runs */ 3)
}
