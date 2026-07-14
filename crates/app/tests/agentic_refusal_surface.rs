//! Phase 3.1 acceptance tests for the task-refusal surface.
//!
//! All tests that mutate env vars hold `ENV_LOCK` while the engine runs to
//! prevent cross-test contamination (env is process-global in Rust tests).
//!
//! Trigger probability = (queue_factor + fatigue_factor) / 2.
//! Setting `PS_AGENTIC_REFUSAL_QUEUE_THRESHOLD=0` or
//! `PS_AGENTIC_REFUSAL_FATIGUE_THRESHOLD=0` forces factor=1.0 (trigger
//! always fires when the denominator would be zero) — convenient for tests
//! where we want the trigger to always fire regardless of runtime queue/fatigue
//! (which starts at 0.0 during a fresh run).
//!
//! Setting both thresholds to a non-zero value much larger than the actual
//! queue/fatigue (which starts at 0) ensures trigger_prob ≈ 0 and the trigger
//! never fires — used for the "below threshold" test.

mod common;

use std::sync::{Arc, Mutex};

use simulator_domain::model::{ProcessElement, ProcessModel};
use simulator_domain::parameter_set::JoinMode;
use simulator_domain::parameter_set::{BranchParam, GatewayKind, GatewayParam};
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
// Env-var serialization lock
// ─────────────────────────────────────────────────────────────────────────────

/// Process-global mutex to serialize tests that mutate env vars.
static ENV_LOCK: Mutex<()> = Mutex::new(());

// ─────────────────────────────────────────────────────────────────────────────
// PanicPolicy — proves the LLM was NOT called
// ─────────────────────────────────────────────────────────────────────────────

/// A `DecisionPolicy` that panics if it receives a `TaskRefusal` kind.
/// Used to prove the refusal trigger was never consulted.
struct PanicOnRefusalPolicy {
    /// Inner policy to forward non-TaskRefusal decisions to.
    inner: Arc<dyn DecisionPolicy>,
}

