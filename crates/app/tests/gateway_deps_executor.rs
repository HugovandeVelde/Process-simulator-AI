//! Integration tests for **gateway runs-after** scheduling.
//!
//! Mirrors `branch_deps_executor.rs` for tasks, but exercises the equivalent
//! capability on **gateways**: a gateway with `branch_dependencies` or
//! `task_dependencies` must hold its routing decision until those deps are
//! satisfied (per-iteration), and must never fire if a prerequisite gateway
//! picks the wrong branch in that iteration.
//!
//! Five scenarios:
//! 1. Gateway G2 fires when G1 picks the dep'd branch.
//! 2. Gateway G2 does NOT fire when G1 picks a different branch.
//! 3. Gateway G2 fires after a named task completes (`task_dependencies`).
//! 4. Gateway G2 with mixed branch+task deps requires both.
//! 5. Per-iteration: gateway with deps in a loop fires each iteration the
//!    deps are satisfied.

use process_simulator::graph_executor::execute_run;
use simulator_domain::model::ProcessModel;
use simulator_domain::parameter_set::JoinMode;
use simulator_domain::parameter_set::{
    BranchParam, GatewayBranchDep, GatewayKind, GatewayParam,
};
use simulator_domain::sim_io::{
    DistributionSpec, SchedulingMode, SimulationInput, TaskSpec, TimeUnit,
};
use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};

// ─── Helpers ────────────────────────────────────────────────────────────────

fn plain_task(task_name: &str, node_id: &str, duration: f64) -> TaskSpec {
    TaskSpec {
        task_name: task_name.to_string(),
        graph_node_id: Some(node_id.to_string()),
        distribution: DistributionSpec::Fixed { value: duration },
        unit: TimeUnit::Minutes,
        resource: None,
        ignore_duration: false,
        dependencies: vec![],
        limitation: None,
        conditions: vec![],
        cost_distribution: None,
        branch_dependencies: vec![],
        join_mode: JoinMode::default(),
        priority: None,
        reneging: None,
        agentic_issue_hint: None,
        max_rework_per_task: None,
        agentic_duration_volatility: None,
    }
}

fn edge(id: &str, src: &str, tgt: &str) -> GraphEdge {
    GraphEdge {
        id: id.to_string(),
        source_id: src.to_string(),
        target_id: tgt.to_string(),
        name: None,
        condition_expression: None,
        is_default: false,
        is_message_flow: false,
    }
}

fn named_edge(id: &str, src: &str, tgt: &str, name: &str) -> GraphEdge {
    GraphEdge {
        id: id.to_string(),
        source_id: src.to_string(),
        target_id: tgt.to_string(),
        name: Some(name.to_string()),
        condition_expression: None,
        is_default: false,
        is_message_flow: false,
    }
}

fn node(id: &str, name: &str, kind: NodeKind) -> GraphNode {
    GraphNode { id: id.to_string(), name: name.to_string(), kind }
}

