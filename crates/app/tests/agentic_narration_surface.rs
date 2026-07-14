//! Phase 3.3 acceptance tests for the trace-narration surface.
//!
//! These tests verify:
//! 1. Narration is disabled by default (narration_text == None, no traces).
//! 2. When enabled, the LLM is called once and narration_text is populated.
//! 3. Empty response yields narration_text == None (with trace still recorded).
//! 4. Narration is called exactly once per simulation (not per run).
//! 5. When the policy errors, narration_text stays None (no crash).
//!
//! All tests use `input.agentic_narration_enabled = Some(true/false)` rather
//! than env vars to avoid cross-test interference.

mod common;

use std::sync::{Arc, Mutex};

use simulator_domain::model::{ProcessElement, ProcessModel};
use simulator_domain::parameter_set::JoinMode;
// No gateway types needed — narration is a post-simulation surface with no gateways in the fixture.
use simulator_domain::ports::{
    Decision, DecisionContext, DecisionError, DecisionKind, DecisionPolicy, DecisionTrace,
    SimulationEngine,
};
use simulator_domain::sim_io::{
    ActorSpec, DistributionSpec, SimulationInput, TaskSpec, TimeUnit,
};
use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
use simulator_engines::{AgenticEngine, FallbackDecisionPolicy};
use simulator_engines::test_support::FakeDecisionPolicy;

// ─────────────────────────────────────────────────────────────────────────────
// Shared fixture: single-actor linear model (no gateways needed for narration)
// ─────────────────────────────────────────────────────────────────────────────