impl PanicOnRefusalPolicy {
    fn new(inner: Arc<dyn DecisionPolicy>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

impl DecisionPolicy for PanicOnRefusalPolicy {
    fn decide(
        &self,
        ctx: &mut DecisionContext<'_>,
        kind: DecisionKind,
    ) -> Result<(Decision, DecisionTrace), DecisionError> {
        if matches!(kind, DecisionKind::TaskRefusal { .. }) {
            panic!(
                "PanicOnRefusalPolicy: TaskRefusal should not have been called \
                 (trigger should have been below threshold or feature disabled)"
            );
        }
        self.inner.decide(ctx, kind)
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Shared fixture: three-actor model with two sequential tasks
// ─────────────────────────────────────────────────────────────────────────────

/// Build a minimal graph model with three actors (Alice, Bob, Charlie) and two
/// sequential tasks. No resource constraint so ALL actors are eligible for
/// every task.
///
///   Start → T_alpha → G1(XOR) → Work → T_beta → End
///                              → Skip → End
///
/// With `agentic_refusal_enabled: Some(true)` and
/// `PS_AGENTIC_REFUSAL_QUEUE_THRESHOLD=0` (forces trigger to fire), the refusal
/// surface will be consulted for every task dispatch where ≥1 eligible actor
/// exists.
fn three_actor_model_and_input() -> (ProcessModel, SimulationInput) {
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
        distribution:       DistributionSpec::Fixed { value: 5.0 },
        unit:               TimeUnit::Minutes,
        resource:           None, // all actors eligible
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
        actors: vec![
            make_actor("Alice"),
            make_actor("Bob"),
            make_actor("Charlie"),
        ],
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
        agentic_refusal_enabled: Some(true),
        base_seed: 42,
        ..SimulationInput::default()
    };

    (model, input)
}

// ─────────────────────────────────────────────────────────────────────────────
// Test 1: trigger below threshold → no LLM refusal call
// ─────────────────────────────────────────────────────────────────────────────

/// When queue_length=0 and fatigue=0.0 (both start at 0 during fresh execution),
/// trigger_prob = 0.0. The refusal LLM should never be consulted.
///
/// PanicOnRefusalPolicy wraps a simple gateway-only FakeDecisionPolicy and
/// panics if it ever receives a TaskRefusal kind.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refusal_trigger_below_threshold_does_not_consult_llm() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // Defaults: QUEUE_THRESHOLD=10, FATIGUE_THRESHOLD=0.7.
    // With queue=0 and fatigue=0, trigger_prob = 0.0 → trigger never fires.
    std::env::remove_var("PS_AGENTIC_REFUSAL_QUEUE_THRESHOLD");
    std::env::remove_var("PS_AGENTIC_REFUSAL_FATIGUE_THRESHOLD");

    let (model, mut input) = three_actor_model_and_input();
    // Use only 2 actors (still triggers the >= 2 eligible path) to keep canned responses simple.
    input.actors.truncate(2);

    // FakeDecisionPolicy handles gateway decisions; TaskRefusal calls panic.
    let gateway_fake = Arc::new(FakeDecisionPolicy::new(vec![
        "Alice".into(), // T_alpha assignment
        "Work".into(),  // G1 gateway
        "Alice".into(), // T_beta assignment
    ]));
    let inner: Arc<dyn DecisionPolicy> = Arc::new(FallbackDecisionPolicy::new(gateway_fake.clone()));
    let panic_policy = PanicOnRefusalPolicy::new(inner);

    let engine = AgenticEngine::new(panic_policy, 100);

    // This should NOT panic — trigger never fires with zero queue/fatigue.
    // `engine.run()` bridges async-to-sync internally via block_in_place.
    // Calling it from a multi_thread async context is safe.
    let out = tokio::task::spawn_blocking(move || engine.run(&model, &input, 1))
        .await
        .expect("spawn_blocking joined");

    let dec = out.agentic_decisions.expect("agentic_decisions populated");

    // No task_refusal traces should exist.
    let refusal_traces: Vec<_> = dec
        .decision_traces
        .iter()
        .filter(|t| t.kind_label == "task_refusal")
        .collect();
    assert_eq!(
        refusal_traces.len(), 0,
        "expected zero task_refusal traces with below-threshold trigger; got {refusal_traces:?}"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Test 2: trigger above threshold → LLM call made, actor refuses
// ─────────────────────────────────────────────────────────────────────────────

/// When `PS_AGENTIC_REFUSAL_QUEUE_THRESHOLD=0`, queue_factor=1.0 and
/// `PS_AGENTIC_REFUSAL_FATIGUE_THRESHOLD=0`, fatigue_factor=1.0, so
/// trigger_prob=1.0 — trigger always fires.
///
/// FakeDecisionPolicy is primed to return `refused=true` for the first actor
/// and `refused=false` for the second. Asserts at least one task_refusal trace.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refusal_trigger_above_threshold_calls_llm() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // Force thresholds to 0 so trigger_prob = 1.0 (always fires).
    std::env::set_var("PS_AGENTIC_REFUSAL_QUEUE_THRESHOLD", "0");
    std::env::set_var("PS_AGENTIC_REFUSAL_FATIGUE_THRESHOLD", "0");

    let (model, mut input) = three_actor_model_and_input();
    input.actors.truncate(2); // Alice and Bob only

    // FakeDecisionPolicy responses (in order):
    //   1. TaskAssignment for T_alpha → "Alice"
    //   2. TaskRefusal for T_alpha (Alice consulted) → "true" (refuses)
    //   3. TaskAssignment for T_alpha (excluded Alice) → "Bob"
    //   4. TaskRefusal for T_alpha (Bob consulted) → "false" (accepts)
    //   5. G1 gateway → "Work"
    //   6. TaskAssignment for T_beta → "Alice"
    //   7. TaskRefusal for T_beta (Alice consulted) → "false" (accepts)
    let fake = Arc::new(FakeDecisionPolicy::new(vec![
        "Alice".into(), // T_alpha: TaskAssignment
        "true".into(),  // T_alpha: TaskRefusal (Alice refuses)
        "Bob".into(),   // T_alpha: TaskAssignment (Alice excluded)
        "false".into(), // T_alpha: TaskRefusal (Bob accepts)
        "Work".into(),  // G1: GatewayRoute
        "Alice".into(), // T_beta: TaskAssignment
        "false".into(), // T_beta: TaskRefusal (Alice accepts)
    ]));
    let policy: Arc<dyn DecisionPolicy> =
        Arc::new(FallbackDecisionPolicy::new(fake.clone()));

    let engine = AgenticEngine::new(policy, 1000);
    let out = tokio::task::spawn_blocking(move || {
        engine.run(&model, &input, 1)
    }).await.expect("spawn_blocking joined");

    std::env::remove_var("PS_AGENTIC_REFUSAL_QUEUE_THRESHOLD");
    std::env::remove_var("PS_AGENTIC_REFUSAL_FATIGUE_THRESHOLD");

    let dec = out.agentic_decisions.expect("agentic_decisions populated");

    // At least one task_refusal trace must exist.
    let refusal_traces: Vec<_> = dec
        .decision_traces
        .iter()
        .filter(|t| t.kind_label == "task_refusal")
        .collect();
    assert!(
        !refusal_traces.is_empty(),
        "expected at least one task_refusal trace when trigger fires; got zero"
    );

    // At least one trace should have decision="refused".
    let refused_count = refusal_traces
        .iter()
        .filter(|t| t.decision == "refused")
        .count();
    assert!(
        refused_count >= 1,
        "expected at least one 'refused' trace; got {refusal_traces:?}"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Test 3: actor accepts → original assignment stands
// ─────────────────────────────────────────────────────────────────────────────

/// When the trigger fires and the LLM returns `refused=false`, the originally
/// chosen actor should be kept. Exactly one task_refusal trace with
/// `decision="accepted"` should appear per task.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refusal_accepted_response_keeps_original_assignment() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    std::env::set_var("PS_AGENTIC_REFUSAL_QUEUE_THRESHOLD", "0");
    std::env::set_var("PS_AGENTIC_REFUSAL_FATIGUE_THRESHOLD", "0");

    let (model, mut input) = three_actor_model_and_input();
    input.actors.truncate(2); // Alice and Bob only

    // FakeDecisionPolicy: trigger fires, but all refusal responses are "false" (accept).
    let fake = Arc::new(FakeDecisionPolicy::new(vec![
        "Alice".into(), // T_alpha: TaskAssignment
        "false".into(), // T_alpha: TaskRefusal (Alice accepts)
        "Work".into(),  // G1: GatewayRoute
        "Alice".into(), // T_beta: TaskAssignment
        "false".into(), // T_beta: TaskRefusal (Alice accepts)
    ]));
    let policy: Arc<dyn DecisionPolicy> =
        Arc::new(FallbackDecisionPolicy::new(fake.clone()));

    let engine = AgenticEngine::new(policy, 1000);
    let out = tokio::task::spawn_blocking(move || {
        engine.run(&model, &input, 1)
    }).await.expect("spawn_blocking joined");

    std::env::remove_var("PS_AGENTIC_REFUSAL_QUEUE_THRESHOLD");
    std::env::remove_var("PS_AGENTIC_REFUSAL_FATIGUE_THRESHOLD");

    let dec = out.agentic_decisions.expect("agentic_decisions populated");

    let refusal_traces: Vec<_> = dec
        .decision_traces
        .iter()
        .filter(|t| t.kind_label == "task_refusal")
        .collect();

    // All refusal traces should have decision="accepted".
    let accepted_count = refusal_traces.iter().filter(|t| t.decision == "accepted").count();
    assert_eq!(
        accepted_count,
        refusal_traces.len(),
        "all task_refusal traces should have decision='accepted'; got {refusal_traces:?}"
    );
    assert!(
        accepted_count > 0,
        "expected at least one 'accepted' refusal trace"
    );

    // No fallback traces (no force-assign should have fired).
    let fallback_count = refusal_traces.iter().filter(|t| t.fallback_used).count();
    assert_eq!(
        fallback_count, 0,
        "no force-assign traces expected when actor accepts"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Test 4: third consecutive refusal → force-assign, no third LLM call
// ─────────────────────────────────────────────────────────────────────────────

/// When the trigger fires on every task and the first two actors refuse, the
/// third candidate MUST be force-assigned without a third LLM refusal call.
///
/// Exactly 2 TaskRefusal LLM traces + 1 force-assign trace (fallback_used=true,
/// fallback_reason="max_refusals_exhausted") should appear per task dispatch.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refusal_third_consecutive_force_assigns_without_consulting() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    std::env::set_var("PS_AGENTIC_REFUSAL_QUEUE_THRESHOLD", "0");
    std::env::set_var("PS_AGENTIC_REFUSAL_FATIGUE_THRESHOLD", "0");

    let (model, input) = three_actor_model_and_input();
    // Three actors (Alice, Bob, Charlie) all eligible.

    // FakeDecisionPolicy responses for one full run.
    //
    // Key insight: when only ONE eligible actor remains (Charlie), `dispatch_task_with_policy`
    // short-circuits WITHOUT calling the policy (eligible_actors.len() <= 1). So there are
    // NO "Charlie" items — the engine returns Charlie directly without consuming a response.
    //
    //   T_alpha dispatch:
    //     1. TaskAssignment [Alice,Bob,Charlie] → "Alice"
    //     2. TaskRefusal (Alice) → "true" (refuses, LLM call 1)
    //     3. TaskAssignment [Bob,Charlie] → "Bob"
    //     4. TaskRefusal (Bob) → "true" (refuses, LLM call 2)
    //        dispatch [Charlie] → SHORT-CIRCUIT (no policy call)
    //        force-assign Charlie (refusal_calls_remaining=0)
    //   G1 gateway:
    //     5. GatewayRoute → "Work"
    //   T_beta dispatch:
    //     6. TaskAssignment [Alice,Bob,Charlie] → "Alice"
    //     7. TaskRefusal (Alice) → "true" (refuses, LLM call 1)
    //     8. TaskAssignment [Bob,Charlie] → "Bob"
    //     9. TaskRefusal (Bob) → "true" (refuses, LLM call 2)
    //        dispatch [Charlie] → SHORT-CIRCUIT (no policy call)
    //        force-assign Charlie (refusal_calls_remaining=0)
    let fake = Arc::new(FakeDecisionPolicy::new(vec![
        "Alice".into(), // T_alpha: TaskAssignment [Alice,Bob,Charlie] → Alice
        "true".into(),  // T_alpha: TaskRefusal → Alice refuses (LLM call 1)
        "Bob".into(),   // T_alpha: TaskAssignment [Bob,Charlie] → Bob
        "true".into(),  // T_alpha: TaskRefusal → Bob refuses (LLM call 2)
        // [Charlie] only: short-circuit, no response consumed; force-assigned
        "Work".into(),  // G1: GatewayRoute → Work
        "Alice".into(), // T_beta: TaskAssignment [Alice,Bob,Charlie] → Alice
        "true".into(),  // T_beta: TaskRefusal → Alice refuses (LLM call 1)
        "Bob".into(),   // T_beta: TaskAssignment [Bob,Charlie] → Bob
        "true".into(),  // T_beta: TaskRefusal → Bob refuses (LLM call 2)
        // [Charlie] only: short-circuit, no response consumed; force-assigned
    ]));
    let fake_arc = fake.clone();
    let policy: Arc<dyn DecisionPolicy> =
        Arc::new(FallbackDecisionPolicy::new(fake_arc));

    let engine = AgenticEngine::new(policy, 1000);
    let out = tokio::task::spawn_blocking(move || {
        engine.run(&model, &input, 1)
    }).await.expect("spawn_blocking joined");

    std::env::remove_var("PS_AGENTIC_REFUSAL_QUEUE_THRESHOLD");
    std::env::remove_var("PS_AGENTIC_REFUSAL_FATIGUE_THRESHOLD");

    let dec = out.agentic_decisions.expect("agentic_decisions populated");

    let refusal_traces: Vec<_> = dec
        .decision_traces
        .iter()
        .filter(|t| t.kind_label == "task_refusal")
        .collect();

    // Each of the 2 tasks should produce exactly 2 LLM refusal calls + 1 force-assign trace.
    let llm_refusal_count = refusal_traces.iter().filter(|t| !t.fallback_used).count();
    let force_assign_count = refusal_traces
        .iter()
        .filter(|t| t.fallback_used && t.fallback_reason.as_deref() == Some("max_refusals_exhausted"))
        .count();

    assert_eq!(
        llm_refusal_count, 4,
        "expected 4 LLM refusal traces (2 per task × 2 tasks); got {llm_refusal_count}. \
         All traces: {refusal_traces:?}"
    );
    assert_eq!(
        force_assign_count, 2,
        "expected 2 force-assign traces (1 per task × 2 tasks); got {force_assign_count}. \
         All traces: {refusal_traces:?}"
    );

    // Phase 2/3: the FakeDecisionPolicy is also called for quality-outcome
    // (one per task completion) and duration-modulator (one per task start)
    // decisions, each returning identity. We don't count them here — only
    // assert on the subset that matters for refusal behavior.
    // Gateway + assignment + refusal calls:
    let log = fake.call_log();
    let is_emergent = |d: &str| d == "quality_identity" || d == "duration_identity";
    let meaningful_calls: Vec<_> = log.iter()
        .filter(|(t, d)| !is_emergent(t) && !is_emergent(d))
        .collect();
    // 4 task assignments + 4 refusal consultations + 1 gateway = 9.
    // (Filter: exclude the identity entries added by FakeDecisionPolicy for the
    // Phase 2/3 emergent-variable decision kinds.)
    let gateway_refusal_assignment_count = fake.call_log().iter()
        .filter(|(_, d)| !is_emergent(d))
        .count();
    assert_eq!(
        gateway_refusal_assignment_count, 9,
        "Gateway + assignment + refusal policy calls = {gateway_refusal_assignment_count}; \
         expected 9 (4 assignments + 4 refusals + 1 gateway). Log: {meaningful_calls:?}"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Test 5: refusal disabled via per-request flag → trigger logic entirely skipped
// ─────────────────────────────────────────────────────────────────────────────

/// When `input.agentic_refusal_enabled = Some(false)`, the refusal trigger must
/// never fire regardless of queue/fatigue or threshold env vars.
/// `PanicOnRefusalPolicy` panics if any TaskRefusal call is made — so if the
/// test completes without panic, the surface was correctly disabled.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refusal_disabled_via_flag_skips_trigger_entirely() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // Force thresholds to 0 (would make trigger fire if not for the flag).
    std::env::set_var("PS_AGENTIC_REFUSAL_QUEUE_THRESHOLD", "0");
    std::env::set_var("PS_AGENTIC_REFUSAL_FATIGUE_THRESHOLD", "0");

    let (model, mut input) = three_actor_model_and_input();
    input.actors.truncate(2); // Alice and Bob

    // Disable refusal via per-request flag (overrides env var).
    input.agentic_refusal_enabled = Some(false);

    let gateway_fake = Arc::new(FakeDecisionPolicy::new(vec![
        "Alice".into(), // T_alpha: TaskAssignment
        "Work".into(),  // G1: GatewayRoute
        "Alice".into(), // T_beta: TaskAssignment
    ]));
    let inner: Arc<dyn DecisionPolicy> = Arc::new(FallbackDecisionPolicy::new(gateway_fake));
    let panic_policy = PanicOnRefusalPolicy::new(inner);

    let engine = AgenticEngine::new(panic_policy, 100);

    // Must NOT panic — refusal is disabled via the per-request flag.
    let out = tokio::task::spawn_blocking(move || {
        engine.run(&model, &input, 1)
    }).await.expect("spawn_blocking joined");

    std::env::remove_var("PS_AGENTIC_REFUSAL_QUEUE_THRESHOLD");
    std::env::remove_var("PS_AGENTIC_REFUSAL_FATIGUE_THRESHOLD");

    let dec = out.agentic_decisions.expect("agentic_decisions populated");

    let refusal_traces: Vec<_> = dec
        .decision_traces
        .iter()
        .filter(|t| t.kind_label == "task_refusal")
        .collect();
    assert_eq!(
        refusal_traces.len(), 0,
        "expected zero task_refusal traces when refusal is disabled; got {refusal_traces:?}"
    );
}
