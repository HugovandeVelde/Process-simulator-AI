//! BPMN topology extraction — turns a BPMN 2.0 XML document into a
//! strongly-typed `ProcessGraph` for downstream consumption by the
//! gateway-aware simulation engine.
//!
//! Phase 1 scope: extraction + structural validation + Tarjan SCC analysis.
//! The graph is **not yet consumed** by the simulation engines in this phase;
//! it is collected, stored on `ProcessModel`, and round-tripped through DTOs.

use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq)]
pub struct ProcessGraph {
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
    pub start_node_ids: Vec<String>,
    pub end_node_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GraphNode {
    pub id: String,
    pub name: String,
    pub kind: NodeKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum NodeKind {
    Task,
    StartEvent,
    EndEvent,
    IntermediateEvent,
    ExclusiveGateway,
    ParallelGateway,
    /// Carries the original BPMN element name (e.g. "eventBasedGateway") for diagnostics.
    Unsupported(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct GraphEdge {
    pub id: String,
    pub source_id: String,
    pub target_id: String,
    pub name: Option<String>,
    pub condition_expression: Option<String>,
    pub is_default: bool,
    /// True when this edge originates from a BPMN `<messageFlow>` (cross-pool
    /// message), false for ordinary `<sequenceFlow>` control flow. Message
    /// flows are kept as graph edges so multi-pool diagrams render connected,
    /// but the graph executor must NOT follow a message flow back into a node
    /// the case has already visited — that re-fires a completed task and turns
    /// request/response message pairs (e.g. Pay ⇄ ReceivePayment) into an
    /// unbounded control cycle. Forward cross-pool triggers (message into a
    /// not-yet-visited node, e.g. Order → vendor's start event) still fire.
    pub is_message_flow: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TopologyError {
    MalformedXml(String),
    MissingDefinitions,
    MissingProcess,
    UnescapableLoop { node_ids: Vec<String> },
}

impl std::fmt::Display for TopologyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TopologyError::MalformedXml(detail) => write!(f, "Malformed BPMN XML: {detail}"),
            TopologyError::MissingDefinitions => write!(f, "BPMN XML missing <definitions> root"),
            TopologyError::MissingProcess => write!(f, "BPMN XML has no <process> element"),
            TopologyError::UnescapableLoop { node_ids } => write!(
                f,
                "Unescapable loop detected; SCC has no exit edge: nodes = {node_ids:?}"
            ),
        }
    }
}

impl std::error::Error for TopologyError {}

/// Parse a BPMN 2.0 XML string into a `ProcessGraph`.
/// Returns `Err(TopologyError)` if the XML is malformed or missing required elements.
pub fn extract_topology(xml: &str) -> Result<ProcessGraph, TopologyError> {
    let doc = roxmltree::Document::parse(xml)
        .map_err(|e| TopologyError::MalformedXml(e.to_string()))?;

    let root = doc.root_element();
    if root.tag_name().name() != "definitions" {
        return Err(TopologyError::MissingDefinitions);
    }

    // BPMN collaborations contain multiple <process> elements — one per pool
    // (e.g., a "Customer" pool and a "My Shop" pool). Walk every <process>
    // and accumulate; single-pool diagrams still work because find() over a
    // single element yields one iteration.
    let processes: Vec<roxmltree::Node> = root
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "process")
        .collect();
    if processes.is_empty() {
        return Err(TopologyError::MissingProcess);
    }

    let mut nodes: Vec<GraphNode> = Vec::new();
    let mut edges: Vec<GraphEdge> = Vec::new();
    let mut start_node_ids: Vec<String> = Vec::new();
    let mut end_node_ids: Vec<String> = Vec::new();

    for process in &processes {
        for child in process.children().filter(|n| n.is_element()) {
            collect_child(&child, &mut nodes, &mut edges, &mut start_node_ids, &mut end_node_ids);
        }
        resolve_default_flows(process, &mut edges);
    }

    // <messageFlow> elements live at the <collaboration> level (siblings of
    // <process>) and represent cross-pool ordering: PoolA's send-activity
    // delivers a message to PoolB's receive-activity. Treat them as graph
    // edges so layout consumers see the ordering — e.g., Customer's
    // "Place Order" feeds Shop's "Process Order" via Flow_Message in order.xml,
    // and the live overview should render them as a linear flow rather than
    // disconnected pools.
    for collab in root
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "collaboration")
    {
        for child in collab
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "messageFlow")
        {
            let id = match child.attribute("id") {
                Some(s) => s.to_string(),
                None => continue,
            };
            let source_id = child.attribute("sourceRef").unwrap_or("").to_string();
            let target_id = child.attribute("targetRef").unwrap_or("").to_string();
            if source_id.is_empty() || target_id.is_empty() {
                continue;
            }
            edges.push(GraphEdge {
                id,
                source_id,
                target_id,
                name: child.attribute("name").map(str::to_string),
                condition_expression: None,
                is_default: false,
                is_message_flow: true,
            });
        }
    }

    dedupe_edges(&mut edges);

    Ok(ProcessGraph {
        nodes,
        edges,
        start_node_ids,
        end_node_ids,
    })
}

