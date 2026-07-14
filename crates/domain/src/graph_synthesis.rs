//! Graph synthesis — builds a minimal executable `ProcessGraph` from a
//! parameter-set task list when no BPMN graph exists.
//!
//! Markdown-only / manual / LLM-generated models carry `model.graph == None`,
//! which historically forced the agentic engine onto the DES sub-run where no
//! LLM hook ever fires. Synthesizing a graph lets those models run the same
//! agentic graph-executor path as BPMN models ("agentic first").
//!
//! Shape of the synthesized graph:
//! - One `StartEvent` (`__synth_start__`) and one `EndEvent` (`__synth_end__`).
//! - One `Task` node per `TaskSpec`, in listed order. Node ids are GENERATED
//!   (`__synth_task_<idx>__`), never task names: the executor keys its node and
//!   edge maps by id, so duplicate task names sharing an id would merge their
//!   outgoing-edge sets and can turn a linear chain into an unbounded token
//!   loop. The exact task name goes in `GraphNode.name`, which is what the
//!   executor's TaskSpec lookup matches on for graph-less models.
//! - Task `dependencies` (plus `conditions[].reference_task` as an ordering
//!   approximation) become edges. A task with two or more predecessors gets a
//!   synthesized `ParallelGateway` join in front of it — task nodes have
//!   implicit XOR-merge semantics (fire once per arriving token), so direct
//!   multi-edges would execute the task once per predecessor.
//! - No `GatewayParam` entries are produced: the executor defaults parallel
//!   joins to AND semantics, and with `input.gateways` empty the XOR/LLM
//!   gateway path is unreachable by construction.
//!
//! Documented v1 limitations (all surfaced via [`SynthesisDiagnostics`] where
//! applicable):
//! - `join_mode == Or` over multiple dependencies is treated as an AND join.
//! - `TimeCondition.delay_minutes` and competing-task skips are not preserved;
//!   only the reference-task ordering survives (as a dependency edge).
//! - `branch_dependencies` are ignored — there are no gateways to satisfy them.

use std::collections::{BTreeSet, HashMap};

use crate::parameter_set::normalize_name;
use crate::sim_io::TaskSpec;
use crate::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};

/// Node id of the synthesized start event.
pub const SYNTH_START_ID: &str = "__synth_start__";
/// Node id of the synthesized end event.
pub const SYNTH_END_ID: &str = "__synth_end__";

/// Non-fatal observations made while synthesizing. Synthesis always degrades
/// gracefully (mirroring the DES `build_execution_plan` leniency); these fields
/// exist so callers can log what was dropped instead of silently truncating.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct SynthesisDiagnostics {
    /// `(task_name, missing dep name)` — the dep matched no task after
    /// normalization and was dropped; the task may have become a root.
    pub unknown_dependencies: Vec<(String, String)>,
    /// Task names that collide under `normalize_name`. Dependency resolution
    /// and the executor's name-based spec lookup are both last-wins, so all
    /// occurrences execute the last spec with that name.
    pub duplicate_task_names: Vec<String>,
    /// Tasks that could not be ordered because of a dependency cycle. Their
    /// dependency edges are dropped and they are chained in listed order after
    /// the last orderable task, so the synthesized graph is always acyclic.
    pub cyclic_tasks_degraded: Vec<String>,
    /// Tasks carrying `branch_dependencies`, which synthesis ignores (no
    /// gateways exist to satisfy them). The web layer rejects these upstream
    /// for graph-less models, but direct engine callers bypass that guard.
    pub ignored_branch_dependencies: Vec<String>,
}

/// Synthesize a minimal executable `ProcessGraph` from a TaskSpec list.
/// Returns `None` when `tasks` is empty (the caller keeps `graph = None`).
/// Never returns a cyclic graph.
pub fn synthesize_graph_from_tasks(tasks: &[TaskSpec]) -> Option<ProcessGraph> {
    synthesize_graph_from_tasks_with_diagnostics(tasks).map(|(g, _)| g)
}

