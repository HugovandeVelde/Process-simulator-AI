//! Phase 7 calibration sanity test — spec §11.4.
//!
//! ## Purpose
//!
//! Validates that the LLM's emitted `issue_probability` values for `Low`-hint
//! tasks produce observed issue-fire rates within the spec-mandated bounds when
//! the engine performs its per-case `Bernoulli(probability × strength)` roll:
//!
//! | `realism_strength` | Expected observed issue rate |
//! |----|------|
//! | 0.0 | exactly 0% (strength collapses all probabilities to 0) |
//! | 1.0 | within [0.5%, 5%] (Low hint → ~1% emitted probability × LLM variance) |
//! | 0.5 | within [0.2%, 3%] and approximately half the 1.0 rate |
//!
//! ## How to run
//!
//! This test is `#[ignore]` because it requires a live Ollama instance with the
//! agentic model loaded (`PS_AGENTIC_MODEL`, default `gemma4:e4b`). It must NOT
//! run in normal CI — it is a manual validation gate before declaring v1 done.
//!
//! ```bash
//! PS_AGENTIC_MODEL=gemma4:e4b \
//!   cargo test -p process-simulator --test calibration_sanity \
//!   -- --ignored --nocapture
//! ```
//!
//! ## Calibration guidance
//!
//! If the `strength=1.0` rate is consistently outside `[0.5%, 5%]`, the LLM is
//! over- or under-stating `issue_probability` for `Low` hints. Calibrate by
//! revising the prompt wording in `decide_quality_outcome` (e.g., add "Low
//! likelihood means roughly 1 in 100 tasks has an issue — your
//! `issue_probability` should usually be near 0.01"). Re-run before shipping.
//!
//! ## Mode-A vs Mode-B accuracy check
//!
//! Run with `PS_AGENTIC_QUALITY_MODE=think_on` and compare rates. If they
//! differ by more than 50%, Mode A may be unreliable for QualityOutcome and
//! Mode B should become the default for that kind.
//!
//! ## What "observed issue rate" means here
//!
//! `quality_outcome_count` in `AgenticDecisions` counts the number of task
//! completions where the engine's Bernoulli roll fired (i.e., the LLM returned
//! a non-zero probability AND the roll came up true). Dividing by the total
//! task completions across all runs gives the observed rate.

// This test requires a live Ollama instance — it is excluded from normal CI.
// Run manually per the instructions above.
#![allow(dead_code)]

mod common;

use std::sync::Arc;

use simulator_domain::model::{ProcessElement, ProcessModel};
use simulator_domain::parameter_set::{
    IssueLikelihoodHint, JoinMode,
};
use simulator_domain::ports::{DecisionPolicy, SimulationEngine};
use simulator_domain::sim_io::{
    ActorSpec, DistributionSpec, SimulationInput, TaskSpec, TimeUnit,
};
use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
use simulator_engines::{AgenticEngine, FallbackDecisionPolicy};

// ─────────────────────────────────────────────────────────────────────────────
// Env-var serialisation lock
// ─────────────────────────────────────────────────────────────────────────────

static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

// ─────────────────────────────────────────────────────────────────────────────
// Fixture: small linear model, 5 tasks, all Low issue hint, no gateways
// ─────────────────────────────────────────────────────────────────────────────
//
// Topology: Start → T1 → T2 → T3 → T4 → T5 → End
//
// All tasks use `agentic_issue_hint: Low` (~1% expected issue probability).
// No gateways — all gateway decisions are absent, so 100 cases × 5 tasks = 500
// task completions total. This keeps the calibration harness fast and focused.

const N_TASKS: usize = 5;
const N_CASES: usize = 100;