/// Classify and accumulate a single direct child of `<process>` into the
/// appropriate node/edge bucket. Children without an `id` attribute, and
/// sequence flows missing source/target, are silently skipped.
fn collect_child(
    child: &roxmltree::Node,
    nodes: &mut Vec<GraphNode>,
    edges: &mut Vec<GraphEdge>,
    start_node_ids: &mut Vec<String>,
    end_node_ids: &mut Vec<String>,
) {
    let id = match child.attribute("id") {
        Some(s) => s.to_string(),
        None => return, // BPMN nodes/edges without id are unusable
    };
    let tag = child.tag_name().name();

    if tag == "sequenceFlow" {
        let source_id = child.attribute("sourceRef").unwrap_or("").to_string();
        let target_id = child.attribute("targetRef").unwrap_or("").to_string();
        if source_id.is_empty() || target_id.is_empty() {
            return;
        }
        let condition_expression = child
            .children()
            .find(|c| c.is_element() && c.tag_name().name() == "conditionExpression")
            .and_then(|c| c.text())
            .map(str::to_string);
        edges.push(GraphEdge {
            id,
            source_id,
            target_id,
            name: child.attribute("name").map(str::to_string),
            condition_expression,
            is_default: false, // patched in resolve_default_flows
            is_message_flow: false,
        });
        return;
    }

    let kind = match classify_node_kind(tag) {
        Some(k) => k,
        // Container/data/extension elements (laneSet, lane, dataObject, etc.)
        // aren't graph nodes — skip silently.
        None => return,
    };
    if matches!(kind, NodeKind::StartEvent) {
        start_node_ids.push(id.clone());
    }
    if matches!(kind, NodeKind::EndEvent) {
        end_node_ids.push(id.clone());
    }
    let name = child.attribute("name").unwrap_or("").to_string();
    nodes.push(GraphNode { id, name, kind });
}

/// Post-pass: resolve each gateway's `default` attribute into the matching
/// edge's `is_default` flag. We re-walk process children to find every default
/// flow id, then set the flag on any edge whose id matches.
fn resolve_default_flows(process: &roxmltree::Node, edges: &mut [GraphEdge]) {
    let default_flow_ids: HashSet<String> = process
        .children()
        .filter(|c| c.is_element())
        .filter_map(|c| c.attribute("default").map(str::to_string))
        .collect();
    for edge in edges {
        if default_flow_ids.contains(&edge.id) {
            edge.is_default = true;
        }
    }
}

/// Dedupe edges by (source_id, target_id). Real BPMN editors sometimes emit
/// duplicate sequence flows between the same node pair — sometimes with
/// distinct ids only (e.g. business.xml has Flow_1 and Flow_1ki73lf both
/// going Start→SalesContract), sometimes with case-variant names (No / no,
/// Yes / yes). Such duplicates are always modeling errors regardless of how
/// the names happen to differ; treat them as one edge. Keeps the first
/// occurrence; drops subsequent matches.
fn dedupe_edges(edges: &mut Vec<GraphEdge>) {
    let mut seen: HashSet<(String, String)> = HashSet::new();
    edges.retain(|e| seen.insert((e.source_id.clone(), e.target_id.clone())));
}

/// Classify a BPMN element's local tag name into a `NodeKind`, or `None` if
/// the element is not a graph node (container, data object, extension, etc.).
///
/// Returns `Some(...)` for the BPMN element types we model, plus
/// `Some(NodeKind::Unsupported(...))` for any tag whose name still ends in
/// "Gateway" — that catches `eventBasedGateway`, `inclusiveGateway`,
/// `complexGateway`, which the executor treats as XOR-equal-weights per
/// spec §3.2. Returns `None` for everything else, so structural elements
/// like `<bpmn:laneSet>`, `<bpmn:lane>`, `<bpmn:dataObject>`,
/// `<bpmn:dataStoreReference>`, `<bpmn:extensionElements>`, and
/// `<bpmn:documentation>` are silently skipped instead of being misclassified
/// as gateways.
fn classify_node_kind(tag: &str) -> Option<NodeKind> {
    match tag {
        "task" | "userTask" | "serviceTask" | "scriptTask" | "businessRuleTask"
        | "manualTask" | "sendTask" | "receiveTask" | "callActivity" | "subProcess"
            => Some(NodeKind::Task),
        "startEvent" => Some(NodeKind::StartEvent),
        "endEvent" => Some(NodeKind::EndEvent),
        "intermediateThrowEvent" | "intermediateCatchEvent" => Some(NodeKind::IntermediateEvent),
        "exclusiveGateway" => Some(NodeKind::ExclusiveGateway),
        "parallelGateway" => Some(NodeKind::ParallelGateway),
        // Other gateway types (eventBasedGateway, inclusiveGateway, complexGateway):
        // tagged Unsupported → executor treats as XOR-equal-weights (spec §3.2).
        other if other.ends_with("Gateway") || other.ends_with("gateway")
            => Some(NodeKind::Unsupported(other.to_string())),
        // Containers, data objects, extension elements: not graph nodes.
        _ => None,
    }
}

