//! Integration tests for agentic-first graph synthesis.
//!
//! Models without a BPMN graph (markdown-only / manual) get a minimal graph
//! synthesized from the parameter-set tasks and run the agentic graph-executor
//! path — LLM hooks and executor-only output fields included. The legacy DES
//! sub-run is covered separately in `agentic_kill_switch.rs` (its own binary,
//! because it mutates the process-global `PS_GATEWAY_ENGINE` env var).

use std::sync::Arc;

use simulator_domain::model::{ProcessElement, ProcessModel};
use simulator_domain::ports::{DecisionPolicy, SimulationEngine};
use simulator_domain::sim_io::{
    ActorSpec, DistributionSpec, SimulationInput, TaskSpec, TimeUnit,
};
use simulator_engines::test_support::FakeDecisionPolicy;
use simulator_engines::{AgenticEngine, FallbackDecisionPolicy};

fn md_task(name: &str, deps: &[&str], resource: Option<&str>) -> TaskSpec {
    TaskSpec {
        task_name: name.to_string(),
        distribution: DistributionSpec::Fixed { value: 5.0 },
        unit: TimeUnit::Minutes,
        resource: resource.map(|r| r.to_string()),
        dependencies: deps.iter().map(|d| d.to_string()).collect(),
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

/// Markdown-only model: `graph: None`, ProcessElements mirror the task names.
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

fn engine_with_fake(
    responses: Vec<String>,
) -> (AgenticEngine, Arc<FakeDecisionPolicy>) {
    let fake = Arc::new(FakeDecisionPolicy::new(responses));
    let policy: Arc<dyn DecisionPolicy> = Arc::new(FallbackDecisionPolicy::new(fake.clone()));
    (AgenticEngine::new(policy, 1000), fake)
}

fn detail<'a>(
    run: &'a simulator_domain::sim_io::RunResult,
    task: &str,
) -> &'a simulator_domain::sim_io::TaskRunDetail {
    run.task_details
        .iter()
        .find(|d| d.task_name == task)
        .unwrap_or_else(|| panic!("task {task} should have executed"))
}

/// A dependency chain on a graph-less model runs through the graph executor:
/// executor-only fields (case_id, synthetic graph_node_id) are populated and
/// the dependency order is honored.
#[test]
fn synthesized_run_executes_dep_chain_via_executor() {
    let model = md_model(&["A", "B", "C"]);
    let input = SimulationInput {
        actors: vec![actor("Alice")],
        tasks: vec![
            md_task("A", &[], Some("Alice")),
            md_task("B", &["A"], Some("Alice")),
            md_task("C", &["B"], Some("Alice")),
        ],
        ..SimulationInput::default()
    };

    let (engine, _fake) = engine_with_fake(vec![]);
    let out = engine.run(&model, &input, 2);

    assert!(out.agentic_decisions.is_some(), "agentic_decisions populated");
    assert_eq!(out.runs.len(), 2);
    for run in &out.runs {
        assert_eq!(run.task_details.len(), 3, "all three tasks execute");
        for d in &run.task_details {
            assert!(d.case_id.is_some(), "executor path stamps case_id");
            let node_id = d
                .graph_node_id
                .as_deref()
                .expect("executor path stamps graph_node_id");
            assert!(
                node_id.starts_with("__synth_task_"),
                "expected synthetic node id, got {node_id}"
            );
        }
        let (a, b, c) = (detail(run, "A"), detail(run, "B"), detail(run, "C"));
        assert!(b.start_min >= a.finish_min, "B must wait for A");
        assert!(c.start_min >= b.finish_min, "C must wait for B");
    }
}

/// With two eligible actors on a task, the runtime task-assignment LLM hook
/// fires on the synthesized graph and its decision is applied.
#[test]
fn agentic_hooks_engage_on_synthesized_graph() {
    let model = md_model(&["Review"]);
    let input = SimulationInput {
        actors: vec![actor("Alice"), actor("Bob")],
        // resource: None → both actors eligible → LLM assignment consult.
        tasks: vec![md_task("Review", &[], None)],
        ..SimulationInput::default()
    };

    let (engine, fake) = engine_with_fake(vec!["Alice".to_string()]);
    let out = engine.run(&model, &input, 1);

    assert!(
        fake.call_count() > 0,
        "the decision policy must be consulted on the synthesized path"
    );
    let run = &out.runs[0];
    assert_eq!(
        detail(run, "Review").resource_name.as_deref(),
        Some("Alice"),
        "the LLM task-assignment decision must be applied"
    );
}