/// Build a minimal graph model with one actor and two sequential tasks.
/// No gateways — narration is a post-simulation surface that runs regardless.
///
///   Start → T_work → End
fn single_actor_fixture() -> (ProcessModel, SimulationInput) {
    let graph = ProcessGraph {
        nodes: vec![
            GraphNode { id: "S".into(),      name: "Start".into(),  kind: NodeKind::StartEvent },
            GraphNode { id: "T_work".into(), name: "T_work".into(), kind: NodeKind::Task },
            GraphNode { id: "End".into(),    name: "End".into(),    kind: NodeKind::EndEvent },
        ],
        edges: vec![
            GraphEdge { id: "e0".into(), source_id: "S".into(),      target_id: "T_work".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e1".into(), source_id: "T_work".into(), target_id: "End".into(),    name: None, condition_expression: None, is_default: false, is_message_flow: false },
        ],
        start_node_ids: vec!["S".into()],
        end_node_ids:   vec!["End".into()],
    };

    let model = ProcessModel {
        graph: Some(graph),
        tasks: vec![
            ProcessElement { name: "T_work".into(), element_type: "Task".into() },
        ],
        ..ProcessModel::default()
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
        tasks: vec![TaskSpec {
            task_name: "T_work".to_string(),
            graph_node_id: Some("T_work".to_string()),
            distribution: DistributionSpec::Fixed { value: 5.0 },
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
            agentic_issue_hint: None,
            max_rework_per_task: None,
            agentic_duration_volatility: None,
        }],
        gateways: vec![],
        base_seed: 42,
        ..SimulationInput::default()
    };

    (model, input)
}

// ─────────────────────────────────────────────────────────────────────────────
// CountingNarrationPolicy — counts TraceNarration calls
// ─────────────────────────────────────────────────────────────────────────────

/// A policy that tracks how many `TraceNarration` calls it receives, and
/// returns a canned narration text. All other decision kinds are forwarded
/// to an inner `FakeDecisionPolicy`.
struct CountingNarrationPolicy {
    narration_response: String,
    narration_call_count: Mutex<usize>,
    inner: Arc<FakeDecisionPolicy>,
}

impl CountingNarrationPolicy {
    fn new(narration_text: impl Into<String>, inner_responses: Vec<String>) -> Arc<Self> {
        Arc::new(Self {
            narration_response: narration_text.into(),
            narration_call_count: Mutex::new(0),
            inner: Arc::new(FakeDecisionPolicy::new(inner_responses)),
        })
    }

    fn narration_call_count(&self) -> usize {
        *self.narration_call_count.lock().unwrap()
    }
}

impl DecisionPolicy for CountingNarrationPolicy {
    fn decide(
        &self,
        ctx: &mut DecisionContext<'_>,
        kind: DecisionKind,
    ) -> Result<(Decision, DecisionTrace), DecisionError> {
        if let DecisionKind::TraceNarration { ref simulation_summary } = kind {
            *self.narration_call_count.lock().unwrap() += 1;
            let text = self.narration_response.clone();
            let trace = DecisionTrace {
                kind_label: "trace_narration".into(),
                kind_target: "run_summary".into(),
                model_used: "counting-fake".into(),
                mode: ctx.mode,
                latency_ms: 0,
                decision: text.clone(),
                reason: String::new(),
                state_snapshot: simulation_summary.clone(),
                fallback_used: false,
                fallback_reason: None,
                run_idx: None,
                seq_in_run: None,
                cache_hit: None,
                cache_original_latency_ms: None,
                instance_url: None,
                available_edges: None,
                input_tokens: None,
                output_tokens: None,
            };
            Ok((Decision::Narration { text }, trace))
        } else {
            self.inner.decide(ctx, kind)
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Test 1: narration disabled by default → narration_text == None, no traces
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn narration_disabled_by_default_produces_none() {
    let (model, mut input) = single_actor_fixture();
    // Explicitly disable via per-request field (mirrors what the default is when unset).
    input.agentic_narration_enabled = None; // resolver falls back to env var, which defaults false

    // Ensure the env var is unset so the default (false) kicks in.
    std::env::remove_var("PS_AGENTIC_NARRATION_ENABLED");

    let policy = CountingNarrationPolicy::new("should not appear", vec![]);
    let engine = AgenticEngine::new(
        Arc::new(FallbackDecisionPolicy::new(policy.clone())),
        100,
    );

    let out = tokio::task::spawn_blocking(move || engine.run(&model, &input, 1))
        .await
        .expect("spawn_blocking joined");

    let dec = out.agentic_decisions.expect("agentic_decisions present");

    assert_eq!(
        dec.narration_text, None,
        "narration_text must be None when narration is disabled"
    );

    let narration_traces: Vec<_> = dec
        .decision_traces
        .iter()
        .filter(|t| t.kind_label == "trace_narration")
        .collect();
    assert_eq!(
        narration_traces.len(), 0,
        "no trace_narration traces expected when disabled; got {narration_traces:?}"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Test 2: narration enabled → LLM called, narration_text populated
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn narration_enabled_calls_llm_and_populates_text() {
    let (model, mut input) = single_actor_fixture();
    input.agentic_narration_enabled = Some(true);

    const EXPECTED: &str = "The simulation completed 100 runs with strong throughput.";

    let policy = CountingNarrationPolicy::new(EXPECTED, vec![]);
    let engine = AgenticEngine::new(
        Arc::new(FallbackDecisionPolicy::new(policy.clone())),
        100,
    );

    let out = tokio::task::spawn_blocking(move || engine.run(&model, &input, 1))
        .await
        .expect("spawn_blocking joined");

    let dec = out.agentic_decisions.expect("agentic_decisions present");

    assert_eq!(
        dec.narration_text.as_deref(),
        Some(EXPECTED),
        "narration_text must match the LLM response"
    );

    let narration_traces: Vec<_> = dec
        .decision_traces
        .iter()
        .filter(|t| t.kind_label == "trace_narration")
        .collect();
    assert_eq!(
        narration_traces.len(), 1,
        "expected exactly one trace_narration trace; got {narration_traces:?}"
    );
    assert_eq!(
        narration_traces[0].kind_target, "run_summary",
        "trace kind_target must be 'run_summary'"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Test 3: empty response → narration_text == None (trace still recorded)
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn narration_empty_response_yields_none_narration_text() {
    let (model, mut input) = single_actor_fixture();
    input.agentic_narration_enabled = Some(true);

    // Return empty text — engine treats this as failure.
    let policy = CountingNarrationPolicy::new("", vec![]);
    let engine = AgenticEngine::new(
        Arc::new(FallbackDecisionPolicy::new(policy.clone())),
        100,
    );

    let out = tokio::task::spawn_blocking(move || engine.run(&model, &input, 1))
        .await
        .expect("spawn_blocking joined");

    let dec = out.agentic_decisions.expect("agentic_decisions present");

    assert_eq!(
        dec.narration_text, None,
        "empty narration text must be treated as absent"
    );

    // The trace IS still recorded for telemetry even though narration_text is None.
    // CountingNarrationPolicy always records a trace; consult_narration_policy passes
    // it into stats.record() before checking the text.
    let narration_traces: Vec<_> = dec
        .decision_traces
        .iter()
        .filter(|t| t.kind_label == "trace_narration")
        .collect();
    assert_eq!(
        narration_traces.len(), 1,
        "trace must still be recorded even when narration text is empty; \
        got {narration_traces:?}"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Test 4: narration called exactly once per simulation (not per run)
// ─────────────────────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn narration_runs_exactly_once_per_simulation() {
    let (model, mut input) = single_actor_fixture();
    input.agentic_narration_enabled = Some(true);

    let policy = CountingNarrationPolicy::new(
        "The process handled all cases within expected bounds.",
        vec![],
    );
    let counting_policy = policy.clone();
    let engine = AgenticEngine::new(
        Arc::new(FallbackDecisionPolicy::new(policy)),
        100,
    );

    // Run 10 iterations — narration must still fire exactly once.
    let out = tokio::task::spawn_blocking(move || engine.run(&model, &input, 10))
        .await
        .expect("spawn_blocking joined");

    assert_eq!(
        counting_policy.narration_call_count(), 1,
        "narration policy must be called exactly once per simulation, not per run"
    );

    let dec = out.agentic_decisions.expect("agentic_decisions present");
    assert!(
        dec.narration_text.is_some(),
        "narration_text must be populated when policy returns non-empty text"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Test 5: policy errors → narration_text stays None (no crash)
// ─────────────────────────────────────────────────────────────────────────────

/// `ErrorOnNarrationPolicy` returns `LlmUnavailable` for `TraceNarration`,
/// and forwards all other decisions to an inner policy.
struct ErrorOnNarrationPolicy;

impl DecisionPolicy for ErrorOnNarrationPolicy {
    fn decide(
        &self,
        _ctx: &mut DecisionContext<'_>,
        kind: DecisionKind,
    ) -> Result<(Decision, DecisionTrace), DecisionError> {
        if matches!(kind, DecisionKind::TraceNarration { .. }) {
            Err(DecisionError::LlmUnavailable("narration unavailable in test".into()))
        } else {
            // No other decision kinds are expected in the single-actor linear fixture.
            Err(DecisionError::LlmUnavailable("fallthrough".into()))
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn narration_falls_back_when_policy_errors() {
    let (model, mut input) = single_actor_fixture();
    input.agentic_narration_enabled = Some(true);

    // Wrap in FallbackDecisionPolicy so errors are absorbed rather than propagated.
    let engine = AgenticEngine::new(
        Arc::new(FallbackDecisionPolicy::new(Arc::new(ErrorOnNarrationPolicy))),
        100,
    );

    let out = tokio::task::spawn_blocking(move || engine.run(&model, &input, 1))
        .await
        .expect("spawn_blocking joined (no panic expected)");

    let dec = out.agentic_decisions.expect("agentic_decisions present");

    // FallbackDecisionPolicy returns Narration { text: "" } for errors.
    // Empty text is treated as None.
    assert_eq!(
        dec.narration_text, None,
        "narration_text must be None when policy errors"
    );
}