/// Build a graph where a parallel split feeds two parallel paths:
///   S → PG → (slow_path) A → G1 → done
///   S → PG → (fast_path) B → G2 → done
///
/// Path A finishes first (1 min), so G1 fires before G2's token arrives. G2
/// can then check whether G1's pick satisfies its `branch_dependencies`.
///
/// Returns (model, input_template) — caller adjusts the gateway probabilities
/// and dependencies for each test.
fn two_gateway_setup(
    g1_yes_prob: f64,
    g2_branch_deps: Vec<GatewayBranchDep>,
    g2_task_deps: Vec<String>,
) -> (ProcessModel, SimulationInput) {
    let graph = ProcessGraph {
        nodes: vec![
            node("S",        "Start",   NodeKind::StartEvent),
            node("PG",       "Split",   NodeKind::ParallelGateway),
            node("A",        "TaskA",   NodeKind::Task),
            node("G1",       "G1",      NodeKind::ExclusiveGateway),
            node("T_g1_yes", "T_yes",   NodeKind::Task),
            node("T_g1_no",  "T_no",    NodeKind::Task),
            node("E1",       "End1",    NodeKind::EndEvent),
            node("B",        "TaskB",   NodeKind::Task),
            node("G2",       "G2",      NodeKind::ExclusiveGateway),
            node("T_g2_yes", "T_g2y",   NodeKind::Task),
            node("E2",       "End2",    NodeKind::EndEvent),
        ],
        edges: vec![
            edge("f0",  "S",  "PG"),
            edge("f1",  "PG", "A"),
            edge("f2",  "A",  "G1"),
            named_edge("g1_yes", "G1", "T_g1_yes", "yes"),
            named_edge("g1_no",  "G1", "T_g1_no",  "no"),
            edge("f3",  "T_g1_yes", "E1"),
            edge("f4",  "T_g1_no",  "E1"),
            edge("f5",  "PG", "B"),
            edge("f6",  "B",  "G2"),
            named_edge("g2_only", "G2", "T_g2_yes", "go"),
            edge("f7",  "T_g2_yes", "E2"),
        ],
        start_node_ids: vec!["S".to_string()],
        end_node_ids:   vec!["E1".to_string(), "E2".to_string()],
    };
    let model = ProcessModel { graph: Some(graph), ..Default::default() };
    let input = SimulationInput {
        actors: vec![],
        tasks: vec![
            plain_task("A",        "A",        1.0),
            plain_task("B",        "B",        5.0), // slower so G1 fires first
            plain_task("T_g1_yes", "T_g1_yes", 1.0),
            plain_task("T_g1_no",  "T_g1_no",  1.0),
            plain_task("T_g2_yes", "T_g2_yes", 1.0),
        ],
        issues: vec![],
        throughput_per_hour: None,
        scheduling_mode: SchedulingMode::ResourceAware,
        actor_task_affinity: None,
        gateways: vec![
            GatewayParam {
                gateway_id:   "G1".to_string(),
                gateway_name: "G1".to_string(),
                kind:         GatewayKind::Exclusive,
                branches: vec![
                    BranchParam { branch_id: "g1_yes".to_string(), branch_label: Some("yes".into()), probability: g1_yes_prob, target_node_id: "T_g1_yes".to_string(), is_loop_back: false },
                    BranchParam { branch_id: "g1_no".to_string(),  branch_label: Some("no".into()),  probability: 1.0 - g1_yes_prob, target_node_id: "T_g1_no".to_string(),  is_loop_back: false },
                ],
                max_iterations: None,
                branch_dependencies: vec![],
                task_dependencies: vec![],
            },
            GatewayParam {
                gateway_id:   "G2".to_string(),
                gateway_name: "G2".to_string(),
                kind:         GatewayKind::Exclusive,
                branches: vec![
                    BranchParam { branch_id: "g2_only".to_string(), branch_label: Some("go".into()), probability: 1.0, target_node_id: "T_g2_yes".to_string(), is_loop_back: false },
                ],
                max_iterations: None,
                branch_dependencies: g2_branch_deps,
                task_dependencies: g2_task_deps,
            },
        ],
        base_seed: 1,

        agentic_gateway_mode: None,
        agentic_refusal_enabled: None,
        agentic_pace_enabled: None,
        agentic_narration_enabled: None,
        agentic_num_ctx: None,
        agentic_think_budget: None,
        agentic_realism_strength: None,
            simulation_window_minutes: None,
            worker_selection_policy: None,
    };
    (model, input)
}

// ─── Tests ───────────────────────────────────────────────────────────────────

