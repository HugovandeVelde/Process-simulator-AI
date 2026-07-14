//! Integration tests for condition-fired task scheduling (P1.6).
//!
//! **snapshot_tasks_only_graph_unchanged** pins existing tasks-only-graph behaviour.
//! The P1.6 wiring must not alter results for tasks without `branch_dependencies`.
//!
//! The five condition-fired tests cover:
//! 1. Task fires when the gateway picks the named edge.
//! 2. Task does NOT fire when the gateway picks a different edge.
//! 3. Task with mixed deps (branch_dependency + task dependency) requires both.
//! 4. Outgoing edges after a condition-fired task completion still route successors.
//! 5. Per-iteration evaluation: loop-back gateway, condition-fired task runs each iteration.

use process_simulator::graph_executor::execute_run;
use simulator_domain::model::ProcessModel;
use simulator_domain::parameter_set::JoinMode;
use simulator_domain::parameter_set::{BranchParam, GatewayBranchDep, GatewayKind, GatewayParam};
use simulator_domain::sim_io::{
    DistributionSpec, SchedulingMode, SimulationInput, TaskSpec, TimeUnit,
};
use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};

// ─── Helpers ────────────────────────────────────────────────────────────────

fn task_spec(
    task_name: &str,
    node_id: &str,
    duration: f64,
    branch_deps: Vec<GatewayBranchDep>,
) -> TaskSpec {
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
        branch_dependencies: branch_deps,
        join_mode: JoinMode::default(),
        priority: None,
        reneging: None,
        agentic_issue_hint: None,
        max_rework_per_task: None,
        agentic_duration_volatility: None,
    }
}

