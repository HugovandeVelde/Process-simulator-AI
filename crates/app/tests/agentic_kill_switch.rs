//! Kill-switch coverage: `PS_GATEWAY_ENGINE=off` routes the agentic engine
//! onto the legacy DES sub-run, where no LLM is ever consulted.
//!
//! This is its own test binary because `std::env` is process-global: every
//! test here SETS the var to "off" and none removes it, so the tests cannot
//! race each other, and they cannot disturb other binaries (separate
//! processes). These tests preserve the pre-agentic-first contracts that the
//! inline engine tests used to pin on the (then default) fallback path:
//! zero LLM calls, and the DES-only TimeCondition competing-task skip.

use std::sync::Arc;

use simulator_domain::model::{ProcessElement, ProcessModel};
use simulator_domain::ports::{DecisionPolicy, SimulationEngine};
use simulator_domain::sim_io::{
    ActorSpec, DistributionSpec, SimulationInput, TaskSpec, TimeCondition, TimeConditionEvent,
    TimeUnit,
};
use simulator_engines::test_support::FakeDecisionPolicy;
use simulator_engines::{AgenticEngine, FallbackDecisionPolicy};

/// Every test in this binary runs with the kill-switch on. The var is never
/// removed, so concurrent tests all observe the same value.
fn engage_kill_switch() {
    std::env::set_var("PS_GATEWAY_ENGINE", "off");
}

fn md_task(name: &str, resource: Option<&str>) -> TaskSpec {
    TaskSpec {
        task_name: name.to_string(),
        distribution: DistributionSpec::Fixed { value: 5.0 },
        unit: TimeUnit::Minutes,
        resource: resource.map(|r| r.to_string()),
        ..TaskSpec::default()
    }
}

fn actor(name: &str) -> ActorSpec {
    ActorSpec {
        name: name.to_string(),
        count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
        ..ActorSpec::default()
    }
}

fn md_model(task_names: &[&str]) -> ProcessModel {
    ProcessModel {
        tasks: task_names
            .iter()
            .map(|name| ProcessElement {
                name: name.to_string(),
                element_type: "Task".to_string(),
            })
            .collect(),
        graph: None,
        ..ProcessModel::default()
    }
}

/// With the kill-switch on, a graph-less model takes the legacy sub-run:
/// the policy is never consulted and the executor-only fields stay empty.
#[test]
fn kill_switch_makes_zero_llm_calls_on_md_only_model() {
    engage_kill_switch();

    let model = md_model(&["TaskA", "TaskB"]);
    let input = SimulationInput {
        actors: vec![actor("Alice")],
        tasks: vec![md_task("TaskA", Some("Alice")), md_task("TaskB", Some("Alice"))],
        ..SimulationInput::default()
    };

    let fake = Arc::new(FakeDecisionPolicy::new(vec![]));
    let policy: Arc<dyn DecisionPolicy> = Arc::new(FallbackDecisionPolicy::new(fake.clone()));
    let engine = AgenticEngine::new(policy, 1000);
    let out = engine.run(&model, &input, 1);

    let dec = out.agentic_decisions.expect("agentic_decisions populated");
    assert_eq!(dec.llm_decision_count, 0, "kill-switch: no LLM calls");
    assert_eq!(dec.mode_b_count, 0, "kill-switch: no Mode B calls");
    assert_eq!(fake.call_count(), 0, "policy must never be consulted");
    assert_eq!(out.runs.len(), 1);
    for d in &out.runs[0].task_details {
        assert!(d.case_id.is_none(), "legacy sub-run leaves case_id empty");
        assert!(
            d.graph_node_id.is_none(),
            "legacy sub-run leaves graph_node_id empty"
        );
    }
}

/// The DES-only TimeCondition competing-task skip still works behind the
/// kill-switch, and the per-actor averages count only executed tasks.
/// (On the default agentic-first path, conditions survive only as ordering
/// edges — this binary pins the legacy semantics.)
#[test]
fn kill_switch_preserves_competing_task_skip_and_averages() {
    engage_kill_switch();

    let model = md_model(&["A", "B"]);
    let task_a = md_task("A", Some("Worker"));
    let mut task_b = md_task("B", Some("Worker"));
    task_b.dependencies = vec!["A".to_string()];
    task_b.conditions = vec![TimeCondition {
        reference_task: "A".to_string(),
        event: TimeConditionEvent::Completed,
        delay_minutes: 999.0,
        competing_task: Some("A".to_string()),
    }];

    let input = SimulationInput {
        actors: vec![actor("Worker")],
        tasks: vec![task_a, task_b],
        ..SimulationInput::default()
    };

    let fake = Arc::new(FakeDecisionPolicy::new(vec![]));
    let policy: Arc<dyn DecisionPolicy> = Arc::new(FallbackDecisionPolicy::new(fake.clone()));
    let engine = AgenticEngine::new(policy, 1000);
    let out = engine.run(&model, &input, 2);

    assert!(
        out.runs.iter().all(|run| run
            .task_details
            .iter()
            .any(|d| d.task_name == "B" && d.skipped)),
        "task B must be skipped by the DES competing-task condition"
    );

    let decisions = out.agentic_decisions.expect("agentic_decisions populated");
    let worker = decisions
        .per_actor
        .iter()
        .find(|t| t.actor_name == "Worker")
        .expect("worker trace present");
    assert!(
        (worker.avg_tasks_completed - 1.0).abs() < 1e-9,
        "averages must count only executed tasks (B was skipped); got {}",
        worker.avg_tasks_completed
    );
}
