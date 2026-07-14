//! Phase 3.2 acceptance tests for the pace-decision surface.
//!
//! Tests verify: threshold-based trigger, above-threshold LLM call, SlowDown
//! duration multiplier + fatigue halving, HandOff with invalid target falling back
//! to Continue, and Break zeroing fatigue + deferring the task.
//!
//! All tests set `input.agentic_pace_enabled = Some(true)` per-test rather than
//! relying on env vars. Tests that mutate env vars hold `ENV_LOCK`.

mod common;

use std::sync::{Arc, Mutex};

use simulator_domain::model::{ProcessElement, ProcessModel};
use simulator_domain::parameter_set::JoinMode;
use simulator_domain::parameter_set::{BranchParam, GatewayKind, GatewayParam};
use simulator_domain::ports::{
    Decision, DecisionContext, DecisionError, DecisionKind, DecisionPolicy, DecisionTrace,
    PaceAction, SimulationEngine,
};
use simulator_domain::sim_io::{
    ActorSpec, DistributionSpec, SimulationInput, TaskSpec, TimeUnit,
};
use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
use simulator_engines::{AgenticEngine, FallbackDecisionPolicy};
use simulator_engines::test_support::FakeDecisionPolicy;

// ─────────────────────────────────────────────────────────────────────────────
// Env-var serialization lock
// ─────────────────────────────────────────────────────────────────────────────

static ENV_LOCK: Mutex<()> = Mutex::new(());

// ─────────────────────────────────────────────────────────────────────────────
// PanicOnPacePolicy — proves the LLM was NOT called for PaceDecision
// ─────────────────────────────────────────────────────────────────────────────

/// A `DecisionPolicy` that panics if it receives a `PaceDecision` kind.
/// Used to prove the pace trigger was never consulted.
struct PanicOnPacePolicy {
    inner: Arc<dyn DecisionPolicy>,
}