/// G2 has runs-after on G1.yes, and G1.yes has p=1.0. G2 fires, T_g2_yes runs.
#[test]
fn gateway_fires_when_branch_dep_satisfied() {
    let (model, input) = two_gateway_setup(
        /* g1_yes_prob */ 1.0,
        vec![GatewayBranchDep { gateway_id: "G1".to_string(), branch_id: "g1_yes".to_string() }],
        vec![],
    );
    let out = execute_run(&model, &input, 1, 0);
    assert!(out.failure_reason.is_none(), "unexpected failure: {:?}", out.failure_reason);
    let g2y_runs = out.task_details.iter().filter(|t| t.task_name == "T_g2_yes").count();
    assert_eq!(g2y_runs, 1, "T_g2_yes must run exactly once when G1 picks yes; got {}", g2y_runs);
}

/// G2 has runs-after on G1.yes, but G1.yes has p=0 so G1 picks `no`. G2 must
/// never fire — T_g2_yes does not run.
#[test]
fn gateway_does_not_fire_when_branch_dep_unsatisfied() {
    let (model, input) = two_gateway_setup(
        /* g1_yes_prob */ 0.0,
        vec![GatewayBranchDep { gateway_id: "G1".to_string(), branch_id: "g1_yes".to_string() }],
        vec![],
    );
    let out = execute_run(&model, &input, 1, 0);
    assert!(out.failure_reason.is_none(), "unexpected failure: {:?}", out.failure_reason);
    let g2y_runs = out.task_details.iter().filter(|t| t.task_name == "T_g2_yes").count();
    assert_eq!(g2y_runs, 0, "T_g2_yes must NOT run when G1 picks no; got {}", g2y_runs);
}

/// G2 has runs-after on task `A`. A completes at t=1.0, so G2 fires once that
/// completion is recorded. T_g2_yes runs.
#[test]
fn gateway_fires_when_task_dep_satisfied() {
    let (model, input) = two_gateway_setup(
        /* g1_yes_prob */ 0.5,
        vec![],
        vec!["A".to_string()],
    );
    let out = execute_run(&model, &input, 1, 0);
    assert!(out.failure_reason.is_none(), "unexpected failure: {:?}", out.failure_reason);
    let g2y_runs = out.task_details.iter().filter(|t| t.task_name == "T_g2_yes").count();
    assert_eq!(g2y_runs, 1, "T_g2_yes must run after A completes; got {}", g2y_runs);
}

/// G2 has BOTH a branch dep (G1.yes) and a task dep (A). G1.yes has p=1.0 so
/// the branch is taken. A completes. Both deps satisfied → G2 fires.
#[test]
fn gateway_with_mixed_deps_requires_all() {
    let (model, input) = two_gateway_setup(
        /* g1_yes_prob */ 1.0,
        vec![GatewayBranchDep { gateway_id: "G1".to_string(), branch_id: "g1_yes".to_string() }],
        vec!["A".to_string()],
    );
    let out = execute_run(&model, &input, 1, 0);
    assert!(out.failure_reason.is_none(), "unexpected failure: {:?}", out.failure_reason);
    let g2y_runs = out.task_details.iter().filter(|t| t.task_name == "T_g2_yes").count();
    assert_eq!(g2y_runs, 1, "T_g2_yes must run when both deps satisfied; got {}", g2y_runs);
}

/// G2 has BOTH a branch dep (G1.yes) and a task dep (A). G1.yes has p=0.0 so
/// G1 picks `no`. The branch dep is never satisfied even though A completes →
/// G2 must not fire.
#[test]
fn gateway_with_mixed_deps_blocked_when_branch_unsatisfied() {
    let (model, input) = two_gateway_setup(
        /* g1_yes_prob */ 0.0,
        vec![GatewayBranchDep { gateway_id: "G1".to_string(), branch_id: "g1_yes".to_string() }],
        vec!["A".to_string()],
    );
    let out = execute_run(&model, &input, 1, 0);
    assert!(out.failure_reason.is_none(), "unexpected failure: {:?}", out.failure_reason);
    let g2y_runs = out.task_details.iter().filter(|t| t.task_name == "T_g2_yes").count();
    assert_eq!(g2y_runs, 0, "T_g2_yes must NOT run when branch dep unsatisfied; got {}", g2y_runs);
}