fn linear_model_all_low_hint() -> (ProcessModel, SimulationInput) {
    let task_ids: Vec<String> = (1..=N_TASKS).map(|i| format!("T{i}")).collect();

    let mut nodes = vec![
        GraphNode { id: "S".into(), name: "Start".into(), kind: NodeKind::StartEvent },
    ];
    for id in &task_ids {
        nodes.push(GraphNode { id: id.clone(), name: id.clone(), kind: NodeKind::Task });
    }
    nodes.push(GraphNode { id: "End".into(), name: "End".into(), kind: NodeKind::EndEvent });

    // Edges: S → T1 → T2 → ... → T5 → End
    let mut edges = vec![
        GraphEdge {
            id: "e_start".into(),
            source_id: "S".into(),
            target_id: task_ids[0].clone(),
            name: None,
            condition_expression: None,
            is_default: false,
            is_message_flow: false,
        },
    ];
    for i in 0..(N_TASKS - 1) {
        edges.push(GraphEdge {
            id: format!("e{}", i + 1),
            source_id: task_ids[i].clone(),
            target_id: task_ids[i + 1].clone(),
            name: None,
            condition_expression: None,
            is_default: false,
            is_message_flow: false,
        });
    }
    edges.push(GraphEdge {
        id: "e_end".into(),
        source_id: task_ids[N_TASKS - 1].clone(),
        target_id: "End".into(),
        name: None,
        condition_expression: None,
        is_default: false,
        is_message_flow: false,
    });

    let graph = ProcessGraph {
        nodes,
        edges,
        start_node_ids: vec!["S".into()],
        end_node_ids: vec!["End".into()],
    };

    let model = ProcessModel {
        graph: Some(graph),
        tasks: task_ids
            .iter()
            .map(|id| ProcessElement { name: id.clone(), element_type: "Task".into() })
            .collect(),
        ..ProcessModel::default()
    };

    let make_task = |name: &str| TaskSpec {
        task_name: name.to_string(),
        graph_node_id: Some(name.to_string()),
        distribution: DistributionSpec::Fixed { value: 10.0 }, // 10 min baseline
        unit: TimeUnit::Minutes,
        resource: None,
        ignore_duration: false,
        dependencies: Vec::new(),
        limitation: None,
        conditions: Vec::new(),
        cost_distribution: None,
        branch_dependencies: Vec::new(),
        join_mode: JoinMode::default(),
        priority: None,
        reneging: None,
        // Low hint → ~1% base issue probability from the LLM.
        agentic_issue_hint: Some(IssueLikelihoodHint::Low),
        max_rework_per_task: Some(1), // allow one rework to keep total duration bounded
        agentic_duration_volatility: None, // Low (default)
    };

    let input = SimulationInput {
        actors: vec![ActorSpec {
            name: "Worker".into(),
            count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
            cost_distribution: None,
            shift_start_minutes: None,
            shift_duration_minutes: None,
            availability_weekly: None,
            queue_discipline: None,
        }],
        tasks: task_ids.iter().map(|id| make_task(id)).collect(),
        gateways: vec![],
        ..SimulationInput::default()
    };

    (model, input)
}

/// Compute the observed issue-fire rate as a fraction in [0.0, 1.0].
///
/// `quality_outcome_count` in `AgenticDecisions` counts how many task
/// completions had their Bernoulli roll fire. Dividing by
/// `N_CASES × N_TASKS` (the expected total completions in a linear model
/// without rework cycles) gives the observed rate.
///
/// Note: rework re-enqueues add extra completions, so the denominator can
/// exceed `N_CASES × N_TASKS` in practice. We use the actual run count ×
/// expected tasks as a conservative denominator — this slightly under-estimates
/// the rate but keeps the math simple and the assertion conservative.
fn observed_issue_rate(quality_outcome_count: u32, n_runs: usize) -> f64 {
    let denominator = (n_runs * N_TASKS) as f64;
    quality_outcome_count as f64 / denominator
}

// ─────────────────────────────────────────────────────────────────────────────
// Calibration test (ignored — requires live Ollama)
// ─────────────────────────────────────────────────────────────────────────────