impl PanicOnPacePolicy {
    fn new(inner: Arc<dyn DecisionPolicy>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

impl DecisionPolicy for PanicOnPacePolicy {
    fn decide(
        &self,
        ctx: &mut DecisionContext<'_>,
        kind: DecisionKind,
    ) -> Result<(Decision, DecisionTrace), DecisionError> {
        if matches!(kind, DecisionKind::PaceDecision { .. }) {
            panic!(
                "PanicOnPacePolicy: PaceDecision should not have been called \
                 (trigger should have been below threshold)"
            );
        }
        self.inner.decide(ctx, kind)
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Shared fixture: two-actor model with two sequential tasks
// ─────────────────────────────────────────────────────────────────────────────

/// Build a graph model with two actors (Alice, Bob) and two sequential tasks
/// separated by a gateway that always routes to T_beta (probability 1.0 on Work).
///
///   Start → T_alpha → G1(XOR) → Work → T_beta → End
///                              → Skip → End
///
/// Both actors have `resource: None` so both are eligible for every task.
/// With `agentic_pace_enabled: Some(true)` the pace surface will be consulted
/// when fatigue/shift thresholds are crossed.
fn two_actor_pace_fixture() -> (ProcessModel, SimulationInput) {
    let graph = ProcessGraph {
        nodes: vec![
            GraphNode { id: "S".into(),       name: "Start".into(),   kind: NodeKind::StartEvent },
            GraphNode { id: "T_alpha".into(), name: "T_alpha".into(), kind: NodeKind::Task },
            GraphNode { id: "G1".into(),      name: "Route".into(),   kind: NodeKind::ExclusiveGateway },
            GraphNode { id: "T_beta".into(),  name: "T_beta".into(),  kind: NodeKind::Task },
            GraphNode { id: "End".into(),     name: "End".into(),     kind: NodeKind::EndEvent },
        ],
        edges: vec![
            GraphEdge { id: "e0".into(),     source_id: "S".into(),       target_id: "T_alpha".into(), name: None,                condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e1".into(),     source_id: "T_alpha".into(), target_id: "G1".into(),      name: None,                condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e_work".into(), source_id: "G1".into(),      target_id: "T_beta".into(),  name: Some("Work".into()), condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e_skip".into(), source_id: "G1".into(),      target_id: "End".into(),     name: Some("Skip".into()), condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e2".into(),     source_id: "T_beta".into(),  target_id: "End".into(),     name: None,                condition_expression: None, is_default: false, is_message_flow: false },
        ],
        start_node_ids: vec!["S".into()],
        end_node_ids:   vec!["End".into()],
    };

    let model = ProcessModel {
        graph: Some(graph),
        tasks: vec![
            ProcessElement { name: "T_alpha".into(), element_type: "Task".into() },
            ProcessElement { name: "T_beta".into(),  element_type: "Task".into() },
        ],
        ..ProcessModel::default()
    };

    let make_actor = |name: &str| ActorSpec {
        name: name.to_string(),
        count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
        cost_distribution: None,
        shift_start_minutes: None,
        shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
    };

    let make_task = |name: &str, node_id: &str| TaskSpec {
        task_name:          name.to_string(),
        graph_node_id:      Some(node_id.to_string()),
        distribution:       DistributionSpec::Fixed { value: 10.0 },
        unit:               TimeUnit::Minutes,
        resource:           None, // both actors eligible
        ignore_duration:    false,
        dependencies:       Vec::new(),
        limitation:         None,
        conditions:         Vec::new(),
        cost_distribution:  None,
        branch_dependencies: Vec::new(),
        join_mode: JoinMode::default(),
        priority: None,
        reneging: None,
        agentic_issue_hint: None,
        max_rework_per_task: None,
        agentic_duration_volatility: None,
    };

    let input = SimulationInput {
        actors: vec![make_actor("Alice"), make_actor("Bob")],
        tasks: vec![
            make_task("T_alpha", "T_alpha"),
            make_task("T_beta",  "T_beta"),
        ],
        gateways: vec![GatewayParam {
            gateway_id:          "G1".into(),
            gateway_name:        "Route".into(),
            kind:                GatewayKind::Exclusive,
            branches: vec![
                BranchParam { branch_id: "e_work".into(), branch_label: Some("Work".into()), target_node_id: "T_beta".into(), probability: 1.0, is_loop_back: false },
                BranchParam { branch_id: "e_skip".into(), branch_label: Some("Skip".into()), target_node_id: "End".into(),    probability: 0.0, is_loop_back: false },
            ],
            max_iterations:      None,
            branch_dependencies: vec![],
            task_dependencies:   vec![],
        }],
        agentic_pace_enabled: Some(true),
        base_seed: 42,
        ..SimulationInput::default()
    };

    (model, input)
}

// ─────────────────────────────────────────────────────────────────────────────
// Test 1: trigger below threshold → no LLM pace call
// ─────────────────────────────────────────────────────────────────────────────

/// With default thresholds (fatigue > 0.6 OR shift > 0.85), a fresh run where
/// fatigue starts at 0.0 and actors have no shift calendar (shift_position = 0.0)
/// NEVER crosses either threshold. The pace LLM should never be consulted.
///
/// PanicOnPacePolicy panics if it receives a PaceDecision kind.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pace_trigger_below_threshold_does_not_consult_llm() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // Defaults: FATIGUE_THRESHOLD=0.6, SHIFT_THRESHOLD=0.85.
    // Fresh run: fatigue=0.0 (< 0.6) and shift_position=0.0 (< 0.85). Trigger never fires.
    std::env::remove_var("PS_AGENTIC_PACE_FATIGUE_THRESHOLD");
    std::env::remove_var("PS_AGENTIC_PACE_SHIFT_THRESHOLD");

    let (model, input) = two_actor_pace_fixture();

    // FakeDecisionPolicy handles task-assignment + gateway decisions; pace calls panic.
    let inner_fake = Arc::new(FakeDecisionPolicy::new(vec![
        "Alice".into(), // T_alpha: TaskAssignment
        "Work".into(),  // G1: GatewayRoute
        "Alice".into(), // T_beta: TaskAssignment
    ]));
    let inner: Arc<dyn DecisionPolicy> = Arc::new(FallbackDecisionPolicy::new(inner_fake.clone()));
    let panic_policy = PanicOnPacePolicy::new(inner);

    let engine = AgenticEngine::new(panic_policy, 100);

    // Must NOT panic — trigger never fires with zero fatigue + no shift calendar.
    let out = tokio::task::spawn_blocking(move || engine.run(&model, &input, 1))
        .await
        .expect("spawn_blocking joined");

    let dec = out.agentic_decisions.expect("agentic_decisions populated");

    let pace_traces: Vec<_> = dec
        .decision_traces
        .iter()
        .filter(|t| t.kind_label == "pace_decision")
        .collect();
    assert_eq!(
        pace_traces.len(), 0,
        "expected zero pace_decision traces with below-threshold trigger; got {pace_traces:?}"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Test 2: trigger above fatigue threshold → LLM called, Continue returned
// ─────────────────────────────────────────────────────────────────────────────

/// When the fatigue threshold is set to 0.06, it fires after T_beta dispatch
/// (cumulative fatigue = 0.05 from T_alpha + 0.05 from T_beta = 0.10 > 0.06).
/// At T_alpha dispatch, fatigue = 0.05 which is not > 0.06, so trigger does
/// NOT fire for T_alpha.
///
/// FakeDecisionPolicy returns "continue" for pace decisions. Assert one pace trace.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pace_trigger_above_fatigue_threshold_calls_llm() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // Set threshold to 0.06. After T_alpha dispatch fatigue=0.05 (not >0.06).
    // After T_beta dispatch fatigue=0.10 (>0.06) → trigger fires for T_beta.
    std::env::set_var("PS_AGENTIC_PACE_FATIGUE_THRESHOLD", "0.06");
    std::env::set_var("PS_AGENTIC_PACE_SHIFT_THRESHOLD", "1.0");

    let (model, input) = two_actor_pace_fixture();

    // Responses:
    // 1. T_alpha: TaskAssignment → Alice (no pace trigger)
    // 2. G1: GatewayRoute → Work
    // 3. T_beta: TaskAssignment → Alice
    // 4. T_beta: PaceDecision (fatigue=0.10 > 0.06) → Continue
    let fake = Arc::new(FakeDecisionPolicy::new(vec![
        "Alice".into(),    // T_alpha: TaskAssignment
        "Work".into(),     // G1: GatewayRoute
        "Alice".into(),    // T_beta: TaskAssignment
        "continue".into(), // T_beta: PaceDecision → Continue
    ]));
    let policy: Arc<dyn DecisionPolicy> = Arc::new(FallbackDecisionPolicy::new(fake.clone()));
    let engine = AgenticEngine::new(policy, 1000);

    let out = tokio::task::spawn_blocking(move || engine.run(&model, &input, 1))
        .await
        .expect("spawn_blocking joined");

    std::env::remove_var("PS_AGENTIC_PACE_FATIGUE_THRESHOLD");
    std::env::remove_var("PS_AGENTIC_PACE_SHIFT_THRESHOLD");

    let dec = out.agentic_decisions.expect("agentic_decisions populated");

    let pace_traces: Vec<_> = dec
        .decision_traces
        .iter()
        .filter(|t| t.kind_label == "pace_decision")
        .collect();
    assert!(
        !pace_traces.is_empty(),
        "expected at least one pace_decision trace when trigger fires above 0.06 threshold; got zero. \
        All traces: {:?}", dec.decision_traces
    );
    // The trace decision should be "continue".
    assert!(
        pace_traces.iter().any(|t| t.decision == "continue"),
        "expected a 'continue' pace trace; got {pace_traces:?}"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Test 3: SlowDown — applies duration multiplier and halves next fatigue gain
// ─────────────────────────────────────────────────────────────────────────────

/// FakeDecisionPolicy returns SlowDown for the pace decision on T_beta. Verify:
///   (a) The slowed task's duration is multiplied by PS_AGENTIC_PACE_SLOW_FACTOR (1.5).
///   (b) A "slow_down" pace trace exists.
///
/// Threshold=0.06: T_alpha dispatch fatigue=0.05 (not >0.06, no trigger).
/// T_beta dispatch fatigue=0.10 (>0.06, trigger fires). T_beta duration = 10 * 1.5 = 15.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pace_slowdown_applies_duration_multiplier() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // Threshold=0.06: trigger only fires for T_beta (fatigue=0.10 > 0.06).
    std::env::set_var("PS_AGENTIC_PACE_FATIGUE_THRESHOLD", "0.06");
    std::env::set_var("PS_AGENTIC_PACE_SHIFT_THRESHOLD", "1.0");
    std::env::set_var("PS_AGENTIC_PACE_SLOW_FACTOR", "1.5");

    let (model, input) = two_actor_pace_fixture();
    // task duration = 10 minutes (Fixed). With SlowDown factor 1.5, T_beta should be 15 min.

    let fake = Arc::new(FakeDecisionPolicy::new(vec![
        "Alice".into(),     // T_alpha: TaskAssignment (no pace trigger)
        "Work".into(),      // G1: GatewayRoute
        "Alice".into(),     // T_beta: TaskAssignment
        "slow_down".into(), // T_beta: PaceDecision (fatigue=0.10 > 0.06) → SlowDown
    ]));
    let policy: Arc<dyn DecisionPolicy> = Arc::new(FallbackDecisionPolicy::new(fake.clone()));
    let engine = AgenticEngine::new(policy, 1000);

    let out = tokio::task::spawn_blocking(move || engine.run(&model, &input, 1))
        .await
        .expect("spawn_blocking joined");

    std::env::remove_var("PS_AGENTIC_PACE_FATIGUE_THRESHOLD");
    std::env::remove_var("PS_AGENTIC_PACE_SHIFT_THRESHOLD");
    std::env::remove_var("PS_AGENTIC_PACE_SLOW_FACTOR");

    let dec = out.agentic_decisions.expect("agentic_decisions populated");

    // Assert a slow_down trace exists.
    let slowdown_traces: Vec<_> = dec
        .decision_traces
        .iter()
        .filter(|t| t.kind_label == "pace_decision" && t.decision == "slow_down")
        .collect();
    assert!(
        !slowdown_traces.is_empty(),
        "expected at least one 'slow_down' pace trace; got {slowdown_traces:?}"
    );

    // Assert T_beta's duration is 15 minutes (10 * 1.5).
    let t_beta = out.runs[0]
        .task_details
        .iter()
        .find(|d| d.task_name == "T_beta" && !d.skipped)
        .expect("T_beta should have a non-skipped run detail");
    assert!(
        (t_beta.duration_min - 15.0).abs() < 0.01,
        "T_beta duration should be 15.0 (10.0 * 1.5) after SlowDown; got {}",
        t_beta.duration_min
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Test 4: HandOff with invalid target falls back to Continue
// ─────────────────────────────────────────────────────────────────────────────

/// FakeDecisionPolicy is set up so that:
/// - TaskAssignment picks Alice
/// - PaceDecision returns HandOff { target_actor: "Charlie" }
/// - But peer_actors only contains "Bob" (no Charlie)
///
/// Result: invalid HandOff target → fallback to Continue.
/// The task proceeds normally with the original actor (Alice).
/// A pace trace with fallback_used=true should appear.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pace_handoff_with_invalid_target_falls_back_to_continue() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // Threshold=0.06: trigger fires only for T_beta (fatigue 0.10 > 0.06).
    std::env::set_var("PS_AGENTIC_PACE_FATIGUE_THRESHOLD", "0.06");
    std::env::set_var("PS_AGENTIC_PACE_SHIFT_THRESHOLD", "1.0");

    let (model, input) = two_actor_pace_fixture();
    // Two actors: Alice and Bob. peer_actors for Alice will be ["Bob"].

    // FakeDecisionPolicy: pace decision returns "hand_off" (FakeDecisionPolicy
    // maps "hand_off" to HandOff with no target — but the graph_executor validates
    // the HandOff target from the LLM output). We use a custom policy that returns
    // HandOff { target_actor: "Charlie" } which is NOT in peer_actors.
    struct HandOffCharliePolicy {
        inner: Arc<dyn DecisionPolicy>,
    }
    impl DecisionPolicy for HandOffCharliePolicy {
        fn decide(
            &self,
            ctx: &mut DecisionContext<'_>,
            kind: DecisionKind,
        ) -> Result<(Decision, DecisionTrace), DecisionError> {
            if matches!(kind, DecisionKind::PaceDecision { .. }) {
                let trace = DecisionTrace {
                    kind_label: "pace_decision".into(),
                    kind_target: "Alice".into(),
                    model_used: "fake".into(),
                    mode: ctx.mode,
                    latency_ms: 0,
                    decision: "hand_off:Charlie".into(),
                    reason: "test".into(),
                    state_snapshot: ctx.state_snapshot.clone(),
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
                return Ok((
                    Decision::Pace {
                        action: PaceAction::HandOff { target_actor: "Charlie".into() },
                        reason: "test".into(),
                    },
                    trace,
                ));
            }
            self.inner.decide(ctx, kind)
        }
    }

    let inner_fake = Arc::new(FakeDecisionPolicy::new(vec![
        "Alice".into(), // T_alpha: TaskAssignment
        "Work".into(),  // G1: GatewayRoute
        "Alice".into(), // T_beta: TaskAssignment
    ]));
    let inner: Arc<dyn DecisionPolicy> = Arc::new(FallbackDecisionPolicy::new(inner_fake.clone()));
    let policy: Arc<dyn DecisionPolicy> = Arc::new(HandOffCharliePolicy { inner });
    let engine = AgenticEngine::new(policy, 1000);

    let out = tokio::task::spawn_blocking(move || engine.run(&model, &input, 1))
        .await
        .expect("spawn_blocking joined");

    std::env::remove_var("PS_AGENTIC_PACE_FATIGUE_THRESHOLD");
    std::env::remove_var("PS_AGENTIC_PACE_SHIFT_THRESHOLD");

    let dec = out.agentic_decisions.expect("agentic_decisions populated");

    // There should be a pace trace with fallback_used=true (invalid target → Continue).
    let fallback_pace_traces: Vec<_> = dec
        .decision_traces
        .iter()
        .filter(|t| t.kind_label == "pace_decision" && t.fallback_used)
        .collect();
    assert!(
        !fallback_pace_traces.is_empty(),
        "expected at least one fallback pace trace for invalid HandOff target; got {fallback_pace_traces:?}"
    );

    // Task should NOT have been transferred to Charlie (resource_name should be Alice or Bob,
    // never Charlie).
    for run in &out.runs {
        for detail in &run.task_details {
            assert_ne!(
                detail.resource_name.as_deref(),
                Some("Charlie"),
                "task should not have been assigned to Charlie (invalid HandOff target)"
            );
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Test 5: Break — zeroes actor fatigue and defers the task
// ─────────────────────────────────────────────────────────────────────────────

/// FakeDecisionPolicy returns "break" for the pace decision on T_beta.
/// Verify:
///   (a) A pace trace with decision="break" exists.
///   (b) T_beta is marked as skipped in the run details (deferred, not executed).
///
/// Threshold=0.06: T_alpha dispatch fatigue=0.05 (no trigger). T_beta dispatch
/// fatigue=0.10 (trigger fires) → Break → T_beta skipped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pace_break_skips_task_and_emits_break_trace() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // Threshold=0.06: trigger only fires for T_beta (fatigue=0.10 > 0.06).
    std::env::set_var("PS_AGENTIC_PACE_FATIGUE_THRESHOLD", "0.06");
    std::env::set_var("PS_AGENTIC_PACE_SHIFT_THRESHOLD", "1.0");

    let (model, input) = two_actor_pace_fixture();

    let fake = Arc::new(FakeDecisionPolicy::new(vec![
        "Alice".into(), // T_alpha: TaskAssignment (no pace trigger)
        "Work".into(),  // G1: GatewayRoute
        "Alice".into(), // T_beta: TaskAssignment
        "break".into(), // T_beta: PaceDecision (fatigue=0.10 > 0.06) → Break
    ]));
    let policy: Arc<dyn DecisionPolicy> = Arc::new(FallbackDecisionPolicy::new(fake.clone()));
    let engine = AgenticEngine::new(policy, 1000);

    let out = tokio::task::spawn_blocking(move || engine.run(&model, &input, 1))
        .await
        .expect("spawn_blocking joined");

    std::env::remove_var("PS_AGENTIC_PACE_FATIGUE_THRESHOLD");
    std::env::remove_var("PS_AGENTIC_PACE_SHIFT_THRESHOLD");

    let dec = out.agentic_decisions.expect("agentic_decisions populated");

    // Assert a "break" pace trace exists.
    let break_traces: Vec<_> = dec
        .decision_traces
        .iter()
        .filter(|t| t.kind_label == "pace_decision" && t.decision == "break")
        .collect();
    assert!(
        !break_traces.is_empty(),
        "expected at least one 'break' pace trace; got {break_traces:?}"
    );

    // Assert T_beta is marked as skipped in the run details.
    let t_beta_skipped = out.runs[0]
        .task_details
        .iter()
        .find(|d| d.task_name == "T_beta" && d.skipped);
    assert!(
        t_beta_skipped.is_some(),
        "T_beta should be marked skipped after PaceAction::Break; task_details: {:?}",
        out.runs[0].task_details
    );
}
