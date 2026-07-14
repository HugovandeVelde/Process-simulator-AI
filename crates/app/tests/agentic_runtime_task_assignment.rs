//! Phase 2C.B acceptance tests for runtime LLM-driven task assignment.
//!
//! All tests that exercise `PS_AGENTIC_TASK_ASSIGNMENT=runtime` set it via
//! `std::env::set_var`. Because `std::env` is process-global, tests within
//! the same binary that mutate overlapping env vars must not run concurrently.
//! We use `ENV_LOCK` (a process-level `Mutex`) to serialize all env-var-sensitive
//! code paths within this binary. Each test holds the lock while the engine runs.
//!
//! The invariant "default planning keeps existing tests green" is tested in
//! `agentic_default_planning_invariant.rs` (separate binary to avoid env-var
//! races with the runtime tests here).

mod common;

use std::sync::{Arc, Mutex};

use simulator_domain::model::{ProcessElement, ProcessModel};
use simulator_domain::parameter_set::JoinMode;
use simulator_domain::parameter_set::{BranchParam, GatewayKind, GatewayParam};
use simulator_domain::ports::{DecisionPolicy, SimulationEngine};
use simulator_domain::sim_io::{
    ActorSpec, DistributionSpec, SimulationInput, TaskSpec, TimeUnit,
};
use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
use simulator_engines::{AgenticEngine, FallbackDecisionPolicy, ReplayDecisionPolicy};
use simulator_engines::test_support::FakeDecisionPolicy;

// ─────────────────────────────────────────────────────────────────────────────
// Env-var serialization lock
// ─────────────────────────────────────────────────────────────────────────────

/// Process-global mutex to serialize tests that mutate `PS_AGENTIC_TASK_ASSIGNMENT`.
/// Because `std::env` is shared across all threads in a process, tests in this
/// binary that set/remove this var must hold this lock while the engine runs.
static ENV_LOCK: Mutex<()> = Mutex::new(());

// ─────────────────────────────────────────────────────────────────────────────
// Shared fixture builders
// ─────────────────────────────────────────────────────────────────────────────

/// Build a graph-equipped model with two sequential tasks, one gateway, and
/// TWO actors (Alice and Bob). Both actors can handle both tasks (no resource
/// constraint → `resource: None`). The gateway routes to either T_work or End
/// depending on the decision.
///
///   Start → T_dispatch → G1(XOR) → Work → T_work → End
///                                 → Skip → End
///
/// With `PS_AGENTIC_TASK_ASSIGNMENT=runtime` and a `FakeDecisionPolicy`
/// primed with `["Work"]` (gateway) + `["Alice"]` (task assignment for T_dispatch)
/// + `["Alice"]` (task assignment for T_work after Work branch), the executor
/// should call `decide()` for EACH task with ≥2 eligible actors.
fn two_actor_model_and_input() -> (ProcessModel, SimulationInput) {
    let graph = ProcessGraph {
        nodes: vec![
            GraphNode { id: "S".into(),          name: "Start".into(),      kind: NodeKind::StartEvent },
            GraphNode { id: "T_dispatch".into(),  name: "T_dispatch".into(), kind: NodeKind::Task },
            GraphNode { id: "G1".into(),          name: "Route".into(),      kind: NodeKind::ExclusiveGateway },
            GraphNode { id: "T_work".into(),      name: "T_work".into(),     kind: NodeKind::Task },
            GraphNode { id: "End".into(),         name: "End".into(),        kind: NodeKind::EndEvent },
        ],
        edges: vec![
            GraphEdge { id: "e0".into(),    source_id: "S".into(),         target_id: "T_dispatch".into(), name: None,                condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e1".into(),    source_id: "T_dispatch".into(), target_id: "G1".into(),         name: None,                condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e_work".into(), source_id: "G1".into(),        target_id: "T_work".into(),     name: Some("Work".into()), condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e_skip".into(), source_id: "G1".into(),        target_id: "End".into(),        name: Some("Skip".into()), condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e2".into(),    source_id: "T_work".into(),    target_id: "End".into(),         name: None,                condition_expression: None, is_default: false, is_message_flow: false },
        ],
        start_node_ids: vec!["S".into()],
        end_node_ids: vec!["End".into()],
    };

    let model = ProcessModel {
        graph: Some(graph),
        tasks: vec![
            ProcessElement { name: "T_dispatch".into(), element_type: "Task".into() },
            ProcessElement { name: "T_work".into(),     element_type: "Task".into() },
        ],
        ..ProcessModel::default()
    };

    let make_task = |name: &str, node_id: &str| TaskSpec {
        task_name: name.to_string(),
        graph_node_id: Some(node_id.to_string()),
        distribution: DistributionSpec::Fixed { value: 5.0 },
        unit: TimeUnit::Minutes,
        resource: None, // both actors eligible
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
    };

    let input = SimulationInput {
        actors: vec![
            ActorSpec { name: "Alice".into(), count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }), cost_distribution: None,
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            },
            ActorSpec { name: "Bob".into(),   count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }), cost_distribution: None,
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            },
        ],
        tasks: vec![
            make_task("T_dispatch", "T_dispatch"),
            make_task("T_work",     "T_work"),
        ],
        gateways: vec![GatewayParam {
            gateway_id:   "G1".into(),
            gateway_name: "Route".into(),
            kind: GatewayKind::Exclusive,
            branches: vec![
                BranchParam { branch_id: "e_work".into(), branch_label: Some("Work".into()), target_node_id: "T_work".into(), probability: 0.5, is_loop_back: false },
                BranchParam { branch_id: "e_skip".into(), branch_label: Some("Skip".into()), target_node_id: "End".into(),    probability: 0.5, is_loop_back: false },
            ],
            max_iterations: None,
            branch_dependencies: vec![],
            task_dependencies: vec![],
        }],
        ..SimulationInput::default()
    };

    (model, input)
}