/// Like [`synthesize_graph_from_tasks`] but also returns diagnostics about
/// dropped dependencies, duplicates, and cycle degradation.
pub fn synthesize_graph_from_tasks_with_diagnostics(
    tasks: &[TaskSpec],
) -> Option<(ProcessGraph, SynthesisDiagnostics)> {
    if tasks.is_empty() {
        return None;
    }

    let mut diag = SynthesisDiagnostics::default();

    // ── Index task names (normalized, last-wins) ─────────────────────────────
    let mut name_to_idx: HashMap<String, usize> = HashMap::new();
    for (idx, task) in tasks.iter().enumerate() {
        let key = normalize_name(&task.task_name);
        if name_to_idx.insert(key, idx).is_some() {
            diag.duplicate_task_names.push(task.task_name.clone());
        }
        if !task.branch_dependencies.is_empty() {
            diag.ignored_branch_dependencies.push(task.task_name.clone());
        }
    }

    // ── Resolve effective predecessors per task ──────────────────────────────
    // dependencies + conditions[].reference_task (ordering approximation; the
    // condition's delay and competing-task skip are not representable here).
    // Unknown / empty / self references are dropped, matching the DES
    // build_execution_plan rule that unresolvable deps never block a task.
    let mut preds: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); tasks.len()];
    for (idx, task) in tasks.iter().enumerate() {
        let dep_names = task
            .dependencies
            .iter()
            .chain(task.conditions.iter().map(|c| &c.reference_task));
        for dep_name in dep_names {
            let key = normalize_name(dep_name);
            if key.is_empty() {
                continue;
            }
            match name_to_idx.get(&key) {
                Some(&dep_idx) if dep_idx != idx => {
                    preds[idx].insert(dep_idx);
                }
                Some(_) => {} // self-reference — dropped
                None => diag
                    .unknown_dependencies
                    .push((task.task_name.clone(), dep_name.clone())),
            }
        }
    }

    // ── Kahn layering (deterministic: listed order within each pass) ─────────
    let mut ordered: Vec<usize> = Vec::with_capacity(tasks.len());
    let mut placed: Vec<bool> = vec![false; tasks.len()];
    loop {
        let mut progressed = false;
        for idx in 0..tasks.len() {
            if placed[idx] {
                continue;
            }
            let ready = preds[idx].iter().all(|&p| placed[p]);
            if ready {
                ordered.push(idx);
                placed[idx] = true;
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }
    // Anything not placed sits in a dependency cycle (or downstream of one).
    let leftover: Vec<usize> = (0..tasks.len()).filter(|&i| !placed[i]).collect();
    for &idx in &leftover {
        diag.cyclic_tasks_degraded.push(tasks[idx].task_name.clone());
    }

    // ── Build nodes ──────────────────────────────────────────────────────────
    let task_node_id = |idx: usize| format!("__synth_task_{idx}__");

    let mut nodes: Vec<GraphNode> = Vec::with_capacity(tasks.len() + 2);
    nodes.push(GraphNode {
        id: SYNTH_START_ID.to_string(),
        name: SYNTH_START_ID.to_string(),
        kind: NodeKind::StartEvent,
    });
    for (idx, task) in tasks.iter().enumerate() {
        nodes.push(GraphNode {
            id: task_node_id(idx),
            // The exact task name (case-sensitive): the executor resolves the
            // TaskSpec via `node.name == task_name` when graph_node_id is None.
            name: task.task_name.clone(),
            kind: NodeKind::Task,
        });
    }
    nodes.push(GraphNode {
        id: SYNTH_END_ID.to_string(),
        name: SYNTH_END_ID.to_string(),
        kind: NodeKind::EndEvent,
    });

    // ── Build edges ──────────────────────────────────────────────────────────
    let mut edges: Vec<GraphEdge> = Vec::new();
    let mut edge_counter = 0usize;
    let mut push_edge = |edges: &mut Vec<GraphEdge>, source_id: String, target_id: String| {
        let edge = GraphEdge {
            id: format!("__synth_edge_{edge_counter}__"),
            source_id,
            target_id,
            name: None,
            condition_expression: None,
            is_default: false,
            is_message_flow: false,
        };
        edge_counter += 1;
        edges.push(edge);
    };

    // True once task <idx> feeds another task (directly, via a join, or as a
    // chain predecessor). Tasks that never feed anything connect to End.
    let mut has_dependent: Vec<bool> = vec![false; tasks.len()];

    let no_task_has_predecessors = preds.iter().all(|p| p.is_empty());
    if no_task_has_predecessors {
        // Listed-order rule: with no dependency information at all, execute
        // sequentially in listed order (Start → T1 → … → Tn → End).
        let mut prev_id = SYNTH_START_ID.to_string();
        for idx in 0..tasks.len() {
            push_edge(&mut edges, prev_id, task_node_id(idx));
            if idx > 0 {
                has_dependent[idx - 1] = true;
            }
            prev_id = task_node_id(idx);
        }
    } else {
        // Dependency mode. Leftover (cyclic) tasks lost all their dep edges,
        // so only ordered tasks contribute dependency edges here.
        for &idx in &ordered {
            let task_preds = &preds[idx];
            match task_preds.len() {
                0 => push_edge(&mut edges, SYNTH_START_ID.to_string(), task_node_id(idx)),
                1 => {
                    let p = *task_preds.iter().next().expect("len checked");
                    push_edge(&mut edges, task_node_id(p), task_node_id(idx));
                    has_dependent[p] = true;
                }
                _ => {
                    // Task nodes fire once per arriving token, so >= 2 incoming
                    // dependency edges would execute the task multiple times.
                    // A ParallelGateway join (AND semantics, the executor's
                    // default without a GatewayParam) gates it instead. This
                    // also covers join_mode == Or (treated as And in v1).
                    let join_id = format!("__synth_join_{idx}__");
                    nodes.push(GraphNode {
                        id: join_id.clone(),
                        name: join_id.clone(),
                        kind: NodeKind::ParallelGateway,
                    });
                    for &p in task_preds {
                        push_edge(&mut edges, task_node_id(p), join_id.clone());
                        has_dependent[p] = true;
                    }
                    push_edge(&mut edges, join_id, task_node_id(idx));
                }
            }
        }

        // Degraded cyclic tasks: chained in listed order after the last
        // orderable task (mirrors the DES rule of appending unorderable tasks
        // at the end of the execution plan).
        let mut prev: Option<usize> = ordered.last().copied();
        for &idx in &leftover {
            match prev {
                Some(p) => {
                    push_edge(&mut edges, task_node_id(p), task_node_id(idx));
                    has_dependent[p] = true;
                }
                None => {
                    // Every task is cyclic — chain the whole list from Start.
                    push_edge(&mut edges, SYNTH_START_ID.to_string(), task_node_id(idx));
                }
            }
            prev = Some(idx);
        }
    }

    // Terminal tasks flow into the synthesized end event.
    for (idx, has_dep) in has_dependent.iter().enumerate() {
        if !has_dep {
            push_edge(&mut edges, task_node_id(idx), SYNTH_END_ID.to_string());
        }
    }

    let graph = ProcessGraph {
        nodes,
        edges,
        start_node_ids: vec![SYNTH_START_ID.to_string()],
        end_node_ids: vec![SYNTH_END_ID.to_string()],
    };

    Some((graph, diag))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim_io::{DistributionSpec, TimeCondition, TimeConditionEvent, TimeUnit};

    fn task(name: &str) -> TaskSpec {
        TaskSpec {
            task_name: name.to_string(),
            distribution: DistributionSpec::Fixed { value: 5.0 },
            unit: TimeUnit::Minutes,
            ..TaskSpec::default()
        }
    }

    fn task_with_deps(name: &str, deps: &[&str]) -> TaskSpec {
        let mut t = task(name);
        t.dependencies = deps.iter().map(|d| d.to_string()).collect();
        t
    }

    fn synth(tasks: &[TaskSpec]) -> (ProcessGraph, SynthesisDiagnostics) {
        synthesize_graph_from_tasks_with_diagnostics(tasks).expect("non-empty task list")
    }

    fn edge_pairs(graph: &ProcessGraph) -> Vec<(String, String)> {
        graph
            .edges
            .iter()
            .map(|e| (e.source_id.clone(), e.target_id.clone()))
            .collect()
    }

    fn has_edge(graph: &ProcessGraph, source: &str, target: &str) -> bool {
        edge_pairs(graph)
            .iter()
            .any(|(s, t)| s == source && t == target)
    }

    /// DFS cycle check over edge adjacency — the executor would loop or
    /// deadlock on a cyclic synthesized graph, so every test asserts this.
    fn assert_acyclic(graph: &ProcessGraph) {
        let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
        for e in &graph.edges {
            adj.entry(e.source_id.as_str())
                .or_default()
                .push(e.target_id.as_str());
        }
        // 0 = unvisited, 1 = on stack, 2 = done
        let mut state: HashMap<&str, u8> = HashMap::new();
        fn visit<'a>(
            node: &'a str,
            adj: &HashMap<&'a str, Vec<&'a str>>,
            state: &mut HashMap<&'a str, u8>,
        ) {
            state.insert(node, 1);
            for &next in adj.get(node).map(|v| v.as_slice()).unwrap_or(&[]) {
                match state.get(next).copied().unwrap_or(0) {
                    0 => visit(next, adj, state),
                    1 => panic!("cycle detected through node {next}"),
                    _ => {}
                }
            }
            state.insert(node, 2);
        }
        for node in &graph.nodes {
            if state.get(node.id.as_str()).copied().unwrap_or(0) == 0 {
                visit(node.id.as_str(), &adj, &mut state);
            }
        }
    }

    fn assert_all_node_ids_unique(graph: &ProcessGraph) {
        let mut seen = std::collections::HashSet::new();
        for node in &graph.nodes {
            assert!(seen.insert(node.id.clone()), "duplicate node id {}", node.id);
        }
    }

    #[test]
    fn empty_tasks_returns_none() {
        assert!(synthesize_graph_from_tasks(&[]).is_none());
        assert!(synthesize_graph_from_tasks_with_diagnostics(&[]).is_none());
    }

    #[test]
    fn single_task_start_to_end() {
        let (graph, diag) = synth(&[task("Prepare")]);
        assert_eq!(graph.start_node_ids, vec![SYNTH_START_ID.to_string()]);
        assert_eq!(graph.end_node_ids, vec![SYNTH_END_ID.to_string()]);
        assert!(has_edge(&graph, SYNTH_START_ID, "__synth_task_0__"));
        assert!(has_edge(&graph, "__synth_task_0__", SYNTH_END_ID));
        assert_eq!(graph.edges.len(), 2);
        assert_eq!(diag, SynthesisDiagnostics::default());
        assert_acyclic(&graph);
    }

    #[test]
    fn node_name_is_exact_task_name() {
        let (graph, _) = synth(&[task("Pack Order")]);
        let node = graph
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Task)
            .expect("task node");
        assert_eq!(node.name, "Pack Order", "name must be exact, case-sensitive");
        assert_eq!(node.id, "__synth_task_0__", "id must be generated");
    }

    #[test]
    fn no_dependencies_chains_in_listed_order() {
        let (graph, diag) = synth(&[task("A"), task("B"), task("C")]);
        assert_eq!(
            edge_pairs(&graph),
            vec![
                (SYNTH_START_ID.to_string(), "__synth_task_0__".to_string()),
                ("__synth_task_0__".to_string(), "__synth_task_1__".to_string()),
                ("__synth_task_1__".to_string(), "__synth_task_2__".to_string()),
                ("__synth_task_2__".to_string(), SYNTH_END_ID.to_string()),
            ],
            "dependency-free task lists must execute sequentially in listed order"
        );
        assert_eq!(diag, SynthesisDiagnostics::default());
        assert_acyclic(&graph);
    }

    #[test]
    fn single_dependency_becomes_direct_edge() {
        let (graph, _) = synth(&[task("A"), task_with_deps("B", &["A"])]);
        assert!(has_edge(&graph, SYNTH_START_ID, "__synth_task_0__"));
        assert!(has_edge(&graph, "__synth_task_0__", "__synth_task_1__"));
        assert!(has_edge(&graph, "__synth_task_1__", SYNTH_END_ID));
        assert!(
            !graph.nodes.iter().any(|n| n.kind == NodeKind::ParallelGateway),
            "single-dep tasks need no join gateway"
        );
        assert_acyclic(&graph);
    }

    #[test]
    fn multi_dependency_gets_parallel_join() {
        let (graph, _) = synth(&[
            task("A"),
            task("B"),
            task_with_deps("C", &["A", "B"]),
        ]);
        let joins: Vec<_> = graph
            .nodes
            .iter()
            .filter(|n| n.kind == NodeKind::ParallelGateway)
            .collect();
        assert_eq!(joins.len(), 1, "exactly one join for the one multi-dep task");
        let join_id = &joins[0].id;
        assert!(has_edge(&graph, "__synth_task_0__", join_id));
        assert!(has_edge(&graph, "__synth_task_1__", join_id));
        assert!(has_edge(&graph, join_id, "__synth_task_2__"));
        // Roots fan out from Start in parallel.
        assert!(has_edge(&graph, SYNTH_START_ID, "__synth_task_0__"));
        assert!(has_edge(&graph, SYNTH_START_ID, "__synth_task_1__"));
        // C must NOT receive direct edges from A or B — that would fire it twice.
        assert!(!has_edge(&graph, "__synth_task_0__", "__synth_task_2__"));
        assert!(!has_edge(&graph, "__synth_task_1__", "__synth_task_2__"));
        assert_acyclic(&graph);
    }

    #[test]
    fn condition_reference_task_becomes_ordering_edge() {
        let mut b = task("B");
        b.conditions = vec![TimeCondition {
            reference_task: "A".to_string(),
            event: TimeConditionEvent::Completed,
            delay_minutes: 30.0,
            competing_task: None,
        }];
        let (graph, diag) = synth(&[task("A"), b]);
        assert!(
            has_edge(&graph, "__synth_task_0__", "__synth_task_1__"),
            "condition reference task must order B after A"
        );
        assert_eq!(diag, SynthesisDiagnostics::default());
        assert_acyclic(&graph);
    }

    #[test]
    fn dep_and_condition_on_same_task_deduplicate() {
        let mut b = task_with_deps("B", &["A"]);
        b.conditions = vec![TimeCondition {
            reference_task: "A".to_string(),
            event: TimeConditionEvent::Completed,
            delay_minutes: 0.0,
            competing_task: None,
        }];
        let (graph, _) = synth(&[task("A"), b]);
        let incoming_b = edge_pairs(&graph)
            .iter()
            .filter(|(_, t)| t == "__synth_task_1__")
            .count();
        assert_eq!(incoming_b, 1, "duplicate predecessors must collapse to one edge");
        assert!(
            !graph.nodes.iter().any(|n| n.kind == NodeKind::ParallelGateway),
            "a deduped single predecessor needs no join"
        );
    }

    #[test]
    fn unknown_dependency_dropped_with_diagnostic() {
        let (graph, diag) = synth(&[task_with_deps("A", &["DoesNotExist"])]);
        assert!(has_edge(&graph, SYNTH_START_ID, "__synth_task_0__"));
        assert_eq!(
            diag.unknown_dependencies,
            vec![("A".to_string(), "DoesNotExist".to_string())]
        );
        assert_acyclic(&graph);
    }

    #[test]
    fn self_dependency_dropped_silently() {
        let (graph, diag) = synth(&[task_with_deps("A", &["A"])]);
        assert!(has_edge(&graph, SYNTH_START_ID, "__synth_task_0__"));
        assert!(has_edge(&graph, "__synth_task_0__", SYNTH_END_ID));
        assert!(diag.unknown_dependencies.is_empty());
        assert_acyclic(&graph);
    }

    #[test]
    fn dependency_cycle_degrades_to_listed_order_chain() {
        // A <-> B cycle; C is orderable.
        let (graph, diag) = synth(&[
            task_with_deps("A", &["B"]),
            task_with_deps("B", &["A"]),
            task("C"),
        ]);
        assert_eq!(
            diag.cyclic_tasks_degraded,
            vec!["A".to_string(), "B".to_string()]
        );
        // C is the last (only) ordered task; cyclic tasks chain after it.
        assert!(has_edge(&graph, SYNTH_START_ID, "__synth_task_2__"));
        assert!(has_edge(&graph, "__synth_task_2__", "__synth_task_0__"));
        assert!(has_edge(&graph, "__synth_task_0__", "__synth_task_1__"));
        assert!(has_edge(&graph, "__synth_task_1__", SYNTH_END_ID));
        assert_acyclic(&graph);
    }

    #[test]
    fn all_tasks_cyclic_chains_from_start() {
        let (graph, diag) = synth(&[
            task_with_deps("A", &["B"]),
            task_with_deps("B", &["A"]),
        ]);
        assert_eq!(diag.cyclic_tasks_degraded.len(), 2);
        assert!(has_edge(&graph, SYNTH_START_ID, "__synth_task_0__"));
        assert!(has_edge(&graph, "__synth_task_0__", "__synth_task_1__"));
        assert!(has_edge(&graph, "__synth_task_1__", SYNTH_END_ID));
        assert_acyclic(&graph);
    }

    #[test]
    fn duplicate_task_names_get_distinct_node_ids() {
        let (graph, diag) = synth(&[task("A"), task("B"), task("A")]);
        assert_all_node_ids_unique(&graph);
        assert_eq!(diag.duplicate_task_names, vec!["A".to_string()]);
        // Chain still follows listed order positionally — the second "A" is a
        // distinct node, so no outgoing-edge merging (which would loop A<->B).
        assert!(has_edge(&graph, "__synth_task_0__", "__synth_task_1__"));
        assert!(has_edge(&graph, "__synth_task_1__", "__synth_task_2__"));
        assert_acyclic(&graph);
    }

    #[test]
    fn task_named_like_synth_start_does_not_collide() {
        let (graph, _) = synth(&[task(SYNTH_START_ID), task("B")]);
        assert_all_node_ids_unique(&graph);
        // The reserved name appears only as a node *name*, where it is inert.
        let task_node = graph
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Task && n.name == SYNTH_START_ID)
            .expect("task node named like the start id");
        assert_eq!(task_node.id, "__synth_task_0__");
        assert_acyclic(&graph);
    }

    #[test]
    fn branch_dependencies_ignored_with_diagnostic() {
        let mut t = task("A");
        t.branch_dependencies = vec![crate::parameter_set::GatewayBranchDep {
            gateway_id: "G1".to_string(),
            branch_id: "e_yes".to_string(),
        }];
        let (graph, diag) = synth(&[t]);
        assert_eq!(diag.ignored_branch_dependencies, vec!["A".to_string()]);
        assert!(has_edge(&graph, SYNTH_START_ID, "__synth_task_0__"));
        assert_acyclic(&graph);
    }

    #[test]
    fn multiple_terminals_all_reach_end() {
        // A is a shared root; B and C both depend on A and nothing depends on
        // them — both must flow into the end event.
        let (graph, _) = synth(&[
            task("A"),
            task_with_deps("B", &["A"]),
            task_with_deps("C", &["A"]),
        ]);
        assert!(has_edge(&graph, "__synth_task_1__", SYNTH_END_ID));
        assert!(has_edge(&graph, "__synth_task_2__", SYNTH_END_ID));
        assert!(!has_edge(&graph, "__synth_task_0__", SYNTH_END_ID));
        assert_acyclic(&graph);
    }

    #[test]
    fn dep_matching_uses_normalized_names() {
        // Dep written with different casing/punctuation than the task name.
        let (graph, diag) = synth(&[task("Pack Order"), task_with_deps("Ship", &["pack-order"])]);
        assert!(
            has_edge(&graph, "__synth_task_0__", "__synth_task_1__"),
            "dep matching must use normalize_name like the DES topo path"
        );
        assert!(diag.unknown_dependencies.is_empty());
    }
}
