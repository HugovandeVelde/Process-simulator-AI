//! Integration tests for P1.4: validate(&model) is called inside
//! handle_stream_simulate_v2 before simulation spawns.
//!
//! These tests exercise the validation layer directly (not through HTTP) to
//! verify that invalid branch_dependencies produce the expected gaps and that
//! the gaps serialize cleanly to JSON (i.e. the SSE payload is well-formed).

use simulator_domain::model::ProcessModel;
use simulator_domain::parameter_set::{
    GapKind, GatewayBranchDep, GatewayParam, GatewayKind, BranchParam, ParameterSet, TaskParam,
};
use simulator_domain::ports::SimulationEngineKind;
use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};

/// A ParameterSet with a branch_dep referencing a non-existent gateway should
/// produce a BranchDepGatewayMissing gap, and that gap must serialize to JSON
/// without errors (so the SSE data payload is valid).
#[test]
fn validate_bad_branch_dep_produces_gap_and_serializes() {
    let mut ps = ParameterSet::default();
    ps.tasks.push(TaskParam {
        task_name: "T1".into(),
        branch_dependencies: vec![GatewayBranchDep {
            gateway_id: "DoesNotExist".into(),
            branch_id: "some_edge".into(),
        }],
        ..Default::default()
    });

    let model = ProcessModel::default();
    let result = ps.validate(&model);

    // There must be at least one gap.
    assert!(
        !result.gaps.is_empty(),
        "expected validation gaps for missing gateway reference"
    );

    // At least one gap is BranchDepGatewayMissing.
    assert!(
        result.gaps.iter().any(|g| matches!(g.kind, GapKind::BranchDepGatewayMissing)),
        "expected BranchDepGatewayMissing gap, got: {:?}",
        result.gaps.iter().map(|g| &g.kind).collect::<Vec<_>>()
    );

    // The gap list must serialize to JSON without panicking (validates that
    // GapKind and ValidationGap both derive Serialize correctly — a
    // prerequisite for the SSE payload construction in the handler).
    let payload = serde_json::json!({
        "type": "validation_failed",
        "gaps": result.gaps,
    });
    let serialized = serde_json::to_string(&payload)
        .expect("gaps must serialize to JSON for SSE payload");
    assert!(
        serialized.contains("branch_dep_gateway_missing"),
        "serialized payload should contain the snake_case kind variant, got: {serialized}"
    );
    assert!(
        serialized.contains("DoesNotExist"),
        "serialized payload should mention the missing gateway id, got: {serialized}"
    );
}

/// A clean ParameterSet (no branch_deps) must produce zero gaps related to
/// branch dependencies, so validation does not block valid simulate calls.
#[test]
fn validate_clean_parameter_set_has_no_branch_dep_gaps() {
    let ps = ParameterSet::default();
    let model = ProcessModel::default();
    let result = ps.validate(&model);

    let branch_dep_gaps: Vec<_> = result
        .gaps
        .iter()
        .filter(|g| {
            matches!(
                g.kind,
                GapKind::BranchDepGatewayMissing | GapKind::BranchDepBranchMissing
            )
        })
        .collect();

    assert!(
        branch_dep_gaps.is_empty(),
        "clean ParameterSet should not produce branch_dep gaps, got: {branch_dep_gaps:?}"
    );
}

// ── Engine-eligibility guard unit tests ─────────────────────────────────────
//
// These tests exercise the same eligibility predicate used by
// `handle_stream_simulate_v2` to decide whether to emit a
// `BranchDepEngineUnsupported` event, without going through the HTTP handler.
// The predicate is: `any_branch_deps && !graph_eligible`, where
// `graph_eligible = model.graph.is_some() && !ps.gateways.is_empty()
//                  && (engine == Des || engine == Agentic)`.
// (F6 positive-list form from pass-7 codex review — agentic IS graph-backed.)

/// Helper that replicates the handler's engine-eligibility predicate and
/// returns `true` when a `BranchDepEngineUnsupported` gap should be emitted.
///
/// Uses the positive-list form from F6 (pass-7 codex review): only Des and
/// Agentic are graph-eligible. The two pre-conditions (graph present + gateways
/// non-empty) are kept intact so that markdown-only models still block.
fn engine_ineligible_for_branch_deps(
    ps: &ParameterSet,
    model: &ProcessModel,
    engine_kind: SimulationEngineKind,
) -> bool {
    let any_branch_deps = ps.tasks.iter().any(|t| !t.branch_dependencies.is_empty());
    let graph_eligible = model.graph.is_some()
        && !ps.gateways.is_empty()
        && (engine_kind == SimulationEngineKind::Des
            || engine_kind == SimulationEngineKind::Agentic);
    any_branch_deps && !graph_eligible
}

