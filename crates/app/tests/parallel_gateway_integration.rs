//! Integration test for Phase 3 parallel-gateway support.
//! Asserts that a parallel split/join with asymmetric branch durations
//! correctly synchronizes on the slower branch.

use process_simulator::graph_executor::execute_run;
use simulator_domain::model::ProcessModel;
use simulator_domain::parameter_set::JoinMode;
use simulator_domain::sim_io::{
    DistributionSpec, SchedulingMode, SimulationInput, TaskSpec, TimeUnit,
};
use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};

fn build_split_join_model() -> ProcessModel {
    let graph = ProcessGraph {
        nodes: vec![
            GraphNode { id: "S".to_string(),  name: "".to_string(),      kind: NodeKind::StartEvent },
            GraphNode { id: "PS".to_string(), name: "split".to_string(), kind: NodeKind::ParallelGateway },
            GraphNode { id: "A".to_string(),  name: "Fast".to_string(),  kind: NodeKind::Task },
            GraphNode { id: "B".to_string(),  name: "Slow".to_string(),  kind: NodeKind::Task },
            GraphNode { id: "PJ".to_string(), name: "join".to_string(),  kind: NodeKind::ParallelGateway },
            GraphNode { id: "C".to_string(),  name: "After".to_string(), kind: NodeKind::Task },
            GraphNode { id: "E".to_string(),  name: "".to_string(),      kind: NodeKind::EndEvent },
        ],
        edges: vec![
            GraphEdge { id: "e1".to_string(), source_id: "S".to_string(),  target_id: "PS".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e2".to_string(), source_id: "PS".to_string(), target_id: "A".to_string(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e3".to_string(), source_id: "PS".to_string(), target_id: "B".to_string(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e4".to_string(), source_id: "A".to_string(),  target_id: "PJ".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e5".to_string(), source_id: "B".to_string(),  target_id: "PJ".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e6".to_string(), source_id: "PJ".to_string(), target_id: "C".to_string(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e7".to_string(), source_id: "C".to_string(),  target_id: "E".to_string(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
        ],
        start_node_ids: vec!["S".to_string()],
        end_node_ids: vec!["E".to_string()],
    };
    ProcessModel { graph: Some(graph), ..Default::default() }
}

#[test]
fn parallel_split_join_synchronizes_on_slow_branch() {
    let model = build_split_join_model();
    let input = SimulationInput {
        actors: vec![],
        tasks: vec![
            TaskSpec {
                task_name: "Fast".to_string(),
                graph_node_id: Some("A".to_string()),
                distribution: DistributionSpec::Fixed { value: 5.0 },
                unit: TimeUnit::Minutes,
                resource: None,
                ignore_duration: false,
                dependencies: vec![],
                branch_dependencies: Vec::new(),
                limitation: None,
                conditions: vec![],
                cost_distribution: None,
                join_mode: JoinMode::default(),
                priority: None,
                reneging: None,
                agentic_issue_hint: None,
                max_rework_per_task: None,
                agentic_duration_volatility: None,
            },
            TaskSpec {
                task_name: "Slow".to_string(),
                graph_node_id: Some("B".to_string()),
                distribution: DistributionSpec::Fixed { value: 20.0 },
                unit: TimeUnit::Minutes,
                resource: None,
                ignore_duration: false,
                dependencies: vec![],
                branch_dependencies: Vec::new(),
                limitation: None,
                conditions: vec![],
                cost_distribution: None,
                join_mode: JoinMode::default(),
                priority: None,
                reneging: None,
                agentic_issue_hint: None,
                max_rework_per_task: None,
                agentic_duration_volatility: None,
            },
            TaskSpec {
                task_name: "After".to_string(),
                graph_node_id: Some("C".to_string()),
                distribution: DistributionSpec::Fixed { value: 3.0 },
                unit: TimeUnit::Minutes,
                resource: None,
                ignore_duration: false,
                dependencies: vec![],
                branch_dependencies: Vec::new(),
                limitation: None,
                conditions: vec![],
                cost_distribution: None,
                join_mode: JoinMode::default(),
                priority: None,
                reneging: None,
                agentic_issue_hint: None,
                max_rework_per_task: None,
                agentic_duration_volatility: None,
            },
        ],
        issues: vec![],
        throughput_per_hour: None,
        scheduling_mode: SchedulingMode::ResourceAware,
        actor_task_affinity: None,
        gateways: vec![],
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

    for run_index in 0..50 {
        let out = execute_run(&model, &input, 42, run_index);
        assert!(
            out.failure_reason.is_none(),
            "run {} failed: {:?}", run_index, out.failure_reason
        );
        let after = out
            .task_details
            .iter()
            .find(|t| t.task_name == "After")
            .unwrap_or_else(|| panic!("After task missing on run {}", run_index));
        // The parallel join must wait for the slow branch (~20 min) before
        // unblocking the After task. Allow generous lower-bound to absorb
        // any issue/limitation noise, but clearly above the fast branch (5 min).
        assert!(
            after.start_min >= 15.0,
            "run {}: After.start_min = {} should be >=15 (slow branch takes ~20 min)",
            run_index, after.start_min
        );
    }
}
