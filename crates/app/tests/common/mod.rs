//! Shared fixture builders for agentic-engine integration tests.

use simulator_domain::model::{ProcessElement, ProcessModel};
use simulator_domain::parameter_set::JoinMode;
use simulator_domain::parameter_set::{BranchParam, GatewayKind, GatewayParam};
use simulator_domain::sim_io::{ActorSpec, DistributionSpec, SimulationInput, TaskSpec, TimeUnit};
use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};

/// Build a graph-equipped model with two sequential XOR gateways:
///
///   Start → T1 → G1(XOR) → Yes → T_yes → G2(XOR) → A → End
///                         → No  → End
///                                          → B → End
///
/// With `FakeDecisionPolicy::new(vec!["Yes", "A"])` this produces exactly
/// 2 LLM calls per run (one per gateway).
#[allow(dead_code)]
pub fn two_gateway_model_and_input() -> (ProcessModel, SimulationInput) {
    let graph = ProcessGraph {
        nodes: vec![
            GraphNode { id: "S".into(),     name: "Start".into(),  kind: NodeKind::StartEvent },
            GraphNode { id: "T1".into(),    name: "T1".into(),     kind: NodeKind::Task },
            GraphNode { id: "G1".into(),    name: "Decide".into(), kind: NodeKind::ExclusiveGateway },
            GraphNode { id: "T_yes".into(), name: "T_yes".into(),  kind: NodeKind::Task },
            GraphNode { id: "G2".into(),    name: "Second".into(), kind: NodeKind::ExclusiveGateway },
            GraphNode { id: "T_a".into(),   name: "T_a".into(),    kind: NodeKind::Task },
            GraphNode { id: "T_b".into(),   name: "T_b".into(),    kind: NodeKind::Task },
            GraphNode { id: "T_no".into(),  name: "T_no".into(),   kind: NodeKind::Task },
            GraphNode { id: "End".into(),   name: "End".into(),    kind: NodeKind::EndEvent },
        ],
        edges: vec![
            GraphEdge { id: "e0".into(),    source_id: "S".into(),     target_id: "T1".into(),    name: None,               condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e1".into(),    source_id: "T1".into(),    target_id: "G1".into(),    name: None,               condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e_yes".into(), source_id: "G1".into(),    target_id: "T_yes".into(), name: Some("Yes".into()), condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e_no".into(),  source_id: "G1".into(),    target_id: "T_no".into(),  name: Some("No".into()),  condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e2".into(),    source_id: "T_yes".into(), target_id: "G2".into(),    name: None,               condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e_a".into(),   source_id: "G2".into(),    target_id: "T_a".into(),   name: Some("A".into()),   condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e_b".into(),   source_id: "G2".into(),    target_id: "T_b".into(),   name: Some("B".into()),   condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e3".into(),    source_id: "T_a".into(),   target_id: "End".into(),   name: None,               condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e4".into(),    source_id: "T_b".into(),   target_id: "End".into(),   name: None,               condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e5".into(),    source_id: "T_no".into(),  target_id: "End".into(),   name: None,               condition_expression: None, is_default: false, is_message_flow: false },
        ],
        start_node_ids: vec!["S".into()],
        end_node_ids:   vec!["End".into()],
    };

    let model = ProcessModel {
        graph: Some(graph),
        tasks: vec![
            ProcessElement { name: "T1".into(),    element_type: "Task".into() },
            ProcessElement { name: "T_yes".into(), element_type: "Task".into() },
            ProcessElement { name: "T_a".into(),   element_type: "Task".into() },
            ProcessElement { name: "T_b".into(),   element_type: "Task".into() },
            ProcessElement { name: "T_no".into(),  element_type: "Task".into() },
        ],
        ..ProcessModel::default()
    };

    let make_task = |name: &str, node_id: &str| TaskSpec {
        task_name: name.to_string(),
        graph_node_id: Some(node_id.to_string()),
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
        tasks: vec![
            make_task("T1",    "T1"),
            make_task("T_yes", "T_yes"),
            make_task("T_a",   "T_a"),
            make_task("T_b",   "T_b"),
            make_task("T_no",  "T_no"),
        ],
        gateways: vec![
            GatewayParam {
                gateway_id:   "G1".into(),
                gateway_name: "Decide".into(),
                kind: GatewayKind::Exclusive,
                branches: vec![
                    BranchParam { branch_id: "e_yes".into(), branch_label: Some("Yes".into()), target_node_id: "T_yes".into(), probability: 0.5, is_loop_back: false },
                    BranchParam { branch_id: "e_no".into(),  branch_label: Some("No".into()),  target_node_id: "T_no".into(),  probability: 0.5, is_loop_back: false },
                ],
                max_iterations: None,
                branch_dependencies: vec![],
                task_dependencies: vec![],
            },
            GatewayParam {
                gateway_id:   "G2".into(),
                gateway_name: "Second".into(),
                kind: GatewayKind::Exclusive,
                branches: vec![
                    BranchParam { branch_id: "e_a".into(), branch_label: Some("A".into()), target_node_id: "T_a".into(), probability: 0.5, is_loop_back: false },
                    BranchParam { branch_id: "e_b".into(), branch_label: Some("B".into()), target_node_id: "T_b".into(), probability: 0.5, is_loop_back: false },
                ],
                max_iterations: None,
                branch_dependencies: vec![],
                task_dependencies: vec![],
            },
        ],
        ..SimulationInput::default()
    };

    (model, input)
}

/// Canned decision responses matching the two-gateway fixture:
/// G1 takes "Yes" (reaching G2), G2 takes "A".
#[allow(dead_code)]
pub fn two_gateway_canned_decisions() -> Vec<String> {
    vec!["Yes".into(), "A".into()]
}

/// Build a graph-equipped model with TWO actors (Alice and Bob) competing for
/// every task, used by the Phase 2C.E quality-gate harness.
///
/// Topology:
///
///   Start → T_alpha → G1(XOR) → Work → T_beta → End
///                              → Skip → End
///
/// Both actors have `resource: None` so BOTH are eligible for every task.
/// With ≥2 eligible actors and `PS_AGENTIC_TASK_ASSIGNMENT=runtime` the
/// engine MUST call `decide()` for each dispatched task, exercising the
/// LLM-vs-planning comparison. With `PS_AGENTIC_TASK_ASSIGNMENT=planning`
/// the legacy planning path would have fired (removed in Phase 2C cleanup).
///
/// The gateway is set to a balanced 50/50 so both branches are exercised
/// across Monte Carlo runs.
#[allow(dead_code)]
pub fn two_actor_multi_assignment_fixture() -> (ProcessModel, SimulationInput) {
    let graph = ProcessGraph {
        nodes: vec![
            GraphNode { id: "S".into(),       name: "Start".into(),   kind: NodeKind::StartEvent },
            GraphNode { id: "T_alpha".into(), name: "T_alpha".into(), kind: NodeKind::Task },
            GraphNode { id: "G1".into(),      name: "Route".into(),   kind: NodeKind::ExclusiveGateway },
            GraphNode { id: "T_beta".into(),  name: "T_beta".into(),  kind: NodeKind::Task },
            GraphNode { id: "End".into(),     name: "End".into(),     kind: NodeKind::EndEvent },
        ],
        edges: vec![
            GraphEdge { id: "e0".into(),      source_id: "S".into(),       target_id: "T_alpha".into(), name: None,                condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e1".into(),      source_id: "T_alpha".into(), target_id: "G1".into(),      name: None,                condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e_work".into(),  source_id: "G1".into(),      target_id: "T_beta".into(),  name: Some("Work".into()), condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e_skip".into(),  source_id: "G1".into(),      target_id: "End".into(),     name: Some("Skip".into()), condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e2".into(),      source_id: "T_beta".into(),  target_id: "End".into(),     name: None,                condition_expression: None, is_default: false, is_message_flow: false },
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

    let make_task = |name: &str, node_id: &str| TaskSpec {
        task_name:          name.to_string(),
        graph_node_id:      Some(node_id.to_string()),
        distribution:       DistributionSpec::Fixed { value: 5.0 },
        unit:               TimeUnit::Minutes,
        resource:           None, // both actors eligible — critical for gate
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
            ActorSpec {
                name: "Alice".into(),
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                cost_distribution: None,
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            },
            ActorSpec {
                name: "Bob".into(),
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                cost_distribution: None,
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            },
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
                BranchParam { branch_id: "e_work".into(), branch_label: Some("Work".into()), target_node_id: "T_beta".into(), probability: 0.5, is_loop_back: false },
                BranchParam { branch_id: "e_skip".into(), branch_label: Some("Skip".into()), target_node_id: "End".into(),    probability: 0.5, is_loop_back: false },
            ],
            max_iterations:      None,
            branch_dependencies: vec![],
            task_dependencies:   vec![],
        }],
        ..SimulationInput::default()
    };

    (model, input)
}