/// A task with two dependencies sits behind a synthesized parallel join:
/// it fires exactly once, after both predecessors.
#[test]
fn multi_dep_task_fires_exactly_once() {
    let model = md_model(&["A", "B", "C"]);
    let input = SimulationInput {
        actors: vec![actor("Alice")],
        tasks: vec![
            md_task("A", &[], Some("Alice")),
            md_task("B", &[], Some("Alice")),
            md_task("C", &["A", "B"], Some("Alice")),
        ],
        ..SimulationInput::default()
    };

    let (engine, _fake) = engine_with_fake(vec![]);
    let out = engine.run(&model, &input, 1);

    let run = &out.runs[0];
    let c_count = run.task_details.iter().filter(|d| d.task_name == "C").count();
    assert_eq!(
        c_count, 1,
        "C has two dependency edges but must execute exactly once (AND-join)"
    );
    let (a, b, c) = (detail(run, "A"), detail(run, "B"), detail(run, "C"));
    assert!(
        c.start_min >= a.finish_min.max(b.finish_min),
        "C must wait for BOTH dependencies (join), not fire on the first"
    );
}

/// Without any dependencies, tasks run sequentially in listed order.
#[test]
fn listed_order_without_deps() {
    let model = md_model(&["First", "Second", "Third"]);
    let input = SimulationInput {
        actors: vec![actor("Alice")],
        tasks: vec![
            md_task("First", &[], Some("Alice")),
            md_task("Second", &[], Some("Alice")),
            md_task("Third", &[], Some("Alice")),
        ],
        ..SimulationInput::default()
    };

    let (engine, _fake) = engine_with_fake(vec![]);
    let out = engine.run(&model, &input, 1);

    let names: Vec<&str> = out.runs[0]
        .task_details
        .iter()
        .map(|d| d.task_name.as_str())
        .collect();
    assert_eq!(
        names,
        vec!["First", "Second", "Third"],
        "dependency-free tasks must execute in listed order"
    );
    let run = &out.runs[0];
    assert!(detail(run, "Second").start_min >= detail(run, "First").finish_min);
    assert!(detail(run, "Third").start_min >= detail(run, "Second").finish_min);
}

/// No tasks at all → nothing to synthesize → the engine degrades gracefully
/// to the legacy sub-run (no panic, no LLM calls, empty details).
#[test]
fn no_tasks_degrades_gracefully() {
    let model = md_model(&[]);
    let input = SimulationInput {
        actors: vec![actor("Alice")],
        tasks: vec![],
        ..SimulationInput::default()
    };

    let (engine, fake) = engine_with_fake(vec![]);
    let out = engine.run(&model, &input, 1);

    assert_eq!(out.runs.len(), 1);
    assert!(
        out.runs[0].task_details.is_empty(),
        "an empty model executes nothing"
    );
    assert_eq!(fake.call_count(), 0, "nothing to decide without tasks");
    assert!(out.agentic_decisions.is_some());
}

/// Same seed → bit-identical runs on the synthesized path (per-run RNG
/// isolation survives the new dispatch).
#[test]
fn determinism_same_seed_on_synthesized_graph() {
    let model = md_model(&["A", "B"]);
    let input = SimulationInput {
        actors: vec![actor("Alice")],
        tasks: vec![
            md_task("A", &[], Some("Alice")),
            md_task("B", &["A"], Some("Alice")),
        ],
        ..SimulationInput::default()
    };

    let run_once = || {
        let (engine, _fake) = engine_with_fake(vec![]);
        engine.run(&model, &input, 3)
    };
    let out_a = run_once();
    let out_b = run_once();

    let fingerprint = |out: &simulator_domain::sim_io::SimulationOutput| -> Vec<(String, String, f64, f64, f64)> {
        out.runs
            .iter()
            .flat_map(|r| {
                r.task_details.iter().map(|d| {
                    (
                        d.task_name.clone(),
                        d.graph_node_id.clone().unwrap_or_default(),
                        d.start_min,
                        d.duration_min,
                        d.finish_min,
                    )
                })
            })
            .collect()
    };
    assert_eq!(out_a.runs.len(), out_b.runs.len());
    assert_eq!(
        fingerprint(&out_a),
        fingerprint(&out_b),
        "same seed must produce bit-identical task details"
    );
}