/// Run structural validation on a graph. Currently checks that every non-trivial
/// SCC has at least one non-loop-back outgoing edge (catches unescapable loops).
pub fn validate(graph: &ProcessGraph) -> Result<(), Vec<TopologyError>> {
    let loop_edges = detect_loop_back_edges(graph);

    // Build node→SCC assignments via Tarjan (separate helper because
    // detect_loop_back_edges doesn't expose them). Cost: O(V + E), runs once.
    let node_to_scc = compute_scc_assignments(&graph.nodes, &graph.edges);
    let scc_count = node_to_scc.values().copied().max().map(|m| m + 1).unwrap_or(0);

    // Identify SCCs that have internal loop-back edges (i.e., are non-trivial).
    // A trivial single-node SCC with no edges to itself doesn't need an exit check.
    let mut scc_has_internal_edge: Vec<bool> = vec![false; scc_count];
    let mut scc_has_exit: Vec<bool> = vec![false; scc_count];
    for e in &graph.edges {
        let s = node_to_scc.get(e.source_id.as_str()).copied();
        let t = node_to_scc.get(e.target_id.as_str()).copied();
        if let (Some(s), Some(t)) = (s, t) {
            if s == t && loop_edges.contains(&e.id) {
                scc_has_internal_edge[s] = true;
            } else if s != t {
                scc_has_exit[s] = true;
            }
        }
    }

    // Find SCCs that are non-trivial (have internal loop edges) but have no exit.
    let mut errors: Vec<TopologyError> = Vec::new();
    for scc_idx in 0..scc_count {
        if scc_has_internal_edge[scc_idx] && !scc_has_exit[scc_idx] {
            let mut node_ids: Vec<String> = node_to_scc
                .iter()
                .filter(|(_, c)| **c == scc_idx)
                .map(|(n, _)| n.to_string())
                .collect();
            node_ids.sort();
            errors.push(TopologyError::UnescapableLoop { node_ids });
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// Tarjan SCC analysis result. Returned by `tarjan_scc` so callers can pick
/// either the per-node assignments view (`validate`) or the per-component
/// membership view (`detect_loop_back_edges`) without re-running the walk.
struct SccAnalysis<'a> {
    /// node_id → SCC component id (0-indexed by completion order).
    assignments: HashMap<&'a str, usize>,
    /// SCC component id → set of node_ids in that component.
    members: Vec<HashSet<&'a str>>,
}

/// Mutable state carried through the recursive Tarjan walk. Bundling the maps
/// into one struct keeps `strongconnect`'s signature tight.
#[derive(Default)]
struct TarjanState<'a> {
    index_counter: usize,
    stack: Vec<&'a str>,
    on_stack: HashSet<&'a str>,
    indices: HashMap<&'a str, usize>,
    lowlinks: HashMap<&'a str, usize>,
    assignments: HashMap<&'a str, usize>,
    members: Vec<HashSet<&'a str>>,
}

/// Run Tarjan's SCC algorithm on the (nodes, edges) view of a graph. Returns
/// both per-node assignments and per-component membership so callers can pick
/// the view they need.
///
/// Recursion-based; safe for typical BPMN diagrams (<200 nodes).
fn tarjan_scc<'a>(nodes: &'a [GraphNode], edges: &'a [GraphEdge]) -> SccAnalysis<'a> {
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    for n in nodes {
        adj.entry(n.id.as_str()).or_default();
    }
    for e in edges {
        adj.entry(e.source_id.as_str())
            .or_default()
            .push(e.target_id.as_str());
    }

    let mut state = TarjanState::default();
    for n in nodes {
        let id = n.id.as_str();
        if !state.indices.contains_key(id) {
            strongconnect(id, &adj, &mut state);
        }
    }

    SccAnalysis {
        assignments: state.assignments,
        members: state.members,
    }
}

/// Recursive Tarjan inner function. Iterates the adjacency entry by reference;
/// `adj` (immutable) and `state` (mutable) are independent borrow paths, so the
/// loop body's `&mut state` does not conflict with the `&adj`-borrowed iterator.
fn strongconnect<'a>(
    v: &'a str,
    adj: &HashMap<&'a str, Vec<&'a str>>,
    state: &mut TarjanState<'a>,
) {
    state.indices.insert(v, state.index_counter);
    state.lowlinks.insert(v, state.index_counter);
    state.index_counter += 1;
    state.stack.push(v);
    state.on_stack.insert(v);

    if let Some(neighbours) = adj.get(v) {
        for &w in neighbours {
            visit_neighbour(v, w, adj, state);
        }
    }

    if state.indices.get(v) == state.lowlinks.get(v) {
        pop_scc_component(v, state);
    }
}

