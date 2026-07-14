//! Backward-compatibility regression test. md-only models (no BPMN graph)
//! must produce identical SummaryResult between Phase 4 (graph executor
//! opt-in) and Phase 5 (default-on). The §1.5 invariance guarantee: when
//! `model.graph = None`, the legacy topo-sort path runs unchanged regardless
//! of the PS_GATEWAY_ENGINE env var.

use simulator_domain::model::{ProcessElement, ProcessModel};
use simulator_domain::parameter_set::JoinMode;
use simulator_domain::sim_io::{
    DistributionSpec, SchedulingMode, SimulationInput, TaskSpec, TimeUnit,
};

/// Minimal md-only ProcessModel with two tasks and no BPMN graph.
/// `model.tasks` drives the execution plan order; `input.tasks` provides specs.
fn build_md_only_model() -> (ProcessModel, SimulationInput) {
    // ProcessModel.tasks = ProcessElement list that drives topo-sort ordering.
    let model = ProcessModel {
        tasks: vec![
            ProcessElement { name: "Prepare".to_string(), element_type: "Task".to_string() },
            ProcessElement { name: "Deliver".to_string(),  element_type: "Task".to_string() },
        ],
        graph: None, // md-only: no BPMN graph
        ..Default::default()
    };
    // SimulationInput.tasks = the specs (distributions, dependencies, etc.).
    let input = SimulationInput {
        tasks: vec![
            TaskSpec {
                task_name: "Prepare".to_string(),
                graph_node_id: None,
                distribution: DistributionSpec::Fixed { value: 10.0 },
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
                task_name: "Deliver".to_string(),
                graph_node_id: None,
                distribution: DistributionSpec::Fixed { value: 15.0 },
                unit: TimeUnit::Minutes,
                resource: None,
                ignore_duration: false,
                dependencies: vec!["Prepare".to_string()],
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
        scheduling_mode: SchedulingMode::ResourceAware,
        ..Default::default()
    };
    (model, input)
}

/// ENV_MUTEX serializes the two env-mutating runs in this test so they
/// don't race with other env-sensitive tests that may run in the same process.
static ENV_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn pizza_md_no_graph_produces_unchanged_summary_under_default_on() {
    let (model, input) = build_md_only_model();

    let (output_default, output_killswitch) = {
        let _guard = ENV_MUTEX.lock().unwrap();

        // Run with default env (Phase 5: default-on — but graph=None, so same path).
        // SAFETY: single-thread env access enforced by ENV_MUTEX above.
        unsafe { std::env::remove_var("PS_GATEWAY_ENGINE"); }
        let out_default = process_simulator::sim_engine::run_single_with_seed(&model, &input, 42);

        // Run with explicit kill-switch (forces legacy path explicitly).
        unsafe { std::env::set_var("PS_GATEWAY_ENGINE", "off"); }
        let out_kill = process_simulator::sim_engine::run_single_with_seed(&model, &input, 42);
        unsafe { std::env::remove_var("PS_GATEWAY_ENGINE"); }

        (out_default, out_kill)
    };

    // The two MUST be byte-identical. md-only models never hit the graph
    // executor (graph.is_none() short-circuits in should_use_graph_executor),
    // so default-on vs kill-switch must produce the same result.
    assert_eq!(
        output_default.total_duration_min,
        output_killswitch.total_duration_min,
        "md-only model produced different durations under default-on vs kill-switch"
    );
    assert_eq!(
        output_default.task_details.len(),
        output_killswitch.task_details.len(),
        "md-only model produced different task detail counts under default-on vs kill-switch"
    );
    // Verify the expected outcome: Prepare(10) then Deliver(15) = 25 min total.
    assert_eq!(
        output_default.total_duration_min, 25.0,
        "md-only two-task sequential model should produce 25 min total duration"
    );
    assert_eq!(
        output_default.task_details.len(),
        2,
        "two tasks should produce two task detail entries"
    );
}