/// Build the same model but with ONLY ONE actor (Alice). Used to verify the
/// single-eligible-actor shortcut skips `decide()`.
fn single_actor_model_and_input() -> (ProcessModel, SimulationInput) {
    let (model, mut input) = two_actor_model_and_input();
    input.actors = vec![
        ActorSpec { name: "Alice".into(), count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }), cost_distribution: None,
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            },
    ];
    (model, input)
}

// ─────────────────────────────────────────────────────────────────────────────
// Test 1: decide() called when ≥2 eligible actors
// ─────────────────────────────────────────────────────────────────────────────

/// With two actors and `PS_AGENTIC_TASK_ASSIGNMENT=runtime`, `decide()` should
/// be called for each task with ≥2 eligible actors. The chosen actor must match
/// the canned response, and the trace must have `kind_label == "task_assignment"`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_assignment_calls_decide_when_multiple_eligible_actors() {
    let out = {
        let _guard = ENV_LOCK.lock().unwrap();
        std::env::set_var("PS_AGENTIC_TASK_ASSIGNMENT", "runtime");
        std::env::set_var("PS_AGENTIC_RUN_PARALLEL", "1");

        let (model, input) = two_actor_model_and_input();

        // Gate route: "Work". Two task-assignment calls: T_dispatch → "Alice",
        // T_work → "Alice". Total = 3 decisions: 1 gateway + 2 task assignments.
        let responses = vec![
            "Alice".to_string(), // T_dispatch assignment
            "Work".to_string(),  // G1 gateway
            "Alice".to_string(), // T_work assignment
        ];
        let fake = Arc::new(FakeDecisionPolicy::new(responses));
        let policy: Arc<dyn DecisionPolicy> = Arc::new(FallbackDecisionPolicy::new(fake.clone()));
        let engine = AgenticEngine::new(policy, 10_000);

        let out = engine.run(&model, &input, 1);

        std::env::remove_var("PS_AGENTIC_TASK_ASSIGNMENT");
        std::env::remove_var("PS_AGENTIC_RUN_PARALLEL");
        out
    };

    let agentic = out.agentic_decisions.expect("agentic_decisions present");

    // There must be at least 2 task-assignment traces (one per eligible-actor task).
    let task_assignment_traces: Vec<_> = agentic
        .decision_traces
        .iter()
        .filter(|t| t.kind_label == "task_assignment")
        .collect();

    assert!(
        !task_assignment_traces.is_empty(),
        "expected at least one task_assignment trace; got {}",
        agentic.decision_traces.len()
    );

    // Each task-assignment trace should be non-fallback (FakeDecisionPolicy returned valid actors).
    for trace in &task_assignment_traces {
        assert!(
            !trace.fallback_used,
            "expected non-fallback task_assignment trace; got fallback_reason={:?}",
            trace.fallback_reason
        );
        // Chosen actor must be Alice (canned).
        assert_eq!(
            trace.decision, "Alice",
            "canned response was 'Alice'; trace.decision should match"
        );
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Test 2: single eligible actor shortcuts decide()
// ─────────────────────────────────────────────────────────────────────────────

/// When only one actor is eligible, `dispatch_task_with_policy` returns
/// immediately without calling `decide()`. The FakeDecisionPolicy queue should
/// only be drained for the gateway decision (no extra task-assignment calls).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_assignment_single_eligible_actor_shortcuts_decide() {
    let out = {
        let _guard = ENV_LOCK.lock().unwrap();
        std::env::set_var("PS_AGENTIC_TASK_ASSIGNMENT", "runtime");
        std::env::set_var("PS_AGENTIC_RUN_PARALLEL", "1");

        let (model, input) = single_actor_model_and_input();

        // Only the gateway decision should consume a response. If task assignment
        // calls decide() spuriously, it will consume "Work" as a task choice,
        // causing the gateway call to fail (response queue exhausted).
        let fake = Arc::new(FakeDecisionPolicy::new(vec!["Work".to_string()]));
        let policy: Arc<dyn DecisionPolicy> = Arc::new(FallbackDecisionPolicy::new(fake.clone()));
        let engine = AgenticEngine::new(policy, 10_000);

        let out = engine.run(&model, &input, 1);

        std::env::remove_var("PS_AGENTIC_TASK_ASSIGNMENT");
        std::env::remove_var("PS_AGENTIC_RUN_PARALLEL");
        out
    };

    let agentic = out.agentic_decisions.expect("agentic_decisions present");

    // No task_assignment traces should appear (single actor = shortcut).
    let task_assignment_traces: Vec<_> = agentic
        .decision_traces
        .iter()
        .filter(|t| t.kind_label == "task_assignment")
        .collect();

    assert!(
        task_assignment_traces.is_empty(),
        "single eligible actor → dispatch should shortcut; got {} task_assignment traces",
        task_assignment_traces.len()
    );

    // The only trace should be the gateway route.
    let gateway_traces: Vec<_> = agentic
        .decision_traces
        .iter()
        .filter(|t| t.kind_label == "gateway_route")
        .collect();
    assert!(
        !gateway_traces.is_empty(),
        "gateway decision should still be recorded"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// Test 3: out-of-set response falls back to uniform pick
// ─────────────────────────────────────────────────────────────────────────────

/// When `FakeDecisionPolicy` returns "Charlie" (not in eligible_actors), the
/// `FallbackDecisionPolicy` wrapper picks uniformly and records a fallback trace.
/// The chosen actor must be in {"Alice", "Bob"} and the trace must show `fallback_used`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_assignment_falls_back_to_uniform_on_out_of_set_response() {
    let out = {
        let _guard = ENV_LOCK.lock().unwrap();
        std::env::set_var("PS_AGENTIC_TASK_ASSIGNMENT", "runtime");
        std::env::set_var("PS_AGENTIC_RUN_PARALLEL", "1");

        let (model, input) = two_actor_model_and_input();

        // "Charlie" is not in eligible_actors → FakeDecisionPolicy returns InvalidLlmOutput
        // → FallbackDecisionPolicy picks uniformly from {"Alice", "Bob"}.
        let responses = vec![
            "Charlie".to_string(), // T_dispatch: out-of-set → fallback
            "Work".to_string(),    // G1 gateway: valid
            "Charlie".to_string(), // T_work: out-of-set → fallback
        ];
        let fake = Arc::new(FakeDecisionPolicy::new(responses));
        let policy: Arc<dyn DecisionPolicy> = Arc::new(FallbackDecisionPolicy::new(fake.clone()));
        let engine = AgenticEngine::new(policy, 10_000);

        let out = engine.run(&model, &input, 1);

        std::env::remove_var("PS_AGENTIC_TASK_ASSIGNMENT");
        std::env::remove_var("PS_AGENTIC_RUN_PARALLEL");
        out
    };

    let agentic = out.agentic_decisions.expect("agentic_decisions present");
    let eligible = ["Alice", "Bob"];

    let task_traces: Vec<_> = agentic
        .decision_traces
        .iter()
        .filter(|t| t.kind_label == "task_assignment")
        .collect();

    assert!(
        !task_traces.is_empty(),
        "should have task_assignment traces even on out-of-set response"
    );

    for trace in &task_traces {
        assert!(
            trace.fallback_used,
            "out-of-set response must produce a fallback trace"
        );
        assert_eq!(
            trace.fallback_reason.as_deref(),
            Some("out_of_set"),
            "fallback_reason must be 'out_of_set'"
        );
        assert!(
            eligible.contains(&trace.decision.as_str()),
            "fallback actor must be in eligible set; got '{}'",
            trace.decision
        );
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Test 4: replay with task-assignment decisions is bit-identical
// ─────────────────────────────────────────────────────────────────────────────

/// Record traces with FakeDecisionPolicy under runtime mode, then replay with
/// ReplayDecisionPolicy. Assert bit-identical engine output.
///
/// This validates the replay regression net covers task-assignment decisions
/// (per spec §4.3 F2C.3: replay test must NOT depend on live-LLM determinism).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_assignment_replay_produces_bit_identical_output() {
    let (out_a, out_b) = {
        let _guard = ENV_LOCK.lock().unwrap();
        std::env::set_var("PS_AGENTIC_TASK_ASSIGNMENT", "runtime");
        std::env::set_var("PS_AGENTIC_RUN_PARALLEL", "1");

        let (model, input) = two_actor_model_and_input();

        // ── Phase 1: record with FakeDecisionPolicy ──────────────────────────
        // Responses: T_dispatch → Alice, G1 → Work, T_work → Bob.
        let record_responses = vec![
            "Alice".to_string(),
            "Work".to_string(),
            "Bob".to_string(),
        ];
        let fake = Arc::new(FakeDecisionPolicy::new(record_responses));
        let record_policy: Arc<dyn DecisionPolicy> =
            Arc::new(FallbackDecisionPolicy::new(fake.clone()));
        let engine_record = AgenticEngine::new(record_policy, 10_000);
        let out_a = engine_record.run(&model, &input, 1);

        let recorded_traces = out_a
            .agentic_decisions
            .as_ref()
            .expect("agentic_decisions populated")
            .decision_traces
            .clone();

        assert!(
            !recorded_traces.is_empty(),
            "no traces recorded — fixture not exercising decisions"
        );
        assert!(
            recorded_traces.iter().any(|t| t.kind_label == "task_assignment"),
            "recorded traces should include task_assignment decisions"
        );
        assert!(
            recorded_traces.iter().any(|t| t.kind_label == "gateway_route"),
            "recorded traces should include gateway_route decisions"
        );

        // ── Phase 2: replay with ReplayDecisionPolicy ────────────────────────
        let replay = Arc::new(ReplayDecisionPolicy::new(recorded_traces));
        let engine_replay = AgenticEngine::new(replay, 10_000);
        let out_b = engine_replay.run(&model, &input, 1);

        std::env::remove_var("PS_AGENTIC_TASK_ASSIGNMENT");
        std::env::remove_var("PS_AGENTIC_RUN_PARALLEL");
        (out_a, out_b)
    };

    // Compare via JSON roundtrip.
    assert_eq!(
        out_a.runs.len(),
        out_b.runs.len(),
        "replay produced different number of runs"
    );

    for (ra, rb) in out_a.runs.iter().zip(out_b.runs.iter()) {
        let ja = serde_json::to_value(ra).expect("run serializable");
        let jb = serde_json::to_value(rb).expect("run serializable");
        assert_eq!(
            ja, jb,
            "replay drift between record and replay (run {})",
            ra.run_index
        );
    }

    let dec_a = out_a.agentic_decisions.as_ref().unwrap();
    let dec_b = out_b.agentic_decisions.as_ref().unwrap();
    assert_eq!(
        dec_a.llm_decision_count,
        dec_b.llm_decision_count,
        "replay must make the same number of decisions as record"
    );
}