/// Process one neighbour `w` of `v` during the Tarjan walk: either recurse
/// into `w` and propagate its lowlink, or — if `w` is on the stack — pull its
/// index up into `v`'s lowlink. No-op when `w` is already finalised in another
/// SCC (i.e. visited but not on the stack).
fn visit_neighbour<'a>(
    v: &'a str,
    w: &'a str,
    adj: &HashMap<&'a str, Vec<&'a str>>,
    state: &mut TarjanState<'a>,
) {
    if !state.indices.contains_key(w) {
        strongconnect(w, adj, state);
        let lw = *state.lowlinks.get(w).unwrap();
        let lv = state.lowlinks.get_mut(v).unwrap();
        if lw < *lv {
            *lv = lw;
        }
    } else if state.on_stack.contains(w) {
        let iw = *state.indices.get(w).unwrap();
        let lv = state.lowlinks.get_mut(v).unwrap();
        if iw < *lv {
            *lv = iw;
        }
    }
}

/// Pop nodes off the stack until and including `v`, building one SCC component.
/// Records each popped node's component assignment and the component's full
/// member set on `state`.
fn pop_scc_component<'a>(v: &'a str, state: &mut TarjanState<'a>) {
    let comp_id = state.members.len();
    let mut component: HashSet<&str> = HashSet::new();
    loop {
        let w = state.stack.pop().expect("stack non-empty during SCC pop");
        state.on_stack.remove(w);
        state.assignments.insert(w, comp_id);
        component.insert(w);
        if w == v {
            break;
        }
    }
    state.members.push(component);
}

/// Thin wrapper kept so `validate`'s call site reads as "give me the
/// node→component mapping" — the only view it cares about.
fn compute_scc_assignments<'a>(
    nodes: &'a [GraphNode],
    edges: &'a [GraphEdge],
) -> HashMap<&'a str, usize> {
    tarjan_scc(nodes, edges).assignments
}

/// Identify edges that close a cycle, using Tarjan's SCC algorithm.
/// An edge is a loop-back if its source and target lie in the same non-trivial SCC.
pub fn detect_loop_back_edges(graph: &ProcessGraph) -> HashSet<String> {
    let analysis = tarjan_scc(&graph.nodes, &graph.edges);
    let self_loop_singletons = collect_self_loop_singletons(&graph.edges, &analysis);

    graph
        .edges
        .iter()
        .filter(|e| is_loop_back_edge(e, &analysis, &self_loop_singletons))
        .map(|e| e.id.clone())
        .collect()
}

/// Find every SCC component id that contains at least one self-loop edge.
/// These singletons must be treated as non-trivial when classifying loop-backs.
fn collect_self_loop_singletons(
    edges: &[GraphEdge],
    analysis: &SccAnalysis<'_>,
) -> HashSet<usize> {
    let mut self_loop_singletons: HashSet<usize> = HashSet::new();
    for e in edges {
        if e.source_id != e.target_id {
            continue;
        }
        if let Some(comp) = analysis.assignments.get(e.source_id.as_str()) {
            self_loop_singletons.insert(*comp);
        }
    }
    self_loop_singletons
}