/// Simple task spec without branch dependencies.
fn plain_task(task_name: &str, node_id: &str, duration: f64) -> TaskSpec {
    task_spec(task_name, node_id, duration, vec![])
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

// ─── Snapshot test ──────────────────────────────────────────────────────────

/// Builds a deterministic linear graph (Start → T1 → T2 → End) with fixed
/// durations and no branch_dependencies.
fn build_snapshot_input() -> (ProcessModel, SimulationInput) {
    let graph = ProcessGraph {
        nodes: vec![
            node("S",  "Start",  NodeKind::StartEvent),
            node("T1", "Alpha",  NodeKind::Task),
            node("T2", "Beta",   NodeKind::Task),
            node("T3", "Gamma",  NodeKind::Task),
            node("E",  "End",    NodeKind::EndEvent),
        ],
        edges: vec![
            edge("e1", "S",  "T1"),
            edge("e2", "T1", "T2"),
            edge("e3", "T2", "T3"),
            edge("e4", "T3", "E"),
        ],
        start_node_ids: vec!["S".to_string()],
        end_node_ids:   vec!["E".to_string()],
    };
    let model = ProcessModel { graph: Some(graph), ..Default::default() };
    let input = SimulationInput {
        actors: vec![],
        tasks: vec![
            plain_task("Alpha", "T1", 5.0),
            plain_task("Beta",  "T2", 3.0),
            plain_task("Gamma", "T3", 7.0),
        ],
        issues: vec![],
        throughput_per_hour: None,
        scheduling_mode: SchedulingMode::ResourceAware,
        actor_task_affinity: None,
        gateways: vec![],
        base_seed: 42,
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

#[test]
fn snapshot_tasks_only_graph_unchanged() {
    let (model, input) = build_snapshot_input();
    let out = execute_run(&model, &input, /* base_seed */ 42, /* run_index */ 0);

    // Serialize only the stable, deterministic fields.
    #[derive(serde::Serialize)]
    struct SnapTask<'a> {
        task_name: &'a str,
        start_min: f64,
        duration_min: f64,
        finish_min: f64,
        loop_iteration: usize,
    }
    let snap_tasks: Vec<SnapTask> = out
        .task_details
        .iter()
        .map(|t| SnapTask {
            task_name: &t.task_name,
            start_min: t.start_min,
            duration_min: t.duration_min,
            finish_min: t.finish_min,
            loop_iteration: t.loop_iteration,
        })
        .collect();
    let actual = serde_json::to_string_pretty(&snap_tasks).unwrap();

    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let snapshot_path = std::path::Path::new(manifest_dir)
        .join("tests/fixtures/branch_deps_snapshot.json");
    if !snapshot_path.exists() {
        std::fs::write(&snapshot_path, &actual).unwrap();
        return; // First run — baseline saved.
    }
    let expected = std::fs::read_to_string(&snapshot_path).unwrap();
    assert_eq!(
        actual.trim(),
        expected.trim(),
        "tasks-only-graph behaviour changed; investigate before committing"
    );
}

// ─── Condition-fired tests ───────────────────────────────────────────────────

/// **Discriminating test** — this test only passes with condition-fired blocking.
///
/// Graph:  S → Pre → T_cf → E
///         S → GW(xor) → [T_other] → E
///
/// T_cf has a topology edge from Pre (so it would normally run after Pre).
/// T_cf also has a branch_dep on GW/e_gw (the only gateway branch, p=1.0).
/// WITHOUT condition-fired blocking: topology sends a token to T_cf from Pre → T_cf
///   runs regardless of gateway outcome, and also runs when the gateway fires (double).
/// WITH condition-fired blocking: topology arrival at T_cf is dropped; T_cf only
///   runs via re-evaluation after GW fires e_gw.
/// The test asserts T_cf runs exactly ONCE (not twice).
#[test]
fn condition_fired_blocks_extra_topology_arrival() {
    // Graph: S → Pre → T_cf → E
    //        S → GW → T_other → E
    // T_cf has branch_dep on GW/e_gw.
    let graph = ProcessGraph {
        nodes: vec![
            node("S",       "Start",  NodeKind::StartEvent),
            node("Pre",     "Pre",    NodeKind::Task),
            node("T_cf",    "CF",     NodeKind::Task),
            node("GW",      "gw",     NodeKind::ExclusiveGateway),
            node("T_other", "Other",  NodeKind::Task),
            node("E1",      "End1",   NodeKind::EndEvent),
            node("E2",      "End2",   NodeKind::EndEvent),
        ],
        edges: vec![
            edge("f0",  "S",       "Pre"),
            edge("f1",  "Pre",     "T_cf"),   // topology path to T_cf
            edge("f2",  "T_cf",    "E1"),
            edge("f3",  "S",       "GW"),
            named_edge("e_gw", "GW", "T_other", "gw"),
            edge("f5",  "T_other", "E2"),
        ],
        start_node_ids: vec!["S".to_string()],
        end_node_ids:   vec!["E1".to_string(), "E2".to_string()],
    };
    let model = ProcessModel { graph: Some(graph), ..Default::default() };

    let input = SimulationInput {
        actors: vec![],
        tasks: vec![
            plain_task("Pre",   "Pre",    2.0),
            task_spec("CF",     "T_cf",   3.0, vec![GatewayBranchDep {
                gateway_id: "GW".to_string(),
                branch_id:  "e_gw".to_string(),
            }]),
            plain_task("Other", "T_other",1.0),
        ],
        issues: vec![],
        throughput_per_hour: None,
        scheduling_mode: SchedulingMode::ResourceAware,
        actor_task_affinity: None,
        gateways: vec![GatewayParam {
            gateway_id:   "GW".to_string(),
            gateway_name: "gw".to_string(),
            kind:         GatewayKind::Exclusive,
            branches: vec![
                BranchParam {
                    branch_id:     "e_gw".to_string(),
                    branch_label:  Some("gw".to_string()),
                    probability:   1.0,
                    target_node_id:"T_other".to_string(),
                    is_loop_back:  false,
                },
            ],
            max_iterations: None,
            branch_dependencies: vec![],
            task_dependencies: vec![],
        }],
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

    let out = execute_run(&model, &input, 1, 0);
    assert!(
        out.failure_reason.is_none(),
        "unexpected failure: {:?}",
        out.failure_reason
    );
    let cf_runs = out.task_details.iter().filter(|t| t.task_name == "CF").count();
    assert_eq!(
        cf_runs, 1,
        "CF must run exactly once (topology arrival should be dropped); got {}",
        cf_runs
    );
}

/// **Discriminating test** — CF task must NOT fire if gateway picks wrong branch.
/// Graph: S → GW → [T_other(e_gw)] and Pre → T_cf topology edge.
/// T_cf has branch_dep on GW/e_gw. But GW has p(e_gw)=0 so picks e_nope.
/// WITHOUT condition-fired blocking: Pre → T_cf topology causes CF to run.
/// WITH condition-fired blocking: topology arrival dropped; re-evaluation never
///   satisfies the branch dep; T_cf must NOT run.
#[test]
fn condition_fired_task_suppressed_when_branch_dep_not_satisfied() {
    let graph = ProcessGraph {
        nodes: vec![
            node("S",       "Start",  NodeKind::StartEvent),
            node("Pre",     "Pre",    NodeKind::Task),
            node("T_cf",    "CF",     NodeKind::Task),
            node("GW",      "gw",     NodeKind::ExclusiveGateway),
            node("T_nope",  "Nope",   NodeKind::Task),
            node("T_other", "Other",  NodeKind::Task),
            node("E1",      "End1",   NodeKind::EndEvent),
            node("E2",      "End2",   NodeKind::EndEvent),
            node("E3",      "End3",   NodeKind::EndEvent),
        ],
        edges: vec![
            edge("f0",  "S",       "Pre"),
            edge("f1",  "Pre",     "T_cf"),     // topology delivers token to T_cf
            edge("f2",  "T_cf",    "E1"),
            edge("f3",  "S",       "GW"),
            named_edge("e_gw",   "GW", "T_other","gw"),   // T_cf depends on this
            named_edge("e_nope", "GW", "T_nope", "nope"), // gateway actually picks this
            edge("f5",  "T_other", "E2"),
            edge("f6",  "T_nope",  "E3"),
        ],
        start_node_ids: vec!["S".to_string()],
        end_node_ids:   vec!["E1".to_string(), "E2".to_string(), "E3".to_string()],
    };
    let model = ProcessModel { graph: Some(graph), ..Default::default() };

    let input = SimulationInput {
        actors: vec![],
        tasks: vec![
            plain_task("Pre",   "Pre",    2.0),
            task_spec("CF",     "T_cf",   3.0, vec![GatewayBranchDep {
                gateway_id: "GW".to_string(),
                branch_id:  "e_gw".to_string(), // depends on e_gw
            }]),
            plain_task("Other", "T_other",1.0),
            plain_task("Nope",  "T_nope", 1.0),
        ],
        issues: vec![],
        throughput_per_hour: None,
        scheduling_mode: SchedulingMode::ResourceAware,
        actor_task_affinity: None,
        gateways: vec![GatewayParam {
            gateway_id:   "GW".to_string(),
            gateway_name: "gw".to_string(),
            kind:         GatewayKind::Exclusive,
            branches: vec![
                BranchParam {
                    branch_id:     "e_gw".to_string(),
                    branch_label:  Some("gw".to_string()),
                    probability:   0.0, // never picked
                    target_node_id:"T_other".to_string(),
                    is_loop_back:  false,
                },
                BranchParam {
                    branch_id:     "e_nope".to_string(),
                    branch_label:  Some("nope".to_string()),
                    probability:   1.0, // always picked
                    target_node_id:"T_nope".to_string(),
                    is_loop_back:  false,
                },
            ],
            max_iterations: None,
            branch_dependencies: vec![],
            task_dependencies: vec![],
        }],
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

    let out = execute_run(&model, &input, 1, 0);
    assert!(
        out.failure_reason.is_none(),
        "unexpected failure: {:?}",
        out.failure_reason
    );
    let cf_runs = out.task_details.iter().filter(|t| t.task_name == "CF").count();
    assert_eq!(
        cf_runs, 0,
        "CF must NOT run: gateway never fired e_gw (topology arrival must be blocked); got {}",
        cf_runs
    );
}

/// Graph:  Start → GW(xor) → [T_yes, T_no] → End
///
/// T_yes has branch_dependency on (GW, e_yes) with probability 1.0.
/// T_no  has branch_dependency on (GW, e_no)  with probability 0.0.
///
/// With p(yes)=1.0 the gateway always picks e_yes.  T_yes must run; T_no must not.
#[test]
fn condition_fired_task_fires_when_gateway_picks_named_edge() {
    let graph = ProcessGraph {
        nodes: vec![
            node("S",     "Start", NodeKind::StartEvent),
            node("GW",    "gw",    NodeKind::ExclusiveGateway),
            node("T_yes", "Yes",   NodeKind::Task),
            node("T_no",  "No",    NodeKind::Task),
            node("E",     "End",   NodeKind::EndEvent),
        ],
        edges: vec![
            edge("f0",    "S",     "GW"),
            named_edge("e_yes", "GW", "T_yes", "yes"),
            named_edge("e_no",  "GW", "T_no",  "no"),
            edge("fe1", "T_yes", "E"),
            edge("fe2", "T_no",  "E"),
        ],
        start_node_ids: vec!["S".to_string()],
        end_node_ids:   vec!["E".to_string()],
    };
    let model = ProcessModel { graph: Some(graph), ..Default::default() };

    let input = SimulationInput {
        actors: vec![],
        tasks: vec![
            task_spec("Yes", "T_yes", 2.0, vec![GatewayBranchDep {
                gateway_id: "GW".to_string(),
                branch_id:  "e_yes".to_string(),
            }]),
            task_spec("No", "T_no", 2.0, vec![GatewayBranchDep {
                gateway_id: "GW".to_string(),
                branch_id:  "e_no".to_string(),
            }]),
        ],
        issues: vec![],
        throughput_per_hour: None,
        scheduling_mode: SchedulingMode::ResourceAware,
        actor_task_affinity: None,
        gateways: vec![GatewayParam {
            gateway_id:   "GW".to_string(),
            gateway_name: "gw".to_string(),
            kind:         GatewayKind::Exclusive,
            branches: vec![
                BranchParam { branch_id: "e_yes".to_string(), branch_label: Some("yes".to_string()), probability: 1.0, target_node_id: "T_yes".to_string(), is_loop_back: false },
                BranchParam { branch_id: "e_no".to_string(),  branch_label: Some("no".to_string()),  probability: 0.0, target_node_id: "T_no".to_string(),  is_loop_back: false },
            ],
            max_iterations: None,
            branch_dependencies: vec![],
            task_dependencies: vec![],
        }],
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

    let out = execute_run(&model, &input, 1, 0);
    assert!(
        out.failure_reason.is_none(),
        "unexpected failure: {:?}",
        out.failure_reason
    );
    assert!(
        out.task_details.iter().any(|t| t.task_name == "Yes"),
        "expected Yes to run"
    );
    assert!(
        !out.task_details.iter().any(|t| t.task_name == "No"),
        "expected No NOT to run (gateway picked e_yes)"
    );
}

/// Same graph as above, but gateway has p(yes)=0.0 so e_no is always picked.
/// T_no (branch_dep on e_no) must run; T_yes (branch_dep on e_yes) must not.
#[test]
fn condition_fired_task_does_not_fire_when_gateway_picks_other_edge() {
    let graph = ProcessGraph {
        nodes: vec![
            node("S",     "Start", NodeKind::StartEvent),
            node("GW",    "gw",    NodeKind::ExclusiveGateway),
            node("T_yes", "Yes",   NodeKind::Task),
            node("T_no",  "No",    NodeKind::Task),
            node("E",     "End",   NodeKind::EndEvent),
        ],
        edges: vec![
            edge("f0",    "S",     "GW"),
            named_edge("e_yes", "GW", "T_yes", "yes"),
            named_edge("e_no",  "GW", "T_no",  "no"),
            edge("fe1", "T_yes", "E"),
            edge("fe2", "T_no",  "E"),
        ],
        start_node_ids: vec!["S".to_string()],
        end_node_ids:   vec!["E".to_string()],
    };
    let model = ProcessModel { graph: Some(graph), ..Default::default() };

    let input = SimulationInput {
        actors: vec![],
        tasks: vec![
            task_spec("Yes", "T_yes", 2.0, vec![GatewayBranchDep {
                gateway_id: "GW".to_string(),
                branch_id:  "e_yes".to_string(),
            }]),
            task_spec("No", "T_no", 2.0, vec![GatewayBranchDep {
                gateway_id: "GW".to_string(),
                branch_id:  "e_no".to_string(),
            }]),
        ],
        issues: vec![],
        throughput_per_hour: None,
        scheduling_mode: SchedulingMode::ResourceAware,
        actor_task_affinity: None,
        gateways: vec![GatewayParam {
            gateway_id:   "GW".to_string(),
            gateway_name: "gw".to_string(),
            kind:         GatewayKind::Exclusive,
            branches: vec![
                BranchParam { branch_id: "e_yes".to_string(), branch_label: Some("yes".to_string()), probability: 0.0, target_node_id: "T_yes".to_string(), is_loop_back: false },
                BranchParam { branch_id: "e_no".to_string(),  branch_label: Some("no".to_string()),  probability: 1.0, target_node_id: "T_no".to_string(),  is_loop_back: false },
            ],
            max_iterations: None,
            branch_dependencies: vec![],
            task_dependencies: vec![],
        }],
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

    let out = execute_run(&model, &input, 1, 0);
    assert!(
        out.failure_reason.is_none(),
        "unexpected failure: {:?}",
        out.failure_reason
    );
    assert!(
        !out.task_details.iter().any(|t| t.task_name == "Yes"),
        "expected Yes NOT to run (gateway picked e_no)"
    );
    assert!(
        out.task_details.iter().any(|t| t.task_name == "No"),
        "expected No to run"
    );
}

/// Graph: Start → Pre → GW(xor) → [T_yes(branch_dep on GW/e_yes, task_dep Pre), T_no] → End
///
/// T_yes requires BOTH the branch dep (GW picks e_yes) AND the task dep (Pre finishes).
/// With p(yes)=1.0, both should be satisfied and T_yes should run.
///
/// This validates the "mixed deps" path: branch_dependencies + regular dependencies.
#[test]
fn condition_fired_task_with_mixed_deps_requires_both() {
    // Graph: S → Pre → GW → [T_yes, T_no] → End
    // T_yes depends on branch GW/e_yes AND has task dependency on "Pre".
    let graph = ProcessGraph {
        nodes: vec![
            node("S",     "Start", NodeKind::StartEvent),
            node("Pre",   "Pre",   NodeKind::Task),
            node("GW",    "gw",    NodeKind::ExclusiveGateway),
            node("T_yes", "Yes",   NodeKind::Task),
            node("T_no",  "No",    NodeKind::Task),
            node("E",     "End",   NodeKind::EndEvent),
        ],
        edges: vec![
            edge("f0",    "S",     "Pre"),
            edge("f1",    "Pre",   "GW"),
            named_edge("e_yes", "GW", "T_yes", "yes"),
            named_edge("e_no",  "GW", "T_no",  "no"),
            edge("fe1", "T_yes", "E"),
            edge("fe2", "T_no",  "E"),
        ],
        start_node_ids: vec!["S".to_string()],
        end_node_ids:   vec!["E".to_string()],
    };
    let model = ProcessModel { graph: Some(graph), ..Default::default() };

    let mut t_yes_spec = task_spec("Yes", "T_yes", 2.0, vec![GatewayBranchDep {
        gateway_id: "GW".to_string(),
        branch_id:  "e_yes".to_string(),
    }]);
    // Add a task-name dependency on "Pre" as well.
    t_yes_spec.dependencies = vec!["Pre".to_string()];

    let input = SimulationInput {
        actors: vec![],
        tasks: vec![
            plain_task("Pre", "Pre", 5.0),
            t_yes_spec,
            task_spec("No", "T_no", 2.0, vec![GatewayBranchDep {
                gateway_id: "GW".to_string(),
                branch_id:  "e_no".to_string(),
            }]),
        ],
        issues: vec![],
        throughput_per_hour: None,
        scheduling_mode: SchedulingMode::ResourceAware,
        actor_task_affinity: None,
        gateways: vec![GatewayParam {
            gateway_id:   "GW".to_string(),
            gateway_name: "gw".to_string(),
            kind:         GatewayKind::Exclusive,
            branches: vec![
                BranchParam { branch_id: "e_yes".to_string(), branch_label: Some("yes".to_string()), probability: 1.0, target_node_id: "T_yes".to_string(), is_loop_back: false },
                BranchParam { branch_id: "e_no".to_string(),  branch_label: Some("no".to_string()),  probability: 0.0, target_node_id: "T_no".to_string(),  is_loop_back: false },
            ],
            max_iterations: None,
            branch_dependencies: vec![],
            task_dependencies: vec![],
        }],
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

    let out = execute_run(&model, &input, 1, 0);
    assert!(
        out.failure_reason.is_none(),
        "unexpected failure: {:?}",
        out.failure_reason
    );
    assert!(
        out.task_details.iter().any(|t| t.task_name == "Pre"),
        "Pre must run"
    );
    assert!(
        out.task_details.iter().any(|t| t.task_name == "Yes"),
        "Yes must run: both branch dep (GW→e_yes) and task dep (Pre) are satisfied"
    );
    assert!(
        !out.task_details.iter().any(|t| t.task_name == "No"),
        "No must not run"
    );
    // Yes must start no earlier than Pre finishes (5 min).
    let yes = out.task_details.iter().find(|t| t.task_name == "Yes").unwrap();
    assert!(
        yes.start_min >= 5.0,
        "Yes must start after Pre (≥5 min), got {}",
        yes.start_min
    );
}

/// Verify that outgoing edges from a condition-fired task still route tokens
/// correctly to downstream nodes.
///
/// Graph: S → GW → T_cf → T_after → E
/// T_cf is condition-fired (branch_dep on GW/e1).
/// T_after has NO branch_deps — it should be reached via topology from T_cf.
#[test]
fn condition_fired_task_runs_outgoing_edges_after_completion() {
    let graph = ProcessGraph {
        nodes: vec![
            node("S",      "Start",  NodeKind::StartEvent),
            node("GW",     "gw",     NodeKind::ExclusiveGateway),
            node("T_cf",   "CF",     NodeKind::Task),
            node("T_after","After",  NodeKind::Task),
            node("E",      "End",    NodeKind::EndEvent),
        ],
        edges: vec![
            edge("f0",  "S",      "GW"),
            named_edge("e1", "GW", "T_cf", "cf"),
            edge("f2",  "T_cf",   "T_after"),
            edge("f3",  "T_after","E"),
        ],
        start_node_ids: vec!["S".to_string()],
        end_node_ids:   vec!["E".to_string()],
    };
    let model = ProcessModel { graph: Some(graph), ..Default::default() };

    let input = SimulationInput {
        actors: vec![],
        tasks: vec![
            task_spec("CF", "T_cf", 3.0, vec![GatewayBranchDep {
                gateway_id: "GW".to_string(),
                branch_id:  "e1".to_string(),
            }]),
            plain_task("After", "T_after", 2.0),
        ],
        issues: vec![],
        throughput_per_hour: None,
        scheduling_mode: SchedulingMode::ResourceAware,
        actor_task_affinity: None,
        gateways: vec![GatewayParam {
            gateway_id:   "GW".to_string(),
            gateway_name: "gw".to_string(),
            kind:         GatewayKind::Exclusive,
            branches: vec![
                BranchParam { branch_id: "e1".to_string(), branch_label: Some("cf".to_string()), probability: 1.0, target_node_id: "T_cf".to_string(), is_loop_back: false },
            ],
            max_iterations: None,
            branch_dependencies: vec![],
            task_dependencies: vec![],
        }],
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

    let out = execute_run(&model, &input, 1, 0);
    assert!(
        out.failure_reason.is_none(),
        "unexpected failure: {:?}",
        out.failure_reason
    );
    assert!(
        out.task_details.iter().any(|t| t.task_name == "CF"),
        "CF must run"
    );
    assert!(
        out.task_details.iter().any(|t| t.task_name == "After"),
        "After must run — downstream topology from CF must be preserved"
    );
    let cf    = out.task_details.iter().find(|t| t.task_name == "CF").unwrap();
    let after = out.task_details.iter().find(|t| t.task_name == "After").unwrap();
    assert!(
        after.start_min >= cf.finish_min - 1e-9,
        "After must start after CF finishes"
    );
}

// ─── Multi-gateway AND-join test ────────────────────────────────────────────

/// A task with `branch_dependencies` from TWO different gateways must require
/// BOTH conditions to be met before it fires.
///
/// Graph layout:
///   S → GW_A (xor) → [T_a_yes (e_a_yes), T_a_no (e_a_no)] → Join
///   S → GW_B (xor) → [T_b_yes (e_b_yes), T_b_no (e_b_no)] → Join
///   Join → T_both (branch_deps: [A→e_a_yes, B→e_b_yes]) → E
///
/// Because topology wiring is intricate and the executor uses graph tokens,
/// we test the AND-join semantics by building three separate simulation inputs:
///   1. A picks yes, B picks yes → T_both fires.
///   2. A picks yes, B picks no  → T_both does NOT fire.
///   3. A picks no,  B picks yes → T_both does NOT fire.
#[test]
fn condition_fired_task_with_branch_deps_from_two_gateways_requires_both() {
    // We model this without explicit "Join" topology — instead T_both has
    // branch_deps on both gateways but NO incoming topology edges, so it can
    // only be unblocked via re_evaluate_condition_fired.  We give T_both a
    // graph_node_id but NO topology predecessors so topology never delivers a
    // token to it — it must wait for both gateway re-evals.
    //
    // A minimal graph that exercises this path:
    //   S → GW_A → [T_a_yes → E1, T_a_no → E2]
    //   S → GW_B → [T_b_yes → E3, T_b_no → E4]
    //   T_both has branch_deps [GW_A/e_a_yes, GW_B/e_b_yes], topology edge from T_a_yes.
    //   → With topology edge, T_both would fire from topology when A fires e_a_yes.
    //     To isolate the AND-join: DON'T add a topology edge to T_both; rely purely
    //     on condition_fired re-evaluation.

    fn build_two_gw_input(p_a_yes: f64, p_b_yes: f64) -> (ProcessModel, SimulationInput) {
        let graph = ProcessGraph {
            nodes: vec![
                node("S",      "Start",  NodeKind::StartEvent),
                node("GW_A",   "GW_A",   NodeKind::ExclusiveGateway),
                node("GW_B",   "GW_B",   NodeKind::ExclusiveGateway),
                node("T_a_yes","TaYes",  NodeKind::Task),
                node("T_a_no", "TaNo",   NodeKind::Task),
                node("T_b_yes","TbYes",  NodeKind::Task),
                node("T_b_no", "TbNo",   NodeKind::Task),
                node("T_both", "Both",   NodeKind::Task),
                node("E1",     "End1",   NodeKind::EndEvent),
                node("E2",     "End2",   NodeKind::EndEvent),
                node("E3",     "End3",   NodeKind::EndEvent),
                node("E4",     "End4",   NodeKind::EndEvent),
                node("E5",     "End5",   NodeKind::EndEvent),
            ],
            edges: vec![
                edge("s_to_a",  "S",      "GW_A"),
                edge("s_to_b",  "S",      "GW_B"),
                named_edge("e_a_yes", "GW_A", "T_a_yes", "yes"),
                named_edge("e_a_no",  "GW_A", "T_a_no",  "no"),
                named_edge("e_b_yes", "GW_B", "T_b_yes", "yes"),
                named_edge("e_b_no",  "GW_B", "T_b_no",  "no"),
                edge("a_yes_end","T_a_yes","E1"),
                edge("a_no_end", "T_a_no", "E2"),
                edge("b_yes_end","T_b_yes","E3"),
                edge("b_no_end", "T_b_no", "E4"),
                edge("both_end", "T_both", "E5"),
            ],
            start_node_ids: vec!["S".to_string()],
            end_node_ids: vec![
                "E1".to_string(), "E2".to_string(),
                "E3".to_string(), "E4".to_string(),
                "E5".to_string(),
            ],
        };
        let model = ProcessModel { graph: Some(graph), ..Default::default() };
        let input = SimulationInput {
            actors: vec![],
            tasks: vec![
                plain_task("TaYes", "T_a_yes", 1.0),
                plain_task("TaNo",  "T_a_no",  1.0),
                plain_task("TbYes", "T_b_yes", 1.0),
                plain_task("TbNo",  "T_b_no",  1.0),
                task_spec("Both", "T_both", 2.0, vec![
                    GatewayBranchDep { gateway_id: "GW_A".to_string(), branch_id: "e_a_yes".to_string() },
                    GatewayBranchDep { gateway_id: "GW_B".to_string(), branch_id: "e_b_yes".to_string() },
                ]),
            ],
            issues: vec![],
            throughput_per_hour: None,
            scheduling_mode: SchedulingMode::ResourceAware,
            actor_task_affinity: None,
            gateways: vec![
                GatewayParam {
                    gateway_id: "GW_A".to_string(),
                    gateway_name: "GW_A".to_string(),
                    kind: GatewayKind::Exclusive,
                    branches: vec![
                        BranchParam { branch_id: "e_a_yes".to_string(), branch_label: Some("yes".into()), probability: p_a_yes, target_node_id: "T_a_yes".to_string(), is_loop_back: false },
                        BranchParam { branch_id: "e_a_no".to_string(),  branch_label: Some("no".into()),  probability: 1.0 - p_a_yes, target_node_id: "T_a_no".to_string(),  is_loop_back: false },
                    ],
                    max_iterations: None,
                    branch_dependencies: vec![],
                    task_dependencies: vec![],
                },
                GatewayParam {
                    gateway_id: "GW_B".to_string(),
                    gateway_name: "GW_B".to_string(),
                    kind: GatewayKind::Exclusive,
                    branches: vec![
                        BranchParam { branch_id: "e_b_yes".to_string(), branch_label: Some("yes".into()), probability: p_b_yes, target_node_id: "T_b_yes".to_string(), is_loop_back: false },
                        BranchParam { branch_id: "e_b_no".to_string(),  branch_label: Some("no".into()),  probability: 1.0 - p_b_yes, target_node_id: "T_b_no".to_string(),  is_loop_back: false },
                    ],
                    max_iterations: None,
                    branch_dependencies: vec![],
                    task_dependencies: vec![],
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

    // Case 1: both gateways pick "yes" → Both must fire.
    {
        let (model, input) = build_two_gw_input(1.0, 1.0);
        let out = execute_run(&model, &input, 1, 0);
        assert!(
            out.failure_reason.is_none(),
            "case 1: unexpected failure: {:?}", out.failure_reason
        );
        let both_runs = out.task_details.iter().filter(|t| t.task_name == "Both").count();
        assert_eq!(
            both_runs, 1,
            "case 1 (A=yes, B=yes): Both must fire exactly once, got {}", both_runs
        );
    }

    // Case 2: A=yes, B=no → Both must NOT fire.
    {
        let (model, input) = build_two_gw_input(1.0, 0.0);
        let out = execute_run(&model, &input, 1, 0);
        assert!(
            out.failure_reason.is_none(),
            "case 2: unexpected failure: {:?}", out.failure_reason
        );
        let both_runs = out.task_details.iter().filter(|t| t.task_name == "Both").count();
        assert_eq!(
            both_runs, 0,
            "case 2 (A=yes, B=no): Both must NOT fire, got {}", both_runs
        );
    }

    // Case 3: A=no, B=yes → Both must NOT fire.
    {
        let (model, input) = build_two_gw_input(0.0, 1.0);
        let out = execute_run(&model, &input, 1, 0);
        assert!(
            out.failure_reason.is_none(),
            "case 3: unexpected failure: {:?}", out.failure_reason
        );
        let both_runs = out.task_details.iter().filter(|t| t.task_name == "Both").count();
        assert_eq!(
            both_runs, 0,
            "case 3 (A=no, B=yes): Both must NOT fire, got {}", both_runs
        );
    }
}

/// Verify per-iteration semantics: a loop where T_loop has a branch_dep on the
/// loop-back edge should run exactly once per iteration that picks the loop branch.
///
/// Graph:
///   S → GW(xor) → T_loop(branch_dep GW/e_loop, loop_back) → GW
///               → E (non-loop exit)
///
/// max_iterations=4 on the gateway, p(loop)=1.0 (always loops until cap).
/// T_loop should execute exactly 4 times (once per loop iteration before cap).
/// N=4 (vs the previously used N=2) catches off-by-one errors in iteration
/// keying that a 2-iteration run might mask.
#[test]
fn loop_back_gateway_per_iteration_evaluation() {
    let graph = ProcessGraph {
        nodes: vec![
            node("GW",     "gw",   NodeKind::ExclusiveGateway),
            node("T_loop", "Loop", NodeKind::Task),
            node("E",      "End",  NodeKind::EndEvent),
        ],
        edges: vec![
            named_edge("e_loop", "GW", "T_loop", "loop"),
            edge("e_back", "T_loop", "GW"),
            named_edge("e_exit", "GW", "E", "exit"),
        ],
        start_node_ids: vec!["GW".to_string()],
        end_node_ids:   vec!["E".to_string()],
    };
    let model = ProcessModel { graph: Some(graph), ..Default::default() };

    let input = SimulationInput {
        actors: vec![],
        tasks: vec![
            task_spec("Loop", "T_loop", 1.0, vec![GatewayBranchDep {
                gateway_id: "GW".to_string(),
                branch_id:  "e_loop".to_string(),
            }]),
        ],
        issues: vec![],
        throughput_per_hour: None,
        scheduling_mode: SchedulingMode::ResourceAware,
        actor_task_affinity: None,
        gateways: vec![GatewayParam {
            gateway_id:   "GW".to_string(),
            gateway_name: "gw".to_string(),
            kind:         GatewayKind::Exclusive,
            branches: vec![
                BranchParam { branch_id: "e_loop".to_string(), branch_label: Some("loop".to_string()), probability: 1.0, target_node_id: "T_loop".to_string(), is_loop_back: true },
                BranchParam { branch_id: "e_exit".to_string(), branch_label: Some("exit".to_string()), probability: 0.0, target_node_id: "E".to_string(),      is_loop_back: false },
            ],
            max_iterations: Some(4),
            branch_dependencies: vec![],
            task_dependencies: vec![],
        }],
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

    let out = execute_run(&model, &input, 1, 0);
    // The run will hit the cap (CapHit failure is expected).
    // T_loop must have run exactly max_iterations=2 times.
    let loop_runs = out.task_details.iter().filter(|t| t.task_name == "Loop").count();
    assert_eq!(
        loop_runs,
        4,
        "Loop must execute exactly 4 times (max_iterations=4, p(loop)=1.0), got {}",
        loop_runs
    );
}

// ────────────────────────────────────────────────────────────────────────────
// Phase 2 of per-task AND/OR join semantics: OR-mode behavior on the CF path.
// ────────────────────────────────────────────────────────────────────────────

/// AND-mode on two mutually-exclusive branch_deps deadlocks (only one branch
/// fires per iteration). This test pins THAT behavior — proves AND is unchanged
/// after Phase 2.
///
/// Graph: S → GW → [T_yes / T_no] → E; T_target listed branch_deps for BOTH
/// edges, join_mode = And (default). GW picks "yes" (prob=1.0). T_target
/// requires both "yes" AND "no" to fire — impossible.
#[test]
fn and_mode_with_two_exclusive_branch_deps_does_not_fire() {
    let graph = ProcessGraph {
        nodes: vec![
            node("S",         "Start",  NodeKind::StartEvent),
            node("GW",        "gw",     NodeKind::ExclusiveGateway),
            node("T_yes",     "Yes",    NodeKind::Task),
            node("T_no",      "No",     NodeKind::Task),
            node("T_target",  "Target", NodeKind::Task),
            node("E",         "End",    NodeKind::EndEvent),
        ],
        edges: vec![
            edge("f0",            "S",        "GW"),
            named_edge("e_yes",   "GW",       "T_yes", "yes"),
            named_edge("e_no",    "GW",       "T_no",  "no"),
            edge("ye",            "T_yes",    "T_target"),
            edge("ne",            "T_no",     "T_target"),
            edge("fe",            "T_target", "E"),
        ],
        start_node_ids: vec!["S".to_string()],
        end_node_ids:   vec!["E".to_string()],
    };
    let model = ProcessModel { graph: Some(graph), ..Default::default() };

    let t_target = task_spec("Target", "T_target", 1.0, vec![
        GatewayBranchDep { gateway_id: "GW".to_string(), branch_id: "e_yes".to_string() },
        GatewayBranchDep { gateway_id: "GW".to_string(), branch_id: "e_no".to_string()  },
    ]);
    // join_mode left at default (And).
    assert_eq!(t_target.join_mode, JoinMode::And);

    let input = SimulationInput {
        actors: vec![],
        tasks: vec![
            plain_task("Yes", "T_yes", 2.0),
            plain_task("No",  "T_no",  2.0),
            t_target,
        ],
        issues: vec![],
        throughput_per_hour: None,
        scheduling_mode: SchedulingMode::ResourceAware,
        actor_task_affinity: None,
        gateways: vec![GatewayParam {
            gateway_id:   "GW".to_string(),
            gateway_name: "gw".to_string(),
            kind:         GatewayKind::Exclusive,
            branches: vec![
                BranchParam { branch_id: "e_yes".to_string(), branch_label: Some("yes".to_string()), probability: 1.0, target_node_id: "T_yes".to_string(), is_loop_back: false },
                BranchParam { branch_id: "e_no".to_string(),  branch_label: Some("no".to_string()),  probability: 0.0, target_node_id: "T_no".to_string(),  is_loop_back: false },
            ],
            max_iterations: None,
            branch_dependencies: vec![],
            task_dependencies: vec![],
        }],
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

    let out = execute_run(&model, &input, 1, 0);
    assert!(
        !out.task_details.iter().any(|t| t.task_name == "Target"),
        "AND-mode Target must NOT fire: 'no' branch is never picked",
    );
}

/// OR-mode on the SAME setup fires the target when EITHER branch is picked.
/// This is the case AND-mode deadlocks on, demonstrating OR's utility.
#[test]
fn or_mode_with_two_exclusive_branch_deps_fires_when_one_picked() {
    let graph = ProcessGraph {
        nodes: vec![
            node("S",         "Start",  NodeKind::StartEvent),
            node("GW",        "gw",     NodeKind::ExclusiveGateway),
            node("T_yes",     "Yes",    NodeKind::Task),
            node("T_no",      "No",     NodeKind::Task),
            node("T_target",  "Target", NodeKind::Task),
            node("E",         "End",    NodeKind::EndEvent),
        ],
        edges: vec![
            edge("f0",            "S",        "GW"),
            named_edge("e_yes",   "GW",       "T_yes", "yes"),
            named_edge("e_no",    "GW",       "T_no",  "no"),
            edge("ye",            "T_yes",    "T_target"),
            edge("ne",            "T_no",     "T_target"),
            edge("fe",            "T_target", "E"),
        ],
        start_node_ids: vec!["S".to_string()],
        end_node_ids:   vec!["E".to_string()],
    };
    let model = ProcessModel { graph: Some(graph), ..Default::default() };

    let mut t_target = task_spec("Target", "T_target", 1.0, vec![
        GatewayBranchDep { gateway_id: "GW".to_string(), branch_id: "e_yes".to_string() },
        GatewayBranchDep { gateway_id: "GW".to_string(), branch_id: "e_no".to_string()  },
    ]);
    t_target.join_mode = JoinMode::Or;

    let input = SimulationInput {
        actors: vec![],
        tasks: vec![
            plain_task("Yes", "T_yes", 2.0),
            plain_task("No",  "T_no",  2.0),
            t_target,
        ],
        issues: vec![],
        throughput_per_hour: None,
        scheduling_mode: SchedulingMode::ResourceAware,
        actor_task_affinity: None,
        gateways: vec![GatewayParam {
            gateway_id:   "GW".to_string(),
            gateway_name: "gw".to_string(),
            kind:         GatewayKind::Exclusive,
            branches: vec![
                BranchParam { branch_id: "e_yes".to_string(), branch_label: Some("yes".to_string()), probability: 1.0, target_node_id: "T_yes".to_string(), is_loop_back: false },
                BranchParam { branch_id: "e_no".to_string(),  branch_label: Some("no".to_string()),  probability: 0.0, target_node_id: "T_no".to_string(),  is_loop_back: false },
            ],
            max_iterations: None,
            branch_dependencies: vec![],
            task_dependencies: vec![],
        }],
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

    let out = execute_run(&model, &input, 1, 0);
    let target = out.task_details.iter().find(|t| t.task_name == "Target");
    assert!(target.is_some(), "OR-mode Target must fire when 'yes' branch is picked");
}

/// OR-mode on a single branch_dep is identical to AND-mode (same semantics
/// when len == 1). Regression / sanity check.
#[test]
fn or_mode_with_single_branch_dep_behaves_like_and() {
    let graph = ProcessGraph {
        nodes: vec![
            node("S",         "Start",  NodeKind::StartEvent),
            node("GW",        "gw",     NodeKind::ExclusiveGateway),
            node("T_yes",     "Yes",    NodeKind::Task),
            node("T_no",      "No",     NodeKind::Task),
            node("E",         "End",    NodeKind::EndEvent),
        ],
        edges: vec![
            edge("f0",          "S",     "GW"),
            named_edge("e_yes", "GW",    "T_yes", "yes"),
            named_edge("e_no",  "GW",    "T_no",  "no"),
            edge("ye",          "T_yes", "E"),
            edge("ne",          "T_no",  "E"),
        ],
        start_node_ids: vec!["S".to_string()],
        end_node_ids:   vec!["E".to_string()],
    };
    let model = ProcessModel { graph: Some(graph), ..Default::default() };

    let mut t_yes_or = task_spec("Yes", "T_yes", 2.0, vec![GatewayBranchDep {
        gateway_id: "GW".to_string(),
        branch_id:  "e_yes".to_string(),
    }]);
    t_yes_or.join_mode = JoinMode::Or;

    let input = SimulationInput {
        actors: vec![],
        tasks: vec![
            t_yes_or,
            task_spec("No", "T_no", 2.0, vec![GatewayBranchDep {
                gateway_id: "GW".to_string(),
                branch_id:  "e_no".to_string(),
            }]),
        ],
        issues: vec![],
        throughput_per_hour: None,
        scheduling_mode: SchedulingMode::ResourceAware,
        actor_task_affinity: None,
        gateways: vec![GatewayParam {
            gateway_id:   "GW".to_string(),
            gateway_name: "gw".to_string(),
            kind:         GatewayKind::Exclusive,
            branches: vec![
                BranchParam { branch_id: "e_yes".to_string(), branch_label: Some("yes".to_string()), probability: 1.0, target_node_id: "T_yes".to_string(), is_loop_back: false },
                BranchParam { branch_id: "e_no".to_string(),  branch_label: Some("no".to_string()),  probability: 0.0, target_node_id: "T_no".to_string(),  is_loop_back: false },
            ],
            max_iterations: None,
            branch_dependencies: vec![],
            task_dependencies: vec![],
        }],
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

    let out = execute_run(&model, &input, 1, 0);
    assert!(out.task_details.iter().any(|t| t.task_name == "Yes"),
            "OR-with-1-branch-dep must fire same as AND-with-1-branch-dep");
    assert!(!out.task_details.iter().any(|t| t.task_name == "No"),
            "'No' branch is not picked → must not fire");
}

/// OR-mode on mixed deps (branch_dep + task_dep) fires when EITHER is satisfied.
/// Specifically: a task with [branch_dep=GW/e_no (NOT picked), task_dep=Pre]
/// in OR mode fires as soon as Pre completes — even though the branch_dep
/// never fires.
#[test]
fn or_mode_with_mixed_deps_fires_when_task_dep_satisfied_alone() {
    let graph = ProcessGraph {
        nodes: vec![
            node("S",        "Start",  NodeKind::StartEvent),
            node("Pre",      "Pre",    NodeKind::Task),
            node("GW",       "gw",     NodeKind::ExclusiveGateway),
            node("T_yes",    "Yes",    NodeKind::Task),
            node("T_no",     "No",     NodeKind::Task),
            node("T_target", "Target", NodeKind::Task),
            node("E",        "End",    NodeKind::EndEvent),
        ],
        edges: vec![
            edge("f0",          "S",        "Pre"),
            edge("f1",          "Pre",      "GW"),
            named_edge("e_yes", "GW",       "T_yes",    "yes"),
            named_edge("e_no",  "GW",       "T_no",     "no"),
            edge("ye",          "T_yes",    "T_target"),
            edge("ne",          "T_no",     "T_target"),
            edge("fe",          "T_target", "E"),
        ],
        start_node_ids: vec!["S".to_string()],
        end_node_ids:   vec!["E".to_string()],
    };
    let model = ProcessModel { graph: Some(graph), ..Default::default() };

    // T_target lists branch_dep on the NOT-picked branch (e_no) AND a task_dep
    // on Pre. In OR mode, it should fire when Pre completes (t=5), independent
    // of which branch the gateway picks.
    let mut t_target = task_spec("Target", "T_target", 1.0, vec![
        GatewayBranchDep { gateway_id: "GW".to_string(), branch_id: "e_no".to_string() },
    ]);
    t_target.dependencies = vec!["Pre".to_string()];
    t_target.join_mode = JoinMode::Or;

    let input = SimulationInput {
        actors: vec![],
        tasks: vec![
            plain_task("Pre", "Pre", 5.0),
            plain_task("Yes", "T_yes", 2.0),
            plain_task("No",  "T_no",  2.0),
            t_target,
        ],
        issues: vec![],
        throughput_per_hour: None,
        scheduling_mode: SchedulingMode::ResourceAware,
        actor_task_affinity: None,
        gateways: vec![GatewayParam {
            gateway_id:   "GW".to_string(),
            gateway_name: "gw".to_string(),
            kind:         GatewayKind::Exclusive,
            branches: vec![
                BranchParam { branch_id: "e_yes".to_string(), branch_label: Some("yes".to_string()), probability: 1.0, target_node_id: "T_yes".to_string(), is_loop_back: false },
                BranchParam { branch_id: "e_no".to_string(),  branch_label: Some("no".to_string()),  probability: 0.0, target_node_id: "T_no".to_string(),  is_loop_back: false },
            ],
            max_iterations: None,
            branch_dependencies: vec![],
            task_dependencies: vec![],
        }],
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

    let out = execute_run(&model, &input, 1, 0);
    let target = out.task_details.iter().find(|t| t.task_name == "Target");
    assert!(
        target.is_some(),
        "OR-mode Target must fire because Pre (task_dep) is satisfied even though e_no (branch_dep) is not",
    );
    // Target should start at t=5 (when Pre completes) — Pre is the earliest
    // satisfied predecessor in OR mode.
    assert!(
        target.unwrap().start_min >= 5.0 && target.unwrap().start_min < 6.0,
        "Target should start ~5 min (when Pre completes), got {}",
        target.unwrap().start_min,
    );
}