fn minimal_graph_model() -> ProcessModel {
    let graph = ProcessGraph {
        nodes: vec![
            GraphNode { id: "S".into(), name: "Start".into(), kind: NodeKind::StartEvent },
            GraphNode { id: "GW".into(), name: "gw".into(), kind: NodeKind::ExclusiveGateway },
            GraphNode { id: "T1".into(), name: "T1".into(), kind: NodeKind::Task },
            GraphNode { id: "E".into(), name: "End".into(), kind: NodeKind::EndEvent },
        ],
        edges: vec![
            GraphEdge { id: "e0".into(), source_id: "S".into(), target_id: "GW".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e1".into(), source_id: "GW".into(), target_id: "T1".into(), name: Some("yes".into()), condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "e2".into(), source_id: "T1".into(), target_id: "E".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
        ],
        start_node_ids: vec!["S".into()],
        end_node_ids: vec!["E".into()],
    };
    ProcessModel { graph: Some(graph), ..Default::default() }
}

fn ps_with_branch_dep_and_gateway() -> ParameterSet {
    let mut ps = ParameterSet::default();
    ps.tasks.push(TaskParam {
        task_name: "T1".into(),
        branch_dependencies: vec![GatewayBranchDep {
            gateway_id: "GW".into(),
            branch_id: "e1".into(),
        }],
        ..Default::default()
    });
    ps.gateways.push(GatewayParam {
        gateway_id: "GW".into(),
        gateway_name: "gw".into(),
        kind: GatewayKind::Exclusive,
        branches: vec![BranchParam {
            branch_id: "e1".into(),
            branch_label: Some("yes".into()),
            probability: 1.0,
            target_node_id: "T1".into(),
            is_loop_back: false,
        }],
        max_iterations: None,
        branch_dependencies: vec![],
        task_dependencies: vec![],
    });
    ps
}

/// Agentic engine + graph + gateways + branch_deps → eligible (no unsupported gap).
///
/// After the F6 predicate flip (pass-7 codex review), the agentic engine is
/// graph-backed and must be accepted, not rejected, when branch_deps are present.
#[test]
fn branch_dep_with_agentic_engine_and_graph_is_eligible() {
    let ps = ps_with_branch_dep_and_gateway();
    let model = minimal_graph_model();

    assert!(
        !engine_ineligible_for_branch_deps(&ps, &model, SimulationEngineKind::Agentic),
        "Agentic engine with graph + gateways must NOT be flagged as ineligible"
    );
}

/// Verify that BranchDepEngineUnsupported still serializes correctly (it can
/// still be emitted for markdown-only models regardless of engine).
#[test]
fn branch_dep_engine_unsupported_gap_serializes() {
    let gap = simulator_domain::parameter_set::ValidationGap {
        path: "parameter_set.tasks[*].branch_dependencies".into(),
        message: "test message".into(),
        kind: GapKind::BranchDepEngineUnsupported,
    };
    let serialized = serde_json::to_string(&gap).expect("gap must serialize");
    assert!(
        serialized.contains("branch_dep_engine_unsupported"),
        "serialized GapKind::BranchDepEngineUnsupported should use snake_case, got: {serialized}"
    );
}

/// DES engine + graph + gateways → eligible (no unsupported gap).
#[test]
fn branch_dep_with_des_engine_and_graph_is_eligible() {
    let ps = ps_with_branch_dep_and_gateway();
    let model = minimal_graph_model();

    assert!(
        !engine_ineligible_for_branch_deps(&ps, &model, SimulationEngineKind::Des),
        "DES engine with graph + gateways must NOT be flagged as ineligible"
    );
}

/// DES engine but markdown-only model (no graph) → ineligible.
#[test]
fn branch_dep_with_des_engine_but_no_graph_is_ineligible() {
    let ps = ps_with_branch_dep_and_gateway();
    let model = ProcessModel::default(); // graph = None

    assert!(
        engine_ineligible_for_branch_deps(&ps, &model, SimulationEngineKind::Des),
        "DES engine with no graph must be flagged as ineligible when branch_deps present"
    );
}

/// DES engine + graph but no gateways in parameter_set → ineligible.
#[test]
fn branch_dep_with_des_engine_but_no_gateways_in_ps_is_ineligible() {
    let mut ps = ParameterSet::default();
    ps.tasks.push(TaskParam {
        task_name: "T1".into(),
        branch_dependencies: vec![GatewayBranchDep {
            gateway_id: "GW".into(),
            branch_id: "e1".into(),
        }],
        ..Default::default()
    });
    // Note: ps.gateways is empty.
    let model = minimal_graph_model();

    assert!(
        engine_ineligible_for_branch_deps(&ps, &model, SimulationEngineKind::Des),
        "DES engine with graph but no gateways must be flagged as ineligible"
    );
}

// ─── Gateway runs-after validation tests ─────────────────────────────────────

/// Gateway with branch_dep referencing a non-existent gateway → GatewayDepGatewayMissing.
#[test]
fn gateway_branch_dep_missing_gateway_emits_gap() {
    let mut ps = ps_with_branch_dep_and_gateway();
    // Add a second gateway whose branch_dep references a non-existent gateway.
    ps.gateways.push(GatewayParam {
        gateway_id: "GW2".into(),
        gateway_name: "gw2".into(),
        kind: GatewayKind::Exclusive,
        branches: vec![BranchParam {
            branch_id: "e2".into(),
            branch_label: None,
            probability: 1.0,
            target_node_id: "T1".into(),
            is_loop_back: false,
        }],
        max_iterations: None,
        branch_dependencies: vec![GatewayBranchDep {
            gateway_id: "GW_NONEXISTENT".into(),
            branch_id: "anything".into(),
        }],
        task_dependencies: vec![],
    });
    let result = ps.validate(&minimal_graph_model());
    assert!(
        result.gaps.iter().any(|g| matches!(g.kind, GapKind::GatewayDepGatewayMissing)),
        "expected GatewayDepGatewayMissing gap, got: {:?}",
        result.gaps.iter().map(|g| &g.kind).collect::<Vec<_>>()
    );
}

/// Gateway with branch_dep referencing a real gateway but a non-existent
/// branch → GatewayDepBranchMissing.
#[test]
fn gateway_branch_dep_missing_branch_emits_gap() {
    let mut ps = ps_with_branch_dep_and_gateway();
    ps.gateways.push(GatewayParam {
        gateway_id: "GW2".into(),
        gateway_name: "gw2".into(),
        kind: GatewayKind::Exclusive,
        branches: vec![BranchParam {
            branch_id: "e2".into(),
            branch_label: None,
            probability: 1.0,
            target_node_id: "T1".into(),
            is_loop_back: false,
        }],
        max_iterations: None,
        // GW exists but its only branch is "e1", not "e_does_not_exist".
        branch_dependencies: vec![GatewayBranchDep {
            gateway_id: "GW".into(),
            branch_id: "e_does_not_exist".into(),
        }],
        task_dependencies: vec![],
    });
    let result = ps.validate(&minimal_graph_model());
    assert!(
        result.gaps.iter().any(|g| matches!(g.kind, GapKind::GatewayDepBranchMissing)),
        "expected GatewayDepBranchMissing gap, got: {:?}",
        result.gaps.iter().map(|g| &g.kind).collect::<Vec<_>>()
    );
}

/// Gateway with task_dep referencing a non-existent task → GatewayDepTaskMissing.
#[test]
fn gateway_task_dep_missing_task_emits_gap() {
    let mut ps = ps_with_branch_dep_and_gateway();
    ps.gateways.push(GatewayParam {
        gateway_id: "GW2".into(),
        gateway_name: "gw2".into(),
        kind: GatewayKind::Exclusive,
        branches: vec![BranchParam {
            branch_id: "e2".into(),
            branch_label: None,
            probability: 1.0,
            target_node_id: "T1".into(),
            is_loop_back: false,
        }],
        max_iterations: None,
        branch_dependencies: vec![],
        task_dependencies: vec!["T_DOES_NOT_EXIST".into()],
    });
    let result = ps.validate(&minimal_graph_model());
    assert!(
        result.gaps.iter().any(|g| matches!(g.kind, GapKind::GatewayDepTaskMissing)),
        "expected GatewayDepTaskMissing gap, got: {:?}",
        result.gaps.iter().map(|g| &g.kind).collect::<Vec<_>>()
    );
}

/// Gateway with branch_dep on itself → GatewayDepSelfReference.
#[test]
fn gateway_branch_dep_on_self_emits_self_reference_gap() {
    let mut ps = ParameterSet::default();
    ps.tasks.push(TaskParam {
        task_name: "T1".into(),
        ..Default::default()
    });
    ps.gateways.push(GatewayParam {
        gateway_id: "GW".into(),
        gateway_name: "gw".into(),
        kind: GatewayKind::Exclusive,
        branches: vec![BranchParam {
            branch_id: "e1".into(),
            branch_label: Some("yes".into()),
            probability: 1.0,
            target_node_id: "T1".into(),
            is_loop_back: false,
        }],
        max_iterations: None,
        // Self-referential — points back to its own branch.
        branch_dependencies: vec![GatewayBranchDep {
            gateway_id: "GW".into(),
            branch_id: "e1".into(),
        }],
        task_dependencies: vec![],
    });
    let result = ps.validate(&minimal_graph_model());
    assert!(
        result.gaps.iter().any(|g| matches!(g.kind, GapKind::GatewayDepSelfReference)),
        "expected GatewayDepSelfReference gap, got: {:?}",
        result.gaps.iter().map(|g| &g.kind).collect::<Vec<_>>()
    );
}