/// True iff `e`'s endpoints lie in the same non-trivial SCC. A non-trivial SCC
/// is either size > 1 or a singleton whose component contains a self-loop.
fn is_loop_back_edge(
    e: &GraphEdge,
    analysis: &SccAnalysis<'_>,
    self_loop_singletons: &HashSet<usize>,
) -> bool {
    let src_comp = match analysis.assignments.get(e.source_id.as_str()).copied() {
        Some(s) => s,
        None => return false,
    };
    let tgt_comp = match analysis.assignments.get(e.target_id.as_str()).copied() {
        Some(t) => t,
        None => return false,
    };
    if src_comp != tgt_comp {
        return false;
    }
    let comp_size = analysis.members.get(src_comp).map(|m| m.len()).unwrap_or(0);
    comp_size > 1 || self_loop_singletons.contains(&src_comp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topology_error_implements_display() {
        let err = TopologyError::MissingDefinitions;
        assert_eq!(err.to_string(), "BPMN XML missing <definitions> root");
    }

    #[test]
    fn process_graph_can_be_default_constructed() {
        // Smoke test that the types compile and PartialEq works.
        let g1 = ProcessGraph {
            nodes: vec![],
            edges: vec![],
            start_node_ids: vec![],
            end_node_ids: vec![],
        };
        let g2 = g1.clone();
        assert_eq!(g1, g2);
    }

    const MINIMAL_BPMN: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<bpmn:definitions xmlns:bpmn="http://www.omg.org/spec/BPMN/20100524/MODEL">
  <bpmn:process id="P1">
    <bpmn:startEvent id="Start_1" name="Begin"/>
    <bpmn:task id="Task_1" name="Do the work"/>
    <bpmn:endEvent id="End_1" name="Done"/>
    <bpmn:sequenceFlow id="Flow_1" sourceRef="Start_1" targetRef="Task_1"/>
    <bpmn:sequenceFlow id="Flow_2" sourceRef="Task_1" targetRef="End_1"/>
  </bpmn:process>
</bpmn:definitions>"#;

    #[test]
    fn extract_topology_pulls_nodes_edges_starts_ends() {
        let g = extract_topology(MINIMAL_BPMN).expect("extract_topology should succeed");
        assert_eq!(g.nodes.len(), 3, "expected 3 nodes (start, task, end)");
        assert_eq!(g.edges.len(), 2, "expected 2 sequence flows");

        let start = g.nodes.iter().find(|n| n.id == "Start_1").expect("start present");
        assert_eq!(start.name, "Begin");
        assert_eq!(start.kind, NodeKind::StartEvent);

        let task = g.nodes.iter().find(|n| n.id == "Task_1").expect("task present");
        assert_eq!(task.name, "Do the work");
        assert_eq!(task.kind, NodeKind::Task);

        let end = g.nodes.iter().find(|n| n.id == "End_1").expect("end present");
        assert_eq!(end.kind, NodeKind::EndEvent);

        let flow1 = g.edges.iter().find(|e| e.id == "Flow_1").expect("flow_1 present");
        assert_eq!(flow1.source_id, "Start_1");
        assert_eq!(flow1.target_id, "Task_1");
        assert_eq!(flow1.name, None);
        assert_eq!(flow1.condition_expression, None);
        assert!(!flow1.is_default);

        assert_eq!(g.start_node_ids, vec!["Start_1".to_string()]);
        assert_eq!(g.end_node_ids, vec!["End_1".to_string()]);
    }

    const GATEWAY_BPMN: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<bpmn:definitions xmlns:bpmn="http://www.omg.org/spec/BPMN/20100524/MODEL">
  <bpmn:process id="P">
    <bpmn:exclusiveGateway id="GW_X" name="Quality OK?"/>
    <bpmn:parallelGateway id="GW_P" name="Split"/>
    <bpmn:eventBasedGateway id="GW_E" name="Wait for either"/>
    <bpmn:inclusiveGateway id="GW_I" name="Choose any"/>
  </bpmn:process>
</bpmn:definitions>"#;

    #[test]
    fn extract_topology_classifies_gateway_kinds() {
        let g = extract_topology(GATEWAY_BPMN).expect("parses");
        let kind = |id: &str| g.nodes.iter().find(|n| n.id == id).unwrap().kind.clone();

        assert_eq!(kind("GW_X"), NodeKind::ExclusiveGateway);
        assert_eq!(kind("GW_P"), NodeKind::ParallelGateway);
        assert_eq!(kind("GW_E"), NodeKind::Unsupported("eventBasedGateway".to_string()));
        assert_eq!(kind("GW_I"), NodeKind::Unsupported("inclusiveGateway".to_string()));
    }

    /// Regression for multi-pool BPMN. Real-world diagrams created in
    /// drawio/Camunda often have a collaboration with one <process> per pool
    /// (Customer pool, My Shop pool, etc.). The previous extractor used
    /// `children().find(...)` and stopped after the first <process>, so
    /// gateways and tasks living in subsequent pools were silently dropped.
    /// The fix walks every <process>.
    const MULTI_POOL_BPMN: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<bpmn:definitions xmlns:bpmn="http://www.omg.org/spec/BPMN/20100524/MODEL">
  <bpmn:collaboration id="C">
    <bpmn:participant id="P_A" name="Customer" processRef="Proc_A" />
    <bpmn:participant id="P_B" name="Shop" processRef="Proc_B" />
  </bpmn:collaboration>
  <bpmn:process id="Proc_A">
    <bpmn:startEvent id="Start_A" />
    <bpmn:task id="Task_A" name="Order" />
    <bpmn:sequenceFlow id="F_A1" sourceRef="Start_A" targetRef="Task_A" />
  </bpmn:process>
  <bpmn:process id="Proc_B">
    <bpmn:task id="Task_B" name="Fulfil" />
    <bpmn:exclusiveGateway id="GW_B" name="OK?" />
    <bpmn:parallelGateway id="GW_PSplit" />
    <bpmn:parallelGateway id="GW_PJoin" />
    <bpmn:endEvent id="End_B" />
    <bpmn:sequenceFlow id="F_B1" sourceRef="Task_B" targetRef="GW_B" />
  </bpmn:process>
</bpmn:definitions>"#;

    /// MessageFlows live at the <collaboration> level (siblings of
    /// <process>) and connect activities across pools. They're real
    /// ordering constraints — e.g., a Customer's "Place Order" send-activity
    /// feeds the Shop's "Process Order" receive-activity. Layout consumers
    /// need them as edges; without them the cross-pool elements end up
    /// disconnected in the flow view.
    const COLLAB_WITH_MESSAGE_FLOW: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<bpmn:definitions xmlns:bpmn="http://www.omg.org/spec/BPMN/20100524/MODEL">
  <bpmn:collaboration id="C">
    <bpmn:participant id="P_A" name="Customer" processRef="Proc_A" />
    <bpmn:participant id="P_B" name="Shop" processRef="Proc_B" />
    <bpmn:messageFlow id="F_Msg" sourceRef="Task_A" targetRef="Task_B" />
  </bpmn:collaboration>
  <bpmn:process id="Proc_A">
    <bpmn:task id="Task_A" name="Place Order" />
  </bpmn:process>
  <bpmn:process id="Proc_B">
    <bpmn:task id="Task_B" name="Process Order" />
  </bpmn:process>
</bpmn:definitions>"#;

    #[test]
    fn extract_topology_includes_message_flows_as_edges() {
        let g = extract_topology(COLLAB_WITH_MESSAGE_FLOW).expect("parses");
        let edge_ids: Vec<&str> = g.edges.iter().map(|e| e.id.as_str()).collect();
        assert!(
            edge_ids.contains(&"F_Msg"),
            "messageFlow must be present in edges so cross-pool ordering is visible to layout"
        );
        let msg_edge = g.edges.iter().find(|e| e.id == "F_Msg").unwrap();
        assert_eq!(msg_edge.source_id, "Task_A");
        assert_eq!(msg_edge.target_id, "Task_B");
        assert!(!msg_edge.is_default);
    }

    #[test]
    fn extract_topology_walks_every_process_in_a_collaboration() {
        let g = extract_topology(MULTI_POOL_BPMN).expect("parses");
        let ids: Vec<&str> = g.nodes.iter().map(|n| n.id.as_str()).collect();

        // Nodes from BOTH pools must be present.
        assert!(ids.contains(&"Start_A"), "Proc_A start event missing");
        assert!(ids.contains(&"Task_A"), "Proc_A task missing");
        assert!(ids.contains(&"Task_B"), "Proc_B task missing — multi-pool walk regressed");
        assert!(ids.contains(&"GW_B"), "Proc_B exclusive gateway missing");
        assert!(ids.contains(&"GW_PSplit"), "Proc_B parallel split missing");
        assert!(ids.contains(&"GW_PJoin"), "Proc_B parallel join missing");
        assert!(ids.contains(&"End_B"), "Proc_B end event missing");

        // Edges from both pools are accumulated.
        let edge_ids: Vec<&str> = g.edges.iter().map(|e| e.id.as_str()).collect();
        assert!(edge_ids.contains(&"F_A1"));
        assert!(edge_ids.contains(&"F_B1"));

        // Start/end indexes pull from both processes.
        assert!(g.start_node_ids.contains(&"Start_A".to_string()));
        assert!(g.end_node_ids.contains(&"End_B".to_string()));
    }

    #[test]
    fn extract_topology_classifies_task_subtypes() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<bpmn:definitions xmlns:bpmn="http://www.omg.org/spec/BPMN/20100524/MODEL">
  <bpmn:process id="P">
    <bpmn:userTask id="UT" name="user"/>
    <bpmn:serviceTask id="ST" name="service"/>
    <bpmn:callActivity id="CA" name="call"/>
  </bpmn:process>
</bpmn:definitions>"#;
        let g = extract_topology(xml).expect("parses");
        for id in &["UT", "ST", "CA"] {
            let n = g.nodes.iter().find(|n| n.id == *id).unwrap();
            assert_eq!(n.kind, NodeKind::Task, "{} should classify as Task", id);
        }
    }

    const EDGE_ATTR_BPMN: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<bpmn:definitions xmlns:bpmn="http://www.omg.org/spec/BPMN/20100524/MODEL">
  <bpmn:process id="P">
    <bpmn:exclusiveGateway id="GW" name="Pass?" default="Flow_Yes"/>
    <bpmn:task id="T_yes"/>
    <bpmn:task id="T_no"/>
    <bpmn:sequenceFlow id="Flow_Yes" name="Yes" sourceRef="GW" targetRef="T_yes"/>
    <bpmn:sequenceFlow id="Flow_No" name="No" sourceRef="GW" targetRef="T_no">
      <bpmn:conditionExpression xsi:type="bpmn:tFormalExpression"
        xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">amount &gt; 1000</bpmn:conditionExpression>
    </bpmn:sequenceFlow>
  </bpmn:process>
</bpmn:definitions>"#;

    #[test]
    fn extract_topology_captures_edge_name_condition_default() {
        let g = extract_topology(EDGE_ATTR_BPMN).expect("parses");

        let yes = g.edges.iter().find(|e| e.id == "Flow_Yes").unwrap();
        assert_eq!(yes.name.as_deref(), Some("Yes"));
        assert_eq!(yes.condition_expression, None);
        assert!(yes.is_default, "Flow_Yes should be marked default for GW");

        let no = g.edges.iter().find(|e| e.id == "Flow_No").unwrap();
        assert_eq!(no.name.as_deref(), Some("No"));
        assert_eq!(no.condition_expression.as_deref(), Some("amount > 1000"));
        assert!(!no.is_default);
    }

    const DUPLICATE_FLOWS_BPMN: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<bpmn:definitions xmlns:bpmn="http://www.omg.org/spec/BPMN/20100524/MODEL">
  <bpmn:process id="P">
    <bpmn:startEvent id="S"/>
    <bpmn:task id="T"/>
    <bpmn:sequenceFlow id="Flow_A" sourceRef="S" targetRef="T"/>
    <bpmn:sequenceFlow id="Flow_B" sourceRef="S" targetRef="T"/>
    <bpmn:sequenceFlow id="Flow_C" sourceRef="S" targetRef="T" name="labelled"/>
  </bpmn:process>
</bpmn:definitions>"#;

    #[test]
    fn extract_topology_dedupes_duplicate_sequence_flows() {
        let g = extract_topology(DUPLICATE_FLOWS_BPMN).expect("parses");
        // All three flows share (source=S, target=T). Under the Tier-A
        // dedup contract — keying on (source, target) only — duplicates
        // collapse regardless of differing names, since same-pair flows are
        // always BPMN modeling errors. First occurrence (Flow_A) wins.
        assert_eq!(g.edges.len(), 1);
        assert!(g.edges.iter().any(|e| e.id == "Flow_A"), "Flow_A (first) kept");
        assert!(!g.edges.iter().any(|e| e.id == "Flow_B"), "Flow_B (duplicate) dropped");
        assert!(!g.edges.iter().any(|e| e.id == "Flow_C"), "Flow_C (duplicate, different name) dropped");
    }

    #[test]
    fn extract_topology_rejects_malformed_xml() {
        let result = extract_topology("<not-closed");
        assert!(matches!(result, Err(TopologyError::MalformedXml(_))));
    }

    #[test]
    fn extract_topology_rejects_missing_definitions_root() {
        let xml = r#"<?xml version="1.0"?><other/>"#;
        let result = extract_topology(xml);
        assert!(matches!(result, Err(TopologyError::MissingDefinitions)));
    }

    #[test]
    fn extract_topology_rejects_missing_process_element() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<bpmn:definitions xmlns:bpmn="http://www.omg.org/spec/BPMN/20100524/MODEL">
</bpmn:definitions>"#;
        let result = extract_topology(xml);
        assert!(matches!(result, Err(TopologyError::MissingProcess)));
    }

    const LOOPING_BPMN: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<bpmn:definitions xmlns:bpmn="http://www.omg.org/spec/BPMN/20100524/MODEL">
  <bpmn:process id="P">
    <bpmn:startEvent id="S"/>
    <bpmn:task id="A"/>
    <bpmn:exclusiveGateway id="GW"/>
    <bpmn:task id="B"/>
    <bpmn:endEvent id="E"/>
    <bpmn:sequenceFlow id="F1" sourceRef="S"  targetRef="A"/>
    <bpmn:sequenceFlow id="F2" sourceRef="A"  targetRef="GW"/>
    <bpmn:sequenceFlow id="F3" sourceRef="GW" targetRef="B"   name="No"/>
    <bpmn:sequenceFlow id="F4" sourceRef="B"  targetRef="GW"/>
    <bpmn:sequenceFlow id="F5" sourceRef="GW" targetRef="E"   name="Yes"/>
  </bpmn:process>