/// Calibration sanity gate: Low-hint tasks at three realism-strength levels.
///
/// This test requires `PS_AGENTIC_MODEL=gemma4:e4b` (or another model set via
/// the env var) and a live Ollama instance. Run manually:
///
/// ```bash
/// PS_AGENTIC_MODEL=gemma4:e4b \
///   cargo test -p process-simulator --test calibration_sanity \
///   quality_outcome_low_hint_issue_rate_calibration -- --ignored --nocapture
/// ```
///
/// Pass criteria (spec §11.4):
/// - `strength=0.0`: exactly 0% issue rate.
/// - `strength=1.0`: within [0.5%, 5%].
/// - `strength=0.5`: within [0.2%, 3%], approximately half the 1.0 rate.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires live Ollama instance with PS_AGENTIC_MODEL loaded; run manually"]
async fn quality_outcome_low_hint_issue_rate_calibration() {
    use simulator_adapters_llm::OllamaDecisionPolicy;

    let (model, input) = linear_model_all_low_hint();

    // Build an Ollama-backed policy (the real LLM path).
    // OllamaDecisionPolicy::from_env() reads PS_AGENTIC_MODEL, OLLAMA_URL,
    // PS_AGENTIC_NUM_CTX, PS_AGENTIC_THINK_BUDGET etc. from the environment.
    let ollama_policy = Arc::new(OllamaDecisionPolicy::from_env());
    let policy: Arc<dyn DecisionPolicy> = Arc::new(FallbackDecisionPolicy::new(ollama_policy));

    // ── Strength 0.0 ──────────────────────────────────────────────────────────
    let rate_0 = {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        std::env::set_var("PS_AGENTIC_QUALITY_OUTCOME", "on");
        std::env::set_var("PS_AGENTIC_DURATION_MOD", "off"); // isolate quality
        std::env::set_var("PS_AGENTIC_RUN_PARALLEL", "1");

        let mut input_s0 = input.clone();
        input_s0.agentic_realism_strength = Some(0.0);

        let engine = AgenticEngine::new(Arc::clone(&policy), 10_000);
        let out = engine.run(&model, &input_s0, N_CASES);

        std::env::remove_var("PS_AGENTIC_QUALITY_OUTCOME");
        std::env::remove_var("PS_AGENTIC_DURATION_MOD");
        std::env::remove_var("PS_AGENTIC_RUN_PARALLEL");

        let ad = out.agentic_decisions.expect("agentic_decisions present");
        eprintln!(
            "[calibration] strength=0.0: quality_outcome_count={}, fallbacks={}",
            ad.quality_outcome_count, ad.quality_outcome_fallbacks
        );
        observed_issue_rate(ad.quality_outcome_count, N_CASES)
    };

    // ── Strength 1.0 ──────────────────────────────────────────────────────────
    let rate_1 = {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        std::env::set_var("PS_AGENTIC_QUALITY_OUTCOME", "on");
        std::env::set_var("PS_AGENTIC_DURATION_MOD", "off");
        std::env::set_var("PS_AGENTIC_RUN_PARALLEL", "1");

        let mut input_s1 = input.clone();
        input_s1.agentic_realism_strength = Some(1.0);

        let engine = AgenticEngine::new(Arc::clone(&policy), 10_000);
        let out = engine.run(&model, &input_s1, N_CASES);

        std::env::remove_var("PS_AGENTIC_QUALITY_OUTCOME");
        std::env::remove_var("PS_AGENTIC_DURATION_MOD");
        std::env::remove_var("PS_AGENTIC_RUN_PARALLEL");

        let ad = out.agentic_decisions.expect("agentic_decisions present");
        eprintln!(
            "[calibration] strength=1.0: quality_outcome_count={}, fallbacks={}",
            ad.quality_outcome_count, ad.quality_outcome_fallbacks
        );
        observed_issue_rate(ad.quality_outcome_count, N_CASES)
    };

    // ── Strength 0.5 ──────────────────────────────────────────────────────────
    let rate_05 = {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        std::env::set_var("PS_AGENTIC_QUALITY_OUTCOME", "on");
        std::env::set_var("PS_AGENTIC_DURATION_MOD", "off");
        std::env::set_var("PS_AGENTIC_RUN_PARALLEL", "1");

        let mut input_s05 = input.clone();
        input_s05.agentic_realism_strength = Some(0.5);

        let engine = AgenticEngine::new(Arc::clone(&policy), 10_000);
        let out = engine.run(&model, &input_s05, N_CASES);

        std::env::remove_var("PS_AGENTIC_QUALITY_OUTCOME");
        std::env::remove_var("PS_AGENTIC_DURATION_MOD");
        std::env::remove_var("PS_AGENTIC_RUN_PARALLEL");

        let ad = out.agentic_decisions.expect("agentic_decisions present");
        eprintln!(
            "[calibration] strength=0.5: quality_outcome_count={}, fallbacks={}",
            ad.quality_outcome_count, ad.quality_outcome_fallbacks
        );
        observed_issue_rate(ad.quality_outcome_count, N_CASES)
    };

    eprintln!(
        "[calibration] Observed rates — strength=0.0: {:.2}% | strength=1.0: {:.2}% | strength=0.5: {:.2}%",
        rate_0 * 100.0, rate_1 * 100.0, rate_05 * 100.0
    );

    // ── Assertions (spec §11.4) ───────────────────────────────────────────────

    // strength=0.0 → exactly 0% (effective_p = p × 0.0 = 0.0 always).
    assert_eq!(
        rate_0, 0.0,
        "strength=0.0: observed issue rate must be exactly 0% (effective_p = 0 always); \
         got {:.4}%",
        rate_0 * 100.0
    );

    // strength=1.0 → within [0.5%, 5%] for Low hint.
    assert!(
        rate_1 >= 0.005,
        "strength=1.0: observed rate {:.2}% is below the [0.5%, 5%] lower bound. \
         The LLM may be underestimating issue_probability for Low hints. \
         Revise the prompt: add 'Low likelihood means roughly 1 in 100 tasks — \
         issue_probability should be near 0.01.'",
        rate_1 * 100.0
    );
    assert!(
        rate_1 <= 0.05,
        "strength=1.0: observed rate {:.2}% exceeds the [0.5%, 5%] upper bound. \
         The LLM is overestimating issue_probability for Low hints. \
         Revise the prompt to emphasise that 'Low' means rare (near 1%).",
        rate_1 * 100.0
    );

    // strength=0.5 → within [0.2%, 3%].
    assert!(
        rate_05 >= 0.002,
        "strength=0.5: observed rate {:.2}% is below the [0.2%, 3%] lower bound.",
        rate_05 * 100.0
    );
    assert!(
        rate_05 <= 0.03,
        "strength=0.5: observed rate {:.2}% exceeds the [0.2%, 3%] upper bound.",
        rate_05 * 100.0
    );

    // strength=0.5 should be approximately half the strength=1.0 rate.
    // Allow ±50% relative tolerance (the halving is an expectation, not an exact law).
    if rate_1 > 0.0 {
        let ratio = rate_05 / rate_1;
        eprintln!("[calibration] rate_0.5 / rate_1.0 = {ratio:.3} (expected ~0.5)");
        assert!(
            ratio >= 0.25 && ratio <= 0.75,
            "strength=0.5 rate ({:.2}%) should be roughly half the strength=1.0 rate ({:.2}%). \
             Got ratio {ratio:.3}. The linear Bernoulli scaling may not be working correctly.",
            rate_05 * 100.0, rate_1 * 100.0
        );
    }

    eprintln!("[calibration] PASSED — all rate assertions within spec bounds.");
}
