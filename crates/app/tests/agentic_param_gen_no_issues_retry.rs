//! Phase A integration test: agentic param-gen converges in one cycle.
//!
//! When the LLM returns a valid ParameterSet with empty issues and null
//! limitations, the agent loop must NOT retry — the agentic engine path
//! must suppress those gaps entirely, so `cycles == 1` and
//! `validation.complete == true`.

use process_simulator::config::Config;
use simulator_domain::engine_kind::SimulationEngineKind;
use simulator_domain::model::{ProcessElement, ProcessModel};
use simulator_domain::parameter_set::{Distribution, ActorParam, ParameterSet, TaskParam, JoinMode};
use simulator_domain::sim_io::SchedulingMode;
use simulator_domain::test_utils::FakeLlmClient;

fn test_model() -> ProcessModel {
    ProcessModel {
        pools_and_lanes: vec!["Chef".to_string()],
        tasks: vec![
            ProcessElement {
                name: "Take Order".to_string(),
                element_type: "Task".to_string(),
            },
            ProcessElement {
                name: "Bake Pizza".to_string(),
                element_type: "Task".to_string(),
            },
        ],
        ..ProcessModel::default()
    }
}

fn config() -> Config {
    Config {
        ollama_url: "http://127.0.0.1:1".to_string(),
        model: "stub-model".to_string(),
        embedding_model: None,
        embedding_dim: 1024,
        scheduling_mode: SchedulingMode::ResourceAware,
        chroma_url: "http://127.0.0.1:1".to_string(),
        chroma_event_collection_prefix: "test".to_string(),
        chroma_preference_collection_prefix: "test".to_string(),
        learning_recency_half_life_days: 30.0,
        sim_engine: SimulationEngineKind::Agentic,
    }
}

/// Build a valid ParameterSet with empty issues and null limitations for
/// the test_model. This is what we expect an agentic-mode LLM to output.
fn valid_agentic_parameter_set() -> ParameterSet {
    ParameterSet {
        actors: vec![ActorParam {
            name: "Chef".to_string(),
            count_distribution: Some(Distribution::Fixed { value: 2.0 }),
            cost_distribution: Some(Distribution::Fixed { value: 20.0 }),
            availability_weekly: None,
            queue_discipline: None,
        }],
        tasks: vec![
            TaskParam {
                task_name: "Take Order".to_string(),
                duration: Distribution::Normal {
                    mean: 5.0,
                    stddev: 1.0,
                },
                unit: "minutes".to_string(),
                resource: Some("Chef".to_string()),
                ignore_duration: false,
                // Non-zero cost distribution avoids PlaceholderSuspected gap.
                cost_distribution: Some(Distribution::Normal { mean: 3.0, stddev: 0.5 }),
                dependencies: Vec::new(),
                limitation: None,    // correct for agentic
                conditions: Vec::new(),
                issues: Vec::new(),  // correct for agentic — empty, no gap expected
                graph_node_id: None,
                branch_dependencies: Vec::new(),
                join_mode: JoinMode::default(),
                priority: None,
                reneging: None,
                agentic_issue_hint: None,
                max_rework_per_task: None,
                agentic_duration_volatility: None,
            },
            TaskParam {
                task_name: "Bake Pizza".to_string(),
                duration: Distribution::Normal {
                    mean: 12.0,
                    stddev: 2.0,
                },
                unit: "minutes".to_string(),
                resource: Some("Chef".to_string()),
                ignore_duration: false,
                // Non-zero cost distribution avoids PlaceholderSuspected gap.
                cost_distribution: Some(Distribution::Normal { mean: 2.0, stddev: 0.3 }),
                dependencies: vec!["Take Order".to_string()],
                limitation: None,    // correct for agentic
                conditions: Vec::new(),
                issues: Vec::new(),  // correct for agentic — empty, no gap expected
                graph_node_id: None,
                branch_dependencies: Vec::new(),
                join_mode: JoinMode::default(),
                priority: None,
                reneging: None,
                agentic_issue_hint: None,
                max_rework_per_task: None,
                agentic_duration_volatility: None,
            },
        ],
        throughput_per_hour: None,
        gateways: Vec::new(),
        simulation_window_minutes: None,
        worker_selection_policy: None,
    }
}

fn parameter_set_json(ps: &ParameterSet) -> String {
    serde_json::to_string(ps).unwrap()
}

/// Agentic param-gen converges without retrying on issues/limitation.
///
/// The LLM stub returns a valid ParameterSet with empty issues + null
/// limitations. Under the agentic engine the validator must not flag those
/// as gaps, so the loop completes in exactly 1 cycle (generator + one
/// validator pass) with no Generator-retry round.
#[tokio::test]
async fn agentic_param_gen_converges_without_issues_retry() {
    let llm = FakeLlmClient::new();

    // Generator returns a valid agentic ParameterSet (empty issues, null limitations).
    llm.enqueue_chat(parameter_set_json(&valid_agentic_parameter_set()));
    // Validator returns a no-op patch (nothing to fix).
    llm.enqueue_chat(
        serde_json::json!({
            "patch": { "actors": [], "tasks": [], "throughput_per_hour": null },
            "approved_removals": [],
            "generator_followups": []
        })
        .to_string(),
    );

    let result = process_simulator::param_agents::generate_parameters(
        &llm,
        &config(),
        &test_model(),
        "",
        SimulationEngineKind::Agentic,
        |_| {},
        |_| {},
    )
    .await
    .unwrap();

    assert!(
        result.validation.complete,
        "agentic param-gen with empty issues must complete without retry; gaps: {:?}",
        result.validation.gaps
    );
    assert_eq!(
        result.cycles, 1,
        "agentic param-gen with a valid draft must converge in 1 cycle"
    );
    assert!(
        !result.fallback_applied,
        "no fallback should be needed when the draft is valid"
    );
    // No gaps involving issues or limitation must appear.
    assert!(
        !result.validation.gaps.iter().any(|g| g.path.contains(":issues")),
        "agentic validation must not produce issues gaps"
    );
    assert!(
        result.validation.tasks_missing_issues.is_empty(),
        "tasks_missing_issues must be empty for agentic engine"
    );
}