</bpmn:definitions>"#;

    #[test]
    fn detect_loop_back_edges_marks_back_edge_only() {
        let g = extract_topology(LOOPING_BPMN).expect("parses");
        let loops = detect_loop_back_edges(&g);
        // GW and B form a 2-node SCC. The two edges INSIDE the SCC are F3 (GW→B) and F4 (B→GW).
        // Both edges are part of the cycle, so both should be marked as loop-back.
        assert!(loops.contains("F3"), "F3 (GW→B) is part of the cycle");
        assert!(loops.contains("F4"), "F4 (B→GW) is part of the cycle");
        // F1, F2, F5 connect distinct SCCs (each a singleton with no self-loop).
        assert!(!loops.contains("F1"));
        assert!(!loops.contains("F2"));
        assert!(!loops.contains("F5"));
    }

    #[test]
    fn detect_loop_back_edges_empty_for_acyclic_graph() {
        // The MINIMAL_BPMN graph from Task 3 is purely linear.
        let g = extract_topology(MINIMAL_BPMN).expect("parses");
        let loops = detect_loop_back_edges(&g);
        assert!(loops.is_empty(), "linear graph has no loop-back edges");
    }

    #[test]
    fn validate_passes_on_well_formed_graph() {
        let g = extract_topology(LOOPING_BPMN).expect("parses");
        // LOOPING_BPMN has a GW↔B cycle but GW also has F5 (GW→E) which exits the SCC.
        assert!(validate(&g).is_ok());
    }

    #[test]
    fn validate_rejects_unescapable_loop() {
        // GW and B form an SCC with NO exit edge.
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<bpmn:definitions xmlns:bpmn="http://www.omg.org/spec/BPMN/20100524/MODEL">
  <bpmn:process id="P">
    <bpmn:exclusiveGateway id="GW"/>
    <bpmn:task id="B"/>
    <bpmn:sequenceFlow id="F1" sourceRef="GW" targetRef="B"/>
    <bpmn:sequenceFlow id="F2" sourceRef="B"  targetRef="GW"/>
  </bpmn:process>
</bpmn:definitions>"#;
        let g = extract_topology(xml).expect("parses");
        let result = validate(&g);
        assert!(result.is_err());
        let errs = result.unwrap_err();
        assert!(
            errs.iter().any(|e| matches!(e, TopologyError::UnescapableLoop { .. })),
            "expected UnescapableLoop error in {:?}",
            errs
        );
    }

    // ───────── Tier-A bug fixes: regression pins ─────────

    #[test]
    fn extract_topology_skips_lane_set_and_lanes() {
        // <bpmn:laneSet> and <bpmn:lane> are swim-lane containers, not graph
        // nodes. They must NOT show up in graph.nodes — otherwise the frontend
        // synthesizer renders them as bogus gateways.
        let xml = r#"<?xml version="1.0"?>
<bpmn:definitions xmlns:bpmn="http://www.omg.org/spec/BPMN/20100524/MODEL">
  <bpmn:process id="P">
    <bpmn:laneSet id="LaneSet_1">
      <bpmn:lane id="Lane_Sales" name="Sales">
        <bpmn:flowNodeRef>S</bpmn:flowNodeRef>
      </bpmn:lane>
    </bpmn:laneSet>
    <bpmn:dataObject id="DataObj_1" name="Order" />
    <bpmn:startEvent id="S"/>
    <bpmn:endEvent id="E"/>
    <bpmn:sequenceFlow id="F1" sourceRef="S" targetRef="E"/>
  </bpmn:process>
</bpmn:definitions>"#;
        let g = extract_topology(xml).expect("parses");
        let ids: Vec<&str> = g.nodes.iter().map(|n| n.id.as_str()).collect();
        assert!(!ids.contains(&"LaneSet_1"), "LaneSet_1 leaked into graph.nodes: {:?}", ids);
        assert!(!ids.contains(&"Lane_Sales"), "Lane_Sales leaked: {:?}", ids);
        assert!(!ids.contains(&"DataObj_1"), "DataObj_1 leaked: {:?}", ids);
        assert!(ids.contains(&"S"));
        assert!(ids.contains(&"E"));
    }

    #[test]
    fn dedupe_edges_collapses_case_variant_names_and_id_only_duplicates() {
        // business.xml has 4 edges from one XOR with case-variant names
        // ("No"/"no", "Yes"/"yes"). The user expected 2 branches; the old
        // dedup keyed on (source, target, name) so all 4 survived.
        let mut edges = vec![
            GraphEdge { id: "F1".into(), source_id: "GW".into(), target_id: "A".into(),
                        name: Some("No".into()), condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "F2".into(), source_id: "GW".into(), target_id: "A".into(),
                        name: Some("no".into()), condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "F3".into(), source_id: "GW".into(), target_id: "B".into(),
                        name: Some("Yes".into()), condition_expression: None, is_default: false, is_message_flow: false },
            GraphEdge { id: "F4".into(), source_id: "GW".into(), target_id: "B".into(),
                        name: Some("yes".into()), condition_expression: None, is_default: false, is_message_flow: false },
        ];
        dedupe_edges(&mut edges);
        assert_eq!(edges.len(), 2, "expected 2 unique (src,tgt) pairs, got: {:?}",
                   edges.iter().map(|e| (&e.source_id, &e.target_id)).collect::<Vec<_>>());
        // First-occurrence wins per BPMN modeling-error convention
        assert_eq!(edges[0].id, "F1");
        assert_eq!(edges[1].id, "F3");
    }

    #[test]
    fn extract_topology_keeps_event_based_gateway_as_unsupported() {
        // The Tier-A topology fix narrows the catch-all from "anything" to
        // "anything ending in Gateway". Event-based / inclusive / complex
        // gateways must still survive as Unsupported(_) per spec §3.2.
        let xml = r#"<?xml version="1.0"?>
<bpmn:definitions xmlns:bpmn="http://www.omg.org/spec/BPMN/20100524/MODEL">
  <bpmn:process id="P">
    <bpmn:startEvent id="S"/>
    <bpmn:eventBasedGateway id="EBG"/>
    <bpmn:endEvent id="E"/>
    <bpmn:sequenceFlow id="F1" sourceRef="S" targetRef="EBG"/>
    <bpmn:sequenceFlow id="F2" sourceRef="EBG" targetRef="E"/>
  </bpmn:process>
</bpmn:definitions>"#;
        let g = extract_topology(xml).expect("parses");
        let ebg = g.nodes.iter().find(|n| n.id == "EBG").expect("EBG present");
        assert!(matches!(ebg.kind, NodeKind::Unsupported(ref s) if s == "eventBasedGateway"),
                "expected Unsupported(\"eventBasedGateway\"), got: {:?}", ebg.kind);
    }
}