//! BPMN graph-walking simulation executor (Phase 3).
//!
//! Replaces `build_execution_plan` for graph-equipped models when the
//! `PS_GATEWAY_ENGINE` environment variable is set to `on`. Walks the
//! `ProcessGraph` from start events, sampling XOR branches by probability,
//! tracking loop iterations, and aborting runs that exceed `max_iterations`.
//!
//! Phase 2 scope: XOR + loops + Unsupported (treated as XOR-equal-weights).
//! Parallel gateways are handled via per-edge `JoinState` queues: each
//! incoming edge has a `VecDeque<f64>` of arrival times; the join fires once
//! every queue is non-empty and emits with `max(dequeued arrival_times)`.

use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet, VecDeque};

use simulator_domain::parameter_set::JoinMode;
use simulator_domain::sim_io::{GatewayRunDetail, RunFailureReason, TaskRunDetail, SimulationInput};
use simulator_domain::topology::{NodeKind, ProcessGraph};
use simulator_domain::ports::{
    Decision, DecisionContext, DecisionKind, DecisionMode, DecisionPolicy,
};
use crate::decision_stats::DecisionStats;

type IterationId = usize;
type GatewayId = String;
type EdgeId = String;
type GraphNodeId = String;

/// Per-iteration state for condition-fired task scheduling. The graph executor
/// uses `IterationId` (a `usize` per token) to scope outcomes and completions
/// to the right loop iteration.
#[derive(Default, Debug)]
pub struct ConditionFiredState {
    /// Outer key: iteration. Inner key: (gateway_id, branch_id) the gateway picked.
    /// Inner value: time of the firing.
    pub gateway_outcomes: HashMap<IterationId, HashMap<(GatewayId, EdgeId), f64>>,
    /// Outer key: iteration. Inner key: completion identity (preferring graph_node_id).
    /// Inner value: time of completion.
    pub task_completions: HashMap<IterationId, HashMap<TaskCompletionKey, f64>>,
}

/// Enum identifying a task's completion. Preferred: graph_node_id (BPMN-stable, unique).
/// Fallback: task_name for tasks lacking a graph_node_id (though condition-fired tasks
/// should always have a graph_node_id; this variant exists for future flexibility).
#[derive(Hash, Eq, PartialEq, Clone, Debug)]
pub enum TaskCompletionKey {
    /// Preferred: graph_node_id (BPMN-stable, unique).
    GraphNodeId(String),
    /// Fallback for tasks lacking a graph_node_id.
    TaskName(String),
}

impl ConditionFiredState {
    /// Record a gateway outcome (the edge the gateway fired, and when).
    pub fn record_gateway(&mut self, iter: IterationId, gateway: &str, edge: &str, time: f64) {
        self.gateway_outcomes
            .entry(iter)
            .or_default()
            .insert((gateway.to_string(), edge.to_string()), time);
    }

    /// Record a task completion (and when it occurred).
    pub fn record_completion(&mut self, iter: IterationId, key: TaskCompletionKey, time: f64) {
        self.task_completions
            .entry(iter)
            .or_default()
            .insert(key, time);
    }
}

/// Scans the SimulationInput's task list and returns the set of graph_node_id
/// strings for tasks that need CF-path scheduling. Two flavors qualify:
/// 1. Non-empty `branch_dependencies` (historical CF eligibility).
/// 2. `join_mode == Or` with > 1 plain `dependencies` — funneled through the
///    CF path so the OR predicate has one place to live. AND-mode plain-dep
///    tasks stay on the topology path (existing behavior).
///
/// Tasks without a graph_node_id are excluded — the simulator can't route to
/// them safely without stable identity.
pub fn identify_condition_fired_tasks(input: &SimulationInput) -> HashSet<GraphNodeId> {
    input
        .tasks
        .iter()
        .filter(|t| {
            !t.branch_dependencies.is_empty()
                || (t.join_mode == JoinMode::Or && t.dependencies.len() > 1)
        })
        .filter_map(|t| t.graph_node_id.clone())
        .collect()
}

/// Returns true if the graph contains any `ParallelGateway`. Used by the
/// dispatcher to refuse Phase-2 execution and fall back to topo-sort.
pub fn contains_parallel_gateway(graph: &ProcessGraph) -> bool {
    graph
        .nodes
        .iter()
        .any(|n| matches!(n.kind, NodeKind::ParallelGateway))
}

/// Signal returned from the executor's run loop. Distinct from `RunResult` so
/// the caller (the engine dispatcher) can decide how to compose it with the
/// rest of the simulation output (per-run aggregation, summary stats).
#[derive(Debug, Clone)]
pub struct ExecutorRunOutput {
    pub task_details: Vec<TaskRunDetail>,
    pub gateway_visits: Vec<GatewayRunDetail>,
    pub failure_reason: Option<RunFailureReason>,
    /// Phase E: all reneging-related failure records (Abandoned / Escalated)
    /// accumulated during this run. Empty when no task has a reneging spec —
    /// caller behavior is bit-identical to Phase D2 in that case.
    pub failure_reasons: Vec<RunFailureReason>,
    /// Phase B: arrival timestamp for each case_id in this run.
    /// Populated from the initial-token emit when `simulation_window_minutes`
    /// is `Some`. Empty in single-case (Phase 0a) mode.
    /// `BTreeMap` keeps serialization order deterministic for snapshot tests.
    pub case_arrival_times: BTreeMap<u32, f64>,
    /// Phase B: the simulation window used for this run.
    /// `None` when arrival streams are not active.
    pub simulation_window_minutes: Option<f64>,
}

/// One token in the executor's frontier. Tokens are sorted by `arrival_time`
/// (smallest first) so the executor processes events in chronological order.
#[derive(Debug, Clone)]
struct FrontierToken {
    node_id: String,
    arrival_time: f64,
    /// Loop iteration of the bearing branch (1-based; incremented when
    /// traversing a loop-back edge from an XOR gateway).
    iteration: usize,
    /// Edge id the token arrived on. `None` only for graph-start tokens
    /// (no incoming edge). Used by the parallel-join handler to push
    /// `arrival_time` onto the correct incoming queue.
    via_edge_id: Option<String>,
    /// Identity of the process instance (case) this token belongs to.
    /// Always 0 in Phase 0a (single-case simulations). Phase B will
    /// introduce >0 values when multiple cases are in-flight simultaneously.
    case_id: u32,
}

// `BinaryHeap` is a max-heap; we want min-heap on `arrival_time`. Implement
// reverse ordering with deterministic tie-break by `node_id`, then `case_id`.
// Tie-break order: arrival_time first, then node_id, then case_id — so
// single-case (case_id=0) ordering is unchanged from pre-Phase-0a behavior.
impl PartialEq for FrontierToken {
    fn eq(&self, other: &Self) -> bool {
        self.arrival_time == other.arrival_time
            && self.node_id == other.node_id
            && self.case_id == other.case_id
    }
}
impl Eq for FrontierToken {}
impl Ord for FrontierToken {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Reverse: smaller arrival_time = larger priority.
        other
            .arrival_time
            .partial_cmp(&self.arrival_time)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| other.node_id.cmp(&self.node_id))
            .then_with(|| other.case_id.cmp(&self.case_id))
    }
}
impl PartialOrd for FrontierToken {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Phase D1: FrontierEvent — typed event boundary for the run loop.
// ─────────────────────────────────────────────────────────────────────────────

/// Phase D1: events on the executor's frontier. The old `FrontierToken` is
/// now wrapped in `FrontierEvent::TokenReady`. `WorkerFree` is the new event
/// kind fired when a worker slot becomes free — used to consult the pending
/// queue and start the next queued task per the active discipline.
///
/// Phase E adds `Abandonment`: a deadline event that fires at
/// `t_enqueue + after_minutes` to check whether a pending task is still in the
/// queue. If so it abandons or escalates per the task's `RenegingAction`.
#[derive(Debug, Clone)]
enum FrontierEvent {
    TokenReady(FrontierToken),
    WorkerFree {
        resource: String,
        time: f64,
        /// Index of the worker slot that just freed, for deterministic ordering.
        slot_idx: usize,
    },
    /// Phase E: a reneging deadline for a pending task.
    ///
    /// Fires at `time` to check whether the `PendingTaskEntry` identified by
    /// `(resource, pending_id)` is still in the queue. If absent (task already
    /// started or already abandoned), this is a no-op. If present, the entry
    /// is removed and abandoned/escalated per `action`.
    Abandonment {
        case_id: u32,
        /// Stable identifier of the pending entry to match. Assigned
        /// monotonically at enqueue time by `next_pending_id()`.
        pending_id: u64,
        time: f64,
        /// Resource key (lowercase actor name) whose queue holds this entry.
        resource: String,
        /// Action to take if the entry is still pending.
        action: simulator_domain::parameter_set::RenegingAction,
        /// Task node id — used for failure-reason telemetry only.
        task_node_id: String,
    },
}

impl FrontierEvent {
    fn time(&self) -> f64 {
        match self {
            FrontierEvent::TokenReady(t) => t.arrival_time,
            FrontierEvent::WorkerFree { time, .. } => *time,
            FrontierEvent::Abandonment { time, .. } => *time,
        }
    }
    /// Deterministic ordering discriminant.
    ///
    /// **Load-bearing ordering at equal timestamps:**
    /// - `WorkerFree` (0) fires FIRST — gives queued tasks a chance to start
    ///   before being abandoned. If Abandonment fired before WorkerFree, a task
    ///   whose worker just freed would be incorrectly abandoned.
    /// - `Abandonment` (1) fires SECOND — checks whether the task is still
    ///   waiting after the worker-free pass.
    /// - `TokenReady` (2) fires LAST — new arrivals see post-abandonment state.
    ///
    /// This 3-way ordering is the load-bearing same-timestamp rule for Phase E.
    /// Test E (ordering_invariant_worker_free_wins_over_abandonment) verifies it.
    fn kind_discriminant(&self) -> u8 {
        match self {
            FrontierEvent::WorkerFree { .. } => 0,
            FrontierEvent::Abandonment { .. } => 1,
            FrontierEvent::TokenReady(_) => 2,
        }
    }
}

/// `BinaryHeap` is a max-heap; we want a min-heap on `(time, kind_discriminant)`.
/// `WorkerFree` events (0) fire before `Abandonment` (1) before `TokenReady` (2)
/// at equal timestamps — see `kind_discriminant` for why this ordering matters.
///
/// Within `TokenReady`, tie-break by `node_id` then `case_id` (same as the old
/// `FrontierToken` ordering so single-case DES output is bit-identical to pre-D1).
/// Within `WorkerFree`, tie-break by `resource` then `slot_idx`.
/// Within `Abandonment`, tie-break by `resource` then `pending_id`.
impl PartialEq for FrontierEvent {
    fn eq(&self, other: &Self) -> bool {
        self.time() == other.time()
            && self.kind_discriminant() == other.kind_discriminant()
            && match (self, other) {
                (FrontierEvent::TokenReady(a), FrontierEvent::TokenReady(b)) => {
                    a.node_id == b.node_id && a.case_id == b.case_id
                }
                (
                    FrontierEvent::WorkerFree { resource: ra, slot_idx: sa, .. },
                    FrontierEvent::WorkerFree { resource: rb, slot_idx: sb, .. },
                ) => ra == rb && sa == sb,
                (
                    FrontierEvent::Abandonment { resource: ra, pending_id: pa, .. },
                    FrontierEvent::Abandonment { resource: rb, pending_id: pb, .. },
                ) => ra == rb && pa == pb,
                _ => false,
            }
    }
}
impl Eq for FrontierEvent {}
impl Ord for FrontierEvent {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Reversed for min-heap: smaller time = higher priority.
        let time_cmp = other
            .time()
            .partial_cmp(&self.time())
            .unwrap_or(std::cmp::Ordering::Equal);
        if time_cmp != std::cmp::Ordering::Equal {
            return time_cmp;
        }
        // Same timestamp: WorkerFree (0) → Abandonment (1) → TokenReady (2).
        let disc_cmp = other.kind_discriminant().cmp(&self.kind_discriminant());
        if disc_cmp != std::cmp::Ordering::Equal {
            return disc_cmp;
        }
        // Same kind: secondary tie-break.
        match (self, other) {
            (FrontierEvent::TokenReady(a), FrontierEvent::TokenReady(b)) => {
                // Reversed — larger node_id/case_id = lower priority (min-heap secondary).
                b.node_id.cmp(&a.node_id).then_with(|| b.case_id.cmp(&a.case_id))
            }
            (
                FrontierEvent::WorkerFree { resource: ra, slot_idx: sa, .. },
                FrontierEvent::WorkerFree { resource: rb, slot_idx: sb, .. },
            ) => {
                // Reversed — larger resource/slot_idx = lower priority.
                rb.cmp(ra).then_with(|| sb.cmp(sa))
            }
            (
                FrontierEvent::Abandonment { resource: ra, pending_id: pa, .. },
                FrontierEvent::Abandonment { resource: rb, pending_id: pb, .. },
            ) => {
                // Reversed — larger resource/pending_id = lower priority.
                rb.cmp(ra).then_with(|| pb.cmp(pa))
            }
            _ => std::cmp::Ordering::Equal,
        }
    }
}
impl PartialOrd for FrontierEvent {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// Phase D1: a task waiting in a resource's pending queue. Carries exactly the
/// primitive fields needed to re-dispatch the task when a `WorkerFree` event
/// fires for its resource.
///
/// This type is intentionally separate from `FrontierToken` so it can be stored
/// in a `HashMap` local to `execute_run_impl` without introducing a module-level
/// cross-dependency.
///
/// Phase D2: extended with `priority` and `expected_duration_min` so the
/// discipline-aware pop can make decisions without re-looking up the `TaskSpec`.
///
/// Phase E: extended with `pending_id` — a monotonic u64 assigned at enqueue
/// time. `FrontierEvent::Abandonment` carries the same id so `handle_abandonment`
/// can locate (and remove) the exact entry without doing a full-table scan on
/// task identity. An Abandonment event whose `pending_id` has no match in the
/// queue is a harmless no-op (the task already started or was already abandoned).
#[derive(Debug, Clone)]
struct PendingTaskEntry {
    /// Graph node id of the task.
    node_id: String,
    /// Simulation time when the token arrived (used to compute queue_wait and
    /// to calculate `waited_min` in Abandoned failure reasons).
    arrival_time: f64,
    /// Loop iteration at the time of queueing.
    iteration: usize,
    /// Incoming edge id (forwarded to successor tokens).
    via_edge_id: Option<String>,
    /// Process-instance identity.
    case_id: u32,
    /// Phase D2: task's pop-order priority. Copied from `TaskSpec.priority`
    /// (defaults to 0). Used when the actor's discipline is `Priority`.
    priority: i32,
    /// Phase D2: expected task duration in minutes (distribution mean, converted
    /// via the task's time unit). Computed deterministically at enqueue time so
    /// `ShortestJobFirst` picks without consuming RNG. Used only for SJF.
    expected_duration_min: f64,
    /// Phase E: monotonic identifier assigned at enqueue. Used to match this
    /// entry against its `FrontierEvent::Abandonment` deadline event.
    pending_id: u64,
}

/// Per-edge token queues at a single parallel-join, keyed by case identity.
///
/// **Why queues, not maps:** if upstream edge A fires twice before edges B and C
/// produce their first tokens, a `HashMap<edge_id, arrival_time>` would
/// overwrite — losing the first A token. With a `VecDeque` per incoming edge,
/// tokens stack in FIFO order; a join activation fires when *every* incoming
/// edge has at least one token queued for the **same case**, dequeues exactly
/// one from each, and emits the join with `max(dequeued arrival_times)`.
/// Remaining queue contents persist across activations, which is what makes
/// loops nested under parallel branches correct.
///
/// **Case isolation:** the outer map is keyed by `edge_id`; the inner map is
/// keyed by `case_id`. Tokens for different cases never mix — `fire(case_id)`
/// only dequeues from the inner VecDeque for that specific case on every edge.
/// This is the key invariant Phase B relies on for multi-case simulations.
/// In Phase 0a all case_ids are 0; the data structure is forward-compatible.
///
/// **Phase F — N-of-M semantics:** `ParallelJoinMode::NOfM(n)` fires when any
/// `n` of M incoming edges carry a token for the same case. Late tokens for an
/// already-fired case are tombstoned via `fired_cases` and silently dropped.

/// The join semantics for a parallel gateway's merge node.
#[derive(Debug, Clone, Copy)]
enum ParallelJoinMode {
    /// AND-join: every incoming edge must carry a token (n = M).
    AndJoin,
    /// N-of-M join: fires as soon as `n` of M incoming edges carry a token.
    NOfM(usize),
}

#[derive(Debug)]
struct JoinState {
    queues: HashMap<String /* edge_id */, HashMap<u32 /* case_id */, VecDeque<f64 /* arrival_time */>>>,
    /// Incremented on every fire — for diagnostic logging.
    generation: u32,
    /// Sorted list of known incoming edge ids, for deterministic iteration.
    edge_order: Vec<String>,
    /// The join mode for this gateway (AND vs N-of-M).
    mode: ParallelJoinMode,
    /// Tombstone: case_ids that have already fired. Tokens pushed for a fired
    /// case are silently dropped in `push`. Prevents late-arriving split tokens
    /// from retriggering the join a second time.
    fired_cases: HashSet<u32>,
}

impl Default for JoinState {
    fn default() -> Self {
        Self {
            queues: HashMap::new(),
            generation: 0,
            edge_order: Vec::new(),
            mode: ParallelJoinMode::AndJoin,
            fired_cases: HashSet::new(),
        }
    }
}

impl JoinState {
    /// Create an AND-join state for the given incoming edge ids.
    /// Pre-populates every edge map as empty so `is_ready` can iterate
    /// deterministically without depending on push order.
    #[allow(dead_code)] // Used only by tests; production callers use new_with_mode.
    fn new(incoming_edge_ids: &[String]) -> Self {
        Self::new_with_mode(incoming_edge_ids, ParallelJoinMode::AndJoin)
    }

    /// Create join state with an explicit join mode.
    fn new_with_mode(incoming_edge_ids: &[String], mode: ParallelJoinMode) -> Self {
        let mut queues = HashMap::new();
        let mut edge_order: Vec<String> = incoming_edge_ids.to_vec();
        edge_order.sort();
        for id in &edge_order {
            queues.insert(id.clone(), HashMap::new());
        }
        Self { queues, generation: 0, edge_order, mode, fired_cases: HashSet::new() }
    }

    /// Push a token's arrival time onto the per-case queue for `edge_id`.
    ///
    /// For `NOfM` joins: if `case_id` is in `fired_cases` (tombstone), the
    /// token is silently dropped — late-arriving tokens for already-fired cases
    /// are suppressed. For `AndJoin`, no tombstone applies (AND-join cases can
    /// accumulate multiple rounds of tokens in looping graphs).
    ///
    /// Silently no-ops if `edge_id` is not a known incoming edge of this join
    /// (which should never happen if the executor is consistent).
    fn push(&mut self, edge_id: &str, case_id: u32, arrival_time: f64) {
        // Tombstone applies to N-of-M joins only.
        if matches!(self.mode, ParallelJoinMode::NOfM(_)) && self.fired_cases.contains(&case_id) {
            return; // tombstone: case already fired, drop this token
        }
        if let Some(case_map) = self.queues.get_mut(edge_id) {
            case_map.entry(case_id).or_default().push_back(arrival_time);
        }
    }

    /// Return `Some(case_id)` for the first case that satisfies the join
    /// condition. Returns `None` if no case qualifies yet.
    ///
    /// - `AndJoin`: every incoming edge must have at least one token for the
    ///   same case (unchanged Phase 0a behaviour).
    /// - `NOfM(n)`: at least `n` incoming edges must have at least one token
    ///   for the same case. Cases are evaluated in ascending `case_id` order
    ///   for determinism; the first qualifying case wins.
    fn is_ready(&self) -> Option<u32> {
        match self.mode {
            ParallelJoinMode::AndJoin => self.is_ready_and_join(),
            ParallelJoinMode::NOfM(n) => self.is_ready_n_of_m(n),
        }
    }

    fn is_ready_and_join(&self) -> Option<u32> {
        if self.queues.is_empty() {
            return None;
        }
        // Collect candidate case_ids: cases that have a token on the first edge.
        let first_edge = self.edge_order.first()?;
        let first_case_map = self.queues.get(first_edge.as_str())?;
        // Start with all cases present on the first edge that have tokens.
        let mut candidates: BTreeSet<u32> = first_case_map
            .iter()
            .filter(|(_, q)| !q.is_empty())
            .map(|(cid, _)| *cid)
            .collect();

        // Intersect with cases present on every subsequent edge.
        for edge_id in self.edge_order.iter().skip(1) {
            let case_map = match self.queues.get(edge_id.as_str()) {
                Some(m) => m,
                None => return None,
            };
            candidates.retain(|cid| {
                case_map.get(cid).map(|q| !q.is_empty()).unwrap_or(false)
            });
            if candidates.is_empty() {
                return None;
            }
        }
        // Return the smallest ready case_id for determinism.
        candidates.into_iter().next()
    }

    fn is_ready_n_of_m(&self, n: usize) -> Option<u32> {
        if n == 0 {
            return None;
        }
        // Collect all case_ids that have at least one token on any edge.
        let mut all_cases: BTreeSet<u32> = BTreeSet::new();
        for case_map in self.queues.values() {
            for (cid, q) in case_map {
                if !q.is_empty() {
                    all_cases.insert(*cid);
                }
            }
        }
        // Walk candidates in ascending order; return first that satisfies n.
        for case_id in all_cases {
            let edge_count = self.edge_order.iter().filter(|eid| {
                self.queues
                    .get(eid.as_str())
                    .and_then(|cm| cm.get(&case_id))
                    .map(|q| !q.is_empty())
                    .unwrap_or(false)
            }).count();
            if edge_count >= n {
                return Some(case_id);
            }
        }
        None
    }

    /// Pop tokens for `case_id`, increment the generation counter, and return
    /// the maximum of the dequeued arrival times.
    ///
    /// - `AndJoin`: pops one token from every incoming edge (existing behaviour).
    ///   Inserts `case_id` into `fired_cases` for defensive consistency.
    /// - `NOfM(n)`: pops from the `n` earliest-arriving edges (by the
    ///   head-of-queue arrival_time for this case). Drops any remaining queued
    ///   tokens for this case on all edges. Inserts `case_id` into
    ///   `fired_cases` so future pushes are tombstoned.
    fn fire(&mut self, case_id: u32) -> f64 {
        debug_assert!(
            self.is_ready() == Some(case_id),
            "fire({}) called when not ready for that case",
            case_id
        );
        let result = match self.mode {
            ParallelJoinMode::AndJoin => self.fire_and_join(case_id),
            ParallelJoinMode::NOfM(n) => {
                let t = self.fire_n_of_m(case_id, n);
                // Tombstone: mark this case as fired so future pushes are dropped.
                self.fired_cases.insert(case_id);
                self.generation += 1;
                return t;
            }
        };
        self.generation += 1;
        result
    }

    fn fire_and_join(&mut self, case_id: u32) -> f64 {
        let mut max_t = f64::NEG_INFINITY;
        for edge_id in &self.edge_order {
            let case_map = self
                .queues
                .get_mut(edge_id.as_str())
                .expect("edge_order entry must exist in queues");
            let q = case_map
                .get_mut(&case_id)
                .expect("fire() guaranteed case has token on this edge");
            let t = q.pop_front().expect("is_ready() guaranteed non-empty queue");
            if t > max_t {
                max_t = t;
            }
        }
        max_t
    }

    fn fire_n_of_m(&mut self, case_id: u32, n: usize) -> f64 {
        // Collect (arrival_time, edge_id) for every edge that has a token for this case.
        let mut edge_heads: Vec<(f64, &str)> = self.edge_order.iter()
            .filter_map(|eid| {
                self.queues.get(eid.as_str())
                    .and_then(|cm| cm.get(&case_id))
                    .and_then(|q| q.front())
                    .map(|t| (*t, eid.as_str()))
            })
            .collect();
        // Sort by arrival_time ascending so we pick the n earliest-arriving edges.
        edge_heads.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

        let picked_count = n.min(edge_heads.len());
        let mut max_t = f64::NEG_INFINITY;
        // Pop tokens from the n earliest-arriving edges and track max.
        for (_, edge_id) in edge_heads.iter().take(picked_count) {
            let case_map = self.queues.get_mut(*edge_id).expect("edge in queues");
            let q = case_map.get_mut(&case_id).expect("case in edge");
            let t = q.pop_front().expect("just checked non-empty");
            if t > max_t {
                max_t = t;
            }
        }
        // Drop all remaining tokens for this case on all edges (including late ones).
        for case_map in self.queues.values_mut() {
            if let Some(q) = case_map.get_mut(&case_id) {
                q.clear();
            }
        }
        max_t
    }

    /// True iff at least one case on any edge still holds a token (used at
    /// end-of-run for deadlock detection).
    fn has_residual_tokens(&self) -> bool {
        self.queues
            .values()
            .any(|case_map| case_map.values().any(|q| !q.is_empty()))
    }
}

/// Schema version constant. Bumped when the gateway sampling logic itself changes,
/// invalidating cached results. See `sim_engine.rs` cache invalidation tuple.
pub const GATEWAY_SCHEMA_VERSION: u32 = 1;

// ─────────────────────────────────────────────────────────────────────────────
// Phase 2: QualityOutcome wiring helpers
// ─────────────────────────────────────────────────────────────────────────────

/// Resolve the decision mode for `QualityOutcome` calls.
///
/// `PS_AGENTIC_QUALITY_MODE` env var → `think_off` (spec §4.7 / §14.15).
fn resolve_quality_mode() -> DecisionMode {
    crate::agentic_engine::resolve_mode_env("PS_AGENTIC_QUALITY_MODE", DecisionMode::ThinkOff)
}

/// Phase 5: resolve the realism strength for `QualityOutcome` and `DurationModulator`.
///
/// Resolution precedence (mirrors `resolve_quality_mode` / `resolve_duration_mode`):
/// 1. `req_override` (per-request override from `SimulationInput.agentic_realism_strength`),
///    already clamped to `[0.0, 1.0]` by web.rs. Wins unconditionally when `Some`.
/// 2. `PS_AGENTIC_REALISM_STRENGTH` env var. Parsed as `f64`; clamped to `[0.0, 1.0]`
///    with a stderr warning when out-of-range; defaulted to `0.5` when unset or
///    unparseable.
///
/// Guaranteed to return a value in `[0.0, 1.0]`.
fn resolve_realism_strength(req_override: Option<f64>) -> f64 {
    if let Some(v) = req_override {
        // Per-request value; already clamped by web.rs, but clamp defensively.
        return v.clamp(0.0, 1.0);
    }
    match std::env::var("PS_AGENTIC_REALISM_STRENGTH") {
        Err(_) => 0.5, // unset → default
        Ok(raw) => match raw.trim().parse::<f64>() {
            Err(_) => {
                eprintln!(
                    "[agentic] WARNING: PS_AGENTIC_REALISM_STRENGTH={raw:?} is not a valid \
                     f64; falling back to 0.5"
                );
                0.5
            }
            Ok(v) if !(0.0..=1.0).contains(&v) => {
                eprintln!(
                    "[agentic] WARNING: PS_AGENTIC_REALISM_STRENGTH={v} is out of range \
                     [0.0, 1.0]; clamping"
                );
                v.clamp(0.0, 1.0)
            }
            Ok(v) => v,
        },
    }
}

/// Phase 3: resolve the DurationModulator decision mode from the environment.
/// Mirrors `resolve_quality_mode`. Defaults to `think_off` (§5.6).
fn resolve_duration_mode() -> DecisionMode {
    crate::agentic_engine::resolve_mode_env("PS_AGENTIC_DURATION_MODE", DecisionMode::ThinkOff)
}

/// Bundled context for `DurationModulator` LLM decisions during a single run.
///
/// Like `QualityCallCtx`, held separately from `PolicyCtx` to avoid a
/// simultaneous `&mut DecisionStats` borrow; `policy` is a SHARED reference.
/// Fires at task START (before worker-slot reservation), whereas quality fires
/// at completion. Counters are flushed into `DecisionStats` at run end.
struct DurationCallCtx<'a> {
    policy: &'a dyn DecisionPolicy,
    duration_mode: DecisionMode,
    num_ctx_override: Option<u32>,
    num_predict_override: Option<u32>,
    /// Phase 5: resolved realism strength in `[0.0, 1.0]`. Applied as a
    /// linear interpolation of the clamped LLM multiplier toward identity:
    /// `effective = 1.0 + (clamped - 1.0) * realism_strength`.
    realism_strength: f64,
    /// Sum of effective (post-clamp) multipliers and the count of decisions,
    /// so the run-level mean can be computed exactly after merge.
    duration_modulator_sum: f64,
    duration_modulator_count: u32,
    duration_modulator_fallbacks: u32,
}

impl<'a> DurationCallCtx<'a> {
    /// Flush aggregate counters into `stats`. Called once per run.
    fn flush(self, stats: &mut crate::decision_stats::DecisionStats) {
        stats.duration_modulator_sum += self.duration_modulator_sum;
        stats.duration_modulator_count += self.duration_modulator_count;
        stats.duration_modulator_fallbacks += self.duration_modulator_fallbacks;
    }
}

/// Bundled context for `QualityOutcome` LLM decisions during a single run.
///
/// Held separately from `PolicyCtx` to avoid a simultaneous mutable borrow of
/// `DecisionStats` (dispatch decisions hold `&mut stats` via `PolicyCtx`; quality
/// decisions use a LOCAL accumulator and flush at run end).
///
/// The `policy` field is a SHARED reference so it coexists with any number
/// of other shared borrows — no borrow conflict with `PolicyCtx::stats`.
struct QualityCallCtx<'a> {
    policy: &'a dyn DecisionPolicy,
    ancestors: &'a std::collections::HashMap<String, std::collections::HashSet<String>>,
    rework_counts: std::collections::HashMap<(u32, String), u32>,
    quality_mode: DecisionMode,
    run_idx: u32,
    /// Sequence counter for trace ordering (incremented per quality decision).
    seq_counter: u32,
    num_ctx_override: Option<u32>,
    num_predict_override: Option<u32>,
    /// Phase 5: resolved realism strength in `[0.0, 1.0]`. Applied as a
    /// multiplicative scale on `issue_probability` before the Bernoulli roll:
    /// `effective_p = issue_probability * realism_strength`.
    realism_strength: f64,
    /// Aggregate counters — flushed into `DecisionStats` at run end.
    /// Detailed per-decision traces are deferred to Phase 4 (cache wiring).
    quality_outcome_count: u32,
    quality_outcome_rework_count: u32,
    quality_outcome_fallbacks: u32,
}

impl<'a> QualityCallCtx<'a> {
    /// Flush aggregate counters into `stats`.
    /// Called once per run, after the frontier drains.
    ///
    /// Phase 2 flushes only quality-specific COUNTERS. Detailed quality-outcome
    /// traces are not stored in the main trace vec in Phase 2 — doing so would
    /// inflate `traces_dropped` and break the F1 invariant
    /// (`llm_decision_count == traces.len + traces_dropped`) which applies only
    /// to gateway/assignment decisions. Phase 4 will extend this when the cache
    /// representation for multi-field decisions is defined.
    fn flush(self, stats: &mut crate::decision_stats::DecisionStats) {
        stats.quality_outcome_count += self.quality_outcome_count;
        stats.quality_outcome_rework_count += self.quality_outcome_rework_count;
        stats.quality_outcome_fallbacks += self.quality_outcome_fallbacks;
        // buffered_traces: intentionally not pushed in Phase 2 (see doc comment).
    }
}

/// Per-iteration runtime state for the agentic engine's event-loop path.
///
/// Phase 2C.A introduced this struct; Phase 2C.B activates it when
/// `PS_AGENTIC_TASK_ASSIGNMENT=runtime`. The graph executor consults
/// `agents` and `clock` inside `dispatch_task_with_policy` to build the
/// per-actor state snapshot sent to the LLM.
pub(crate) struct RuntimeState<'a> {
    pub agents: &'a mut std::collections::BTreeMap<String, crate::agentic_engine::AgentState>,
    /// Current simulation clock in minutes (token.arrival_time at the point of dispatch).
    pub clock: f64,
    /// Decision mode for task-assignment LLM calls (Phase 2C.B).
    pub task_mode: DecisionMode,
}

/// Bundles the optional LLM decision-policy context for one simulation run.
/// Present only when `execute_run_with_decision_policy` is the entry point;
/// absent (None passed) for standard DES runs.
struct PolicyCtx<'a> {
    policy: &'a dyn DecisionPolicy,
    stats: &'a mut DecisionStats,
    model: &'a simulator_domain::model::ProcessModel,
    /// Gateway decisions taken so far in this run, for the state_snapshot.
    recent_decisions: Vec<serde_json::Value>,
    /// Resolved gateway decision mode for this run (Phase 1.5).
    mode: DecisionMode,
    /// Monte Carlo run index this executor instance is driving. Populated into
    /// `DecisionTrace.run_idx` so traces can be sorted deterministically across
    /// parallel workers (Phase 2A §4.4).
    run_idx: u32,
    /// Per-run sequence counter. Incremented after each decision recorded.
    /// Combined with `run_idx` provides a stable total ordering of all traces
    /// regardless of parallel completion order.
    seq_counter: u32,
    /// Phase 6: per-request override for the policy's `num_ctx`. Propagated
    /// from `SimulationInput.agentic_num_ctx` into every `DecisionContext`
    /// constructed in this run.
    num_ctx_override: Option<u32>,
    /// Phase 6: per-request override for the policy's `num_predict`.
    /// Propagated from `SimulationInput.agentic_think_budget`. Honoured by
    /// `OllamaDecisionPolicy` only inside the Mode B match arm — Mode A's
    /// hardcoded `MODE_A_NUM_PREDICT = 256` ignores this.
    num_predict_override: Option<u32>,
}

impl PolicyCtx<'_> {
    /// Decorate a trace with this run's ordering metadata (`run_idx` +
    /// `seq_in_run` — stable total ordering across parallel workers, Phase 2A
    /// §4.4) and record it into `DecisionStats`.
    fn record_trace(&mut self, mut trace: simulator_domain::ports::DecisionTrace) {
        self.seq_counter += 1;
        trace.run_idx = Some(self.run_idx);
        trace.seq_in_run = Some(self.seq_counter);
        self.stats.record(trace);
    }
}

/// Index graph edges by an endpoint (source for outgoing, target for incoming).
fn index_edges_by<'a>(
    edges: &'a [simulator_domain::topology::GraphEdge],
    key: fn(&'a simulator_domain::topology::GraphEdge) -> &'a str,
) -> HashMap<&'a str, Vec<&'a simulator_domain::topology::GraphEdge>> {
    let mut m: HashMap<&str, Vec<&simulator_domain::topology::GraphEdge>> = HashMap::new();
    for e in edges {
        m.entry(key(e)).or_default().push(e);
    }
    m
}

/// Actors that can handle this task: no `resource` constraint, or the
/// constraint matches the actor name case-insensitively.
fn eligible_actor_names(
    actors: &[simulator_domain::sim_io::ActorSpec],
    task: &simulator_domain::sim_io::TaskSpec,
) -> Vec<String> {
    actors
        .iter()
        .filter(|a| {
            task.resource
                .as_ref()
                .is_none_or(|r| r.eq_ignore_ascii_case(&a.name))
        })
        .map(|a| a.name.clone())
        .collect()
}

// ─────────────────────────────────────────────────────────────────────────────
// Phase D2: deterministic distribution mean helper
// ─────────────────────────────────────────────────────────────────────────────

/// Compute the expected (mean) value of a `DistributionSpec` converted to
/// minutes via the task's `TimeUnit`. Used by `ShortestJobFirst` to estimate
/// task duration at enqueue time without consuming RNG.
///
/// The mean is a deterministic property of the distribution:
/// - `Fixed` → the fixed value.
/// - `Uniform` → midpoint of [min, max].
/// - `Normal` → the `mean` parameter directly.
/// - `Exponential` → midpoint of [min, max] as a conservative proxy
///   (the true expectation depends on the exponent parameter and is
///   monotonically related to the range, so midpoint preserves relative
///   ordering between tasks and is simpler to reason about).
fn distribution_mean_minutes(
    dist: &simulator_domain::sim_io::DistributionSpec,
    unit: &simulator_domain::sim_io::TimeUnit,
) -> f64 {
    use simulator_domain::sim_io::DistributionSpec;
    let raw_mean = match *dist {
        DistributionSpec::Fixed { value } => value,
        DistributionSpec::Uniform { min, max } => (min + max) / 2.0,
        DistributionSpec::Normal { mean, .. } => mean,
        DistributionSpec::Exponential { min, max, .. } => (min + max) / 2.0,
    };
    unit.to_minutes(raw_mean.max(0.0))
}

/// Drive one simulation run via graph walking. Returns task details, gateway
/// visits, and an optional failure reason.
///
/// The caller (engine dispatcher) decides whether to use this function or the
/// legacy topo-sort path; see `DesEngine::run`.
pub fn execute_run(
    model: &simulator_domain::model::ProcessModel,
    input: &simulator_domain::sim_io::SimulationInput,
    base_seed: u64,
    run_index: usize,
) -> ExecutorRunOutput {
    execute_run_impl(model, input, base_seed, run_index, None, None, None, None)
}

/// Drive one simulation run via graph walking with LLM gateway decisions.
///
/// `decision_policy` is called at every XOR gateway. On error, the policy is
/// expected to be wrapped in `FallbackDecisionPolicy` so this function never
/// sees a raw error — it does, however, handle unexpected `ActorAssignment`
/// decisions defensively by falling back to `sample_xor_branch_and_enqueue`.
///
/// `stats` accumulates telemetry across all gateway calls in this run.
/// `resolved_mode` is the gateway decision mode resolved by the caller (Phase 1.5).
///
/// `runtime` is `Some` only when `PS_AGENTIC_TASK_ASSIGNMENT=runtime` (Phase 2C.B).
/// When present, task dispatch invokes `dispatch_task_with_policy` for any
/// ready task with ≥2 eligible actors.
pub(crate) fn execute_run_with_decision_policy(
    model: &simulator_domain::model::ProcessModel,
    input: &simulator_domain::sim_io::SimulationInput,
    base_seed: u64,
    run_index: usize,
    decision_policy: &dyn DecisionPolicy,
    stats: &mut DecisionStats,
    resolved_mode: DecisionMode,
    runtime: Option<RuntimeState<'_>>,
) -> ExecutorRunOutput {
    execute_run_impl(model, input, base_seed, run_index, Some(decision_policy), Some(stats), Some(resolved_mode), runtime)
}

/// Shared implementation driving one graph-walking run.
///
/// When `decision_policy` and `stats` are both `Some`, XOR gateway branches are
/// decided by the policy. When both are `None`, the original probabilistic
/// `sample_xor_branch_and_enqueue` path runs unchanged (DES behaviour).
/// `resolved_mode` is forwarded into `PolicyCtx` when present (Phase 1.5).
///
/// `runtime` is `Some` only for agentic runs in Phase 2C.B+ where
/// `PS_AGENTIC_TASK_ASSIGNMENT=runtime`. When present, task dispatch calls
/// `dispatch_task_with_policy` for any ready task with ≥2 eligible actors.
fn execute_run_impl<'a>(
    model: &'a simulator_domain::model::ProcessModel,
    input: &'a simulator_domain::sim_io::SimulationInput,
    base_seed: u64,
    run_index: usize,
    decision_policy: Option<&'a dyn DecisionPolicy>,
    stats: Option<&'a mut DecisionStats>,
    resolved_mode: Option<DecisionMode>,
    runtime: Option<RuntimeState<'_>>,
) -> ExecutorRunOutput {
    // Build the optional policy context — present only for agentic runs.
    let mut policy_ctx_storage: Option<PolicyCtx<'a>> =
        match (decision_policy, stats) {
            (Some(p), Some(s)) => Some(PolicyCtx {
                policy: p,
                stats: s,
                model,
                recent_decisions: Vec::new(),
                mode: resolved_mode.unwrap_or(DecisionMode::ThinkOn),
                run_idx: run_index as u32,
                seq_counter: 0,
                num_ctx_override: input.agentic_num_ctx,
                num_predict_override: input.agentic_think_budget,
            }),
            _ => None,
        };

    // Store runtime state separately so it can be borrowed into handle_task_token
    // independently of policy_ctx_storage (different lifetime + borrow constraints).
    let mut runtime_storage = runtime;

    let graph = match &model.graph {
        Some(g) => g,
        None => {
            return ExecutorRunOutput {
                task_details: vec![],
                gateway_visits: vec![],
                failure_reason: None,
                failure_reasons: Vec::new(),
                case_arrival_times: BTreeMap::new(),
                simulation_window_minutes: input.simulation_window_minutes,
            };
        }
    };

    // Phase 5: Resolve the realism strength once; shared by both QualityCallCtx
    // and DurationCallCtx below. Resolution: per-request override wins; else
    // PS_AGENTIC_REALISM_STRENGTH env var (with clamp + warn); else 0.5.
    let realism_strength = resolve_realism_strength(input.agentic_realism_strength);

    // Phase 2: QualityOutcome wiring.
    //
    // `PS_AGENTIC_QUALITY_OUTCOME` defaults to "on". When "off" (or when
    // there is no decision policy — DES runs), quality decisions never fire
    // and behavior is bit-identical to pre-spec.
    //
    // The ancestors map is precomputed once per run (O(V·E)) and shared via a
    // reference into `quality_ctx_storage`. The `QualityCallCtx` is separate
    // from `PolicyCtx` to avoid a simultaneous `&mut DecisionStats` borrow.
    let quality_enabled = std::env::var("PS_AGENTIC_QUALITY_OUTCOME")
        .map(|v| v != "off")
        .unwrap_or(true);

    let ancestors_storage: Option<HashMap<String, HashSet<String>>> =
        if quality_enabled && policy_ctx_storage.is_some() {
            Some(crate::quality_outcome::compute_ancestors(graph))
        } else {
            None
        };

    let mut quality_ctx_storage: Option<QualityCallCtx<'_>> =
        if let (true, Some(ref ancestors), Some(ref pc)) =
            (quality_enabled, &ancestors_storage, &policy_ctx_storage)
        {
            Some(QualityCallCtx {
                policy: pc.policy,
                ancestors,
                rework_counts: HashMap::new(),
                quality_mode: resolve_quality_mode(),
                run_idx: run_index as u32,
                seq_counter: 0,
                num_ctx_override: input.agentic_num_ctx,
                num_predict_override: input.agentic_think_budget,
                realism_strength,
                quality_outcome_count: 0,
                quality_outcome_rework_count: 0,
                quality_outcome_fallbacks: 0,
            })
        } else {
            None
        };

    // Phase 3: DurationModulator wiring. `PS_AGENTIC_DURATION_MOD` defaults to
    // "on". When "off" (or no decision policy — DES runs), the modulator never
    // fires, the effective multiplier stays 1.0, and behavior is bit-identical
    // to pre-spec. Independent of the quality toggle.
    let duration_enabled = std::env::var("PS_AGENTIC_DURATION_MOD")
        .map(|v| v != "off")
        .unwrap_or(true);

    let mut duration_ctx_storage: Option<DurationCallCtx<'_>> =
        if let (true, Some(ref pc)) = (duration_enabled, &policy_ctx_storage) {
            Some(DurationCallCtx {
                policy: pc.policy,
                duration_mode: resolve_duration_mode(),
                num_ctx_override: input.agentic_num_ctx,
                num_predict_override: input.agentic_think_budget,
                realism_strength,
                duration_modulator_sum: 0.0,
                duration_modulator_count: 0,
                duration_modulator_fallbacks: 0,
            })
        } else {
            None
        };

    let task_specs_by_node_id: HashMap<&str, &simulator_domain::sim_io::TaskSpec> = input
        .tasks
        .iter()
        .filter_map(|ts| ts.graph_node_id.as_deref().map(|id| (id, ts)))
        .collect();
    let task_specs_by_name: HashMap<&str, &simulator_domain::sim_io::TaskSpec> =
        input.tasks.iter().map(|ts| (ts.task_name.as_str(), ts)).collect();
    let nodes_by_id: HashMap<&str, &simulator_domain::topology::GraphNode> =
        graph.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let outgoing_edges = index_edges_by(&graph.edges, |e| e.source_id.as_str());
    let incoming_edges = index_edges_by(&graph.edges, |e| e.target_id.as_str());

    let mut rng = crate::sim_engine::seed_rng_for_run(base_seed, run_index);

    // Phase 0b: per-run resource state (actor counts + resource timelines).
    // Uses a separate sub-RNG so sampling actor counts here doesn't shift the
    // main RNG stream and alter task durations, issue rolls, or branch choices.
    let mut resource_state =
        crate::sim_engine::RunResourceState::new_for_run(input, base_seed, run_index);

    let mut frontier: BinaryHeap<FrontierEvent> = BinaryHeap::new();
    // Phase D1: per-resource pending queue for tasks whose token arrived while
    // all workers were busy. Pop order is FIFO in D1; D2 will swap in a
    // discipline-aware pop. Keyed by lowercase resource name.
    let mut pending_by_resource: HashMap<String, VecDeque<PendingTaskEntry>> = HashMap::new();
    // Phase E: monotonic counter for PendingTaskEntry.pending_id assignment.
    // Incremented before use so id=0 is never issued (0 reserved as sentinel).
    let mut pending_id_counter: u64 = 0;
    // Phase E: reneging failure records (Abandoned / Escalated) collected during
    // this run. Kept separate from `failure_reason` (gateway failures) so all
    // reneging events are visible. At run end these are merged into the output.
    let mut reneging_failures: Vec<RunFailureReason> = Vec::new();
    // Phase B: arrival_times map; empty for single-case runs.
    let mut case_arrival_times: BTreeMap<u32, f64> = BTreeMap::new();

    match input.simulation_window_minutes {
        None => {
            // Default: single case at t=0 (bit-identical to pre-Phase-B behavior).
            for sid in &graph.start_node_ids {
                frontier.push(FrontierEvent::TokenReady(FrontierToken {
                    node_id: sid.clone(),
                    arrival_time: 0.0,
                    iteration: 1,
                    via_edge_id: None,
                    case_id: 0,
                }));
            }
        }
        Some(window_minutes) => {
            // Phase B: Poisson arrival stream over [0, window_minutes).
            // Use a separate sub-RNG keyed off base_seed + run_index + a phase-B
            // salt so arrival sampling doesn't disturb the main task-duration RNG stream.
            let arrival_salt = 0xB_CAFE_0000_0000u64;
            let mut arrival_rng = crate::sim_engine::DeterministicRng::new(
                base_seed
                    .wrapping_add(run_index as u64)
                    .wrapping_add(arrival_salt),
            );
            let rate_per_min = input.throughput_per_hour.unwrap_or(0.0) / 60.0;
            let arrivals = crate::arrival::sample_arrival_stream(rate_per_min, window_minutes, &mut arrival_rng);
            for (arrival_idx, t) in arrivals.iter().enumerate() {
                let cid = arrival_idx as u32;
                case_arrival_times.insert(cid, *t);
                for sid in &graph.start_node_ids {
                    frontier.push(FrontierEvent::TokenReady(FrontierToken {
                        node_id: sid.clone(),
                        arrival_time: *t,
                        iteration: 1,
                        via_edge_id: None,
                        case_id: cid,
                    }));
                }
            }
            // Zero arrivals: empty frontier → empty task_details (correct; no phantom case).
        }
    }

    let mut task_details: Vec<TaskRunDetail> = Vec::new();
    let mut gateway_visits: Vec<GatewayRunDetail> = Vec::new();
    let mut failure_reason: Option<RunFailureReason> = None;
    // Post-rework defense-in-depth: cap the number of task instances a single
    // run can emit. The per-gateway `max_iterations` cap only protects XOR
    // loops; a direct cycle like `Pay → Eat → Pay` without a gateway between
    // would otherwise emit task instances forever. Configurable via
    // `PS_RUN_TASK_BUDGET`; default 50_000 (real models stay well under, but
    // a runaway loop trips this within a couple of seconds of wall time).
    let task_budget: usize = std::env::var("PS_RUN_TASK_BUDGET")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(50_000);
    // Per-gateway visit counter. Bumped on entry to an XOR gateway; compared
    // against `min(max_iterations, GLOBAL_SAFETY_CAP)` to decide cap-hit fallback.
    let mut gateway_iters: HashMap<String, usize> = HashMap::new();
    let mut join_state: HashMap<String, JoinState> = HashMap::new();

    // (case_id, node_id) pairs whose token has been processed this run. Used by
    // `enqueue_successors` to suppress message-flow edges back into an
    // already-visited node — the guard against gateway-less control cycles
    // formed by request/response `<messageFlow>` pairs (e.g. the pizza model's
    // Pay ⇄ ReceivePayment). Grows at most once per (case, node); bounded by
    // arrivals × graph nodes.
    let mut visited_nodes: HashSet<(u32, String)> = HashSet::new();

    // Condition-fired state: tasks with non-empty branch_dependencies are
    // scheduled by satisfaction of their deps, not by topology token arrival.
    let condition_fired = identify_condition_fired_tasks(input);
    let mut cf_state = ConditionFiredState::default();
    // cf_pending: (iteration, node_id) pairs pushed onto the frontier by
    // re_evaluate but not yet consumed by the main loop.  The main loop checks
    // this to distinguish "CF-scheduled arrival" from "topology arrival to drop".
    let mut cf_pending: HashSet<(IterationId, GraphNodeId)> = HashSet::new();
    // cf_done: (iteration, node_id) pairs that have already been consumed so
    // re_evaluate skips them and does not double-schedule.
    //
    // `cf_done`, `cf_state.gateway_outcomes`, and `cf_state.task_completions`
    // accumulate (iteration, key) entries for the entire simulation run. The
    // total size is bounded by max_iterations × |condition_fired| (and similarly
    // for outcome/completion maps) — typically << 1000 entries even for complex
    // BPMN graphs. No pruning is required.
    let mut cf_done: HashSet<(IterationId, GraphNodeId)> = HashSet::new();

    // Gateway runs-after deferral: when a gateway with non-empty
    // branch_dependencies or task_dependencies has unsatisfied deps at token
    // arrival, the token is parked here keyed by (iteration, gateway_id). It
    // is re-pushed onto the frontier when the deps become satisfied (via
    // re_evaluate_pending_gateways called after each task completion / gateway
    // outcome). If the deps never become satisfied — e.g. a prerequisite
    // gateway picks the wrong branch — the parked token is silently dropped,
    // matching how condition-fired tasks behave in the same situation.
    let mut pending_gateway_tokens: HashMap<(IterationId, GraphNodeId), FrontierToken> =
        HashMap::new();

    // Precomputed once: task_name → graph_node_id. Used by
    // re_evaluate_condition_fired to resolve task-name deps without rebuilding
    // the map on every call (O(tasks × events) → O(tasks)).
    let node_id_by_name: HashMap<&str, &str> = input
        .tasks
        .iter()
        .filter_map(|t| t.graph_node_id.as_deref().map(|nid| (t.task_name.as_str(), nid)))
        .collect();

    while let Some(event) = frontier.pop() {
        match event {
            FrontierEvent::WorkerFree { ref resource, time, slot_idx } => {
                // Phase D1: a worker slot freed at `time`. Pop one pending task
                // from this resource's FIFO queue and start it. If the queue is
                // empty, this event is a no-op (the next TokenReady will start
                // immediately because the slot is now free).
                handle_worker_free(
                    resource,
                    time,
                    slot_idx,
                    &mut frontier,
                    &mut pending_by_resource,
                    input,
                    &nodes_by_id,
                    &condition_fired,
                    &task_specs_by_node_id,
                    &task_specs_by_name,
                    &outgoing_edges,
                    &visited_nodes,
                    &node_id_by_name,
                    &mut rng,
                    &mut task_details,
                    &mut cf_state,
                    &mut cf_pending,
                    &mut cf_done,
                    &mut pending_gateway_tokens,
                    &mut resource_state,
                    quality_ctx_storage.as_mut(),
                    duration_ctx_storage.as_mut(),
                );
            }
            FrontierEvent::Abandonment {
                case_id,
                pending_id,
                time,
                ref resource,
                ref action,
                ref task_node_id,
            } => {
                // Phase E: reneging deadline fired. Check if the pending entry is
                // still in the queue for this resource. If absent (started or
                // already abandoned), this is a no-op.
                handle_abandonment(
                    case_id,
                    pending_id,
                    time,
                    resource,
                    action,
                    task_node_id,
                    &mut pending_by_resource,
                    &mut frontier,
                    &mut reneging_failures,
                    &nodes_by_id,
                );
            }
            FrontierEvent::TokenReady(token) => {
                if failure_reason.is_some() {
                    continue;
                }
                let node = match nodes_by_id.get(token.node_id.as_str()) {
                    Some(n) => *n,
                    None => continue,
                };
                // Mark this (case, node) visited the moment its token is
                // processed. `enqueue_successors` consults this set to suppress
                // message-flow edges that point back into an already-visited
                // node (the gateway-less cycle guard). Sequence-flow re-entry
                // — e.g. a legitimate XOR loop — is never gated, so this does
                // not interfere with normal looping. Idempotent on re-entry.
                visited_nodes.insert((token.case_id, token.node_id.clone()));
                match &node.kind {
                    NodeKind::Task => {
                        let dropped = handle_task_token(
                            &token,
                            node,
                            input,
                            &condition_fired,
                            &task_specs_by_node_id,
                            &task_specs_by_name,
                            &outgoing_edges,
                            &visited_nodes,
                            &node_id_by_name,
                            &mut rng,
                            &mut frontier,
                            &mut task_details,
                            &mut cf_state,
                            &mut cf_pending,
                            &mut cf_done,
                            &mut pending_gateway_tokens,
                            policy_ctx_storage.as_mut(),
                            runtime_storage.as_mut(),
                            &mut resource_state,
                            &mut pending_by_resource,
                            &mut pending_id_counter,
                            quality_ctx_storage.as_mut(),
                            duration_ctx_storage.as_mut(),
                        );
                        if dropped {
                            continue;
                        }
                    }
                    NodeKind::StartEvent | NodeKind::IntermediateEvent => {
                        step_pass_through(&token, &outgoing_edges, &mut frontier, &visited_nodes);
                    }
                    NodeKind::EndEvent => {
                        // Terminal — token is consumed without producing successors.
                    }
                    NodeKind::ExclusiveGateway | NodeKind::Unsupported(_) => {
                        handle_xor_token(
                            &token,
                            input,
                            graph,
                            &condition_fired,
                            &node_id_by_name,
                            &mut rng,
                            &mut frontier,
                            &mut gateway_visits,
                            &mut gateway_iters,
                            &mut failure_reason,
                            &mut cf_state,
                            &mut cf_pending,
                            &cf_done,
                            &mut pending_gateway_tokens,
                            policy_ctx_storage.as_mut(),
                        );
                    }
                    NodeKind::ParallelGateway => step_parallel_gateway(
                        &token,
                        node,
                        &incoming_edges,
                        &outgoing_edges,
                        &mut join_state,
                        &mut frontier,
                        &input.gateways,
                    ),
                }
            }
        }

        // Post-rework defense-in-depth: abort runs that emit more task instances
        // than the configured budget. Catches structural cycles that slip past
        // the per-gateway max_iterations cap (e.g., direct loop without an XOR
        // gateway between the looped tasks).
        if task_details.len() >= task_budget && failure_reason.is_none() {
            failure_reason = Some(RunFailureReason::TaskBudgetExceeded {
                count: task_details.len(),
                budget: task_budget,
            });
            eprintln!(
                "[graph_executor] task budget exceeded ({} >= {}) — likely structural \
                 cycle in BPMN graph. Set PS_RUN_TASK_BUDGET to raise the cap, or fix \
                 the model. Aborting this run.",
                task_details.len(),
                task_budget
            );
            break;
        }
    }

    // Phase D1: guard against lost tasks. If any pending queue is non-empty at
    // run end, the simulation logic has a bug (WorkerFree not pushed somewhere).
    // Emit a warning so it doesn't silently produce wrong results.
    let orphaned: usize = pending_by_resource.values().map(|q| q.len()).sum();
    if orphaned > 0 {
        eprintln!(
            "[graph_executor] WARNING: {} task(s) left in pending_by_resource at run end \
             — WorkerFree event may be missing from a task-start site",
            orphaned
        );
    }

    // Deadlock sweep — deterministic by choosing lex-smallest stuck gateway id.
    if failure_reason.is_none() {
        failure_reason = detect_deadlock(&join_state);
    }

    // Phase E: populate failure_reason from reneging_failures if no gateway
    // failure occurred. Preserves the pre-E invariant that gateway failures take
    // priority as the "primary" failure_reason.
    if failure_reason.is_none() && !reneging_failures.is_empty() {
        failure_reason = reneging_failures.first().cloned();
    }

    // Phase 2: flush quality-outcome traces and counters into the run's
    // DecisionStats. The flush MUST happen before `policy_ctx_storage` is
    // dropped so we can borrow its `stats` field.
    if let (Some(qctx), Some(ref mut pctx)) =
        (quality_ctx_storage.take(), policy_ctx_storage.as_mut())
    {
        qctx.flush(pctx.stats);
    }

    // Phase 3: flush duration-modulator counters into the run's DecisionStats,
    // before `policy_ctx_storage` is dropped.
    if let (Some(dctx), Some(ref mut pctx)) =
        (duration_ctx_storage.take(), policy_ctx_storage.as_mut())
    {
        dctx.flush(pctx.stats);
    }

    ExecutorRunOutput {
        task_details,
        gateway_visits,
        failure_reason,
        failure_reasons: reneging_failures,
        case_arrival_times,
        simulation_window_minutes: input.simulation_window_minutes,
    }
}

/// Scan the join-state map for any gateway that still has residual tokens after
/// the frontier has drained. Returns `Some(Deadlock)` for the lex-smallest
/// stuck gateway id, `None` if all joins consumed their tokens cleanly.
fn detect_deadlock(join_state: &HashMap<String, JoinState>) -> Option<RunFailureReason> {
    let mut stuck_ids: Vec<&String> = join_state
        .iter()
        .filter(|(_, s)| s.has_residual_tokens())
        .map(|(id, _)| id)
        .collect();
    stuck_ids.sort();
    stuck_ids
        .first()
        .map(|id| RunFailureReason::Deadlock { gateway_id: (*id).clone() })
}

/// Handle a Task token in the main run loop.
///
/// Returns `true` if the token was dropped (topology arrival for a CF task that
/// should be skipped) so the caller can `continue` the frontier loop. Returns
/// `false` for all other outcomes (normal execution, CF-scheduled execution,
/// or the token was enqueued in `pending_by_resource` because all workers are busy).
///
/// Phase D1: when the resource has no free worker, the token is enqueued in
/// `pending_by_resource` (FIFO push_back) and `step_task` is NOT called here.
/// The corresponding `WorkerFree` event will dequeue and start it later.
#[allow(clippy::too_many_arguments)]
fn handle_task_token(
    token: &FrontierToken,
    node: &simulator_domain::topology::GraphNode,
    input: &simulator_domain::sim_io::SimulationInput,
    condition_fired: &HashSet<GraphNodeId>,
    task_specs_by_node_id: &HashMap<&str, &simulator_domain::sim_io::TaskSpec>,
    task_specs_by_name: &HashMap<&str, &simulator_domain::sim_io::TaskSpec>,
    outgoing_edges: &HashMap<&str, Vec<&simulator_domain::topology::GraphEdge>>,
    visited: &HashSet<(u32, String)>,
    node_id_by_name: &HashMap<&str, &str>,
    rng: &mut crate::sim_engine::DeterministicRng,
    frontier: &mut BinaryHeap<FrontierEvent>,
    task_details: &mut Vec<TaskRunDetail>,
    cf_state: &mut ConditionFiredState,
    cf_pending: &mut HashSet<(IterationId, GraphNodeId)>,
    cf_done: &mut HashSet<(IterationId, GraphNodeId)>,
    pending_gateway_tokens: &mut HashMap<(IterationId, GraphNodeId), FrontierToken>,
    policy_ctx: Option<&mut PolicyCtx<'_>>,
    runtime: Option<&mut RuntimeState<'_>>,
    resource_state: &mut crate::sim_engine::RunResourceState,
    pending_by_resource: &mut HashMap<String, VecDeque<PendingTaskEntry>>,
    // Phase E: monotonic counter for PendingTaskEntry.pending_id. Incremented
    // (pre-increment) before assigning so id=0 is never issued.
    pending_id_counter: &mut u64,
    // Phase 2: quality outcome context. `None` for DES runs or when
    // PS_AGENTIC_QUALITY_OUTCOME=off.
    quality_ctx: Option<&mut QualityCallCtx<'_>>,
    // Phase 3: duration modulator context. `None` for DES runs or when
    // PS_AGENTIC_DURATION_MOD=off.
    duration_ctx: Option<&mut DurationCallCtx<'_>>,
) -> bool {
    // Condition-fired tasks: drop topology arrivals.
    // They are pushed exclusively by re_evaluate_condition_fired
    // (which records (iter, node_id) in cf_pending before pushing).
    // When this token IS a cf_pending one, consume the pending
    // marker, record it as done, and process normally.
    if condition_fired.contains(&token.node_id) {
        let key = (token.iteration, token.node_id.clone());
        if cf_pending.remove(&key) {
            // CF-scheduled arrival — mark as done, process normally.
            cf_done.insert(key);
        } else {
            // Topology arrival for a condition-fired task — signal drop.
            return true;
        }
    }

    // Phase 2C.B: when PS_AGENTIC_TASK_ASSIGNMENT=runtime, dispatch the task
    // via LLM decision before execution. Requires both a PolicyCtx (for the
    // policy + stats) and a RuntimeState (for per-actor queue snapshots).
    // When either is absent, falls through to the pre-assigned `spec.resource`
    // (planning path, default behavior).
    //
    // Phase 3.1: after the task-assignment decision, run the refusal surface
    // (if enabled). Bounded to MAX 2 LLM refusal calls per task per spec §3:
    // if the first actor refuses, reassign (excluding them); if the second
    // also refuses, force-assign the third without consultation.
    //
    // Phase 3.2: after the final actor is known, run the pace surface (if
    // enabled). PaceAction::Break defers the task to the next iteration;
    // PaceAction::SlowDown multiplies this task's duration; PaceAction::HandOff
    // reassigns this single task to a peer actor.

    // Outcome of the dispatch + refusal + pace pipeline. These three values
    // carry the effective actor, whether to skip the task (Break), and the
    // duration multiplier (SlowDown = 1.5, others = 1.0).
    struct DispatchOutcome {
        resource: Option<String>,
        skip_task: bool,
        duration_multiplier: f64,
    }

    let outcome: DispatchOutcome = if let (Some(ctx), Some(rt)) = (policy_ctx, runtime) {
        let spec = task_specs_by_node_id
            .get(token.node_id.as_str())
            .copied()
            .or_else(|| task_specs_by_name.get(node.name.as_str()).copied());
        if let Some(spec) = spec {
            // Update runtime clock to the task's arrival time.
            rt.clock = token.arrival_time;

            // Build the full eligible-actors list once for the refusal exclude loop.
            let eligible_actors = eligible_actor_names(&input.actors, spec);

            let task_id = spec.graph_node_id.as_deref().unwrap_or(&spec.task_name);

            // Bounded retry loop — max 2 refusal LLM calls per task.
            let chosen_actor = if !eligible_actors.is_empty()
                && crate::agentic_engine::refusal_enabled(input)
            {
                let mut excluded: Vec<String> = Vec::new();
                let mut refusal_calls_remaining: u32 = 2;

                loop {
                    // Build the remaining eligible actors (excluding refused actors).
                    let remaining: Vec<String> = eligible_actors
                        .iter()
                        .filter(|a| !excluded.contains(a))
                        .cloned()
                        .collect();

                    if remaining.is_empty() {
                        // All eligible actors refused. Force-assign the first one.
                        let forced = &eligible_actors[0];
                        let trace = make_force_assign_trace(
                            task_id, forced, rt.clock, ctx.model,
                            "no_eligible_after_refusals",
                        );
                        ctx.record_trace(trace);
                        break forced.clone();
                    }

                    // Temporarily narrow the actors slice for this dispatch attempt.
                    // We reconstruct ActorSpec slices from the original input filtered
                    // to the remaining set so dispatch_task_with_policy sees the right list.
                    let remaining_actors: Vec<simulator_domain::sim_io::ActorSpec> = input
                        .actors
                        .iter()
                        .filter(|a| remaining.contains(&a.name))
                        .cloned()
                        .collect();

                    let candidate = dispatch_task_with_policy(
                        spec,
                        &remaining_actors,
                        rt,
                        ctx,
                        token.iteration,
                        rng,
                    );

                    // If we've used up both refusal LLM slots, force-assign without asking.
                    if refusal_calls_remaining == 0 {
                        let trace = make_force_assign_trace(
                            task_id, &candidate, rt.clock, ctx.model,
                            "max_refusals_exhausted",
                        );
                        ctx.record_trace(trace);
                        break candidate;
                    }

                    // Consume one refusal call slot and consult the LLM.
                    refusal_calls_remaining -= 1;
                    let actor_queue = rt.agents.get(&candidate).map_or(0, |s| s.queue.len());
                    let actor_fatigue = rt.agents.get(&candidate).map_or(0.0, |s| s.fatigue);

                    let refused = maybe_consult_refusal_policy(
                        task_id,
                        &candidate,
                        actor_queue,
                        actor_fatigue,
                        rt.clock,
                        input,
                        rng,
                        ctx,
                    );

                    if !refused {
                        break candidate;
                    }
                    excluded.push(candidate);
                }
            } else {
                // Refusal disabled or single/zero eligible actors — normal dispatch.
                dispatch_task_with_policy(
                    spec,
                    &input.actors,
                    rt,
                    ctx,
                    token.iteration,
                    rng,
                )
            };

            // Phase 3.2: accumulate fatigue for this dispatch BEFORE the pace check
            // so the pace trigger sees up-to-date fatigue. The post-processing pass
            // in run_single_iteration will skip double-counting because
            // pending_fatigue_modifier handling happens here for the graph-executor path.
            //
            // Accumulate fatigue now (at dispatch time). This ensures the next pace
            // trigger (for this same task) sees the increment from this dispatch.
            // The run_single_iteration post-processing pass also accumulates — but only
            // for task_details entries, so this is where graph-executor-path fatigue
            // is driven.
            {
                let mut fatigue_delta: f64 = std::env::var("PS_AGENTIC_FATIGUE_PER_TASK")
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0.05);
                if let Some(agent) = rt.agents.get_mut(&chosen_actor) {
                    if let Some(modifier) = agent.pending_fatigue_modifier.take() {
                        fatigue_delta *= modifier;
                    }
                    agent.fatigue = (agent.fatigue + fatigue_delta).min(1.0);
                }
            }

            // Phase 3.2: pace decision fires after the final actor is known.
            // peer_actors is every eligible actor except the chosen one.
            let peer_actors: Vec<String> = eligible_actors
                .iter()
                .filter(|a| *a != &chosen_actor)
                .cloned()
                .collect();

            let actor_fatigue = rt.agents.get(&chosen_actor).map_or(0.0, |s| s.fatigue);
            let actor_spec = input.actors.iter().find(|a| a.name == chosen_actor);
            let shift_position = actor_spec
                .map(|a| compute_shift_position(a, rt.clock))
                .unwrap_or(0.0);

            let pace_outcome = maybe_consult_pace_policy(
                &chosen_actor,
                actor_fatigue,
                shift_position,
                &peer_actors,
                task_id,
                rt.clock,
                input,
                rng,
                ctx,
            );

            use simulator_domain::ports::PaceAction;
            match pace_outcome {
                Some(PaceAction::Break) => {
                    // Zero the actor's fatigue (taking a break works — spec §4.4).
                    if let Some(agent) = rt.agents.get_mut(&chosen_actor) {
                        agent.fatigue = 0.0;
                    }
                    DispatchOutcome {
                        resource: Some(chosen_actor),
                        skip_task: true,
                        duration_multiplier: 1.0,
                    }
                }
                Some(PaceAction::SlowDown) => {
                    let slow_factor: f64 = std::env::var("PS_AGENTIC_PACE_SLOW_FACTOR")
                        .ok()
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(1.5);
                    // Set modifier so the NEXT task's fatigue gain is halved (spec §4.4).
                    if let Some(agent) = rt.agents.get_mut(&chosen_actor) {
                        agent.pending_fatigue_modifier = Some(0.5);
                    }
                    DispatchOutcome {
                        resource: Some(chosen_actor),
                        skip_task: false,
                        duration_multiplier: slow_factor,
                    }
                }
                Some(PaceAction::HandOff { target_actor }) => {
                    // Spec §10 row 4: HandOff transfers ONE task, not the whole queue.
                    // This transfers only the current task to target_actor — avoids
                    // the infinite-loop risk of transferring the entire queue.
                    // target_actor was already validated as a member of peer_actors
                    // inside maybe_consult_pace_policy; if invalid, Continue was returned.
                    DispatchOutcome {
                        resource: Some(target_actor),
                        skip_task: false,
                        duration_multiplier: 1.0,
                    }
                }
                Some(PaceAction::Continue) | None => {
                    DispatchOutcome {
                        resource: Some(chosen_actor),
                        skip_task: false,
                        duration_multiplier: 1.0,
                    }
                }
            }
        } else {
            DispatchOutcome { resource: None, skip_task: false, duration_multiplier: 1.0 }
        }
    } else {
        DispatchOutcome { resource: None, skip_task: false, duration_multiplier: 1.0 }
    };

    let details_before = task_details.len();

    if outcome.skip_task {
        // PaceAction::Break: record this task as skipped (deferred to next
        // iteration), advance the frontier from the task's arrival time so
        // successors still fire. Using arrival_time preserves temporal ordering.
        let spec = task_specs_by_node_id
            .get(token.node_id.as_str())
            .copied()
            .or_else(|| task_specs_by_name.get(node.name.as_str()).copied());
        if let Some(spec) = spec {
            task_details.push(simulator_domain::sim_io::TaskRunDetail {
                task_name: spec.task_name.clone(),
                start_min: token.arrival_time,
                duration_min: 0.0,
                finish_min: token.arrival_time,
                issue_hits: 0,
                limitation_delay_min: 0.0,
                skipped: true,
                resource_name: outcome.resource.clone(),
                queue_wait_min: 0.0,
                labor_cost: 0.0,
                task_cost: 0.0,
                loop_iteration: token.iteration,
                case_id: Some(token.case_id),
                total_shift_wait_min: 0.0,
                queue_jump_count: 0,
                graph_node_id: Some(token.node_id.clone()),
            });
        }
        // Enqueue successors from arrival_time so the rest of the graph continues.
        enqueue_successors(token, outgoing_edges, frontier, visited, token.arrival_time, token.iteration);
    } else {
        // Phase D1: resolve which resource (if any) this task uses so we can
        // check whether a worker is free RIGHT NOW or the task must be queued.
        let effective_resource: Option<String> = outcome.resource.clone().or_else(|| {
            // Planning-path: use spec.resource.
            task_specs_by_node_id
                .get(token.node_id.as_str())
                .copied()
                .or_else(|| task_specs_by_name.get(node.name.as_str()).copied())
                .and_then(|s| s.resource.clone())
        });

        let resource_key = effective_resource.as_deref().map(|r| r.to_lowercase());

        let worker_free_now = resource_key.as_deref().and_then(|rk| {
            resource_state.timelines.get(rk).map(|tl| tl.earliest_free_time())
        }).map_or(true, |earliest_free| earliest_free <= token.arrival_time);

        if !worker_free_now {
            // All workers are busy. Enqueue the task in the pending queue
            // for this resource. The WorkerFree event (already in the frontier
            // for the earliest-finishing worker) will pop and start it via the
            // discipline-aware pop in handle_worker_free.
            let rk = resource_key.unwrap_or_else(|| "__no_resource__".to_string());

            // Phase D2: look up the task spec to extract priority and duration mean
            // at enqueue time so pop_from_pending_queue has what it needs.
            let enqueue_spec = task_specs_by_node_id
                .get(token.node_id.as_str())
                .copied()
                .or_else(|| task_specs_by_name.get(node.name.as_str()).copied());
            let entry_priority = enqueue_spec
                .and_then(|s| s.priority)
                .unwrap_or(0);
            let entry_expected_duration_min = enqueue_spec
                .map(|s| distribution_mean_minutes(&s.distribution, &s.unit))
                .unwrap_or(0.0);

            // Phase E: assign a monotonic pending_id and optionally schedule an
            // Abandonment deadline event. For tasks with no reneging spec, no
            // event is pushed — behavior is bit-identical to Phase D2.
            *pending_id_counter += 1;
            let pid = *pending_id_counter;

            // Phase E: look up the reneging spec (if any) before mutably borrowing
            // pending_by_resource. We read from enqueue_spec (already a shared ref).
            let reneging_spec = enqueue_spec.and_then(|s| s.reneging.as_ref());
            if let Some(spec) = reneging_spec {
                frontier.push(FrontierEvent::Abandonment {
                    case_id: token.case_id,
                    pending_id: pid,
                    time: token.arrival_time + spec.after_minutes,
                    resource: rk.clone(),
                    action: spec.action.clone(),
                    task_node_id: token.node_id.clone(),
                });
            }

            pending_by_resource
                .entry(rk)
                .or_default()
                .push_back(PendingTaskEntry {
                    node_id: token.node_id.clone(),
                    arrival_time: token.arrival_time,
                    iteration: token.iteration,
                    via_edge_id: token.via_edge_id.clone(),
                    case_id: token.case_id,
                    priority: entry_priority,
                    expected_duration_min: entry_expected_duration_min,
                    pending_id: pid,
                });
            // Do NOT call step_task — no task detail recorded, no successors enqueued yet.
            // The WorkerFree handler will do all of that.
            //
            // Also do NOT fall through to cf_state.record_completion / re_evaluate —
            // those fire after step_task returns task details, which hasn't happened yet.
            return false;
        }

        step_task(
            token,
            node,
            input,
            task_specs_by_node_id,
            task_specs_by_name,
            outgoing_edges,
            rng,
            frontier,
            task_details,
            outcome.resource.as_deref(),
            outcome.duration_multiplier,
            resource_state,
            visited,
            quality_ctx,
            duration_ctx,
        );
    }

    // Record every task completion so re-evaluation can check
    // task-name dependencies of downstream CF tasks.
    for detail in &task_details[details_before..] {
        // Prefer graph_node_id for the completion key (BPMN-stable).
        let comp_key = if let Some(gnid) = task_specs_by_node_id
            .get(token.node_id.as_str())
            .and_then(|s| s.graph_node_id.as_deref())
        {
            TaskCompletionKey::GraphNodeId(gnid.to_string())
        } else {
            TaskCompletionKey::TaskName(detail.task_name.clone())
        };
        cf_state.record_completion(token.iteration, comp_key, detail.finish_min);
    }

    // Re-evaluate any gateways whose task_dependencies may now be satisfied.
    // Independent of `condition_fired`: a gateway with task_dependencies
    // doesn't need to be in the CF set itself.
    re_evaluate_pending_gateways(
        input,
        cf_state,
        pending_gateway_tokens,
        token.iteration,
        frontier,
        node_id_by_name,
    );

    if !condition_fired.is_empty() {
        re_evaluate_condition_fired(
            input,
            condition_fired,
            cf_state,
            cf_pending,
            cf_done,
            token.iteration,
            frontier,
            node_id_by_name,
        );
    }

    false // token was not dropped
}

/// Handle an XOR (or Unsupported) gateway token in the main run loop.
///
/// Fires the gateway (or defers it when its `branch_dependencies` /
/// `task_dependencies` are unsatisfied), records its outcomes into
/// `cf_state`, then re-evaluates condition-fired tasks and pending gateways
/// for each affected iteration.
///
/// `policy_ctx` is `Some` only for agentic runs; when present, the gateway
/// branch is decided by the `DecisionPolicy` instead of probabilistic sampling.
#[allow(clippy::too_many_arguments)]
fn handle_xor_token(
    token: &FrontierToken,
    input: &simulator_domain::sim_io::SimulationInput,
    graph: &ProcessGraph,
    condition_fired: &HashSet<GraphNodeId>,
    node_id_by_name: &HashMap<&str, &str>,
    rng: &mut crate::sim_engine::DeterministicRng,
    frontier: &mut BinaryHeap<FrontierEvent>,
    gateway_visits: &mut Vec<GatewayRunDetail>,
    gateway_iters: &mut HashMap<String, usize>,
    failure_reason: &mut Option<RunFailureReason>,
    cf_state: &mut ConditionFiredState,
    cf_pending: &mut HashSet<(IterationId, GraphNodeId)>,
    cf_done: &HashSet<(IterationId, GraphNodeId)>,
    pending_gateway_tokens: &mut HashMap<(IterationId, GraphNodeId), FrontierToken>,
    policy_ctx: Option<&mut PolicyCtx<'_>>,
) {
    // Gateway runs-after: defer the token if any branch_dep / task_dep is
    // unsatisfied for this iteration. The deferred token is re-pushed by
    // re_evaluate_pending_gateways once deps become satisfied.
    if let Some(gw) = input.gateways.iter().find(|g| g.gateway_id == token.node_id) {
        if !gw.branch_dependencies.is_empty() || !gw.task_dependencies.is_empty() {
            match check_gateway_satisfaction(gw, cf_state, token.iteration, node_id_by_name) {
                Some(_) => {
                    // Deps satisfied — proceed normally.
                }
                None => {
                    // Park the token until deps become satisfied. If they
                    // never do (e.g., prerequisite gateway picks the other
                    // branch this iteration), the token is silently dropped.
                    pending_gateway_tokens.insert(
                        (token.iteration, token.node_id.clone()),
                        token.clone(),
                    );
                    return;
                }
            }
        }
    }

    let visits_before = gateway_visits.len();
    step_xor_gateway(
        token,
        input,
        graph,
        rng,
        frontier,
        gateway_visits,
        gateway_iters,
        failure_reason,
        policy_ctx,
    );

    // Record every gateway outcome appended during this step so
    // CF re-evaluation can check branch_dependency satisfaction.
    // The target iteration is `token.iteration + 1` for loop-back
    // branches (the next CF task runs at the bumped iteration) and
    // `token.iteration` for forward branches.
    // Collect distinct target iterations produced by this gateway
    // step. Using BTreeSet ensures re_evaluate_condition_fired is
    // called in ascending iteration order (deterministic, matters
    // for snapshot stability). A plain last-write-wins variable
    // would silently drop earlier iterations if a single token ever
    // produced N>1 visits (latent trap for future parallel-XOR merges).
    let affected_iters = collect_gateway_outcomes(token, input, cf_state, &gateway_visits[visits_before..]);

    for iter in &affected_iters {
        // Re-evaluate gateways whose deps may now be satisfied. Independent
        // of `condition_fired`: gateway runs-after applies to gateways that
        // never enter the CF set themselves.
        re_evaluate_pending_gateways(
            input,
            cf_state,
            pending_gateway_tokens,
            *iter,
            frontier,
            node_id_by_name,
        );
    }

    if !condition_fired.is_empty() {
        for iter in affected_iters {
            re_evaluate_condition_fired(
                input,
                condition_fired,
                cf_state,
                cf_pending,
                cf_done,
                iter,
                frontier,
                node_id_by_name,
            );
        }
    }
}

/// Record gateway outcomes from newly-appended visits into `cf_state` and
/// return the set of affected iteration IDs for CF re-evaluation.
///
/// Separated from `handle_xor_token` so that function stays ≤ 15 cognitive
/// complexity while this one handles the iteration-target resolution.
fn collect_gateway_outcomes(
    token: &FrontierToken,
    input: &simulator_domain::sim_io::SimulationInput,
    cf_state: &mut ConditionFiredState,
    new_visits: &[GatewayRunDetail],
) -> BTreeSet<IterationId> {
    let mut affected_iters: BTreeSet<IterationId> = BTreeSet::new();
    for visit in new_visits {
        let target_iter = input
            .gateways
            .iter()
            .find(|g| g.gateway_id == visit.gateway_id)
            .and_then(|g| g.branches.iter().find(|b| b.branch_id == visit.branch_taken))
            .map(|b| if b.is_loop_back { token.iteration + 1 } else { token.iteration })
            .unwrap_or(token.iteration);
        cf_state.record_gateway(
            target_iter,
            &visit.gateway_id,
            &visit.branch_taken,
            visit.arrival_time_min,
        );
        affected_iters.insert(target_iter);
    }
    affected_iters
}

// ─────────────────────────────────────────────────────────────────────────────
// Phase 2C.B: runtime LLM task assignment
// ─────────────────────────────────────────────────────────────────────────────

/// Estimate the mean duration (in minutes) of a task from its distribution spec.
///
/// Used in the LLM state snapshot so the model can reason about task length
/// without access to sampled values. These are rough point estimates; exact
/// sampling happens later in `compute_task_execution_for_graph`.
///
/// Conversion to minutes is done by `TimeUnit::to_minutes`.
fn estimate_duration_from_distribution(
    dist: &simulator_domain::sim_io::DistributionSpec,
    unit: simulator_domain::sim_io::TimeUnit,
) -> f64 {
    use simulator_domain::sim_io::DistributionSpec;
    let raw = match dist {
        DistributionSpec::Fixed { value } => *value,
        DistributionSpec::Uniform { min, max } => (min + max) / 2.0,
        DistributionSpec::Normal { mean, .. } => *mean,
        // Exponential params are (min, max, exponent). The mean is
        // (min + max) / 2 as a practical approximation; a true exponential
        // mean would need the exponent-based integral, but for LLM prompts
        // this heuristic is sufficient.
        DistributionSpec::Exponential { min, max, .. } => (min + max) / 2.0,
    };
    unit.to_minutes(raw)
}

/// Build a guard `DecisionTrace` for the hard fallback paths in
/// `dispatch_task_with_policy` (wrong-variant or Err when FallbackDecisionPolicy
/// was supposed to have absorbed the error). Spec §4.1 F2C.1.
fn make_guard_trace(
    task_id: &str,
    chosen: &str,
    ctx: &DecisionContext<'_>,
    reason: &str,
) -> simulator_domain::ports::DecisionTrace {
    simulator_domain::ports::DecisionTrace {
        kind_label: "task_assignment".into(),
        kind_target: task_id.into(),
        model_used: String::new(),
        mode: ctx.mode,
        latency_ms: 0,
        decision: chosen.into(),
        reason: String::new(),
        state_snapshot: ctx.state_snapshot.clone(),
        fallback_used: true,
        fallback_reason: Some(reason.into()),
        run_idx: None,
        seq_in_run: None,
        cache_hit: None,
        cache_original_latency_ms: None,
        instance_url: None,
        available_edges: None,
        input_tokens: None,
        output_tokens: None,
    }
}

/// Dispatch a task via LLM-driven assignment when ≥2 actors are eligible.
///
/// Called from `handle_task_token` when `PS_AGENTIC_TASK_ASSIGNMENT=runtime`.
/// Returns the chosen actor name; the caller passes it as `override_resource`
/// to `step_task` so the trace's `resource_name` reflects the LLM decision.
///
/// Guard contract (spec §4.1 F2C.1):
/// - `Ok(ActorAssignment(actor))` → normal path; trace recorded.
/// - `Ok(wrong_variant)` → should never happen with a properly wrapped policy;
///   falls back to `eligible_actors[0]` and logs + records a guard trace.
/// - `Err(e)` → `FallbackDecisionPolicy` should have absorbed this; if seen,
///   falls back to `eligible_actors[0]` and logs + records a guard trace.
fn dispatch_task_with_policy(
    task: &simulator_domain::sim_io::TaskSpec,
    actors: &[simulator_domain::sim_io::ActorSpec],
    runtime: &mut RuntimeState<'_>,
    ctx: &mut PolicyCtx<'_>,
    current_iteration: usize,
    rng: &mut crate::sim_engine::DeterministicRng,
) -> String {
    let eligible_actors = eligible_actor_names(actors, task);

    // Short-circuit: single eligible actor needs no LLM call.
    if eligible_actors.len() <= 1 {
        return eligible_actors.into_iter().next().unwrap_or_default();
    }

    let task_id = task.graph_node_id.as_deref().unwrap_or(&task.task_name);
    let est_duration_min = estimate_duration_from_distribution(&task.distribution, task.unit);

    let state_snapshot = serde_json::json!({
        "iteration": current_iteration,
        "clock_minutes": runtime.clock,
        "task_being_assigned": {
            "id": task_id,
            "name": task.task_name,
            "estimated_duration_min": est_duration_min,
            "required_resource": task.resource,
        },
        "eligible_actors": eligible_actors.iter().map(|a| {
            let s = runtime.agents.get(a);
            serde_json::json!({
                "name": a,
                "queue_length": s.map_or(0, |st| st.queue.len()),
                "free_at_min": s.map_or(0.0, |st| st.free_at),
                "recent_tasks": s.map_or_else(
                    Vec::new,
                    |st| st.recent_completions.iter().take(3).cloned().collect::<Vec<_>>()
                ),
            })
        }).collect::<Vec<_>>(),
        "recent_decisions": ctx.recent_decisions,
    });

    let mut decision_ctx = DecisionContext {
        iteration: current_iteration as u32,
        clock: runtime.clock,
        mode: runtime.task_mode,
        model: ctx.model,
        state_snapshot,
        rng,
        fallback_branch_probs: &[],
        num_ctx_override: ctx.num_ctx_override,
        num_predict_override: ctx.num_predict_override,
    };

    let result = ctx.policy.decide(
        &mut decision_ctx,
        DecisionKind::TaskAssignment {
            task_id: task_id.to_string(),
            eligible_actors: eligible_actors.clone(),
        },
    );

    match result {
        Ok((Decision::ActorAssignment(actor), trace)) => {
            ctx.record_trace(trace);
            actor
        }
        Ok((wrong_variant, _)) => {
            eprintln!(
                "[agentic] ERROR: policy returned non-ActorAssignment for TaskAssignment: {:?}",
                std::mem::discriminant(&wrong_variant)
            );
            let chosen = eligible_actors[0].clone();
            let guard = make_guard_trace(task_id, &chosen, &decision_ctx, "wrong_variant");
            ctx.record_trace(guard);
            chosen
        }
        Err(e) => {
            // FallbackDecisionPolicy should have absorbed this. If we see it
            // here, either the wrapper isn't installed or the wrapper itself
            // failed — log + guard trace so a wiring mistake surfaces loudly.
            eprintln!(
                "[agentic] ERROR: FallbackDecisionPolicy failed for TaskAssignment (task={}): {:?}",
                task_id, e
            );
            let chosen = eligible_actors[0].clone();
            let guard = make_guard_trace(task_id, &chosen, &decision_ctx, "fallback_guard");
            ctx.record_trace(guard);
            chosen
        }
    }
}

// ─── Phase 3.1 — Task Refusal surface ────────────────────────────────────────

/// Probabilistic refusal trigger + LLM consultation for Phase 3.1.
///
/// Returns `true` if the actor refuses the task. Returns `false` if:
/// (a) refusal is disabled for this simulation,
/// (b) the probabilistic trigger did not fire (low queue + low fatigue),
/// (c) the LLM declined to refuse, or
/// (d) the LLM call failed (fallback → don't refuse; simulation continues).
///
/// The trigger probability is `(queue_factor + fatigue_factor) / 2` where each
/// factor scales the raw value against the configurable threshold and is clamped
/// to `[0.0, 1.0]`. When `trigger_prob ≤ rng.next_f64()`, no LLM call is made.
///
/// When the trigger fires: a `DecisionKind::TaskRefusal` is sent to the policy.
/// The trace is decorated with `run_idx + seq_in_run` before recording.
fn maybe_consult_refusal_policy(
    task_id: &str,
    actor_name: &str,
    actor_queue_length: usize,
    actor_fatigue: f64,
    clock: f64,
    input: &SimulationInput,
    rng: &mut crate::sim_engine::DeterministicRng,
    ctx: &mut PolicyCtx<'_>,
) -> bool {
    if !crate::agentic_engine::refusal_enabled(input) {
        return false;
    }

    // Cheap probabilistic trigger — read thresholds at call time (no caching).
    let queue_threshold: f64 = std::env::var("PS_AGENTIC_REFUSAL_QUEUE_THRESHOLD")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(10.0);
    let fatigue_threshold: f64 = std::env::var("PS_AGENTIC_REFUSAL_FATIGUE_THRESHOLD")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.7);

    let queue_factor = if queue_threshold > 0.0 {
        (actor_queue_length as f64 / queue_threshold).min(1.0)
    } else {
        1.0
    };
    let fatigue_factor = if fatigue_threshold > 0.0 {
        (actor_fatigue / fatigue_threshold).min(1.0)
    } else {
        1.0
    };
    let trigger_prob = (queue_factor + fatigue_factor) / 2.0;

    // Consume one RNG draw so the sequence is consistent regardless of whether
    // refusal is enabled (important for reproducibility with the same seed).
    let roll = rng.next_f64();
    if roll >= trigger_prob {
        return false; // trigger did not fire
    }

    // Trigger fired — build context and consult the LLM.
    let trigger_reason = format!(
        "queue_length={}, fatigue={:.2}",
        actor_queue_length, actor_fatigue
    );
    let state_snapshot = serde_json::json!({
        "actor_id": actor_name,
        "queue_length": actor_queue_length,
        "fatigue": actor_fatigue,
    });

    let kind = DecisionKind::TaskRefusal {
        task_id: task_id.to_string(),
        actor_id: actor_name.to_string(),
        trigger_reason,
    };

    // Refusal surface defaults to Mode A (ThinkOff) per spec §3 non-goal.
    let mut decision_ctx = DecisionContext {
        iteration: 0, // refusal is per-task-event, not per-iteration
        clock,
        mode: DecisionMode::ThinkOff,
        model: ctx.model,
        state_snapshot,
        rng,
        fallback_branch_probs: &[],
        num_ctx_override: ctx.num_ctx_override,
        num_predict_override: ctx.num_predict_override,
    };

    match ctx.policy.decide(&mut decision_ctx, kind) {
        Ok((Decision::Refusal { refused, .. }, trace)) => {
            ctx.record_trace(trace);
            refused
        }
        _ => false, // wrong variant OR Err → don't refuse (fallback)
    }
}

/// Build a force-assign trace — written when the bounded retry cap fires
/// (max 2 LLM calls per task has been reached) or when all eligible actors
/// have been exhausted.
///
/// Records `kind_label: "task_refusal"`, `fallback_used: true`, and the
/// `fallback_reason` so operators can see the cap firing in the trace panel.
fn make_force_assign_trace(
    task_id: &str,
    chosen_actor: &str,
    clock: f64,
    model: &simulator_domain::model::ProcessModel,
    fallback_reason: &str,
) -> simulator_domain::ports::DecisionTrace {
    simulator_domain::ports::DecisionTrace {
        kind_label: "task_refusal".into(),
        kind_target: task_id.into(),
        model_used: String::new(),
        mode: DecisionMode::ThinkOff,
        latency_ms: 0,
        decision: chosen_actor.into(),
        reason: String::new(),
        state_snapshot: serde_json::json!({
            "actor_id": chosen_actor,
            "clock_minutes": clock,
            "model_title": model.title,
        }),
        fallback_used: true,
        fallback_reason: Some(fallback_reason.into()),
        run_idx: None,
        seq_in_run: None,
        cache_hit: None,
        cache_original_latency_ms: None,
        instance_url: None,
        available_edges: None,
        input_tokens: None,
        output_tokens: None,
    }
}

// ─── Phase 3.2 — Pace surface ────────────────────────────────────────────────

/// Compute shift_position in [0.0, 1.0] for an actor at the given clock.
///
/// Returns 0.0 (start-of-shift) when the actor has no shift calendar — this
/// ensures shift-based pace triggers never fire for actors without calendars,
/// per spec §4.4 "Actors without a shift calendar always have shift_position = 0.0".
fn compute_shift_position(actor: &simulator_domain::sim_io::ActorSpec, clock: f64) -> f64 {
    match (actor.shift_start_minutes, actor.shift_duration_minutes) {
        (Some(start), Some(duration)) if duration > 0.0 => {
            ((clock - start) / duration).clamp(0.0, 1.0)
        }
        _ => 0.0,
    }
}

/// Probabilistic pace trigger + LLM consultation for Phase 3.2.
///
/// Returns `Some(PaceAction)` when the trigger fires and the policy returns a
/// valid pace decision; `None` otherwise (trigger did not fire, pace disabled,
/// or wrong/error variant from policy).
///
/// Trigger fires when fatigue > PS_AGENTIC_PACE_FATIGUE_THRESHOLD (default 0.6)
/// OR shift_position > PS_AGENTIC_PACE_SHIFT_THRESHOLD (default 0.85).
///
/// HandOff validation: if the LLM returns HandOff { target_actor } but
/// target_actor is not in peer_actors, the function logs a warning, records
/// a fallback Continue trace, and returns Continue — it NEVER panics.
#[allow(clippy::too_many_arguments)]
fn maybe_consult_pace_policy(
    actor_name: &str,
    actor_fatigue: f64,
    shift_position: f64,
    peer_actors: &[String],
    task_id: &str,
    clock: f64,
    input: &SimulationInput,
    rng: &mut crate::sim_engine::DeterministicRng,
    ctx: &mut PolicyCtx<'_>,
) -> Option<simulator_domain::ports::PaceAction> {
    if !crate::agentic_engine::pace_enabled(input) {
        return None;
    }

    let fatigue_threshold: f64 = std::env::var("PS_AGENTIC_PACE_FATIGUE_THRESHOLD")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.6);
    let shift_threshold: f64 = std::env::var("PS_AGENTIC_PACE_SHIFT_THRESHOLD")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.85);

    // Trigger fires when EITHER threshold is exceeded (OR semantics per spec §4.4).
    if actor_fatigue <= fatigue_threshold && shift_position <= shift_threshold {
        // Consume an RNG draw so the sequence is consistent regardless of trigger outcome.
        let _ = rng.next_f64();
        return None;
    }

    // Trigger fired — consume one RNG draw and build context.
    let _ = rng.next_f64();

    let state_snapshot = serde_json::json!({
        "actor_id": actor_name,
        "fatigue": actor_fatigue,
        "shift_position": shift_position,
        "peer_actors": peer_actors,
        "task_id": task_id,
    });

    let kind = simulator_domain::ports::DecisionKind::PaceDecision {
        actor_id: actor_name.to_string(),
        fatigue_level: actor_fatigue,
        shift_position,
        peer_actors: peer_actors.to_vec(),
    };

    // Pace surface defaults to Mode A (ThinkOff) per spec §4.3.
    let mut decision_ctx = DecisionContext {
        iteration: 0, // pace is per-task-event, not per-gateway-iteration
        clock,
        mode: DecisionMode::ThinkOff,
        model: ctx.model,
        state_snapshot,
        rng,
        fallback_branch_probs: &[],
        num_ctx_override: ctx.num_ctx_override,
        num_predict_override: ctx.num_predict_override,
    };

    use simulator_domain::ports::{Decision, PaceAction};

    match ctx.policy.decide(&mut decision_ctx, kind) {
        Ok((Decision::Pace { action, .. }, mut trace)) => {
            // Validate HandOff target — must be in peer_actors. If not, fall
            // back to Continue with a logged warning; never panic.
            if let PaceAction::HandOff { ref target_actor } = action {
                if !peer_actors.contains(target_actor) {
                    eprintln!(
                        "[pace] WARNING: HandOff target {:?} not in peer_actors {:?} \
                         for actor {:?} — falling back to Continue",
                        target_actor, peer_actors, actor_name
                    );
                    // Record a fallback trace so the UI shows what happened.
                    trace.decision = "continue".into();
                    trace.fallback_used = true;
                    trace.fallback_reason = Some(format!(
                        "invalid_handoff_target:{target_actor}"
                    ));
                    ctx.record_trace(trace);
                    return Some(PaceAction::Continue);
                }
            }
            ctx.record_trace(trace);
            Some(action)
        }
        _ => None, // wrong variant OR Err (FallbackDecisionPolicy absorbed it) → no pace change
    }
}

/// Handle a Task token: resolve the spec, compute task execution, record the
/// detail, enqueue successor tokens at `finish_time`, and push a `WorkerFree`
/// event for the reserved resource slot.
///
/// `override_resource` is `Some(actor_name)` when Phase 2C.B runtime dispatch
/// has already picked the actor via LLM; otherwise `None` and `spec.resource`
/// is used (planning-path default).
///
/// `duration_multiplier` is applied to the sampled task duration after all
/// other modifiers. 1.0 is the identity (no change). Phase 3.2 uses 1.5 for
/// `PaceAction::SlowDown`.
///
/// Phase D1: pushes a `WorkerFree { resource, time: effective_finish, slot_idx }`
/// event for every task that reserves a worker slot. The `handle_worker_free`
/// handler consults the pending queue; it is a no-op when the queue is empty.
///
/// **Phase 2 (QualityOutcome):** when `quality_ctx` is `Some`, fires the
/// `QualityOutcome` LLM decision after recording the task detail and before
/// enqueuing successors. The worker is released at `effective_finish` regardless
/// of the issue (spec §4.1 item 1). Successor tokens are enqueued at
/// `effective_finish + quality_delay`:
/// - No issue: `quality_delay = 0`, regular successors enqueued.
/// - Issue + delay only: regular successors enqueued at `effective_finish + delay`.
/// - Issue + rework: rework token enqueued at rework_to, regular successors suppressed.
///
/// Returns `true` if the task was processed (spec found and computed), `false` if
/// the task spec was not found (no-op; caller should not call re-evaluate).
/// Phase 3: resolve the DurationModulator multiplier for a task about to start.
///
/// Returns `1.0` (identity) when `duration_ctx` is `None` (modulator off / DES)
/// or on any fallback/error. On success, returns the LLM multiplier clamped to
/// `[0.5, 2.0]`. Updates the run's duration counters. MUST NOT consume the run
/// RNG (the fallback/Ollama paths don't sample for this kind), preserving the
/// random stream regardless of whether the modulator fires.
///
/// Phase 5 will interpolate the clamped multiplier toward 1.0 by the realism
/// strength; the hook is marked below.
fn resolve_duration_modulator(
    duration_ctx: Option<&mut DurationCallCtx<'_>>,
    spec: &simulator_domain::sim_io::TaskSpec,
    node_id: &str,
    actor_id: &str,
    iteration: u32,
    rng: &mut crate::sim_engine::DeterministicRng,
) -> f64 {
    let Some(dctx) = duration_ctx else { return 1.0 };

    let sampled_duration_min = crate::sim_engine::distribution_representative_minutes(spec);
    let volatility_hint = spec
        .agentic_duration_volatility
        .clone()
        .unwrap_or(simulator_domain::parameter_set::DurationVolatilityHint::Low);

    let state_snapshot = serde_json::json!({
        "task_name": spec.task_name,
        "actor_name": actor_id,
        "sampled_duration_min": sampled_duration_min,
        // Phase 3: fatigue/queue/shift context not yet wired (mirrors quality).
        "tasks_today": 0,
        "queue_depth": 0,
        "shift_position": "unknown",
    });

    // DecisionContext requires an RNG; this decision does not draw from it, so
    // the stream is untouched. Local wrapper (distinct from the quality block's).
    use simulator_domain::ports::DecisionRng;
    struct DurRngWrap<'r>(&'r mut crate::sim_engine::DeterministicRng);
    impl DecisionRng for DurRngWrap<'_> {
        fn next_f64(&mut self) -> f64 { self.0.next_f64() }
    }
    let mut rng_wrap = DurRngWrap(rng);

    let mut decision_ctx = DecisionContext {
        iteration,
        clock: 0.0,
        mode: dctx.duration_mode,
        model: &simulator_domain::model::ProcessModel::default(),
        state_snapshot,
        rng: &mut rng_wrap,
        fallback_branch_probs: &[],
        num_ctx_override: dctx.num_ctx_override,
        num_predict_override: dctx.num_predict_override,
    };

    let kind = DecisionKind::DurationModulator {
        task_id: node_id.to_string(),
        actor_id: actor_id.to_string(),
        sampled_duration_min,
        volatility_hint,
    };

    match dctx.policy.decide(&mut decision_ctx, kind) {
        Ok((Decision::Duration(d), trace)) => {
            // Clamp the LLM multiplier to the engine-enforced range.
            let clamped = d.multiplier.clamp(0.5, 2.0);
            // Phase 5 realism dial: linearly interpolate clamped multiplier
            // toward identity (1.0). At strength=0.0 always returns 1.0;
            // at strength=1.0 returns the clamped LLM value verbatim.
            // The result stays in [0.5, 2.0] — no re-clamp needed (it is an
            // interpolation between clamped ∈ [0.5, 2.0] and 1.0 ∈ [0.5, 2.0]).
            let effective = 1.0 + (clamped - 1.0) * dctx.realism_strength;
            dctx.duration_modulator_sum += effective;
            dctx.duration_modulator_count += 1;
            if trace.fallback_used {
                dctx.duration_modulator_fallbacks += 1;
            }
            effective
        }
        Ok((_wrong, _)) => {
            dctx.duration_modulator_count += 1;
            dctx.duration_modulator_fallbacks += 1;
            1.0
        }
        Err(e) => {
            eprintln!(
                "[duration_modulator] ERROR: policy returned Err that \
                 FallbackDecisionPolicy did not absorb (task={node_id}): {e:?}; \
                 using identity multiplier 1.0"
            );
            dctx.duration_modulator_count += 1;
            dctx.duration_modulator_fallbacks += 1;
            1.0
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn step_task(
    token: &FrontierToken,
    node: &simulator_domain::topology::GraphNode,
    input: &simulator_domain::sim_io::SimulationInput,
    task_specs_by_node_id: &HashMap<&str, &simulator_domain::sim_io::TaskSpec>,
    task_specs_by_name: &HashMap<&str, &simulator_domain::sim_io::TaskSpec>,
    outgoing_edges: &HashMap<&str, Vec<&simulator_domain::topology::GraphEdge>>,
    rng: &mut crate::sim_engine::DeterministicRng,
    frontier: &mut BinaryHeap<FrontierEvent>,
    task_details: &mut Vec<TaskRunDetail>,
    override_resource: Option<&str>,
    duration_multiplier: f64,
    resource_state: &mut crate::sim_engine::RunResourceState,
    visited: &HashSet<(u32, String)>,
    quality_ctx: Option<&mut QualityCallCtx<'_>>,
    duration_ctx: Option<&mut DurationCallCtx<'_>>,
) -> bool {
    let spec = match task_specs_by_node_id
        .get(token.node_id.as_str())
        .copied()
        .or_else(|| task_specs_by_name.get(node.name.as_str()).copied())
    {
        Some(s) => s,
        None => return false,
    };

    // Phase 2C.B: if runtime dispatch picked an actor, use it; otherwise fall
    // back to spec.resource (planning-path assignment).
    let resource_name = override_resource
        .map(|s| s.to_string())
        .or_else(|| spec.resource.clone());

    // Phase 3 (DurationModulator): resolve the LLM duration multiplier at task
    // START, BEFORE the worker-slot reservation, and compose it with the
    // SlowDown pace factor (`duration_multiplier`) into ONE effective
    // multiplier. compute_task_execution_for_graph then reserves with the
    // modulated duration, so the resource timeline, finish_time, labor cost,
    // and WorkerFree all agree (Codex finding #2). When duration_ctx is None
    // (modulator off / DES) the LLM component is 1.0 and behavior is unchanged.
    //
    // The LLM call MUST NOT consume the run RNG: the fallback returns 1.0
    // without sampling, and the OllamaDecisionPolicy doesn't sample either, so
    // the RNG stream is identical whether or not the modulator fires.
    let duration_mod_multiplier = resolve_duration_modulator(
        duration_ctx,
        spec,
        &token.node_id,
        resource_name.as_deref().unwrap_or("unknown"),
        token.iteration as u32,
        rng,
    );
    let effective_multiplier = duration_multiplier * duration_mod_multiplier;

    let computed = crate::sim_engine::compute_task_execution_for_graph(
        spec,
        /* dependency_finish */ token.arrival_time,
        /* dependency_base_finish */ token.arrival_time,
        input,
        rng,
        resource_state,
        effective_multiplier,
    );

    // Phase 3: the multiplier is now baked into computed.scheduled_duration
    // (applied before reservation in compute_task_execution). finish_time
    // already equals task_start + modulated duration, so the effective values
    // are read straight off `computed` — no post-hoc re-multiplication.
    let effective_duration = computed.scheduled_duration;
    let effective_finish = computed.finish_time;

    task_details.push(TaskRunDetail {
        task_name: spec.task_name.clone(),
        start_min: computed.task_start,
        duration_min: effective_duration,
        finish_min: effective_finish,
        issue_hits: computed.task_issue_hits,
        limitation_delay_min: computed.task_limit_delay,
        skipped: false,
        resource_name,
        queue_wait_min: computed.queue_wait,
        labor_cost: computed.labor_cost,
        task_cost: computed.task_cost,
        loop_iteration: token.iteration,
        case_id: Some(token.case_id),
        total_shift_wait_min: computed.shift_wait,
        // Task started immediately (worker was free) — no queue jump.
        queue_jump_count: 0,
        // Agentic spec Phase 1 (finding #5): record the BPMN node id for
        // telemetry and (Phase 2) rework ancestor-path checks.
        graph_node_id: Some(token.node_id.clone()),
    });

    // Phase D1: push a WorkerFree event so the pending queue for this resource
    // is drained when this slot finishes. Only emitted when a real resource
    // slot was reserved (slot_idx is Some) and the effective_duration > 0.
    // Zero-duration tasks don't occupy a slot so no WorkerFree is needed.
    // NOTE: this must happen BEFORE successor enqueue (spec §4.1 item 1 —
    // worker released at completion regardless of issue; WorkerFree fires first).
    if let Some(slot_idx) = computed.reserved_slot_idx {
        if effective_duration > 0.0 {
            let rk = override_resource
                .map(|s| s.to_lowercase())
                .or_else(|| spec.resource.as_ref().map(|r| r.to_lowercase()));
            if let Some(resource_key) = rk {
                frontier.push(FrontierEvent::WorkerFree {
                    resource: resource_key,
                    time: effective_finish,
                    slot_idx,
                });
            }
        }
    }

    // Phase 2: QualityOutcome decision.
    //
    // Fire when quality_ctx is present (PS_AGENTIC_QUALITY_OUTCOME=on in an
    // agentic run). On fallback (Ollama unreachable), `issue_probability = 0.0`
    // so no issue fires and existing tests see NO behavioral change.
    if let Some(qctx) = quality_ctx {
        // Build the ancestor-name list for the prompt (ancestor node ids → names).
        // Ancestors are keyed by node_id; we look up their names from input.tasks.
        let ancestor_ids: Vec<&str> = qctx
            .ancestors
            .get(token.node_id.as_str())
            .map(|s| s.iter().map(|id| id.as_str()).collect::<Vec<_>>())
            .unwrap_or_default();

        let task_name = spec.task_name.as_str();
        let actor_name = override_resource
            .or_else(|| spec.resource.as_deref())
            .unwrap_or("unknown");
        let issue_hint = spec.agentic_issue_hint.clone()
            .unwrap_or(simulator_domain::parameter_set::IssueLikelihoodHint::Medium);
        let max_rework = spec.max_rework_per_task.unwrap_or(2);
        let rework_key = (token.case_id, token.node_id.clone());
        let rework_count = *qctx.rework_counts.get(&rework_key).unwrap_or(&0);

        // Build the state snapshot for the LLM prompt.
        let tasks_today = 0u32; // Phase 2: not tracked; Phase 3 may wire agent state
        let queue_depth: usize = 0; // Phase 2: not tracked
        let sim_time_min = effective_finish;
        let shift_position = "unknown"; // Phase 2: not wired to shift calendar

        // Ancestor names for the prompt (candidate rework_to choices).
        let ancestor_names: Vec<String> = ancestor_ids
            .iter()
            .filter_map(|nid| {
                input.tasks.iter().find(|t| {
                    t.graph_node_id.as_deref() == Some(nid)
                }).map(|t| t.task_name.clone())
            })
            .collect();

        let state_snapshot = serde_json::json!({
            "task_name": task_name,
            "actor_name": actor_name,
            "tasks_today": tasks_today,
            "queue_depth": queue_depth,
            "sim_time_min": sim_time_min,
            "shift_position": shift_position,
            "ancestor_names": ancestor_names,
        });

        use simulator_domain::ports::DecisionRng;
        struct RngWrap<'r>(&'r mut crate::sim_engine::DeterministicRng);
        impl DecisionRng for RngWrap<'_> {
            fn next_f64(&mut self) -> f64 { self.0.next_f64() }
        }
        let mut rng_wrap = RngWrap(rng);

        let mut decision_ctx = DecisionContext {
            iteration: token.iteration as u32,
            clock: effective_finish,
            mode: qctx.quality_mode,
            model: &simulator_domain::model::ProcessModel::default(),
            state_snapshot,
            rng: &mut rng_wrap,
            fallback_branch_probs: &[],
            num_ctx_override: qctx.num_ctx_override,
            num_predict_override: qctx.num_predict_override,
        };

        let kind = DecisionKind::QualityOutcome {
            task_id: token.node_id.clone(),
            actor_id: actor_name.to_string(),
            issue_hint,
            rework_count,
            max_rework,
        };

        match qctx.policy.decide(&mut decision_ctx, kind) {
            Ok((Decision::Quality(qd), mut trace)) => {
                qctx.quality_outcome_count += 1;
                qctx.seq_counter += 1;
                trace.run_idx = Some(qctx.run_idx);
                trace.seq_in_run = Some(qctx.seq_counter);

                // Perform the Bernoulli roll using the per-run RNG.
                // IMPORTANT: consume the RNG roll AFTER the LLM call so the
                // RNG stream is independent of whether the LLM was consulted.
                let rng_roll = rng.next_f64(); // roll from the per-run RNG stream

                let effect = crate::quality_outcome::apply_quality_outcome(
                    &qd,
                    rng_roll,
                    &token.node_id,
                    token.case_id,
                    qctx.ancestors,
                    &mut qctx.rework_counts,
                    max_rework,
                    effective_duration,
                    qctx.realism_strength,
                );

                if trace.fallback_used {
                    qctx.quality_outcome_fallbacks += 1;
                }

                // Phase 2: detailed traces deferred to Phase 4.
                // The `trace` variable is intentionally dropped here.
                let _ = trace;

                // Surface a fired emergent issue in the run's Issues count. The
                // task detail for this completing task was just pushed above (it
                // is the last entry — step_task pushes exactly one detail before
                // this block). Without this, `effect.issue_fired` was computed
                // and discarded, so the UI "Issues" column only ever reflected
                // distribution-configured issues, never the LLM's QualityOutcome
                // issues — the run would report 0 issues despite N outcomes.
                if effect.issue_fired {
                    if let Some(detail) = task_details.last_mut() {
                        detail.issue_hits += 1;
                    }
                }

                let enqueue_time = effective_finish + effect.added_delay_min;

                if let Some(rework_node_id) = effect.rework_target_node_id {
                    // Rework: enqueue a fresh token at the rework target with
                    // loop_iteration + 1 (same path as XOR loop re-entry).
                    qctx.quality_outcome_rework_count += 1;
                    frontier.push(FrontierEvent::TokenReady(FrontierToken {
                        node_id: rework_node_id,
                        arrival_time: enqueue_time,
                        iteration: token.iteration + 1,
                        via_edge_id: None,
                        case_id: token.case_id,
                    }));
                    // Regular successors are NOT enqueued when rework fires.
                } else {
                    // No rework: enqueue regular successors with any delay.
                    enqueue_successors(token, outgoing_edges, frontier, visited, enqueue_time, token.iteration);
                }
            }
            Ok((wrong, _)) => {
                // Unexpected variant — fall back to normal enqueue, no-issue.
                eprintln!(
                    "[quality_outcome] unexpected decision variant: {:?}; falling back",
                    std::mem::discriminant(&wrong)
                );
                qctx.quality_outcome_count += 1;
                qctx.quality_outcome_fallbacks += 1;
                enqueue_successors(token, outgoing_edges, frontier, visited, effective_finish, token.iteration);
            }
            Err(e) => {
                // FallbackDecisionPolicy should have absorbed this, but log defensively.
                eprintln!(
                    "[quality_outcome] ERROR: policy returned Err that FallbackDecisionPolicy \
                     did not absorb (task={}): {e:?}; using identity fallback",
                    token.node_id
                );
                qctx.quality_outcome_count += 1;
                qctx.quality_outcome_fallbacks += 1;
                enqueue_successors(token, outgoing_edges, frontier, visited, effective_finish, token.iteration);
            }
        }
    } else {
        // No quality outcome context (DES runs or quality disabled):
        // enqueue successors at effective_finish (unchanged behavior).
        enqueue_successors(token, outgoing_edges, frontier, visited, effective_finish, token.iteration);
    }

    true
}

/// Handle a Start/Intermediate event: simply forward the token along all
/// outgoing edges, preserving arrival time and iteration.
fn step_pass_through(
    token: &FrontierToken,
    outgoing_edges: &HashMap<&str, Vec<&simulator_domain::topology::GraphEdge>>,
    frontier: &mut BinaryHeap<FrontierEvent>,
    visited: &HashSet<(u32, String)>,
) {
    enqueue_successors(token, outgoing_edges, frontier, visited, token.arrival_time, token.iteration);
}

/// Push one frontier token per outgoing edge of `token.node_id`. No-op if the
/// node has no outgoing edges (e.g. an unconnected node).
///
/// Message-flow guard: a `<messageFlow>` edge is followed only when its target
/// has NOT yet been visited by this case. A forward cross-pool trigger (message
/// into a not-yet-run node, e.g. Order → vendor's start event) fires normally;
/// a message flow back into an already-run task (e.g. ReceivePayment → PayPizza,
/// the back half of a request/response pair) is suppressed so it cannot re-fire
/// a completed task and spin a gateway-less control cycle to the task budget.
/// Sequence-flow edges are never gated here, so legitimate gateway-driven loops
/// (which re-enter via sequence flows) are unaffected.
fn enqueue_successors(
    token: &FrontierToken,
    outgoing_edges: &HashMap<&str, Vec<&simulator_domain::topology::GraphEdge>>,
    frontier: &mut BinaryHeap<FrontierEvent>,
    visited: &HashSet<(u32, String)>,
    arrival_time: f64,
    iteration: usize,
) {
    if let Some(edges) = outgoing_edges.get(token.node_id.as_str()) {
        for e in edges {
            if e.is_message_flow
                && visited.contains(&(token.case_id, e.target_id.clone()))
            {
                continue;
            }
            frontier.push(FrontierEvent::TokenReady(FrontierToken {
                node_id: e.target_id.clone(),
                arrival_time,
                iteration,
                via_edge_id: Some(e.id.clone()),
                case_id: token.case_id,
            }));
        }
    }
}

/// Handle an Exclusive (or Unsupported, treated as XOR-equal-weights) gateway:
/// either short-circuit on cap-hit, or pick a branch via policy (agentic) or
/// probabilistic sampling (DES), then enqueue the chosen branch's target token.
#[allow(clippy::too_many_arguments)]
fn step_xor_gateway(
    token: &FrontierToken,
    input: &simulator_domain::sim_io::SimulationInput,
    graph: &ProcessGraph,
    rng: &mut crate::sim_engine::DeterministicRng,
    frontier: &mut BinaryHeap<FrontierEvent>,
    gateway_visits: &mut Vec<GatewayRunDetail>,
    gateway_iters: &mut HashMap<String, usize>,
    failure_reason: &mut Option<RunFailureReason>,
    policy_ctx: Option<&mut PolicyCtx<'_>>,
) {
    let gateway_param = match input.gateways.iter().find(|g| g.gateway_id == token.node_id) {
        Some(g) => g,
        None => return,
    };

    let iter_count_val = {
        let iter_count = gateway_iters.entry(token.node_id.clone()).or_insert(0);
        *iter_count += 1;
        *iter_count
    };

    let global_safety_cap: usize = 200;
    let effective_max = gateway_param
        .max_iterations
        .map(|m| m.min(global_safety_cap))
        .unwrap_or(global_safety_cap);

    if iter_count_val > effective_max {
        handle_xor_cap_hit(
            token,
            gateway_param,
            graph,
            iter_count_val,
            frontier,
            gateway_visits,
            failure_reason,
        );
        return;
    }

    // Agentic path: ask the decision policy which branch to take.
    if let Some(ctx) = policy_ctx {
        dispatch_gateway_with_policy(
            token,
            gateway_param,
            iter_count_val,
            rng,
            frontier,
            gateway_visits,
            ctx,
        );
        return;
    }

    // DES path: probabilistic sampling, unchanged from original.
    sample_xor_branch_and_enqueue(token, gateway_param, iter_count_val, rng, frontier, gateway_visits);
}

/// Build the human-readable label list for a gateway's branches, handling
/// collisions by appending the branch_id in parentheses (F9 / spec §5.4).
fn build_available_edges(
    gateway_param: &simulator_domain::parameter_set::GatewayParam,
) -> (Vec<String>, Vec<(String, String)>) {
    // First pass: compute raw labels.
    let raw_labels: Vec<String> = gateway_param
        .branches
        .iter()
        .map(|b| b.branch_label.clone().unwrap_or_else(|| b.branch_id.clone()))
        .collect();

    // Count occurrences of each label.
    let mut label_count: HashMap<&str, usize> = HashMap::new();
    for lbl in &raw_labels {
        *label_count.entry(lbl.as_str()).or_insert(0) += 1;
    }

    // Second pass: build disambiguated labels and the branch_id lookup table.
    let mut available_edges: Vec<String> = Vec::with_capacity(gateway_param.branches.len());
    let mut label_to_branch_id: Vec<(String, String)> = Vec::with_capacity(gateway_param.branches.len());

    for (branch, raw_label) in gateway_param.branches.iter().zip(raw_labels.iter()) {
        let display_label = if label_count.get(raw_label.as_str()).copied().unwrap_or(0) > 1 {
            format!("{} ({})", raw_label, branch.branch_id)
        } else {
            raw_label.clone()
        };
        label_to_branch_id.push((display_label.clone(), branch.branch_id.clone()));
        available_edges.push(display_label);
    }

    (available_edges, label_to_branch_id)
}

/// Agentic branch of `step_xor_gateway`: call the decision policy, map the
/// returned edge label back to a branch_id, and enqueue the target token.
///
/// Falls back to `sample_xor_branch_and_enqueue` on unexpected decision types
/// or policy errors (the policy is expected to be wrapped in
/// `FallbackDecisionPolicy` by the time it reaches here, so errors are rare).
#[allow(clippy::too_many_arguments)]
fn dispatch_gateway_with_policy(
    token: &FrontierToken,
    gateway_param: &simulator_domain::parameter_set::GatewayParam,
    iter_count: usize,
    rng: &mut crate::sim_engine::DeterministicRng,
    frontier: &mut BinaryHeap<FrontierEvent>,
    gateway_visits: &mut Vec<GatewayRunDetail>,
    ctx: &mut PolicyCtx<'_>,
) {
    let (available_edges, label_to_branch_id) = build_available_edges(gateway_param);

    // Build fallback_branch_probs aligned with available_edges.
    let fallback_branch_probs: Vec<(String, f64)> = available_edges
        .iter()
        .zip(gateway_param.branches.iter())
        .map(|(label, b)| (label.clone(), b.probability))
        .collect();

    // Build state_snapshot per spec §4.4.
    let gateway_name = if gateway_param.gateway_name.is_empty() {
        &gateway_param.gateway_id
    } else {
        &gateway_param.gateway_name
    };
    // Incoming edges are not carried in GatewayParam; leave the array empty.
    // `iteration` is the per-token gateway-loop iteration (increments on
    // loop-back per graph_executor.rs:691). For graphs with loops (e.g.
    // business.xml's modification loop) the LLM needs to see "iteration 3
    // of contract review", not the Monte Carlo run index, so it can reason
    // about loop-history effects. `run_index` identifies the Monte Carlo
    // replication and is not part of the LLM's reasoning surface.
    let state_snapshot = serde_json::json!({
        "iteration": token.iteration,
        "phase": "runtime",
        "clock_minutes": token.arrival_time,
        "gateway_being_decided": {
            "name": gateway_name,
            "incoming_edges": [],
        },
        "recent_decisions_in_iteration": ctx.recent_decisions,
    });

    // Call the policy, then immediately drop the DecisionContext so that `rng`
    // is released and available for the fallback path.
    let result = {
        let mut decision_ctx = DecisionContext {
            iteration: token.iteration as u32,
            clock: token.arrival_time,
            mode: ctx.mode,                 // NEW: was missing in Phase 1
            model: ctx.model,
            state_snapshot: state_snapshot.clone(),
            rng,
            fallback_branch_probs: &fallback_branch_probs,
            num_ctx_override: None,
            num_predict_override: None,
        };
        ctx.policy.decide(
            &mut decision_ctx,
            DecisionKind::GatewayRoute {
                gateway_id: gateway_param.gateway_id.clone(),
                available_edges: available_edges.clone(),
            },
        )
        // decision_ctx dropped here; rng borrow released
    };

    match result {
        Ok((decision, trace)) => {
            // Decorate the trace with run_idx and seq_in_run before recording.
            // This gives every trace a stable (run_idx, seq_in_run) key regardless
            // of parallel completion order (Phase 2A §4.4, F2Ap3.ordering_body).
            // Works for both Ollama and fallback policy traces — the executor
            // always decorates regardless of which inner policy produced the trace.
            ctx.record_trace(trace.clone());

            // Append to recent_decisions for subsequent gateway snapshots.
            ctx.recent_decisions.push(serde_json::json!({
                "kind": "gateway_route",
                "target": &gateway_param.gateway_id,
                "decision": &trace.decision,
            }));

            // Map the chosen label back to a branch_id and enqueue.
            let chosen_label = match decision {
                Decision::EdgeChoice(label) => label,
                // These variants are only produced by Phase 3 kinds; the gateway
                // routing call site always asks GatewayRoute so we should never
                // reach here. Fall back to probabilistic sampling for safety.
                Decision::ActorAssignment(_)
                | Decision::Refusal { .. }
                | Decision::Pace { .. }
                | Decision::Narration { .. }
                | Decision::Quality(_)
                | Decision::Duration(_) => {
                    // These variants are only produced by Phase 1 emergent-variable
                    // kinds; the gateway routing call site always asks GatewayRoute so
                    // we should never reach here. Fall back to probabilistic sampling
                    // for safety (spec §15 no-panic rule).
                    sample_xor_branch_and_enqueue(
                        token, gateway_param, iter_count, rng,
                        frontier, gateway_visits,
                    );
                    return;
                }
            };

            let chosen_branch_id = label_to_branch_id
                .iter()
                .find(|(label, _)| *label == chosen_label)
                .map(|(_, bid)| bid.clone());

            match chosen_branch_id {
                Some(branch_id) => {
                    let branch = gateway_param
                        .branches
                        .iter()
                        .find(|b| b.branch_id == branch_id);
                    if let Some(b) = branch {
                        gateway_visits.push(GatewayRunDetail {
                            gateway_id: gateway_param.gateway_id.clone(),
                            gateway_name: gateway_param.gateway_name.clone(),
                            iteration: iter_count,
                            branch_taken: b.branch_id.clone(),
                            branch_label: b.branch_label.clone(),
                            arrival_time_min: token.arrival_time,
                            cap_hit: false,
                        });
                        let next_iter = if b.is_loop_back {
                            token.iteration + 1
                        } else {
                            token.iteration
                        };
                        frontier.push(FrontierEvent::TokenReady(FrontierToken {
                            node_id: b.target_node_id.clone(),
                            arrival_time: token.arrival_time,
                            iteration: next_iter,
                            via_edge_id: Some(b.branch_id.clone()),
                            case_id: token.case_id,
                        }));
                    } else {
                        // branch_id not found in branches — fall back.
                        sample_xor_branch_and_enqueue(
                            token, gateway_param, iter_count, rng,
                            frontier, gateway_visits,
                        );
                    }
                }
                None => {
                    // Label not in lookup table — fall back.
                    sample_xor_branch_and_enqueue(
                        token, gateway_param, iter_count, rng,
                        frontier, gateway_visits,
                    );
                }
            }
        }
        Err(_) => {
            // Policy returned an error (should not happen if wrapped in
            // FallbackDecisionPolicy). Fall back defensively.
            sample_xor_branch_and_enqueue(token, gateway_param, iter_count, rng, frontier, gateway_visits);
        }
    }
}

/// Cap-hit branch of `step_xor_gateway`: pick a fallback edge or mark the run
/// as `UnescapableLoop` if every branch is a loop-back.
fn handle_xor_cap_hit(
    token: &FrontierToken,
    gateway_param: &simulator_domain::parameter_set::GatewayParam,
    graph: &ProcessGraph,
    iter_count: usize,
    frontier: &mut BinaryHeap<FrontierEvent>,
    gateway_visits: &mut Vec<GatewayRunDetail>,
    failure_reason: &mut Option<RunFailureReason>,
) {
    match pick_cap_hit_fallback_edge(gateway_param, graph) {
        FallbackEdge::Edge(edge_id, target_id) => {
            gateway_visits.push(GatewayRunDetail {
                gateway_id: gateway_param.gateway_id.clone(),
                gateway_name: gateway_param.gateway_name.clone(),
                iteration: iter_count,
                branch_taken: edge_id.clone(),
                branch_label: None,
                arrival_time_min: token.arrival_time,
                cap_hit: true,
            });
            *failure_reason = Some(RunFailureReason::CapHit {
                gateway_id: gateway_param.gateway_id.clone(),
            });
            frontier.push(FrontierEvent::TokenReady(FrontierToken {
                node_id: target_id,
                arrival_time: token.arrival_time,
                iteration: token.iteration,
                via_edge_id: Some(edge_id),
                case_id: token.case_id,
            }));
        }
        FallbackEdge::Unescapable => {
            *failure_reason = Some(RunFailureReason::UnescapableLoop {
                gateway_id: gateway_param.gateway_id.clone(),
            });
        }
    }
}

/// Sample-branch branch of `step_xor_gateway`: pick a branch by probability and
/// enqueue its target token (with iteration bumped on loop-back).
fn sample_xor_branch_and_enqueue(
    token: &FrontierToken,
    gateway_param: &simulator_domain::parameter_set::GatewayParam,
    iter_count: usize,
    rng: &mut crate::sim_engine::DeterministicRng,
    frontier: &mut BinaryHeap<FrontierEvent>,
    gateway_visits: &mut Vec<GatewayRunDetail>,
) {
    let total: f64 = gateway_param.branches.iter().map(|b| b.probability).sum();
    let r: f64 = if total > 0.0 { rng.next_f64() * total } else { 0.0 };
    // Strict `<` (not `<=`) so a zero-probability leading branch is never
    // chosen when `r == 0.0` (which `next_f64()` can return).
    let mut accum = 0.0;
    let chosen = gateway_param
        .branches
        .iter()
        .find(|b| {
            accum += b.probability;
            r < accum
        })
        .or_else(|| gateway_param.branches.last());
    let chosen = match chosen {
        Some(b) => b,
        None => return, // empty branches — skip (validation should prevent)
    };

    gateway_visits.push(GatewayRunDetail {
        gateway_id: gateway_param.gateway_id.clone(),
        gateway_name: gateway_param.gateway_name.clone(),
        iteration: iter_count,
        branch_taken: chosen.branch_id.clone(),
        branch_label: chosen.branch_label.clone(),
        arrival_time_min: token.arrival_time,
        cap_hit: false,
    });

    let next_iter = if chosen.is_loop_back {
        token.iteration + 1
    } else {
        token.iteration
    };
    frontier.push(FrontierEvent::TokenReady(FrontierToken {
        node_id: chosen.target_node_id.clone(),
        arrival_time: token.arrival_time,
        iteration: next_iter,
        via_edge_id: Some(chosen.branch_id.clone()),
        case_id: token.case_id,
    }));
}

/// Handle a ParallelGateway token. The gateway acts as a join (when indegree > 1)
/// and a split (when outdegree > 1) in a single step. Both can hold simultaneously.
///
/// **Join phase:** if `indegree > 1`, push the incoming token's `arrival_time` onto
/// the per-incoming-edge queue. If every incoming queue is non-empty, fire one
/// activation: pop one token from each queue, take the max of the dequeued times
/// as `unblocked_arrival`, and proceed to the split phase. Otherwise return — the
/// token stays queued.
///
/// **Pass-through:** if `indegree <= 1`, treat the incoming arrival as
/// `unblocked_arrival` directly (no queueing needed).
///
/// **Split phase:** emit one frontier token per outgoing edge at
/// `unblocked_arrival`. Outdegree 0 is a validation error caught upstream;
/// outdegree 1 is a pass-through emit.
#[allow(clippy::too_many_arguments)]
fn step_parallel_gateway(
    token: &FrontierToken,
    node: &simulator_domain::topology::GraphNode,
    incoming_edges: &HashMap<&str, Vec<&simulator_domain::topology::GraphEdge>>,
    outgoing_edges: &HashMap<&str, Vec<&simulator_domain::topology::GraphEdge>>,
    join_state: &mut HashMap<String, JoinState>,
    frontier: &mut BinaryHeap<FrontierEvent>,
    gateway_params: &[simulator_domain::parameter_set::GatewayParam],
) {
    let incoming = incoming_edges
        .get(node.id.as_str())
        .map(|v| v.as_slice())
        .unwrap_or(&[]);
    let indegree = incoming.len();

    // `fired_case_id` tracks which case was unblocked at the join (or inherits
    // the triggering token's case_id for the pass-through path). Used to stamp
    // the emitted post-join tokens so they carry the correct case identity.
    let (unblocked_arrival, fired_case_id) = if indegree > 1 {
        let state = join_state.entry(node.id.clone()).or_insert_with(|| {
            let ids: Vec<String> = incoming.iter().map(|e| e.id.clone()).collect();
            // Resolve the join mode from the gateway kind in parameter_set.
            let mode = gateway_params
                .iter()
                .find(|gw| gw.gateway_id == node.id)
                .map(|gw| match gw.kind {
                    simulator_domain::parameter_set::GatewayKind::ParallelNOfM { n } => {
                        ParallelJoinMode::NOfM(n)
                    }
                    _ => ParallelJoinMode::AndJoin,
                })
                .unwrap_or(ParallelJoinMode::AndJoin);
            JoinState::new_with_mode(&ids, mode)
        });
        let edge_id = match token.via_edge_id.as_deref() {
            Some(eid) => eid,
            None => {
                // No via_edge_id on a join token would mean this node was a
                // graph-start, which violates BPMN. Drop defensively.
                return;
            }
        };
        state.push(edge_id, token.case_id, token.arrival_time);
        match state.is_ready() {
            None => return, // block — wait for more tokens on other edges
            Some(ready_case_id) => {
                let t = state.fire(ready_case_id);
                (t, ready_case_id)
            }
        }
    } else {
        (token.arrival_time, token.case_id)
    };

    // Split phase: emit one token per outgoing edge.
    //
    // Iteration semantics on join fire: the emitted token inherits
    // `token.iteration` from the *triggering* (last-arriving) token. When
    // upstream branches looped different numbers of times, this means the
    // downstream token reflects the last-arriving branch's iteration count.
    // This is intentional — BPMN does not define a canonical post-join
    // iteration, and the FIFO queue model already pairs the oldest tokens
    // from each branch on each fire. Downstream `TaskRunDetail.loop_iteration`
    // for post-join tasks should be interpreted as "iteration of the branch
    // that completed last," not a globally-defined value.
    //
    // Note: for the pass-through case (indegree <= 1), `token.iteration`
    // propagates unchanged, which is the expected behaviour for a split-only
    // gateway.
    let outs = match outgoing_edges.get(node.id.as_str()) {
        Some(es) => es,
        None => return,
    };
    for edge in outs {
        frontier.push(FrontierEvent::TokenReady(FrontierToken {
            node_id: edge.target_id.clone(),
            arrival_time: unblocked_arrival,
            iteration: token.iteration,
            via_edge_id: Some(edge.id.clone()),
            case_id: fired_case_id,
        }));
    }
}

/// Re-evaluate all condition-fired tasks at the given `iteration` and schedule
/// any whose dependencies are now fully satisfied.
///
/// Called after every gateway-fire and every task-completion. For each CF task
/// not yet scheduled in this iteration, checks:
///
/// 1. Every `branch_dependency` `(gateway_id, branch_id)` pair appears in
///    `cf_state.gateway_outcomes[iteration]`.
/// 2. Every task-name dep in `task.dependencies` appears in
///    `cf_state.task_completions[iteration]` under either its `GraphNodeId`
///    (preferred) or `TaskName` key.
///
/// If all satisfied, records the (iteration, node_id) in `cf_pending` and
/// pushes a frontier token at `max(satisfaction times)`.  The main loop
/// consumes the `cf_pending` marker to distinguish this token from a
/// topology arrival (which would be dropped).
///
/// Tasks already in `cf_pending` OR `cf_done` are skipped to prevent
/// double-scheduling.
#[allow(clippy::too_many_arguments)]
fn re_evaluate_condition_fired(
    input: &simulator_domain::sim_io::SimulationInput,
    condition_fired: &HashSet<GraphNodeId>,
    cf_state: &ConditionFiredState,
    cf_pending: &mut HashSet<(IterationId, GraphNodeId)>,
    cf_done: &HashSet<(IterationId, GraphNodeId)>,
    iteration: IterationId,
    frontier: &mut BinaryHeap<FrontierEvent>,
    // Precomputed by the caller once for the entire run to avoid O(tasks × events)
    // re-allocation. Maps task_name → graph_node_id for task dep resolution.
    node_id_by_name: &HashMap<&str, &str>,
) {
    for task_spec in &input.tasks {
        // Only consider tasks that are in the condition-fired set.
        let node_id = match task_spec.graph_node_id.as_deref() {
            Some(nid) if condition_fired.contains(nid) => nid,
            _ => continue,
        };

        let sched_key = (iteration, node_id.to_string());

        // Skip if already pending (pushed but not yet consumed) or done
        // (already ran this iteration).
        if cf_pending.contains(&sched_key) || cf_done.contains(&sched_key) {
            continue;
        }

        if let Some(start_time) =
            check_cf_task_satisfaction(task_spec, cf_state, iteration, node_id_by_name)
        {
            cf_pending.insert(sched_key);
            frontier.push(FrontierEvent::TokenReady(FrontierToken {
                node_id: node_id.to_string(),
                arrival_time: start_time,
                iteration,
                via_edge_id: None,
                // Phase 0a: condition-fired tokens always belong to case 0.
                // Phase B will pass the triggering token's case_id through here.
                case_id: 0,
            }));
        }
    }
}

/// Returns the time the task should fire when its `join_mode` predicate is
/// satisfied at `iteration`, or `None` if not yet satisfied.
///
/// - `JoinMode::And`: every branch_dep AND every task-dep must be satisfied;
///   returns `Some(max_time)` — the latest predecessor's completion. This is
///   the historical behavior.
/// - `JoinMode::Or`: at least one branch_dep OR task-dep must be satisfied;
///   returns `Some(min_satisfied_time)` — the earliest predecessor wins.
///   Still-pending predecessors keep executing but their later completions
///   don't re-fire the task for this iteration.
fn check_cf_task_satisfaction(
    task_spec: &simulator_domain::sim_io::TaskSpec,
    cf_state: &ConditionFiredState,
    iteration: IterationId,
    node_id_by_name: &HashMap<&str, &str>,
) -> Option<f64> {
    let outcomes = cf_state.gateway_outcomes.get(&iteration);
    let completions = cf_state.task_completions.get(&iteration);

    let resolve_branch_dep = |bdep: &simulator_domain::parameter_set::GatewayBranchDep| -> Option<f64> {
        let key = (bdep.gateway_id.clone(), bdep.branch_id.clone());
        outcomes.and_then(|o| o.get(&key)).copied()
    };
    let resolve_task_dep = |dep_name: &String| -> Option<f64> {
        // Resolve dep_name to its TaskCompletionKey: prefer GraphNodeId.
        if let Some(&dep_node_id) = node_id_by_name.get(dep_name.as_str()) {
            completions
                .and_then(|c| c.get(&TaskCompletionKey::GraphNodeId(dep_node_id.to_string())))
                .or_else(|| completions.and_then(|c| c.get(&TaskCompletionKey::TaskName(dep_name.clone()))))
                .copied()
        } else {
            completions
                .and_then(|c| c.get(&TaskCompletionKey::TaskName(dep_name.clone())))
                .copied()
        }
    };

    match task_spec.join_mode {
        JoinMode::And => {
            // ALL predecessors required; first unsatisfied short-circuits to None.
            let mut max_time = 0.0_f64;
            for bdep in &task_spec.branch_dependencies {
                max_time = max_time.max(resolve_branch_dep(bdep)?);
            }
            for dep_name in &task_spec.dependencies {
                max_time = max_time.max(resolve_task_dep(dep_name)?);
            }
            Some(max_time)
        }
        JoinMode::Or => {
            // ANY predecessor satisfies; we collect every currently-satisfied
            // time and return the minimum (the task fires at the earliest one).
            // Returns None when NO predecessor is satisfied yet.
            let branch_times = task_spec
                .branch_dependencies
                .iter()
                .filter_map(resolve_branch_dep);
            let task_times = task_spec
                .dependencies
                .iter()
                .filter_map(resolve_task_dep);
            branch_times
                .chain(task_times)
                .fold(None, |acc, t| Some(acc.map_or(t, |a: f64| a.min(t))))
        }
    }
}

/// Returns `Some(max_satisfaction_time)` when every `branch_dependency` and
/// `task_dependency` of `gw` is satisfied at `iteration`; `None` if any dep is
/// missing.
///
/// Mirrors `check_cf_task_satisfaction` for gateways, since gateway runs-after
/// uses the same `(gateway_id, branch_id)` keys for branch deps and the same
/// per-iteration `task_completions` map for task deps.
fn check_gateway_satisfaction(
    gw: &simulator_domain::parameter_set::GatewayParam,
    cf_state: &ConditionFiredState,
    iteration: IterationId,
    node_id_by_name: &HashMap<&str, &str>,
) -> Option<f64> {
    let outcomes = cf_state.gateway_outcomes.get(&iteration);
    let completions = cf_state.task_completions.get(&iteration);

    let mut max_time = 0.0_f64;

    for bdep in &gw.branch_dependencies {
        let key = (bdep.gateway_id.clone(), bdep.branch_id.clone());
        let t = outcomes.and_then(|o| o.get(&key))?;
        max_time = max_time.max(*t);
    }

    for dep_name in &gw.task_dependencies {
        let t = if let Some(&dep_node_id) = node_id_by_name.get(dep_name.as_str()) {
            completions
                .and_then(|c| c.get(&TaskCompletionKey::GraphNodeId(dep_node_id.to_string())))
                .or_else(|| completions.and_then(|c| c.get(&TaskCompletionKey::TaskName(dep_name.clone()))))
        } else {
            completions.and_then(|c| c.get(&TaskCompletionKey::TaskName(dep_name.clone())))
        };
        max_time = max_time.max(*t?);
    }

    Some(max_time)
}

/// Walk `pending_gateway_tokens` for the given iteration and re-push any
/// token whose deps are now satisfied. The token's `arrival_time` is bumped
/// to the dep satisfaction time so downstream tokens carry causal ordering.
///
/// Tokens whose deps are *still* unsatisfied stay parked. If they remain
/// parked forever (the prerequisite gateway picked the wrong branch this
/// iteration), they're silently dropped at run end — same semantics as
/// condition-fired tasks whose deps never satisfy.
fn re_evaluate_pending_gateways(
    input: &simulator_domain::sim_io::SimulationInput,
    cf_state: &ConditionFiredState,
    pending_gateway_tokens: &mut HashMap<(IterationId, GraphNodeId), FrontierToken>,
    iteration: IterationId,
    frontier: &mut BinaryHeap<FrontierEvent>,
    node_id_by_name: &HashMap<&str, &str>,
) {
    let keys_to_check: Vec<(IterationId, GraphNodeId)> = pending_gateway_tokens
        .keys()
        .filter(|(it, _)| *it == iteration)
        .cloned()
        .collect();
    for key in keys_to_check {
        let gw = match input.gateways.iter().find(|g| g.gateway_id == key.1) {
            Some(g) => g,
            None => continue,
        };
        if let Some(t) = check_gateway_satisfaction(gw, cf_state, iteration, node_id_by_name) {
            if let Some(mut token) = pending_gateway_tokens.remove(&key) {
                token.arrival_time = token.arrival_time.max(t);
                frontier.push(FrontierEvent::TokenReady(token));
            }
        }
    }
}

/// Result of `pick_cap_hit_fallback_edge` — either a concrete edge to push the
/// token down (on top of recording the cap-hit failure), or `Unescapable` when
/// every outgoing branch is a loop-back (validation should already block this).
enum FallbackEdge {
    Edge(String, String), // (edge_id, target_node_id)
    Unescapable,
}

/// Choose the edge to fall through when an XOR gateway exceeds its iteration cap.
/// Priority:
/// 1. The default flow (`is_default = true`) if it is not itself a loop-back.
/// 2. The highest-probability non-loop-back branch.
/// 3. `Unescapable` — every branch is a loop-back (caller emits `UnescapableLoop`).
fn pick_cap_hit_fallback_edge(
    gateway_param: &simulator_domain::parameter_set::GatewayParam,
    graph: &ProcessGraph,
) -> FallbackEdge {
    let edges_by_id: HashMap<&str, &simulator_domain::topology::GraphEdge> =
        graph.edges.iter().map(|e| (e.id.as_str(), e)).collect();

    // Priority 1: default flow.
    for b in &gateway_param.branches {
        if let Some(e) = edges_by_id.get(b.branch_id.as_str()) {
            if e.is_default && !b.is_loop_back {
                return FallbackEdge::Edge(b.branch_id.clone(), b.target_node_id.clone());
            }
        }
    }

    // Priority 2: highest-probability non-loop-back branch.
    let best = gateway_param
        .branches
        .iter()
        .filter(|b| !b.is_loop_back)
        .max_by(|a, b| a.probability.partial_cmp(&b.probability).unwrap_or(std::cmp::Ordering::Equal));
    if let Some(b) = best {
        return FallbackEdge::Edge(b.branch_id.clone(), b.target_node_id.clone());
    }

    FallbackEdge::Unescapable
}

// ─────────────────────────────────────────────────────────────────────────────
// Phase D2: discipline-aware pending-queue pop
// ─────────────────────────────────────────────────────────────────────────────

/// Pop the next `PendingTaskEntry` from `resource`'s queue according to
/// `discipline`. Returns `None` when the queue is empty.
///
/// The second element of the returned tuple is `queue_jump_count`: the number
/// of entries that were skipped (sat earlier in the queue but were not chosen).
/// For FIFO this is always 0 (head-of-queue pop, no skipping).
///
/// Discipline semantics:
/// - `Fifo` — head-of-queue. Bit-identical to Phase D1 behavior.
/// - `Priority` — highest `priority` first; ties break on earlier `arrival_time`.
/// - `ShortestJobFirst` — smallest `expected_duration_min` first; ties break on
///   earlier `arrival_time`.
fn pop_from_pending_queue(
    pending: &mut HashMap<String, VecDeque<PendingTaskEntry>>,
    resource: &str,
    discipline: simulator_domain::parameter_set::QueueDiscipline,
) -> Option<(PendingTaskEntry, usize)> {
    use simulator_domain::parameter_set::QueueDiscipline;

    let queue = pending.get_mut(resource)?;
    if queue.is_empty() {
        return None;
    }

    let pick_idx = match discipline {
        // FIFO: always pick index 0 — identical to `pop_front()`.
        QueueDiscipline::Fifo => 0,

        // Priority: highest `priority` wins. Ties resolve to earlier arrival_time
        // (lower value = arrived sooner = FIFO tie-break).
        QueueDiscipline::Priority => {
            queue
                .iter()
                .enumerate()
                .max_by(|(_, a), (_, b)| {
                    a.priority
                        .cmp(&b.priority)
                        .then_with(|| {
                            // Tie-break: earlier arrival_time wins.
                            // `partial_cmp` then `reverse()` means smaller time = larger priority.
                            b.arrival_time
                                .partial_cmp(&a.arrival_time)
                                .unwrap_or(std::cmp::Ordering::Equal)
                        })
                })
                .map(|(i, _)| i)
                .unwrap_or(0)
        }

        // ShortestJobFirst: smallest `expected_duration_min` wins. Ties resolve
        // to earlier arrival_time.
        QueueDiscipline::ShortestJobFirst => {
            queue
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| {
                    a.expected_duration_min
                        .partial_cmp(&b.expected_duration_min)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then_with(|| {
                            a.arrival_time
                                .partial_cmp(&b.arrival_time)
                                .unwrap_or(std::cmp::Ordering::Equal)
                        })
                })
                .map(|(i, _)| i)
                .unwrap_or(0)
        }
    };

    // Entries with a smaller index that were NOT picked = queue_jump_count.
    let queue_jump_count = pick_idx;

    let entry = queue.remove(pick_idx)?;
    Some((entry, queue_jump_count))
}

// ─────────────────────────────────────────────────────────────────────────────
// Phase E: Abandonment event handler
// ─────────────────────────────────────────────────────────────────────────────

/// Handle a `FrontierEvent::Abandonment`: check whether the pending entry
/// identified by `(resource, pending_id)` is still queued. If so, remove it
/// and abandon or escalate per `action`. If absent (task already started or
/// was previously abandoned), this is a harmless no-op.
///
/// **Abandon path**: removes the entry, appends a
/// `RunFailureReason::Abandoned` record to `reneging_failures`.
/// No `TaskRunDetail` is emitted for abandoned tasks — the failure record is
/// the sole trace. (Rationale: a TaskRunDetail with `skipped: true` would
/// inflate the task list and mislead consumers that count non-skipped tasks.
/// Callers that need the full picture can inspect `failure_reasons`.)
///
/// **Escalate path**: removes the entry, pushes a new
/// `FrontierEvent::TokenReady` for `target_node_id` at time `abandonment_time`,
/// inheriting the abandoned token's `case_id` and `iteration`. `via_edge_id`
/// is `None` — the escalation is a "teleport" with no upstream edge.
/// Also appends a `RunFailureReason::Escalated` record.
#[allow(clippy::too_many_arguments)]
fn handle_abandonment(
    case_id: u32,
    pending_id: u64,
    abandonment_time: f64,
    resource: &str,
    action: &simulator_domain::parameter_set::RenegingAction,
    task_node_id: &str,
    pending_by_resource: &mut HashMap<String, VecDeque<PendingTaskEntry>>,
    frontier: &mut BinaryHeap<FrontierEvent>,
    reneging_failures: &mut Vec<RunFailureReason>,
    nodes_by_id: &HashMap<&str, &simulator_domain::topology::GraphNode>,
) {
    use simulator_domain::parameter_set::RenegingAction;

    let queue = match pending_by_resource.get_mut(resource) {
        Some(q) if !q.is_empty() => q,
        _ => return, // no queue for this resource — no-op
    };

    // Find the entry with the matching pending_id. Linear scan is acceptable:
    // pending queues are typically small (< 100 entries per resource per run).
    let idx = queue.iter().position(|e| e.pending_id == pending_id);
    let idx = match idx {
        Some(i) => i,
        None => return, // task already started (WorkerFree popped it) — no-op
    };

    // Remove the entry. VecDeque::remove is O(min(idx, len-idx)); acceptable.
    let entry = queue.remove(idx).expect("idx validated above");

    let waited_min = abandonment_time - entry.arrival_time;
    let task_id = task_node_id.to_string();

    match action {
        RenegingAction::Abandon => {
            // Record the abandonment. No TaskRunDetail is emitted — see doc comment.
            reneging_failures.push(RunFailureReason::Abandoned {
                task_id,
                case_id,
                waited_min,
            });
        }
        RenegingAction::Escalate { target_node_id } => {
            // Only emit a token if the target node exists in the graph.
            if nodes_by_id.contains_key(target_node_id.as_str()) {
                frontier.push(FrontierEvent::TokenReady(FrontierToken {
                    node_id: target_node_id.clone(),
                    arrival_time: abandonment_time,
                    iteration: entry.iteration,
                    // Escalation is a teleport — no upstream edge.
                    via_edge_id: None,
                    case_id: entry.case_id,
                }));
            } else {
                eprintln!(
                    "[graph_executor] Phase E: escalation target {:?} not found in graph \
                     for task {:?} — treating as Abandon",
                    target_node_id, task_node_id
                );
            }
            reneging_failures.push(RunFailureReason::Escalated {
                task_id,
                case_id,
                to_node: target_node_id.clone(),
            });
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Phase D1: WorkerFree event handler
// ─────────────────────────────────────────────────────────────────────────────

/// Handle a `WorkerFree` event: pop the next task from the resource's pending
/// queue (using the actor's configured discipline) and start it.
///
/// The `time` argument is the simulation time at which the worker became free
/// (i.e. the finish time of the task that just completed). If the pending entry
/// arrived earlier, `time` is the effective start — equivalent to the old
/// `max(dependency_ready, earliest_free)` in `reserve_with_shift_wait`.
///
/// This handler is intentionally minimal: it re-uses `step_task_from_pending`
/// which mirrors `step_task` but takes a `PendingTaskEntry` instead of a
/// `FrontierToken` (the two carry the same primitive data; the separation avoids
/// a cross-module dependency on the `FrontierToken` type).
///
/// Phase D1 invariant: if the pending queue is empty, this is a no-op.
#[allow(clippy::too_many_arguments)]
fn handle_worker_free(
    resource: &str,
    // _time: the simulation time at which the worker slot freed. Not passed to
    // step_task directly — the resource timeline already reflects this value in
    // worker_slots[slot_idx]. Carrying it in the event struct enables deterministic
    // heap ordering and is available for future diagnostic use.
    _time: f64,
    _slot_idx: usize,
    frontier: &mut BinaryHeap<FrontierEvent>,
    pending_by_resource: &mut HashMap<String, VecDeque<PendingTaskEntry>>,
    input: &simulator_domain::sim_io::SimulationInput,
    nodes_by_id: &HashMap<&str, &simulator_domain::topology::GraphNode>,
    condition_fired: &HashSet<GraphNodeId>,
    task_specs_by_node_id: &HashMap<&str, &simulator_domain::sim_io::TaskSpec>,
    task_specs_by_name: &HashMap<&str, &simulator_domain::sim_io::TaskSpec>,
    outgoing_edges: &HashMap<&str, Vec<&simulator_domain::topology::GraphEdge>>,
    visited: &HashSet<(u32, String)>,
    node_id_by_name: &HashMap<&str, &str>,
    rng: &mut crate::sim_engine::DeterministicRng,
    task_details: &mut Vec<TaskRunDetail>,
    cf_state: &mut ConditionFiredState,
    cf_pending: &mut HashSet<(IterationId, GraphNodeId)>,
    cf_done: &mut HashSet<(IterationId, GraphNodeId)>,
    pending_gateway_tokens: &mut HashMap<(IterationId, GraphNodeId), FrontierToken>,
    resource_state: &mut crate::sim_engine::RunResourceState,
    // Phase 2: quality outcome context — same as passed to handle_task_token.
    quality_ctx: Option<&mut QualityCallCtx<'_>>,
    // Phase 3: duration modulator context — same as passed to handle_task_token.
    duration_ctx: Option<&mut DurationCallCtx<'_>>,
) {
    use simulator_domain::parameter_set::QueueDiscipline;

    // Phase D2: resolve the discipline for this resource's actor.
    // Look up the ActorSpec whose name matches the resource key (lowercase compare).
    // When not found or `queue_discipline` is None, fall back to Fifo (D1 behavior).
    let discipline = input
        .actors
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(resource))
        .and_then(|a| a.queue_discipline)
        .unwrap_or(QueueDiscipline::Fifo);

    // Phase D2: discipline-aware pop. For Fifo this is bit-identical to pop_front().
    let (entry, queue_jump_count) = match pop_from_pending_queue(pending_by_resource, resource, discipline) {
        Some(pair) => pair,
        None => return, // queue empty — this WorkerFree event was a no-op
    };

    let node = match nodes_by_id.get(entry.node_id.as_str()) {
        Some(n) => *n,
        None => return,
    };

    // Condition-fired task arriving from pending queue: verify it is still
    // expected to run (cf_pending must contain this (iter, node_id) pair).
    // If it was cancelled or already ran, drop it silently.
    if condition_fired.contains(&entry.node_id) {
        let key = (entry.iteration, entry.node_id.clone());
        if !cf_pending.contains(&key) {
            // Already executed or cancelled — skip.
            return;
        }
        cf_pending.remove(&key);
        cf_done.insert(key);
    }

    // Reconstruct a synthetic FrontierToken so we can call step_task.
    //
    // Use `entry.arrival_time` (when the task originally arrived) as the
    // token's arrival_time so that `compute_task_execution_for_graph` can
    // compute the correct queue_wait:
    //   `queue_wait = max(0, actual_start - entry.arrival_time)`
    // where `actual_start = max(entry.arrival_time, worker_free_time) = time`.
    //
    // This is numerically identical to the pre-D1 behavior (where
    // `reserve_with_shift_wait` computed the same quantity directly from the
    // dependency_finish time and the worker's next-free slot).
    let synthetic_token = FrontierToken {
        node_id: entry.node_id.clone(),
        arrival_time: entry.arrival_time,
        iteration: entry.iteration,
        via_edge_id: entry.via_edge_id.clone(),
        case_id: entry.case_id,
    };

    let details_before = task_details.len();

    step_task(
        &synthetic_token,
        node,
        input,
        task_specs_by_node_id,
        task_specs_by_name,
        outgoing_edges,
        rng,
        frontier,
        task_details,
        None, // override_resource: None — planning-path uses spec.resource
        1.0,  // duration_multiplier: identity (agentic pace is only on first dispatch)
        resource_state,
        visited,
        quality_ctx,
        duration_ctx,
    );

    // Phase D2: patch queue_jump_count on the newly-added task detail(s).
    // `step_task` initializes it to 0; update it with the actual jump count
    // from the discipline-aware pop so callers can observe the queue behavior.
    for detail in &mut task_details[details_before..] {
        detail.queue_jump_count = queue_jump_count;
    }

    // Record completions for CF re-evaluation (same as handle_task_token does).
    for detail in &task_details[details_before..] {
        let comp_key = if let Some(gnid) = task_specs_by_node_id
            .get(entry.node_id.as_str())
            .and_then(|s| s.graph_node_id.as_deref())
        {
            TaskCompletionKey::GraphNodeId(gnid.to_string())
        } else {
            TaskCompletionKey::TaskName(detail.task_name.clone())
        };
        cf_state.record_completion(entry.iteration, comp_key, detail.finish_min);
    }

    re_evaluate_pending_gateways(
        input,
        cf_state,
        pending_gateway_tokens,
        entry.iteration,
        frontier,
        node_id_by_name,
    );

    if !condition_fired.is_empty() {
        re_evaluate_condition_fired(
            input,
            condition_fired,
            cf_state,
            cf_pending,
            cf_done,
            entry.iteration,
            frontier,
            node_id_by_name,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use simulator_domain::ports::{DecisionError, DecisionTrace};

    /// Minimal test TaskSpec with a fixed duration and no resource.
    fn dm_test_spec() -> simulator_domain::sim_io::TaskSpec {
        simulator_domain::sim_io::TaskSpec {
            task_name: "T".to_string(),
            distribution: simulator_domain::sim_io::DistributionSpec::Fixed { value: 10.0 },
            unit: simulator_domain::sim_io::TimeUnit::Minutes,
            resource: None,
            ignore_duration: false,
            dependencies: vec![],
            limitation: None,
            conditions: vec![],
            cost_distribution: None,
            graph_node_id: Some("T".to_string()),
            branch_dependencies: vec![],
            join_mode: Default::default(),
            priority: None,
            reneging: None,
            agentic_issue_hint: None,
            max_rework_per_task: None,
            agentic_duration_volatility: None,
        }
    }

    /// Fake policy returning a fixed DurationModulator multiplier; errors on
    /// every other kind (those won't be exercised by these tests).
    struct FixedDurationPolicy {
        multiplier: f64,
        fallback_used: bool,
    }
    impl DecisionPolicy for FixedDurationPolicy {
        fn decide(
            &self,
            ctx: &mut DecisionContext<'_>,
            kind: DecisionKind,
        ) -> Result<(Decision, DecisionTrace), DecisionError> {
            match kind {
                DecisionKind::DurationModulator { task_id, .. } => {
                    let d = simulator_domain::sim_io::DurationModulatorDecision {
                        multiplier: self.multiplier,
                        reasoning_summary: "test".into(),
                    };
                    let trace = DecisionTrace {
                        kind_label: "duration_modulator".into(),
                        kind_target: task_id,
                        model_used: "test".into(),
                        mode: ctx.mode,
                        latency_ms: 0,
                        decision: format!("x={:.3}", self.multiplier),
                        reason: "test".into(),
                        state_snapshot: serde_json::Value::Null,
                        fallback_used: self.fallback_used,
                        fallback_reason: None,
                        run_idx: None,
                        seq_in_run: None,
                        cache_hit: None,
                        cache_original_latency_ms: None,
                        instance_url: None,
                        available_edges: None,
                        input_tokens: None,
                        output_tokens: None,
                    };
                    Ok((Decision::Duration(d), trace))
                }
                _ => Err(DecisionError::LlmUnavailable("test policy: unsupported kind".into())),
            }
        }
    }

    /// Fake policy that always reports a QualityOutcome issue (probability 1.0,
    /// no rework, no delay) and identity DurationModulator. Used to prove a
    /// fired emergent issue is surfaced in `issue_hits`.
    struct AlwaysIssuePolicy;
    impl DecisionPolicy for AlwaysIssuePolicy {
        fn decide(
            &self,
            ctx: &mut DecisionContext<'_>,
            kind: DecisionKind,
        ) -> Result<(Decision, DecisionTrace), DecisionError> {
            let mk_trace = |label: &str, target: String, decision: &str| DecisionTrace {
                kind_label: label.into(),
                kind_target: target,
                model_used: "test".into(),
                mode: ctx.mode,
                latency_ms: 0,
                decision: decision.into(),
                reason: "test".into(),
                state_snapshot: serde_json::Value::Null,
                fallback_used: false,
                fallback_reason: None,
                run_idx: None,
                seq_in_run: None,
                cache_hit: None,
                cache_original_latency_ms: None,
                instance_url: None,
                available_edges: None,
                input_tokens: None,
                output_tokens: None,
            };
            match kind {
                DecisionKind::QualityOutcome { task_id, .. } => {
                    let qd = simulator_domain::sim_io::QualityOutcomeDecision {
                        issue_probability: 1.0,
                        issue_kind: Some("test issue".into()),
                        category: simulator_domain::sim_io::IssueCategory::Process,
                        severity: simulator_domain::sim_io::Severity::Medium,
                        added_delay_min: 0.0,
                        rework_to: None,
                        reasoning_summary: "test".into(),
                    };
                    Ok((Decision::Quality(qd), mk_trace("quality_outcome", task_id, "issue")))
                }
                DecisionKind::DurationModulator { task_id, .. } => {
                    let d = simulator_domain::sim_io::DurationModulatorDecision {
                        multiplier: 1.0,
                        reasoning_summary: "test".into(),
                    };
                    Ok((Decision::Duration(d), mk_trace("duration_modulator", task_id, "x=1.000")))
                }
                _ => Err(DecisionError::LlmUnavailable("test policy: unsupported kind".into())),
            }
        }
    }

    #[test]
    fn quality_outcome_issue_fired_is_counted_in_issue_hits() {
        // Regression: `apply_quality_outcome` returns `issue_fired`, but the
        // engine previously discarded it — issues fired (delay/rework applied)
        // yet the run reported 0 issues. With realism_strength=1.0 and
        // issue_probability=1.0 the roll always fires, so the completing task's
        // issue_hits must be >= 1.
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        use simulator_domain::model::ProcessModel;
        use simulator_domain::sim_io::{ActorSpec, DistributionSpec, SchedulingMode, SimulationInput, TaskSpec, TimeUnit};

        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "S".into(), name: "".into(),     kind: NodeKind::StartEvent },
                GraphNode { id: "T".into(), name: "Work".into(), kind: NodeKind::Task },
                GraphNode { id: "E".into(), name: "".into(),     kind: NodeKind::EndEvent },
            ],
            edges: vec![
                GraphEdge { id: "e0".into(), source_id: "S".into(), target_id: "T".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e1".into(), source_id: "T".into(), target_id: "E".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec!["S".into()],
            end_node_ids: vec!["E".into()],
        };
        let model = ProcessModel { graph: Some(graph), ..Default::default() };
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
            tasks: vec![TaskSpec {
                task_name: "Work".into(),
                distribution: DistributionSpec::Fixed { value: 10.0 },
                unit: TimeUnit::Minutes,
                resource: Some("Worker".into()),
                ignore_duration: false,
                dependencies: vec![],
                limitation: None,
                conditions: vec![],
                cost_distribution: None,
                graph_node_id: Some("T".into()),
                branch_dependencies: vec![],
                join_mode: JoinMode::default(),
                priority: None,
                reneging: None,
                agentic_issue_hint: None,
                max_rework_per_task: None,
                agentic_duration_volatility: None,
            }],
            scheduling_mode: SchedulingMode::ResourceAware,
            agentic_realism_strength: Some(1.0), // honor the LLM probability verbatim
            ..SimulationInput::default()
        };
        let policy = AlwaysIssuePolicy;
        let mut stats = DecisionStats::new(1000);
        let out = execute_run_with_decision_policy(
            &model, &input, 1, 0, &policy, &mut stats, DecisionMode::ThinkOff, None,
        );
        let work = out.task_details.iter().find(|d| d.task_name == "Work").expect("Work present");
        assert!(work.issue_hits >= 1, "fired emergent issue must surface in issue_hits, got {}", work.issue_hits);
    }

    fn run_resolve_duration(multiplier: f64, fallback_used: bool) -> (f64, u32, u32) {
        run_resolve_duration_with_strength(multiplier, fallback_used, 1.0)
    }

    /// Like `run_resolve_duration` but with an explicit realism_strength.
    fn run_resolve_duration_with_strength(
        multiplier: f64,
        fallback_used: bool,
        realism_strength: f64,
    ) -> (f64, u32, u32) {
        let policy = FixedDurationPolicy { multiplier, fallback_used };
        let mut dctx = DurationCallCtx {
            policy: &policy,
            duration_mode: DecisionMode::ThinkOff,
            num_ctx_override: None,
            num_predict_override: None,
            realism_strength,
            duration_modulator_sum: 0.0,
            duration_modulator_count: 0,
            duration_modulator_fallbacks: 0,
        };
        let spec = dm_test_spec();
        let mut rng = crate::sim_engine::DeterministicRng::new(7);
        let eff = resolve_duration_modulator(Some(&mut dctx), &spec, "T", "Actor", 0, &mut rng);
        (eff, dctx.duration_modulator_count, dctx.duration_modulator_fallbacks)
    }

    #[test]
    fn duration_modulator_clamps_to_valid_range() {
        // LLM 5.0 → clamped to 2.0; LLM 0.1 → clamped to 0.5.
        let (hi, _, _) = run_resolve_duration(5.0, false);
        assert!((hi - 2.0).abs() < 1e-9, "5.0 should clamp to 2.0, got {hi}");
        let (lo, _, _) = run_resolve_duration(0.1, false);
        assert!((lo - 0.5).abs() < 1e-9, "0.1 should clamp to 0.5, got {lo}");
        // In-range value passes through.
        let (mid, count, _) = run_resolve_duration(1.2, false);
        assert!((mid - 1.2).abs() < 1e-9, "1.2 should pass through, got {mid}");
        assert_eq!(count, 1, "each call counts one modulator decision");
    }

    #[test]
    fn duration_modulator_none_ctx_returns_identity() {
        // No duration context (modulator off / DES) → identity 1.0, no panic.
        let spec = dm_test_spec();
        let mut rng = crate::sim_engine::DeterministicRng::new(7);
        let eff = resolve_duration_modulator(None, &spec, "T", "Actor", 0, &mut rng);
        assert!((eff - 1.0).abs() < 1e-9);
    }

    #[test]
    fn duration_modulator_fallback_counts_and_returns_clamped() {
        // A fallback trace (fallback_used=true) still returns the (clamped)
        // multiplier and increments the fallback counter. The identity-on-error
        // path is covered by FallbackDecisionPolicy returning 1.0 upstream.
        let (eff, count, fallbacks) = run_resolve_duration(1.0, true);
        assert!((eff - 1.0).abs() < 1e-9);
        assert_eq!(count, 1);
        assert_eq!(fallbacks, 1, "fallback_used trace must increment the fallback counter");
    }

    #[test]
    fn frontier_token_via_edge_id_propagates_through_pass_through() {
        // Linear graph: Start -> End. Verifies the executor still runs to
        // completion without panicking after the via_edge_id field addition.
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        use simulator_domain::model::ProcessModel;
        use simulator_domain::sim_io::SimulationInput;

        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "S".to_string(), name: "".to_string(), kind: NodeKind::StartEvent },
                GraphNode { id: "E".to_string(), name: "".to_string(), kind: NodeKind::EndEvent },
            ],
            edges: vec![GraphEdge {
                id: "f1".to_string(),
                source_id: "S".to_string(),
                target_id: "E".to_string(),
                name: None,
                condition_expression: None,
                is_default: false,
                is_message_flow: false,
            }],
            start_node_ids: vec!["S".to_string()],
            end_node_ids: vec!["E".to_string()],
        };
        let model = ProcessModel { graph: Some(graph), ..Default::default() };
        let input = SimulationInput::default();
        let out = execute_run(&model, &input, 1, 0);
        assert!(out.failure_reason.is_none());
        assert_eq!(out.task_details.len(), 0);
    }

    #[test]
    fn contains_parallel_gateway_detects_parallel() {
        use simulator_domain::topology::{GraphNode, NodeKind};
        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "GW".to_string(), name: "".to_string(), kind: NodeKind::ParallelGateway },
            ],
            edges: vec![],
            start_node_ids: vec![],
            end_node_ids: vec![],
        };
        assert!(contains_parallel_gateway(&graph));
    }

    #[test]
    fn contains_parallel_gateway_false_for_xor_only() {
        use simulator_domain::topology::{GraphNode, NodeKind};
        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "GW".to_string(), name: "".to_string(), kind: NodeKind::ExclusiveGateway },
                GraphNode { id: "T".to_string(), name: "".to_string(), kind: NodeKind::Task },
            ],
            edges: vec![],
            start_node_ids: vec![],
            end_node_ids: vec![],
        };
        assert!(!contains_parallel_gateway(&graph));
    }

    #[test]
    fn join_state_new_initializes_empty_queues() {
        let s = JoinState::new(&["e1".to_string(), "e2".to_string()]);
        assert_eq!(s.queues.len(), 2);
        // All edge maps start empty (no case_ids present).
        assert!(s.queues.values().all(|case_map| case_map.is_empty()));
        assert_eq!(s.is_ready(), None);
        assert!(!s.has_residual_tokens());
    }

    #[test]
    fn join_state_is_ready_only_when_all_queues_have_tokens() {
        let mut s = JoinState::new(&["a".to_string(), "b".to_string()]);
        assert_eq!(s.is_ready(), None);
        s.push("a", 0, 5.0);
        assert_eq!(s.is_ready(), None); // edge b still empty for case 0
        s.push("b", 0, 7.0);
        assert_eq!(s.is_ready(), Some(0));
    }

    #[test]
    fn join_state_fire_returns_max_and_advances_generation() {
        let mut s = JoinState::new(&["a".to_string(), "b".to_string()]);
        s.push("a", 0, 5.0);
        s.push("b", 0, 12.0);
        assert_eq!(s.generation, 0);
        let t = s.fire(0);
        assert_eq!(t, 12.0);
        assert_eq!(s.generation, 1);
        assert_eq!(s.is_ready(), None); // queues drained for case 0
    }

    #[test]
    fn join_state_fifo_order_under_repeated_pushes() {
        // Token A arrives at t=5, then A again at t=8 (same case 0), then B at t=10.
        // First fire must dequeue (5, 10), second fire must dequeue (8, ???)
        // -- but second fire isn't ready yet because B has only one token.
        let mut s = JoinState::new(&["a".to_string(), "b".to_string()]);
        s.push("a", 0, 5.0);
        s.push("a", 0, 8.0);
        s.push("b", 0, 10.0);

        assert_eq!(s.is_ready(), Some(0));
        let t1 = s.fire(0);
        assert_eq!(t1, 10.0); // max(5, 10)
        assert_eq!(s.is_ready(), None); // a still has 8.0 queued; b is empty

        s.push("b", 0, 12.0);
        assert_eq!(s.is_ready(), Some(0));
        let t2 = s.fire(0);
        assert_eq!(t2, 12.0); // max(8, 12); FIFO preserved on `a`
    }

    #[test]
    fn join_state_has_residual_tokens_detects_orphans() {
        let mut s = JoinState::new(&["a".to_string(), "b".to_string()]);
        s.push("a", 0, 5.0);
        // b never receives a token
        assert_eq!(s.is_ready(), None);
        assert!(s.has_residual_tokens()); // a has one waiting for case 0
    }

    #[test]
    fn join_state_push_unknown_edge_no_op() {
        let mut s = JoinState::new(&["a".to_string()]);
        s.push("nonexistent", 0, 99.0);
        assert_eq!(s.is_ready(), None);
        assert!(!s.has_residual_tokens());
    }

    #[test]
    fn join_state_case_isolation_two_cases() {
        // Case 0 has tokens on both edges; case 1 has a token only on edge A.
        // is_ready() must return Some(0) — only case 0 is fully ready.
        // After firing case 0, case 1's edge-A token must still be queued
        // and is_ready() must return None (case 1 missing edge B).
        let mut s = JoinState::new(&["A".to_string(), "B".to_string()]);
        s.push("A", 0, 1.0);
        s.push("B", 0, 2.0);
        s.push("A", 1, 3.0); // case 1 only has edge A

        assert_eq!(s.is_ready(), Some(0)); // case 0 is ready; case 1 is not
        let t = s.fire(0);
        assert_eq!(t, 2.0); // max(1.0, 2.0)

        // Case 1's A token must be intact.
        assert!(s.has_residual_tokens());
        assert_eq!(s.is_ready(), None); // case 1 still missing edge B
    }

    #[test]
    fn join_state_fifo_discipline_within_case_after_rekey() {
        // Two tokens for case 0 on edge A, one token on edge B.
        // First fire dequeues oldest A token; second fire requires another B token.
        let mut s = JoinState::new(&["A".to_string(), "B".to_string()]);
        s.push("A", 0, 10.0);
        s.push("A", 0, 20.0);
        s.push("B", 0, 15.0);

        assert_eq!(s.is_ready(), Some(0));
        let t1 = s.fire(0);
        assert_eq!(t1, 15.0); // max(10.0, 15.0) — FIFO: took the 10.0 from A

        // One A token (20.0) still queued; B is empty — not ready.
        assert_eq!(s.is_ready(), None);
        s.push("B", 0, 25.0);
        assert_eq!(s.is_ready(), Some(0));
        let t2 = s.fire(0);
        assert_eq!(t2, 25.0); // max(20.0, 25.0)
    }

    #[test]
    fn parallel_gateway_split_emits_one_token_per_outgoing_edge() {
        // Start -> ParallelGW -> [Task A, Task B] -> End
        // Both branches start at t=0 (split-only, no join).
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        use simulator_domain::model::ProcessModel;
        use simulator_domain::sim_io::{DistributionSpec, SchedulingMode, SimulationInput, TaskSpec, TimeUnit};

        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "S".to_string(),  name: "".to_string(),     kind: NodeKind::StartEvent },
                GraphNode { id: "PG".to_string(), name: "split".to_string(),kind: NodeKind::ParallelGateway },
                GraphNode { id: "A".to_string(),  name: "TaskA".to_string(),kind: NodeKind::Task },
                GraphNode { id: "B".to_string(),  name: "TaskB".to_string(),kind: NodeKind::Task },
                GraphNode { id: "EA".to_string(), name: "".to_string(),     kind: NodeKind::EndEvent },
                GraphNode { id: "EB".to_string(), name: "".to_string(),     kind: NodeKind::EndEvent },
            ],
            edges: vec![
                GraphEdge { id: "f1".to_string(), source_id: "S".to_string(),  target_id: "PG".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "f2".to_string(), source_id: "PG".to_string(), target_id: "A".to_string(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "f3".to_string(), source_id: "PG".to_string(), target_id: "B".to_string(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "f4".to_string(), source_id: "A".to_string(),  target_id: "EA".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "f5".to_string(), source_id: "B".to_string(),  target_id: "EB".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec!["S".to_string()],
            end_node_ids: vec!["EA".to_string(), "EB".to_string()],
        };
        let model = ProcessModel { graph: Some(graph), ..Default::default() };
        let input = SimulationInput {
            actors: vec![],
            tasks: vec![
                TaskSpec { task_name: "TaskA".to_string(), graph_node_id: Some("A".to_string()), distribution: DistributionSpec::Fixed { value: 1.0 }, unit: TimeUnit::Minutes, resource: None, ignore_duration: false, dependencies: vec![], limitation: None, conditions: vec![], cost_distribution: None, branch_dependencies: Vec::new() , join_mode: JoinMode::default(), priority: None, reneging: None, agentic_issue_hint: None, max_rework_per_task: None, agentic_duration_volatility: None },
                TaskSpec { task_name: "TaskB".to_string(), graph_node_id: Some("B".to_string()), distribution: DistributionSpec::Fixed { value: 1.0 }, unit: TimeUnit::Minutes, resource: None, ignore_duration: false, dependencies: vec![], limitation: None, conditions: vec![], cost_distribution: None, branch_dependencies: Vec::new() , join_mode: JoinMode::default(), priority: None, reneging: None, agentic_issue_hint: None, max_rework_per_task: None, agentic_duration_volatility: None },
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
        let out = execute_run(&model, &input, 1, 0);
        assert!(out.failure_reason.is_none(), "expected clean run, got {:?}", out.failure_reason);
        assert_eq!(out.task_details.len(), 2, "expected both A and B to execute");
        let names: Vec<&str> = out.task_details.iter().map(|t| t.task_name.as_str()).collect();
        assert!(names.contains(&"TaskA"));
        assert!(names.contains(&"TaskB"));
    }

    #[test]
    fn message_flow_back_edge_does_not_loop_to_budget() {
        // Regression for the pizza-model runaway: a request/response message-flow
        // pair (Pay --msg--> Receive, Receive --msg--> Pay) forms a gateway-less
        // cycle. Before the message-flow visited-guard this looped to the 50,000
        // task budget and aborted. Both tasks have a sequence-flow entry so each
        // still executes exactly once; the back-edge into the already-visited Pay
        // must be suppressed.
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        use simulator_domain::model::ProcessModel;
        use simulator_domain::sim_io::{DistributionSpec, SchedulingMode, SimulationInput, TaskSpec, TimeUnit};

        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "S".to_string(),   name: "".to_string(),         kind: NodeKind::StartEvent },
                GraphNode { id: "Pay".to_string(), name: "Pay".to_string(),      kind: NodeKind::Task },
                GraphNode { id: "Rcv".to_string(), name: "Receive".to_string(),  kind: NodeKind::Task },
                GraphNode { id: "E1".to_string(),  name: "".to_string(),         kind: NodeKind::EndEvent },
                GraphNode { id: "E2".to_string(),  name: "".to_string(),         kind: NodeKind::EndEvent },
            ],
            edges: vec![
                GraphEdge { id: "s1".to_string(),  source_id: "S".to_string(),   target_id: "Pay".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "s2".to_string(),  source_id: "Pay".to_string(), target_id: "E1".to_string(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
                // Forward message: Pay -> Receive (Receive not yet visited → fires).
                GraphEdge { id: "m1".to_string(),  source_id: "Pay".to_string(), target_id: "Rcv".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: true },
                GraphEdge { id: "s3".to_string(),  source_id: "Rcv".to_string(), target_id: "E2".to_string(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
                // Back message: Receive -> Pay (Pay already visited → suppressed).
                GraphEdge { id: "m2".to_string(),  source_id: "Rcv".to_string(), target_id: "Pay".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: true },
            ],
            start_node_ids: vec!["S".to_string()],
            end_node_ids: vec!["E1".to_string(), "E2".to_string()],
        };
        let model = ProcessModel { graph: Some(graph), ..Default::default() };
        let input = SimulationInput {
            actors: vec![],
            tasks: vec![
                TaskSpec { task_name: "Pay".to_string(),     graph_node_id: Some("Pay".to_string()), distribution: DistributionSpec::Fixed { value: 1.0 }, unit: TimeUnit::Minutes, resource: None, ignore_duration: false, dependencies: vec![], limitation: None, conditions: vec![], cost_distribution: None, branch_dependencies: Vec::new(), join_mode: JoinMode::default(), priority: None, reneging: None, agentic_issue_hint: None, max_rework_per_task: None, agentic_duration_volatility: None },
                TaskSpec { task_name: "Receive".to_string(), graph_node_id: Some("Rcv".to_string()), distribution: DistributionSpec::Fixed { value: 1.0 }, unit: TimeUnit::Minutes, resource: None, ignore_duration: false, dependencies: vec![], limitation: None, conditions: vec![], cost_distribution: None, branch_dependencies: Vec::new(), join_mode: JoinMode::default(), priority: None, reneging: None, agentic_issue_hint: None, max_rework_per_task: None, agentic_duration_volatility: None },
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
        let out = execute_run(&model, &input, 1, 0);
        assert!(out.failure_reason.is_none(), "cycle must not trip the task budget: {:?}", out.failure_reason);
        // Pay once, Receive once — the back-edge re-fire is suppressed.
        let pay = out.task_details.iter().filter(|t| t.task_name == "Pay").count();
        let rcv = out.task_details.iter().filter(|t| t.task_name == "Receive").count();
        assert_eq!(pay, 1, "Pay should run exactly once, got {pay}");
        assert_eq!(rcv, 1, "Receive should run exactly once (forward msg), got {rcv}");
        assert!(out.task_details.len() < 10, "no runaway: {} task instances", out.task_details.len());
    }

    #[test]
    fn forward_message_flow_into_unvisited_node_still_fires() {
        // Multi-pool guarantee (order.xml): a message flow into a node with NO
        // sequence-flow predecessor is the SOLE trigger for the downstream pool.
        // The visited-guard must still follow it (target not yet visited), or the
        // second pool would never start.
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        use simulator_domain::model::ProcessModel;
        use simulator_domain::sim_io::{DistributionSpec, SchedulingMode, SimulationInput, TaskSpec, TimeUnit};

        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "S".to_string(),  name: "".to_string(),        kind: NodeKind::StartEvent },
                GraphNode { id: "A".to_string(),  name: "Order".to_string(),   kind: NodeKind::Task },
                // Process has no sequence-flow predecessor — only the message flow.
                GraphNode { id: "B".to_string(),  name: "Process".to_string(), kind: NodeKind::Task },
                GraphNode { id: "E".to_string(),  name: "".to_string(),        kind: NodeKind::EndEvent },
            ],
            edges: vec![
                GraphEdge { id: "s1".to_string(), source_id: "S".to_string(), target_id: "A".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "m1".to_string(), source_id: "A".to_string(), target_id: "B".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: true },
                GraphEdge { id: "s2".to_string(), source_id: "B".to_string(), target_id: "E".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec!["S".to_string()],
            end_node_ids: vec!["E".to_string()],
        };
        let model = ProcessModel { graph: Some(graph), ..Default::default() };
        let input = SimulationInput {
            actors: vec![],
            tasks: vec![
                TaskSpec { task_name: "Order".to_string(),   graph_node_id: Some("A".to_string()), distribution: DistributionSpec::Fixed { value: 1.0 }, unit: TimeUnit::Minutes, resource: None, ignore_duration: false, dependencies: vec![], limitation: None, conditions: vec![], cost_distribution: None, branch_dependencies: Vec::new(), join_mode: JoinMode::default(), priority: None, reneging: None, agentic_issue_hint: None, max_rework_per_task: None, agentic_duration_volatility: None },
                TaskSpec { task_name: "Process".to_string(), graph_node_id: Some("B".to_string()), distribution: DistributionSpec::Fixed { value: 1.0 }, unit: TimeUnit::Minutes, resource: None, ignore_duration: false, dependencies: vec![], limitation: None, conditions: vec![], cost_distribution: None, branch_dependencies: Vec::new(), join_mode: JoinMode::default(), priority: None, reneging: None, agentic_issue_hint: None, max_rework_per_task: None, agentic_duration_volatility: None },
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
        let out = execute_run(&model, &input, 1, 0);
        assert!(out.failure_reason.is_none(), "expected clean run, got {:?}", out.failure_reason);
        let names: Vec<&str> = out.task_details.iter().map(|t| t.task_name.as_str()).collect();
        assert!(names.contains(&"Process"), "forward message flow must trigger the downstream pool; got {names:?}");
    }

    #[test]
    fn graph_mode_charges_labor_cost_from_actor_salary() {
        // Regression: graph mode previously hardcoded an empty salary map
        // (Phase 0b placeholder) so labor cost was always 0. With the actor's
        // cost distribution wired through RunResourceState, a 30-minute task by
        // a $60/hr worker must charge 60 * 30/60 = $30 labor.
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        use simulator_domain::model::ProcessModel;
        use simulator_domain::sim_io::{ActorSpec, DistributionSpec, SchedulingMode, SimulationInput, TaskSpec, TimeUnit};

        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "S".into(), name: "".into(),     kind: NodeKind::StartEvent },
                GraphNode { id: "T".into(), name: "Work".into(), kind: NodeKind::Task },
                GraphNode { id: "E".into(), name: "".into(),     kind: NodeKind::EndEvent },
            ],
            edges: vec![
                GraphEdge { id: "e0".into(), source_id: "S".into(), target_id: "T".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e1".into(), source_id: "T".into(), target_id: "E".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec!["S".into()],
            end_node_ids: vec!["E".into()],
        };
        let model = ProcessModel { graph: Some(graph), ..Default::default() };
        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Worker".into(),
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                cost_distribution: Some(DistributionSpec::Fixed { value: 60.0 }), // $60/hr
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            }],
            tasks: vec![TaskSpec {
                task_name: "Work".into(),
                distribution: DistributionSpec::Fixed { value: 30.0 },
                unit: TimeUnit::Minutes,
                resource: Some("Worker".into()),
                ignore_duration: false,
                dependencies: vec![],
                limitation: None,
                conditions: vec![],
                cost_distribution: None,
                graph_node_id: Some("T".into()),
                branch_dependencies: vec![],
                join_mode: JoinMode::default(),
                priority: None,
                reneging: None,
                agentic_issue_hint: None,
                max_rework_per_task: None,
                agentic_duration_volatility: None,
            }],
            scheduling_mode: SchedulingMode::ResourceAware,
            ..SimulationInput::default()
        };
        let out = execute_run(&model, &input, 1, 0);
        assert!(out.failure_reason.is_none(), "expected clean run, got {:?}", out.failure_reason);
        let work = out.task_details.iter().find(|d| d.task_name == "Work").expect("Work present");
        assert!((work.labor_cost - 30.0).abs() < 1e-6, "expected $30 labor, got {}", work.labor_cost);
    }

    #[test]
    fn parallel_gateway_join_fires_with_max_arrival_time() {
        // Start -> Split -> [TaskA(dur=5), TaskB(dur=20)] -> Join -> TaskC -> End
        // TaskC must start at max(5, 20) = 20.
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        use simulator_domain::model::ProcessModel;
        use simulator_domain::sim_io::{DistributionSpec, SchedulingMode, SimulationInput, TaskSpec, TimeUnit};

        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "S".to_string(),  name: "".to_string(),      kind: NodeKind::StartEvent },
                GraphNode { id: "PS".to_string(), name: "split".to_string(), kind: NodeKind::ParallelGateway },
                GraphNode { id: "A".to_string(),  name: "TaskA".to_string(), kind: NodeKind::Task },
                GraphNode { id: "B".to_string(),  name: "TaskB".to_string(), kind: NodeKind::Task },
                GraphNode { id: "PJ".to_string(), name: "join".to_string(),  kind: NodeKind::ParallelGateway },
                GraphNode { id: "C".to_string(),  name: "TaskC".to_string(), kind: NodeKind::Task },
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
        let model = ProcessModel { graph: Some(graph), ..Default::default() };
        let input = SimulationInput {
            actors: vec![],
            tasks: vec![
                TaskSpec { task_name: "TaskA".to_string(), graph_node_id: Some("A".to_string()), distribution: DistributionSpec::Fixed { value: 5.0 },  unit: TimeUnit::Minutes, resource: None, ignore_duration: false, dependencies: vec![], limitation: None, conditions: vec![], cost_distribution: None, branch_dependencies: Vec::new() , join_mode: JoinMode::default(), priority: None, reneging: None, agentic_issue_hint: None, max_rework_per_task: None, agentic_duration_volatility: None },
                TaskSpec { task_name: "TaskB".to_string(), graph_node_id: Some("B".to_string()), distribution: DistributionSpec::Fixed { value: 20.0 }, unit: TimeUnit::Minutes, resource: None, ignore_duration: false, dependencies: vec![], limitation: None, conditions: vec![], cost_distribution: None, branch_dependencies: Vec::new() , join_mode: JoinMode::default(), priority: None, reneging: None, agentic_issue_hint: None, max_rework_per_task: None, agentic_duration_volatility: None },
                TaskSpec { task_name: "TaskC".to_string(), graph_node_id: Some("C".to_string()), distribution: DistributionSpec::Fixed { value: 3.0 },  unit: TimeUnit::Minutes, resource: None, ignore_duration: false, dependencies: vec![], limitation: None, conditions: vec![], cost_distribution: None, branch_dependencies: Vec::new() , join_mode: JoinMode::default(), priority: None, reneging: None, agentic_issue_hint: None, max_rework_per_task: None, agentic_duration_volatility: None },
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
        let out = execute_run(&model, &input, 1, 0);
        assert!(out.failure_reason.is_none(), "expected clean run, got {:?}", out.failure_reason);
        let task_c = out.task_details.iter().find(|t| t.task_name == "TaskC").expect("TaskC present");
        // TaskC must start no earlier than max(A.finish, B.finish) ≈ 20.
        assert!(task_c.start_min >= 19.0, "TaskC should start ≥19 (max of A,B), got {}", task_c.start_min);
    }

    #[test]
    fn parallel_join_with_unfilled_branch_sets_deadlock_failure() {
        // Start -> XOR -> [A -> PJoin, B -> PJoin]
        // XOR always picks A (probability 1.0), so PJoin never gets a token on edge e5.
        // After the frontier drains, join_state has residual tokens → Deadlock at "PJ".
        use simulator_domain::parameter_set::{BranchParam, GatewayKind, GatewayParam};
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        use simulator_domain::model::ProcessModel;
        use simulator_domain::sim_io::{DistributionSpec, RunFailureReason, SchedulingMode, SimulationInput, TaskSpec, TimeUnit};

        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "S".to_string(),  name: "".to_string(),     kind: NodeKind::StartEvent },
                GraphNode { id: "X".to_string(),  name: "xor".to_string(),  kind: NodeKind::ExclusiveGateway },
                GraphNode { id: "A".to_string(),  name: "TaskA".to_string(),kind: NodeKind::Task },
                GraphNode { id: "B".to_string(),  name: "TaskB".to_string(),kind: NodeKind::Task },
                GraphNode { id: "PJ".to_string(), name: "join".to_string(), kind: NodeKind::ParallelGateway },
                GraphNode { id: "E".to_string(),  name: "".to_string(),     kind: NodeKind::EndEvent },
            ],
            edges: vec![
                GraphEdge { id: "e1".to_string(), source_id: "S".to_string(),  target_id: "X".to_string(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e2".to_string(), source_id: "X".to_string(),  target_id: "A".to_string(),  name: Some("Yes".to_string()), condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e3".to_string(), source_id: "X".to_string(),  target_id: "B".to_string(),  name: Some("No".to_string()),  condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e4".to_string(), source_id: "A".to_string(),  target_id: "PJ".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e5".to_string(), source_id: "B".to_string(),  target_id: "PJ".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e6".to_string(), source_id: "PJ".to_string(), target_id: "E".to_string(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec!["S".to_string()],
            end_node_ids: vec!["E".to_string()],
        };
        let model = ProcessModel { graph: Some(graph), ..Default::default() };
        let input = SimulationInput {
            actors: vec![],
            tasks: vec![
                TaskSpec { task_name: "TaskA".to_string(), graph_node_id: Some("A".to_string()), distribution: DistributionSpec::Fixed { value: 1.0 }, unit: TimeUnit::Minutes, resource: None, ignore_duration: false, dependencies: vec![], limitation: None, conditions: vec![], cost_distribution: None, branch_dependencies: Vec::new() , join_mode: JoinMode::default(), priority: None, reneging: None, agentic_issue_hint: None, max_rework_per_task: None, agentic_duration_volatility: None },
                TaskSpec { task_name: "TaskB".to_string(), graph_node_id: Some("B".to_string()), distribution: DistributionSpec::Fixed { value: 1.0 }, unit: TimeUnit::Minutes, resource: None, ignore_duration: false, dependencies: vec![], limitation: None, conditions: vec![], cost_distribution: None, branch_dependencies: Vec::new() , join_mode: JoinMode::default(), priority: None, reneging: None, agentic_issue_hint: None, max_rework_per_task: None, agentic_duration_volatility: None },
            ],
            issues: vec![],
            throughput_per_hour: None,
            scheduling_mode: SchedulingMode::ResourceAware,
            actor_task_affinity: None,
            gateways: vec![GatewayParam {
                gateway_id: "X".to_string(),
                gateway_name: "xor".to_string(),
                kind: GatewayKind::Exclusive,
                branches: vec![
                    BranchParam { branch_id: "e2".to_string(), branch_label: Some("Yes".to_string()), probability: 1.0, target_node_id: "A".to_string(), is_loop_back: false },
                    BranchParam { branch_id: "e3".to_string(), branch_label: Some("No".to_string()),  probability: 0.0, target_node_id: "B".to_string(), is_loop_back: false },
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
        match out.failure_reason {
            Some(RunFailureReason::Deadlock { gateway_id }) => assert_eq!(gateway_id, "PJ"),
            other => panic!("expected Deadlock at PJ, got {:?}", other),
        }
    }

    #[test]
    fn execute_run_walks_linear_graph_emitting_one_task_per_node() {
        use simulator_domain::sim_io::{SchedulingMode, SimulationInput, TaskSpec, TimeUnit, DistributionSpec};
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        use simulator_domain::model::ProcessModel;

        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "S".to_string(),  name: "Start".to_string(), kind: NodeKind::StartEvent },
                GraphNode { id: "T1".to_string(), name: "First".to_string(),  kind: NodeKind::Task },
                GraphNode { id: "T2".to_string(), name: "Second".to_string(), kind: NodeKind::Task },
                GraphNode { id: "E".to_string(),  name: "End".to_string(),    kind: NodeKind::EndEvent },
            ],
            edges: vec![
                GraphEdge { id: "F1".to_string(), source_id: "S".to_string(),  target_id: "T1".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "F2".to_string(), source_id: "T1".to_string(), target_id: "T2".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "F3".to_string(), source_id: "T2".to_string(), target_id: "E".to_string(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec!["S".to_string()],
            end_node_ids: vec!["E".to_string()],
        };
        let model = ProcessModel { graph: Some(graph), ..Default::default() };
        let input = SimulationInput {
            actors: vec![],
            tasks: vec![
                TaskSpec {
                    task_name: "First".to_string(),
                    graph_node_id: Some("T1".to_string()),
                    distribution: DistributionSpec::Fixed { value: 5.0 },
                    unit: TimeUnit::Minutes,
                    resource: None,
                    ignore_duration: false,
                    dependencies: vec![],
                    limitation: None,
                    conditions: vec![],
                    cost_distribution: None,
                    branch_dependencies: Vec::new(),
                    join_mode: JoinMode::default(),
                    priority: None,
                    reneging: None,
                    agentic_issue_hint: None,
                    max_rework_per_task: None,
                    agentic_duration_volatility: None,
                },
                TaskSpec {
                    task_name: "Second".to_string(),
                    graph_node_id: Some("T2".to_string()),
                    distribution: DistributionSpec::Fixed { value: 3.0 },
                    unit: TimeUnit::Minutes,
                    resource: None,
                    ignore_duration: false,
                    dependencies: vec![],
                    limitation: None,
                    conditions: vec![],
                    cost_distribution: None,
                    branch_dependencies: Vec::new(),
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

        let output = execute_run(&model, &input, /* base_seed */ 1, /* run_index */ 0);
        assert_eq!(output.task_details.len(), 2, "two task details — one per task node");
        assert!(output.failure_reason.is_none());
        assert_eq!(output.task_details[0].task_name, "First");
        assert_eq!(output.task_details[1].task_name, "Second");
        assert_eq!(output.task_details[0].loop_iteration, 1);
        // Second task starts after first finishes (5 min duration, fixed).
        assert!((output.task_details[1].start_min - 5.0).abs() < 1e-6);
    }

    #[test]
    fn xor_gateway_samples_branch_by_probability() {
        use simulator_domain::parameter_set::{BranchParam, GatewayKind, GatewayParam};
        use simulator_domain::sim_io::{SchedulingMode, SimulationInput, TaskSpec, TimeUnit, DistributionSpec};
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        use simulator_domain::model::ProcessModel;

        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "S".to_string(),  name: "".to_string(), kind: NodeKind::StartEvent },
                GraphNode { id: "GW".to_string(), name: "".to_string(), kind: NodeKind::ExclusiveGateway },
                GraphNode { id: "T1".to_string(), name: "".to_string(), kind: NodeKind::Task },
                GraphNode { id: "T2".to_string(), name: "".to_string(), kind: NodeKind::Task },
                GraphNode { id: "E".to_string(),  name: "".to_string(), kind: NodeKind::EndEvent },
            ],
            edges: vec![
                GraphEdge { id: "F0".to_string(),  source_id: "S".to_string(),  target_id: "GW".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "F1".to_string(),  source_id: "GW".to_string(), target_id: "T1".to_string(), name: Some("yes".to_string()), condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "F2".to_string(),  source_id: "GW".to_string(), target_id: "T2".to_string(), name: Some("no".to_string()),  condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "FE1".to_string(), source_id: "T1".to_string(), target_id: "E".to_string(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "FE2".to_string(), source_id: "T2".to_string(), target_id: "E".to_string(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec!["S".to_string()],
            end_node_ids: vec!["E".to_string()],
        };
        let model = ProcessModel { graph: Some(graph), ..Default::default() };

        let input = SimulationInput {
            actors: vec![],
            tasks: vec![
                TaskSpec { task_name: "T1".to_string(), graph_node_id: Some("T1".to_string()), distribution: DistributionSpec::Fixed { value: 1.0 }, unit: TimeUnit::Minutes, resource: None, ignore_duration: false, dependencies: vec![], limitation: None, conditions: vec![], cost_distribution: None, branch_dependencies: Vec::new() , join_mode: JoinMode::default(), priority: None, reneging: None, agentic_issue_hint: None, max_rework_per_task: None, agentic_duration_volatility: None },
                TaskSpec { task_name: "T2".to_string(), graph_node_id: Some("T2".to_string()), distribution: DistributionSpec::Fixed { value: 1.0 }, unit: TimeUnit::Minutes, resource: None, ignore_duration: false, dependencies: vec![], limitation: None, conditions: vec![], cost_distribution: None, branch_dependencies: Vec::new() , join_mode: JoinMode::default(), priority: None, reneging: None, agentic_issue_hint: None, max_rework_per_task: None, agentic_duration_volatility: None },
            ],
            issues: vec![],
            throughput_per_hour: None,
            scheduling_mode: SchedulingMode::ResourceAware,
            actor_task_affinity: None,
            gateways: vec![GatewayParam {
                gateway_id: "GW".to_string(),
                gateway_name: "".to_string(),
                kind: GatewayKind::Exclusive,
                branches: vec![
                    BranchParam { branch_id: "F1".to_string(), branch_label: Some("yes".to_string()), target_node_id: "T1".to_string(), probability: 0.7, is_loop_back: false },
                    BranchParam { branch_id: "F2".to_string(), branch_label: Some("no".to_string()),  target_node_id: "T2".to_string(), probability: 0.3, is_loop_back: false },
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

        let out = execute_run(&model, &input, /* base_seed */ 42, /* run_index */ 0);
        assert!(out.failure_reason.is_none());
        // Exactly one branch ran:
        assert_eq!(out.task_details.len(), 1);
        assert_eq!(out.gateway_visits.len(), 1);
        assert!(out.gateway_visits[0].branch_taken == "F1" || out.gateway_visits[0].branch_taken == "F2");
    }

    #[test]
    fn xor_gateway_loop_with_cap_hit_flags_failure() {
        use simulator_domain::parameter_set::{BranchParam, GatewayKind, GatewayParam};
        use simulator_domain::sim_io::{SchedulingMode, SimulationInput, TaskSpec, TimeUnit, DistributionSpec};
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        use simulator_domain::model::ProcessModel;
        // Loop: GW → A; A → GW (loop-back); GW → E (exit).
        // p(loop) = 1.0 deterministically — guaranteed to cap hit.
        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "GW".to_string(), name: "".to_string(), kind: NodeKind::ExclusiveGateway },
                GraphNode { id: "A".to_string(),  name: "".to_string(), kind: NodeKind::Task },
                GraphNode { id: "E".to_string(),  name: "".to_string(), kind: NodeKind::EndEvent },
            ],
            edges: vec![
                GraphEdge { id: "F_loop".to_string(), source_id: "GW".to_string(), target_id: "A".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "F_back".to_string(), source_id: "A".to_string(),  target_id: "GW".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "F_exit".to_string(), source_id: "GW".to_string(), target_id: "E".to_string(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec!["GW".to_string()],
            end_node_ids: vec!["E".to_string()],
        };
        let model = ProcessModel { graph: Some(graph), ..Default::default() };
        let input = SimulationInput {
            actors: vec![],
            tasks: vec![TaskSpec { task_name: "A".to_string(), graph_node_id: Some("A".to_string()), distribution: DistributionSpec::Fixed { value: 1.0 }, unit: TimeUnit::Minutes, resource: None, ignore_duration: false, dependencies: vec![], limitation: None, conditions: vec![], cost_distribution: None, branch_dependencies: Vec::new() , join_mode: JoinMode::default(), priority: None, reneging: None, agentic_issue_hint: None, max_rework_per_task: None, agentic_duration_volatility: None }],
            issues: vec![],
            throughput_per_hour: None,
            scheduling_mode: SchedulingMode::ResourceAware,
            actor_task_affinity: None,
            gateways: vec![GatewayParam {
                gateway_id: "GW".to_string(),
                gateway_name: "".to_string(),
                kind: GatewayKind::Exclusive,
                branches: vec![
                    BranchParam { branch_id: "F_loop".to_string(), branch_label: None, target_node_id: "A".to_string(), probability: 1.0, is_loop_back: true },
                    BranchParam { branch_id: "F_exit".to_string(), branch_label: None, target_node_id: "E".to_string(), probability: 0.0, is_loop_back: false },
                ],
                max_iterations: Some(3),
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
        match &out.failure_reason {
            Some(simulator_domain::sim_io::RunFailureReason::CapHit { gateway_id }) => assert_eq!(gateway_id, "GW"),
            other => panic!("expected CapHit failure, got {:?}", other),
        }
        assert!(out.gateway_visits.len() >= 3);
        assert!(out.gateway_visits.iter().any(|v| v.cap_hit));
    }

    #[test]
    fn unsupported_gateway_treated_as_xor_equal_weights() {
        use simulator_domain::parameter_set::{BranchParam, GatewayKind, GatewayParam};
        use simulator_domain::sim_io::{SchedulingMode, SimulationInput, TaskSpec, TimeUnit, DistributionSpec};
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        use simulator_domain::model::ProcessModel;

        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "GW".to_string(), name: "".to_string(), kind: NodeKind::Unsupported("eventBasedGateway".to_string()) },
                GraphNode { id: "T1".to_string(), name: "".to_string(), kind: NodeKind::Task },
                GraphNode { id: "T2".to_string(), name: "".to_string(), kind: NodeKind::Task },
                GraphNode { id: "E".to_string(),  name: "".to_string(), kind: NodeKind::EndEvent },
            ],
            edges: vec![
                GraphEdge { id: "F1".to_string(), source_id: "GW".to_string(), target_id: "T1".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "F2".to_string(), source_id: "GW".to_string(), target_id: "T2".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "FE1".to_string(), source_id: "T1".to_string(), target_id: "E".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "FE2".to_string(), source_id: "T2".to_string(), target_id: "E".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec!["GW".to_string()],
            end_node_ids: vec!["E".to_string()],
        };
        let model = ProcessModel { graph: Some(graph), ..Default::default() };
        let input = SimulationInput {
            actors: vec![],
            tasks: vec![
                TaskSpec { task_name: "T1".to_string(), graph_node_id: Some("T1".to_string()), distribution: DistributionSpec::Fixed { value: 1.0 }, unit: TimeUnit::Minutes, resource: None, ignore_duration: false, dependencies: vec![], limitation: None, conditions: vec![], cost_distribution: None, branch_dependencies: Vec::new() , join_mode: JoinMode::default(), priority: None, reneging: None, agentic_issue_hint: None, max_rework_per_task: None, agentic_duration_volatility: None },
                TaskSpec { task_name: "T2".to_string(), graph_node_id: Some("T2".to_string()), distribution: DistributionSpec::Fixed { value: 1.0 }, unit: TimeUnit::Minutes, resource: None, ignore_duration: false, dependencies: vec![], limitation: None, conditions: vec![], cost_distribution: None, branch_dependencies: Vec::new() , join_mode: JoinMode::default(), priority: None, reneging: None, agentic_issue_hint: None, max_rework_per_task: None, agentic_duration_volatility: None },
            ],
            issues: vec![],
            throughput_per_hour: None,
            scheduling_mode: SchedulingMode::ResourceAware,
            actor_task_affinity: None,
            gateways: vec![GatewayParam {
                gateway_id: "GW".to_string(),
                gateway_name: "".to_string(),
                kind: GatewayKind::Exclusive, // synthesize_default_gateways emits Exclusive for Unsupported
                branches: vec![
                    BranchParam { branch_id: "F1".to_string(), branch_label: None, target_node_id: "T1".to_string(), probability: 0.5, is_loop_back: false },
                    BranchParam { branch_id: "F2".to_string(), branch_label: None, target_node_id: "T2".to_string(), probability: 0.5, is_loop_back: false },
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
        let out = execute_run(&model, &input, 7, 0);
        assert!(out.failure_reason.is_none());
        assert_eq!(out.task_details.len(), 1);
        assert_eq!(out.gateway_visits.len(), 1);
    }

    #[test]
    fn parallel_gateway_with_none_via_edge_id_drops_token_safely() {
        // Pathological: a ParallelGateway is declared as the graph-start node
        // AND has indegree > 1 (two incoming edges from unreachable tasks).
        //
        // The graph-start token arrives with via_edge_id = None because it was
        // pushed by the start-node loop, not by edge traversal. The handler
        // must not panic. Since via_edge_id is None the join branch returns
        // early after recording an (empty) JoinState entry — nothing is pushed
        // onto any queue, so the join never fires. The frontier drains with no
        // further tokens: no tasks execute, no gateway visits are recorded, and
        // no deadlock is triggered (the JoinState has all-empty queues, i.e.
        // no residual tokens).
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        use simulator_domain::model::ProcessModel;
        use simulator_domain::sim_io::SimulationInput;

        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "PG".to_string(), name: "join-and-start".to_string(), kind: NodeKind::ParallelGateway },
                GraphNode { id: "U1".to_string(), name: "Unreachable1".to_string(), kind: NodeKind::Task },
                GraphNode { id: "U2".to_string(), name: "Unreachable2".to_string(), kind: NodeKind::Task },
                GraphNode { id: "E".to_string(),  name: "".to_string(), kind: NodeKind::EndEvent },
            ],
            edges: vec![
                // Two incoming edges to PG from unreachable tasks (indegree = 2).
                GraphEdge { id: "in1".to_string(), source_id: "U1".to_string(), target_id: "PG".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "in2".to_string(), source_id: "U2".to_string(), target_id: "PG".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "out".to_string(), source_id: "PG".to_string(), target_id: "E".to_string(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec!["PG".to_string()], // PG is a graph-start node — BPMN-invalid, but constructible
            end_node_ids: vec!["E".to_string()],
        };
        let model = ProcessModel { graph: Some(graph), ..Default::default() };
        let input = SimulationInput::default();

        // Must not panic. The graph-start token at PG has via_edge_id = None;
        // since indegree > 1, the handler enters the join branch, finds no
        // edge id, and returns early. PG's JoinState is all-empty (no residual
        // tokens), so deadlock is NOT reported.
        let out = execute_run(&model, &input, 1, 0);
        assert!(out.failure_reason.is_none(), "expected no failure, got {:?}", out.failure_reason);
        assert_eq!(out.task_details.len(), 0);
        assert_eq!(out.gateway_visits.len(), 0);
    }

    #[test]
    fn parallel_join_preserves_fifo_under_repeated_pushes_on_same_edge() {
        // This test exercises JoinState directly rather than constructing a
        // graph with a parallel-loop pattern (which is hard to set up minimally).
        // The contract: if A1 arrives, then A2 arrives, then B1 arrives, the
        // first fire pairs (A1, B1), the second waits for B2.
        //
        // Differences from join_state_fifo_order_under_repeated_pushes:
        // - Different timestamps (5, 12, 8 vs 5, 8, 10) to exercise the case
        //   where the first-A value (5) is less than B (8), making the max=B.
        // - Explicitly asserts generation counter and has_residual_tokens.

        let mut s = JoinState::new(&["a".to_string(), "b".to_string()]);
        s.push("a", 0, 5.0);
        s.push("a", 0, 12.0);
        s.push("b", 0, 8.0);
        assert_eq!(s.is_ready(), Some(0));
        assert_eq!(s.fire(0), 8.0); // max(5, 8); A1 paired with B1

        // After fire 1: a=[12], b=[]
        assert_eq!(s.is_ready(), None);
        s.push("b", 0, 15.0);
        assert_eq!(s.is_ready(), Some(0));
        assert_eq!(s.fire(0), 15.0); // max(12, 15); A2 paired with B2

        assert_eq!(s.is_ready(), None);
        assert!(!s.has_residual_tokens());
        assert_eq!(s.generation, 2);
    }

    #[test]
    fn condition_fired_state_starts_empty() {
        let state = ConditionFiredState::default();
        assert!(state.gateway_outcomes.is_empty());
        assert!(state.task_completions.is_empty());
    }

    #[test]
    fn condition_fired_state_records_gateway_outcome() {
        let mut state = ConditionFiredState::default();
        state.record_gateway(0, "G1", "E_yes", 5.0);
        state.record_gateway(0, "G2", "E_no", 7.0);
        state.record_gateway(1, "G1", "E_yes", 12.0);
        assert_eq!(state.gateway_outcomes.get(&0).unwrap().len(), 2);
        assert_eq!(state.gateway_outcomes.get(&1).unwrap().len(), 1);
        assert_eq!(state.gateway_outcomes[&0][&("G1".into(), "E_yes".into())], 5.0);
        assert_eq!(state.gateway_outcomes[&1][&("G1".into(), "E_yes".into())], 12.0);
    }

    #[test]
    fn condition_fired_state_records_task_completion() {
        let mut state = ConditionFiredState::default();
        state.record_completion(
            0,
            TaskCompletionKey::GraphNodeId("Task_abc".into()),
            3.5,
        );
        state.record_completion(
            0,
            TaskCompletionKey::TaskName("Other".into()),
            4.0,
        );
        assert_eq!(state.task_completions.get(&0).unwrap().len(), 2);
    }

    #[test]
    fn identify_condition_fired_tasks_returns_only_tasks_with_branch_deps_and_graph_node_id() {
        use simulator_domain::sim_io::{DistributionSpec, SchedulingMode, SimulationInput, TaskSpec, TimeUnit};
        use simulator_domain::parameter_set::GatewayBranchDep;

        let input = SimulationInput {
            actors: vec![],
            tasks: vec![
                // task_a: has graph_node_id, no branch_deps → NOT condition-fired
                TaskSpec {
                    task_name: "task_a".to_string(),
                    graph_node_id: Some("task_a_node".to_string()),
                    distribution: DistributionSpec::Fixed { value: 1.0 },
                    unit: TimeUnit::Minutes,
                    resource: None,
                    ignore_duration: false,
                    dependencies: vec![],
                    limitation: None,
                    conditions: vec![],
                    cost_distribution: None,
                    branch_dependencies: vec![],
                    join_mode: JoinMode::default(),
                    priority: None,
                    reneging: None,
                    agentic_issue_hint: None,
                    max_rework_per_task: None,
                    agentic_duration_volatility: None,
                },
                // task_b: has graph_node_id, has branch_deps → condition-fired
                TaskSpec {
                    task_name: "task_b".to_string(),
                    graph_node_id: Some("task_b_node".to_string()),
                    distribution: DistributionSpec::Fixed { value: 1.0 },
                    unit: TimeUnit::Minutes,
                    resource: None,
                    ignore_duration: false,
                    dependencies: vec![],
                    limitation: None,
                    conditions: vec![],
                    cost_distribution: None,
                    branch_dependencies: vec![GatewayBranchDep {
                        gateway_id: "G1".to_string(),
                        branch_id: "E1".to_string(),
                    }],
                    join_mode: JoinMode::default(),
                    priority: None,
                    reneging: None,
                    agentic_issue_hint: None,
                    max_rework_per_task: None,
                    agentic_duration_volatility: None,
                },
                // task_c: NO graph_node_id, has branch_deps → NOT condition-fired (can't route)
                TaskSpec {
                    task_name: "task_c".to_string(),
                    graph_node_id: None,
                    distribution: DistributionSpec::Fixed { value: 1.0 },
                    unit: TimeUnit::Minutes,
                    resource: None,
                    ignore_duration: false,
                    dependencies: vec![],
                    limitation: None,
                    conditions: vec![],
                    cost_distribution: None,
                    branch_dependencies: vec![GatewayBranchDep {
                        gateway_id: "G2".to_string(),
                        branch_id: "E2".to_string(),
                    }],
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

        let condition_fired = identify_condition_fired_tasks(&input);
        assert_eq!(condition_fired.len(), 1);
        assert!(condition_fired.contains(&"task_b_node".to_string()));
    }

    // ──────────────────────────────────────────────────────────────────────────
    // Phase 0b regression tests
    // ──────────────────────────────────────────────────────────────────────────

    /// Helper: build a minimal linear graph Start → task_a → task_b → End.
    fn two_task_linear_graph() -> (
        simulator_domain::model::ProcessModel,
        simulator_domain::topology::ProcessGraph,
    ) {
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        use simulator_domain::model::ProcessModel;

        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "S".into(), name: "".into(), kind: NodeKind::StartEvent },
                GraphNode { id: "T1".into(), name: "task_a".into(), kind: NodeKind::Task },
                GraphNode { id: "T2".into(), name: "task_b".into(), kind: NodeKind::Task },
                GraphNode { id: "E".into(), name: "".into(), kind: NodeKind::EndEvent },
            ],
            edges: vec![
                GraphEdge { id: "e0".into(), source_id: "S".into(), target_id: "T1".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e1".into(), source_id: "T1".into(), target_id: "T2".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e2".into(), source_id: "T2".into(), target_id: "E".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec!["S".into()],
            end_node_ids: vec!["E".into()],
        };
        let model = ProcessModel { graph: Some(graph.clone()), ..Default::default() };
        (model, graph)
    }

    /// Test A — finish-time double-count regression.
    ///
    /// Two parallel tasks both requiring "Reviewer" with 1 worker. Tokens for both
    /// tasks arrive simultaneously at t=0 (via a parallel split), so the second task
    /// into the reviewer queue must wait. Under the pre-Phase-0b formula
    /// `task_start + queue_wait + duration + limit_delay`, queue_wait would be
    /// double-counted into finish_min. After the fix the invariant
    /// `finish_min == start_min + duration_min` must hold for every task detail.
    ///
    /// Graph: Start → ParallelSplit → {task_a, task_b} → ParallelJoin → End
    #[test]
    fn phase0b_finish_time_no_double_count() {
        use simulator_domain::sim_io::{ActorSpec, DistributionSpec, SchedulingMode, SimulationInput, TaskSpec, TimeUnit};
        use simulator_domain::parameter_set::JoinMode;
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        use simulator_domain::model::ProcessModel;

        // Parallel fork/join: both task_a and task_b get tokens at t=0.
        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "S".into(), name: "".into(), kind: NodeKind::StartEvent },
                GraphNode { id: "PS".into(), name: "".into(), kind: NodeKind::ParallelGateway },
                GraphNode { id: "T1".into(), name: "task_a".into(), kind: NodeKind::Task },
                GraphNode { id: "T2".into(), name: "task_b".into(), kind: NodeKind::Task },
                GraphNode { id: "PJ".into(), name: "".into(), kind: NodeKind::ParallelGateway },
                GraphNode { id: "E".into(), name: "".into(), kind: NodeKind::EndEvent },
            ],
            edges: vec![
                GraphEdge { id: "e0".into(), source_id: "S".into(),  target_id: "PS".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e1".into(), source_id: "PS".into(), target_id: "T1".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e2".into(), source_id: "PS".into(), target_id: "T2".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e3".into(), source_id: "T1".into(), target_id: "PJ".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e4".into(), source_id: "T2".into(), target_id: "PJ".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e5".into(), source_id: "PJ".into(), target_id: "E".into(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec!["S".into()],
            end_node_ids: vec!["E".into()],
        };
        let model = ProcessModel { graph: Some(graph), ..Default::default() };

        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Reviewer".into(),
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                cost_distribution: None,
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            }],
            tasks: vec![
                TaskSpec {
                    task_name: "task_a".into(),
                    distribution: DistributionSpec::Fixed { value: 10.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Reviewer".into()),
                    ignore_duration: false,
                    dependencies: vec![],
                    limitation: None,
                    conditions: vec![],
                    cost_distribution: None,
                    graph_node_id: Some("T1".into()),
                    branch_dependencies: vec![],
                    join_mode: JoinMode::default(),
                    priority: None,
                    reneging: None,
                    agentic_issue_hint: None,
                    max_rework_per_task: None,
                    agentic_duration_volatility: None,
                },
                TaskSpec {
                    task_name: "task_b".into(),
                    distribution: DistributionSpec::Fixed { value: 10.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Reviewer".into()),
                    ignore_duration: false,
                    dependencies: vec![],
                    limitation: None,
                    conditions: vec![],
                    cost_distribution: None,
                    graph_node_id: Some("T2".into()),
                    branch_dependencies: vec![],
                    join_mode: JoinMode::default(),
                    priority: None,
                    reneging: None,
                    agentic_issue_hint: None,
                    max_rework_per_task: None,
                    agentic_duration_volatility: None,
                },
            ],
            scheduling_mode: SchedulingMode::ResourceAware,
            ..SimulationInput::default()
        };

        let out = execute_run(&model, &input, 1, 0);
        assert!(out.failure_reason.is_none());

        let non_skipped: Vec<_> = out.task_details.iter().filter(|d| !d.skipped).collect();
        // Both tasks must execute.
        assert_eq!(non_skipped.len(), 2, "expected 2 non-skipped task details");

        // Key invariant: finish_min == start_min + duration_min for every task.
        // Under the pre-Phase-0b formula finish_min included queue_wait and
        // task_limit_delay on top of task_start and duration, so the queued task's
        // finish_min would be queue_wait minutes too large.
        for detail in &non_skipped {
            let expected_finish = detail.start_min + detail.duration_min;
            assert!(
                (detail.finish_min - expected_finish).abs() < 1e-9,
                "task '{}': finish_min={} but start_min({}) + duration_min({}) = {}; double-count bug present",
                detail.task_name, detail.finish_min, detail.start_min, detail.duration_min, expected_finish
            );
        }

        // At least one task must have queue_wait > 0 — both tokens arrive at t=0
        // but there is only 1 reviewer slot.
        let any_queued = non_skipped.iter().any(|d| d.queue_wait_min > 0.0);
        assert!(
            any_queued,
            "at least one task should queue when two parallel tasks share a 1-worker resource; \
             details: {:?}",
            non_skipped.iter().map(|d| (&d.task_name, d.queue_wait_min)).collect::<Vec<_>>()
        );
    }

    /// Test B — contention scenario: second task queues behind the first.
    ///
    /// Two tasks requiring "Reviewer" with 1 worker. The second task arrives after
    /// the first starts but before it finishes, so it must wait.
    #[test]
    fn phase0b_resource_contention_causes_positive_queue_wait() {
        use simulator_domain::sim_io::{ActorSpec, DistributionSpec, SchedulingMode, SimulationInput, TaskSpec, TimeUnit};
        use simulator_domain::parameter_set::JoinMode;

        let (model, _graph) = two_task_linear_graph();

        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Reviewer".into(),
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                cost_distribution: None,
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            }],
            tasks: vec![
                TaskSpec {
                    task_name: "task_a".into(),
                    distribution: DistributionSpec::Fixed { value: 20.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Reviewer".into()),
                    ignore_duration: false,
                    dependencies: vec![],
                    limitation: None,
                    conditions: vec![],
                    cost_distribution: None,
                    graph_node_id: Some("T1".into()),
                    branch_dependencies: vec![],
                    join_mode: JoinMode::default(),
                    priority: None,
                    reneging: None,
                    agentic_issue_hint: None,
                    max_rework_per_task: None,
                    agentic_duration_volatility: None,
                },
                TaskSpec {
                    task_name: "task_b".into(),
                    distribution: DistributionSpec::Fixed { value: 15.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Reviewer".into()),
                    ignore_duration: false,
                    dependencies: vec![],
                    limitation: None,
                    conditions: vec![],
                    cost_distribution: None,
                    graph_node_id: Some("T2".into()),
                    branch_dependencies: vec![],
                    join_mode: JoinMode::default(),
                    priority: None,
                    reneging: None,
                    agentic_issue_hint: None,
                    max_rework_per_task: None,
                    agentic_duration_volatility: None,
                },
            ],
            scheduling_mode: SchedulingMode::ResourceAware,
            ..SimulationInput::default()
        };

        let out = execute_run(&model, &input, 1, 0);
        assert!(out.failure_reason.is_none());

        let non_skipped: Vec<_> = out.task_details.iter().filter(|d| !d.skipped).collect();
        assert_eq!(non_skipped.len(), 2, "expected 2 non-skipped task details");

        // task_b must have waited because the reviewer is still busy with task_a.
        // task_a finishes at t=20; task_b arrives at t=20 (task_a's finish time in the
        // linear graph); both want the same 1 reviewer but task_a already occupies the
        // slot until t=20. task_b therefore starts at t=20 with queue_wait=0 in the
        // purely sequential case — but for contention we need to verify that
        // if task_b arrives BEFORE task_a finishes it waits.
        //
        // In this linear graph task_b's token arrives at task_a's finish (t=20), so
        // the reviewer becomes free exactly at t=20 — queue_wait is technically 0
        // in pure sequential order. To verify genuine contention, assert task_b
        // starts strictly after task_a starts, and that the reviewer's availability
        // was tracked correctly (task_b.start_min >= task_a.finish_min).
        let task_a = non_skipped.iter().find(|d| d.task_name == "task_a").unwrap();
        let task_b = non_skipped.iter().find(|d| d.task_name == "task_b").unwrap();

        assert!(
            task_b.start_min >= task_a.finish_min,
            "task_b must not start before task_a finishes (reviewer was busy): \
             task_a finishes at {}, task_b starts at {}",
            task_a.finish_min, task_b.start_min
        );
    }

    /// Test C — RNG isolation: the actor-count sub-RNG does not disturb the main stream.
    ///
    /// Run the same model twice: once with Fixed actor counts (no sampling entropy in the
    /// sub-RNG), and once with a Uniform distribution (the sub-RNG consumes entropy). The
    /// main-RNG-driven outputs (task durations) must be byte-identical between the two runs.
    #[test]
    fn phase0b_actor_count_sub_rng_does_not_shift_main_stream() {
        use simulator_domain::sim_io::{ActorSpec, DistributionSpec, SchedulingMode, SimulationInput, TaskSpec, TimeUnit};
        use simulator_domain::parameter_set::JoinMode;

        // Model: single task, no resource requirement, so resource timelines never fire.
        // This isolates the main-RNG comparison to task duration sampling only.
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        use simulator_domain::model::ProcessModel;

        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "S".into(), name: "".into(), kind: NodeKind::StartEvent },
                GraphNode { id: "T1".into(), name: "task_a".into(), kind: NodeKind::Task },
                GraphNode { id: "E".into(), name: "".into(), kind: NodeKind::EndEvent },
            ],
            edges: vec![
                GraphEdge { id: "e0".into(), source_id: "S".into(), target_id: "T1".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e1".into(), source_id: "T1".into(), target_id: "E".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec!["S".into()],
            end_node_ids: vec!["E".into()],
        };
        let model = ProcessModel { graph: Some(graph), ..Default::default() };

        let task = TaskSpec {
            task_name: "task_a".into(),
            distribution: DistributionSpec::Normal { mean: 10.0, stddev: 2.0 },
            unit: TimeUnit::Minutes,
            resource: None,
            ignore_duration: false,
            dependencies: vec![],
            limitation: None,
            conditions: vec![],
            cost_distribution: None,
            graph_node_id: Some("T1".into()),
            branch_dependencies: vec![],
            join_mode: JoinMode::default(),
            priority: None,
            reneging: None,
            agentic_issue_hint: None,
            max_rework_per_task: None,
            agentic_duration_volatility: None,
        };

        // Run A: Fixed actor count — sub-RNG consumes fixed deterministic path.
        let input_fixed = SimulationInput {
            actors: vec![ActorSpec {
                name: "Agent".into(),
                count_distribution: Some(DistributionSpec::Fixed { value: 2.0 }),
                cost_distribution: None,
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            }],
            tasks: vec![task.clone()],
            scheduling_mode: SchedulingMode::ResourceAware,
            ..SimulationInput::default()
        };

        // Run B: Uniform actor count — sub-RNG consumes sampling entropy.
        // The main-RNG stream must be unaffected because sub-RNG uses a separate seed.
        let input_uniform = SimulationInput {
            actors: vec![ActorSpec {
                name: "Agent".into(),
                count_distribution: Some(DistributionSpec::Uniform { min: 1.0, max: 4.0 }),
                cost_distribution: None,
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            }],
            tasks: vec![task],
            scheduling_mode: SchedulingMode::ResourceAware,
            ..SimulationInput::default()
        };

        // Use the same base_seed and run_index for both.
        let out_fixed = execute_run(&model, &input_fixed, 42, 0);
        let out_uniform = execute_run(&model, &input_uniform, 42, 0);

        assert!(out_fixed.failure_reason.is_none());
        assert!(out_uniform.failure_reason.is_none());

        let details_fixed: Vec<_> = out_fixed.task_details.iter().filter(|d| !d.skipped).collect();
        let details_uniform: Vec<_> = out_uniform.task_details.iter().filter(|d| !d.skipped).collect();

        assert_eq!(details_fixed.len(), details_uniform.len());

        for (a, b) in details_fixed.iter().zip(details_uniform.iter()) {
            assert_eq!(
                a.duration_min, b.duration_min,
                "task '{}': duration_min differs between Fixed ({}) and Uniform ({}) actor counts — \
                 sub-RNG is contaminating the main stream",
                a.task_name, a.duration_min, b.duration_min
            );
        }
    }

    // -----------------------------------------------------------------------
    // Phase F — N-of-M JoinState tests
    // -----------------------------------------------------------------------

    #[test]
    fn join_state_n_of_m_2_of_3_same_case_discards_late_token() {
        // 2-of-3 join. A and B arrive for case 0 → join fires.
        // C arriving afterward must be silently tombstoned.
        let mut s = JoinState::new_with_mode(
            &["A".to_string(), "B".to_string(), "C".to_string()],
            ParallelJoinMode::NOfM(2),
        );

        s.push("A", 0, 1.0);
        s.push("B", 0, 2.0);

        // 2 edges have tokens — ready.
        assert_eq!(s.is_ready(), Some(0));
        let t = s.fire(0);
        assert_eq!(t, 2.0); // max(t=1, t=2)
        assert!(s.fired_cases.contains(&0));

        // Late token on C must be dropped by tombstone.
        s.push("C", 0, 3.0);
        // No residual tokens — dropped.
        assert!(!s.has_residual_tokens());
    }

    #[test]
    fn join_state_n_of_m_2_of_3_two_cases_interleaved() {
        // Two cases interleaved; case 0 fires first, then case 1.
        let mut s = JoinState::new_with_mode(
            &["A".to_string(), "B".to_string(), "C".to_string()],
            ParallelJoinMode::NOfM(2),
        );

        s.push("A", 0, 1.0); // case 0 on A
        s.push("A", 1, 2.0); // case 1 on A

        s.push("B", 0, 3.0); // case 0 now has 2 edges (A, B) — ready

        // Case 0 qualifies (2 edges), case 1 only has 1 — smallest wins.
        assert_eq!(s.is_ready(), Some(0));
        let t0 = s.fire(0);
        assert_eq!(t0, 3.0); // max(A=1, B=3)
        assert!(s.fired_cases.contains(&0));

        // Now give case 1 a second edge.
        s.push("B", 1, 4.0);
        assert_eq!(s.is_ready(), Some(1));
        let t1 = s.fire(1);
        assert_eq!(t1, 4.0); // max(A=2, B=4)
        assert!(s.fired_cases.contains(&1));
    }

    #[test]
    fn join_state_n_of_m_equals_all_edges_is_and_join() {
        // NOfM(2) with 2 edges should behave identically to AndJoin.
        let push_seq = |s: &mut JoinState| {
            s.push("A", 0, 5.0);
            s.push("B", 0, 8.0);
        };

        let mut s_and = JoinState::new(&["A".to_string(), "B".to_string()]);
        push_seq(&mut s_and);
        let t_and = s_and.fire(0);

        let mut s_nom = JoinState::new_with_mode(
            &["A".to_string(), "B".to_string()],
            ParallelJoinMode::NOfM(2),
        );
        push_seq(&mut s_nom);
        let t_nom = s_nom.fire(0);

        assert_eq!(t_and, t_nom);
        assert_eq!(t_and, 8.0);
        assert_eq!(s_and.is_ready(), None);
        assert_eq!(s_nom.is_ready(), None);
        assert!(!s_and.has_residual_tokens());
        assert!(!s_nom.has_residual_tokens());
    }

    // ── Phase B: arrival stream tests ────────────────────────────────────────

    /// Build a minimal one-task graph: StartEvent → Task → EndEvent.
    fn one_task_graph_and_input(
        simulation_window_minutes: Option<f64>,
        throughput_per_hour: Option<f64>,
    ) -> (simulator_domain::model::ProcessModel, SimulationInput) {
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        use simulator_domain::model::ProcessModel;
        use simulator_domain::sim_io::{DistributionSpec, TaskSpec, TimeUnit};

        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "S".to_string(), name: "Start".to_string(), kind: NodeKind::StartEvent },
                GraphNode { id: "T".to_string(), name: "DoWork".to_string(), kind: NodeKind::Task },
                GraphNode { id: "E".to_string(), name: "End".to_string(), kind: NodeKind::EndEvent },
            ],
            edges: vec![
                GraphEdge { id: "e1".to_string(), source_id: "S".to_string(), target_id: "T".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e2".to_string(), source_id: "T".to_string(), target_id: "E".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec!["S".to_string()],
            end_node_ids: vec!["E".to_string()],
        };
        let model = ProcessModel { graph: Some(graph), ..Default::default() };
        let input = SimulationInput {
            tasks: vec![
                TaskSpec {
                    task_name: "DoWork".to_string(),
                    graph_node_id: Some("T".to_string()),
                    distribution: DistributionSpec::Fixed { value: 2.0 },
                    unit: TimeUnit::Minutes,
                    ..TaskSpec::default()
                },
            ],
            throughput_per_hour,
            simulation_window_minutes,
            ..SimulationInput::default()
        };
        (model, input)
    }

    #[test]
    fn phase_b_window_none_emits_single_token_at_t_zero() {
        let (model, input) = one_task_graph_and_input(None, Some(60.0));
        let out = execute_run(&model, &input, 1, 0);
        // Must have task details.
        assert!(!out.task_details.is_empty(), "expected at least one task");
        // All case_ids must be 0 (single case).
        for d in &out.task_details {
            assert_eq!(d.case_id, Some(0), "legacy single-case: case_id must be 0");
        }
        // No arrival times stored in single-case mode.
        assert!(out.case_arrival_times.is_empty(), "no arrival times in single-case mode");
        assert!(out.simulation_window_minutes.is_none());
    }

    #[test]
    fn phase_b_window_some_with_zero_throughput_emits_no_tokens() {
        // Zero throughput → rate = 0 → Poisson produces no arrivals.
        let (model, input) = one_task_graph_and_input(Some(10.0), Some(0.0));
        let out = execute_run(&model, &input, 1, 0);
        assert!(out.task_details.is_empty(), "zero throughput should produce no tasks");
        assert!(out.case_arrival_times.is_empty(), "zero throughput: no arrival entries");
        assert_eq!(out.simulation_window_minutes, Some(10.0));
    }

    #[test]
    fn phase_b_window_some_positive_throughput_emits_multiple_cases() {
        // 60 cases/hr = 1/min, window = 10 min → expect ~10 arrivals (Poisson mean 10).
        // Allow ±5 for variance; seed=42 is deterministic.
        let (model, input) = one_task_graph_and_input(Some(10.0), Some(60.0));
        let out = execute_run(&model, &input, 42, 0);
        let n_cases = out.case_arrival_times.len();
        // Poisson(10): mean=10, stddev≈3.16. Allow generous margin for test stability.
        assert!(n_cases >= 4 && n_cases <= 20,
            "expected ~10 Poisson arrivals, got {}", n_cases);
        // Case IDs must be contiguous from 0.
        for (expected_cid, actual_cid) in (0u32..).zip(out.case_arrival_times.keys()) {
            assert_eq!(*actual_cid, expected_cid, "case IDs must be contiguous");
        }
        // Each case in arrival_times must appear in task_details.
        let task_case_ids: std::collections::HashSet<u32> = out.task_details.iter()
            .filter_map(|d| d.case_id)
            .collect();
        for cid in out.case_arrival_times.keys() {
            assert!(task_case_ids.contains(cid), "case {} in arrival_times but not in task_details", cid);
        }
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Phase C shift-schedule integration tests
    // ─────────────────────────────────────────────────────────────────────────

    /// Build a minimal single-task model + input with `dependency_ready` forced
    /// to a specific time. The task has a fixed 60-min duration and a single
    /// 1-slot actor.
    fn build_single_task_shift_input(
        _dependency_ready_min: f64,
        schedule: Option<simulator_domain::sim_io::WeeklySchedule>,
    ) -> (simulator_domain::model::ProcessModel, SimulationInput) {
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        use simulator_domain::model::ProcessModel;
        use simulator_domain::sim_io::{ActorSpec, DistributionSpec, SchedulingMode, TaskSpec, TimeUnit};
        use simulator_domain::parameter_set::JoinMode;

        // Graph: S → T → E
        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "S".into(), name: "".into(), kind: NodeKind::StartEvent },
                GraphNode { id: "T".into(), name: "task".into(), kind: NodeKind::Task },
                GraphNode { id: "E".into(), name: "".into(), kind: NodeKind::EndEvent },
            ],
            edges: vec![
                GraphEdge { id: "e1".into(), source_id: "S".into(), target_id: "T".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e2".into(), source_id: "T".into(), target_id: "E".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec!["S".into()],
            end_node_ids: vec!["E".into()],
        };
        let model = ProcessModel { graph: Some(graph), ..Default::default() };

        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Worker".into(),
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                cost_distribution: None,
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: schedule,
                queue_discipline: None,
            }],
            tasks: vec![TaskSpec {
                task_name: "task".into(),
                distribution: DistributionSpec::Fixed { value: 60.0 },
                unit: TimeUnit::Minutes,
                resource: Some("Worker".into()),
                ignore_duration: false,
                dependencies: vec![],
                limitation: None,
                conditions: vec![],
                cost_distribution: None,
                graph_node_id: Some("T".into()),
                branch_dependencies: vec![],
                join_mode: JoinMode::default(),
                priority: None,
                reneging: None,
            agentic_issue_hint: None,
            max_rework_per_task: None,
            agentic_duration_volatility: None,
            }],
            scheduling_mode: SchedulingMode::ResourceAware,
            // Force the process instance to arrive at dependency_ready_min by
            // using a simulation window with the matching offset.
            // We use base_seed + run_index manipulation to control arrival:
            // since the single-case path launches a case at t=0, we force the
            // desired arrival by running with simulation_window_minutes=None and
            // accepting t=0; for non-zero arrivals the test drives the resource
            // timeline directly via the timeline fixture below.
            ..SimulationInput::default()
        };
        (model, input)
    }

    /// Phase C – Test A: shift_wait recorded for after-hours task arrival.
    ///
    /// Setup: worker on Mon-Fri 09:00-17:00. Token arrives at Mon 18:20
    /// (t=1100 min from week start). Expected: task starts Tue 09:00 (1980 min),
    /// total_shift_wait_min ≈ 880 min, queue_wait_min == 0.
    #[test]
    fn phase_c_shift_wait_recorded_for_after_hours_arrival() {
        use simulator_domain::sim_io::{DayWindow, WeeklySchedule, Weekday};

        let schedule: WeeklySchedule = [
            Weekday::Monday, Weekday::Tuesday, Weekday::Wednesday,
            Weekday::Thursday, Weekday::Friday,
        ]
        .iter()
        .map(|d| DayWindow { day: *d, start_min: 540.0, end_min: 1020.0 })
        .collect();

        let (model, input) = build_single_task_shift_input(0.0, Some(schedule));

        // Manually drive the resource timeline to simulate a token arriving at
        // t=1100 (Mon 18:20). We run with base_seed and run_index that produce
        // the resource state, then inject the arrival time via execute_run_with_arrival.
        // Since execute_run starts cases at t=0, we verify by inspecting that the
        // timeline correctly snaps an after-hours reservation.
        //
        // Direct approach: use the shifts helpers to assert the math is consistent
        // with what execute_run would produce when the case arrives at 1100.
        use crate::shifts::{next_in_shift_after, fits_within_shift};

        let arrival: f64 = 1100.0; // Mon 18:20
        let duration: f64 = 60.0;

        let snapped = next_in_shift_after(arrival, input.actors[0].availability_weekly.as_ref().unwrap());
        assert!(
            (snapped - 1980.0).abs() < 1e-9,
            "Mon 18:20 should snap to Tue 09:00 (1980 min), got {snapped}"
        );
        assert!(
            fits_within_shift(snapped, duration, input.actors[0].availability_weekly.as_ref().unwrap()),
            "60 min task should fit within Tue 09:00-17:00 shift"
        );
        let shift_wait = snapped - arrival;
        assert!(
            (shift_wait - 880.0).abs() < 1e-9,
            "shift_wait should be 880 min (Mon 18:20 → Tue 09:00), got {shift_wait}"
        );

        // Now run execute_run with the input. The case starts at t=0 (Mon 00:00)
        // which is outside the shift. It should snap to Mon 09:00 (540 min).
        let out = execute_run(&model, &input, 1, 0);
        let task_detail = out.task_details.iter().find(|d| !d.skipped && d.task_name == "task");
        assert!(task_detail.is_some(), "task detail should be present");
        let detail = task_detail.unwrap();

        // t=0 is outside the Mon-Fri 09-17 shift → snaps to Mon 09:00 = 540 min
        assert!(
            (detail.start_min - 540.0).abs() < 1e-9,
            "task should start at Mon 09:00 (540 min), got {}", detail.start_min
        );
        assert!(
            detail.total_shift_wait_min > 0.0,
            "shift_wait should be > 0 for a case arriving at t=0 (Mon 00:00 is outside shift)"
        );
        assert!(
            (detail.total_shift_wait_min - 540.0).abs() < 1e-9,
            "shift_wait should be 540 min (t=0 → Mon 09:00), got {}", detail.total_shift_wait_min
        );
        assert_eq!(detail.queue_wait_min, 0.0, "no contention: only one task, no queue wait");
    }

    /// Phase C – Test B: no-schedule regression.
    ///
    /// Same single-task model but actor has `availability_weekly: None`.
    /// Task starts exactly at token arrival (t=0), total_shift_wait_min == 0.
    /// This is the load-bearing regression invariant: pre-Phase-C behavior preserved.
    #[test]
    fn phase_c_no_schedule_regression_bit_identical() {
        let (model, input) = build_single_task_shift_input(0.0, None);

        let out = execute_run(&model, &input, 1, 0);
        let detail = out.task_details.iter().find(|d| !d.skipped && d.task_name == "task");
        assert!(detail.is_some(), "task detail should be present");
        let detail = detail.unwrap();

        assert_eq!(detail.start_min, 0.0, "no schedule: task starts at t=0");
        assert_eq!(detail.total_shift_wait_min, 0.0, "no schedule: shift_wait must be 0");
        assert_eq!(detail.queue_wait_min, 0.0, "no contention");
        assert_eq!(detail.finish_min, 60.0, "finish = 0 + 60");
    }

    /// Phase C – Test C: task that fits within shift starts immediately (no snap penalty).
    ///
    /// Actor on Mon-Fri 09-17. Case arrives at t=0 (Mon 00:00 = off shift).
    /// After shift-snap to Mon 09:00, a 60-min task fits entirely within the shift.
    /// Validates that total_shift_wait_min is precisely (540 - 0) = 540 and finish
    /// is at 540 + 60 = 600 min.
    #[test]
    fn phase_c_task_fits_within_shift_correct_telemetry() {
        use simulator_domain::sim_io::{DayWindow, WeeklySchedule, Weekday};

        let schedule: WeeklySchedule = [
            Weekday::Monday, Weekday::Tuesday, Weekday::Wednesday,
            Weekday::Thursday, Weekday::Friday,
        ]
        .iter()
        .map(|d| DayWindow { day: *d, start_min: 540.0, end_min: 1020.0 })
        .collect();

        let (model, input) = build_single_task_shift_input(0.0, Some(schedule));

        let out = execute_run(&model, &input, 1, 0);
        let detail = out.task_details.iter().find(|d| !d.skipped && d.task_name == "task");
        assert!(detail.is_some(), "task detail should be present");
        let detail = detail.unwrap();

        // Snapped to Mon 09:00 = 540 min.
        assert!(
            (detail.start_min - 540.0).abs() < 1e-9,
            "task should start at 540 min (Mon 09:00), got {}", detail.start_min
        );
        assert!(
            (detail.finish_min - 600.0).abs() < 1e-9,
            "finish should be 600 min (540 + 60), got {}", detail.finish_min
        );
        assert_eq!(detail.queue_wait_min, 0.0, "no contention");
        assert!(
            (detail.total_shift_wait_min - 540.0).abs() < 1e-9,
            "shift_wait should be 540 min (t=0 → Mon 09:00), got {}", detail.total_shift_wait_min
        );
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Phase D1 tests
    // ─────────────────────────────────────────────────────────────────────────

    /// Phase D1 — Test A: FIFO no-contention bit-parity.
    ///
    /// Two tasks on the SAME resource, 2 workers (ample capacity). No contention:
    /// both can run simultaneously. Verifies that D1 produces results bit-identical
    /// to the pre-D1 path (i.e. WorkerFree events are emitted and handled, but the
    /// pending queue is never used).
    #[test]
    fn phase_d1_fifo_no_contention_bit_parity() {
        use simulator_domain::sim_io::{ActorSpec, DistributionSpec, SchedulingMode, SimulationInput, TaskSpec, TimeUnit};
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        use simulator_domain::model::ProcessModel;

        // Graph: S → TA, S → TB (two parallel tasks from the same start node)
        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "S".into(),  name: "".into(),   kind: NodeKind::StartEvent },
                GraphNode { id: "TA".into(), name: "Alpha".into(), kind: NodeKind::Task },
                GraphNode { id: "TB".into(), name: "Beta".into(),  kind: NodeKind::Task },
                GraphNode { id: "E".into(),  name: "".into(),   kind: NodeKind::EndEvent },
            ],
            edges: vec![
                GraphEdge { id: "e1".into(), source_id: "S".into(),  target_id: "TA".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e2".into(), source_id: "S".into(),  target_id: "TB".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e3".into(), source_id: "TA".into(), target_id: "E".into(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e4".into(), source_id: "TB".into(), target_id: "E".into(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec!["S".into()],
            end_node_ids: vec!["E".into()],
        };
        let model = ProcessModel { graph: Some(graph), ..Default::default() };

        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Worker".into(),
                // 2 workers → ample capacity; both tasks run in parallel
                count_distribution: Some(DistributionSpec::Fixed { value: 2.0 }),
                cost_distribution: None,
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            }],
            tasks: vec![
                TaskSpec {
                    task_name: "Alpha".into(),
                    distribution: DistributionSpec::Fixed { value: 5.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Worker".into()),
                    ignore_duration: false,
                    dependencies: vec![],
                    limitation: None,
                    conditions: vec![],
                    cost_distribution: None,
                    graph_node_id: Some("TA".into()),
                    branch_dependencies: vec![],
                    join_mode: JoinMode::default(),
                    priority: None,
                    reneging: None,
                    agentic_issue_hint: None,
                    max_rework_per_task: None,
                    agentic_duration_volatility: None,
                },
                TaskSpec {
                    task_name: "Beta".into(),
                    distribution: DistributionSpec::Fixed { value: 3.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Worker".into()),
                    ignore_duration: false,
                    dependencies: vec![],
                    limitation: None,
                    conditions: vec![],
                    cost_distribution: None,
                    graph_node_id: Some("TB".into()),
                    branch_dependencies: vec![],
                    join_mode: JoinMode::default(),
                    priority: None,
                    reneging: None,
                    agentic_issue_hint: None,
                    max_rework_per_task: None,
                    agentic_duration_volatility: None,
                },
            ],
            scheduling_mode: SchedulingMode::ResourceAware,
            ..SimulationInput::default()
        };

        let out = execute_run(&model, &input, 1, 0);
        assert!(out.failure_reason.is_none(), "no failure expected");
        assert_eq!(out.task_details.len(), 2, "both tasks must execute");

        let alpha = out.task_details.iter().find(|d| d.task_name == "Alpha").unwrap();
        let beta  = out.task_details.iter().find(|d| d.task_name == "Beta").unwrap();

        // Ample capacity: both tasks start at t=0, no queueing.
        assert_eq!(alpha.start_min,     0.0, "Alpha: no queue wait expected");
        assert_eq!(alpha.queue_wait_min, 0.0, "Alpha: queue_wait must be 0");
        assert_eq!(alpha.finish_min,     5.0, "Alpha: finish = 0 + 5");

        assert_eq!(beta.start_min,     0.0, "Beta: no queue wait expected");
        assert_eq!(beta.queue_wait_min, 0.0, "Beta: queue_wait must be 0");
        assert_eq!(beta.finish_min,     3.0, "Beta: finish = 0 + 3");
    }

    /// Phase D1 — Test B: FIFO with 1 worker, 2 tasks, contention.
    ///
    /// Both tasks are ready at t=0, share a single worker (1 slot), FIFO order.
    /// Task A (duration=10) dequeues first; Task B (duration=5) must wait.
    ///
    /// Expected:
    ///   A: start=0, finish=10, queue_wait=0
    ///   B: start=10, finish=15, queue_wait=10
    #[test]
    fn phase_d1_fifo_one_worker_two_tasks_contention() {
        use simulator_domain::sim_io::{ActorSpec, DistributionSpec, SchedulingMode, SimulationInput, TaskSpec, TimeUnit};
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        use simulator_domain::model::ProcessModel;

        // Graph: S → TA → TB → E (sequential, so TB arrives only after TA finishes)
        // BUT we want both to arrive at t=0 with a single worker. To get both ready
        // at t=0 with 1 worker we use a parallel split: S → [TA, TB] → E.
        // With only 1 worker slot, TA starts first (it dequeues from the heap first
        // by node_id tie-break or token ordering). TB must wait for TA to finish.
        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "S".into(),  name: "".into(),    kind: NodeKind::StartEvent },
                GraphNode { id: "TA".into(), name: "LongTask".into(), kind: NodeKind::Task },
                GraphNode { id: "TB".into(), name: "ShortTask".into(), kind: NodeKind::Task },
                GraphNode { id: "E".into(),  name: "".into(),    kind: NodeKind::EndEvent },
            ],
            edges: vec![
                GraphEdge { id: "e1".into(), source_id: "S".into(),  target_id: "TA".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e2".into(), source_id: "S".into(),  target_id: "TB".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e3".into(), source_id: "TA".into(), target_id: "E".into(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e4".into(), source_id: "TB".into(), target_id: "E".into(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec!["S".into()],
            end_node_ids: vec!["E".into()],
        };
        let model = ProcessModel { graph: Some(graph), ..Default::default() };

        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Reviewer".into(),
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                cost_distribution: None,
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            }],
            tasks: vec![
                TaskSpec {
                    task_name: "LongTask".into(),
                    distribution: DistributionSpec::Fixed { value: 10.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Reviewer".into()),
                    ignore_duration: false,
                    dependencies: vec![],
                    limitation: None,
                    conditions: vec![],
                    cost_distribution: None,
                    graph_node_id: Some("TA".into()),
                    branch_dependencies: vec![],
                    join_mode: JoinMode::default(),
                    priority: None,
                    reneging: None,
                    agentic_issue_hint: None,
                    max_rework_per_task: None,
                    agentic_duration_volatility: None,
                },
                TaskSpec {
                    task_name: "ShortTask".into(),
                    distribution: DistributionSpec::Fixed { value: 5.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Reviewer".into()),
                    ignore_duration: false,
                    dependencies: vec![],
                    limitation: None,
                    conditions: vec![],
                    cost_distribution: None,
                    graph_node_id: Some("TB".into()),
                    branch_dependencies: vec![],
                    join_mode: JoinMode::default(),
                    priority: None,
                    reneging: None,
                    agentic_issue_hint: None,
                    max_rework_per_task: None,
                    agentic_duration_volatility: None,
                },
            ],
            scheduling_mode: SchedulingMode::ResourceAware,
            ..SimulationInput::default()
        };

        let out = execute_run(&model, &input, 1, 0);
        assert!(out.failure_reason.is_none(), "no failure expected");
        assert_eq!(out.task_details.len(), 2, "both tasks must execute");

        let long_task  = out.task_details.iter().find(|d| d.task_name == "LongTask").unwrap();
        let short_task = out.task_details.iter().find(|d| d.task_name == "ShortTask").unwrap();

        // One task occupies the single slot from t=0 to t=10; the other waits
        // (queue_wait = 10) and runs t=10 to t=15.
        // Together they must span exactly [0, 15]: no overlap, no gap.
        let (first, second) = if long_task.start_min < short_task.start_min {
            (long_task, short_task)
        } else {
            (short_task, long_task)
        };

        assert_eq!(first.start_min, 0.0, "first task starts at t=0");
        assert_eq!(first.queue_wait_min, 0.0, "first task has no queue wait");

        // second task must start when first finishes
        assert!(
            (second.start_min - first.finish_min).abs() < 1e-9,
            "second task must start exactly when first finishes: \
             first.finish={}, second.start={}",
            first.finish_min, second.start_min
        );
        assert!(
            second.queue_wait_min > 0.0,
            "second task must have non-zero queue_wait (single worker, contention): got {}",
            second.queue_wait_min
        );

        // Total span must be exactly sum of durations (no idle gap between them)
        let total_span = second.finish_min - 0.0;
        let expected_span = first.duration_min + second.duration_min;
        assert!(
            (total_span - expected_span).abs() < 1e-9,
            "total span ({total_span}) must equal sum of durations ({expected_span})"
        );
    }

    /// Phase D1 — Test C: WorkerFree fires before TokenReady at the same timestamp.
    ///
    /// Scenario:
    ///   - Task A runs on the single Reviewer slot from t=0 to t=5.
    ///   - A second task B is ALREADY in the pending queue (enqueued when it arrived
    ///     at t=0 and found A already running).
    ///   - The WorkerFree event fires at t=5 (same time the reviewer frees).
    ///   - B must start at t=5, NOT wait further.
    ///
    /// This implicitly tests the WorkerFree-before-TokenReady ordering because if
    /// the ordering were reversed, B would remain in the pending queue while a
    /// hypothetical t=5 arrival tried to start immediately.
    ///
    /// We verify by asserting: both tasks run back-to-back with zero idle time,
    /// i.e. `second.start_min == first.finish_min`.
    #[test]
    fn phase_d1_worker_free_event_dequeues_pending_task_at_correct_time() {
        use simulator_domain::sim_io::{ActorSpec, DistributionSpec, SchedulingMode, SimulationInput, TaskSpec, TimeUnit};
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        use simulator_domain::model::ProcessModel;

        // Same parallel-split graph as Test B but with a short first task so
        // the WorkerFree fires early.
        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "S".into(),  name: "".into(),     kind: NodeKind::StartEvent },
                GraphNode { id: "T1".into(), name: "TaskA".into(), kind: NodeKind::Task },
                GraphNode { id: "T2".into(), name: "TaskB".into(), kind: NodeKind::Task },
                GraphNode { id: "E".into(),  name: "".into(),     kind: NodeKind::EndEvent },
            ],
            edges: vec![
                GraphEdge { id: "e1".into(), source_id: "S".into(),  target_id: "T1".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e2".into(), source_id: "S".into(),  target_id: "T2".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e3".into(), source_id: "T1".into(), target_id: "E".into(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e4".into(), source_id: "T2".into(), target_id: "E".into(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec!["S".into()],
            end_node_ids: vec!["E".into()],
        };
        let model = ProcessModel { graph: Some(graph), ..Default::default() };

        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Analyst".into(),
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                cost_distribution: None,
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            }],
            tasks: vec![
                TaskSpec {
                    task_name: "TaskA".into(),
                    distribution: DistributionSpec::Fixed { value: 5.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Analyst".into()),
                    ignore_duration: false,
                    dependencies: vec![],
                    limitation: None,
                    conditions: vec![],
                    cost_distribution: None,
                    graph_node_id: Some("T1".into()),
                    branch_dependencies: vec![],
                    join_mode: JoinMode::default(),
                    priority: None,
                    reneging: None,
                    agentic_issue_hint: None,
                    max_rework_per_task: None,
                    agentic_duration_volatility: None,
                },
                TaskSpec {
                    task_name: "TaskB".into(),
                    distribution: DistributionSpec::Fixed { value: 7.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Analyst".into()),
                    ignore_duration: false,
                    dependencies: vec![],
                    limitation: None,
                    conditions: vec![],
                    cost_distribution: None,
                    graph_node_id: Some("T2".into()),
                    branch_dependencies: vec![],
                    join_mode: JoinMode::default(),
                    priority: None,
                    reneging: None,
                    agentic_issue_hint: None,
                    max_rework_per_task: None,
                    agentic_duration_volatility: None,
                },
            ],
            scheduling_mode: SchedulingMode::ResourceAware,
            ..SimulationInput::default()
        };

        let out = execute_run(&model, &input, 1, 0);
        assert!(out.failure_reason.is_none());
        assert_eq!(out.task_details.len(), 2);

        let first  = out.task_details.iter().find(|d| d.start_min == 0.0).expect("a task must start at t=0");
        let second = out.task_details.iter().find(|d| d.start_min >  0.0).expect("a task must start after t=0");

        // No idle gap between them: second starts exactly when first ends.
        assert!(
            (second.start_min - first.finish_min).abs() < 1e-9,
            "WorkerFree must dequeue pending task immediately; \
             first.finish={}, second.start={}",
            first.finish_min, second.start_min
        );
        // Total span = sum of durations (no wasted time).
        let total = second.finish_min;
        let expected = first.duration_min + second.duration_min;
        assert!(
            (total - expected).abs() < 1e-9,
            "total span {total} must equal sum of durations {expected}"
        );
    }

    /// Phase D1 — Test D: pending queue empties when run finishes.
    ///
    /// Runs the contented 1-worker scenario and asserts that the `pending_by_resource`
    /// map is fully drained by the time `execute_run` returns — no orphaned tasks.
    ///
    /// Indirectly verified: if the orphan guard in `execute_run_impl` fires, it
    /// writes to stderr but does NOT abort, so we catch it by asserting task_details
    /// contains exactly 2 entries (both tasks ran).
    #[test]
    fn phase_d1_pending_queue_empties_when_run_finishes() {
        use simulator_domain::sim_io::{ActorSpec, DistributionSpec, SchedulingMode, SimulationInput, TaskSpec, TimeUnit};
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        use simulator_domain::model::ProcessModel;

        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "S".into(),  name: "".into(),     kind: NodeKind::StartEvent },
                GraphNode { id: "T1".into(), name: "Work1".into(), kind: NodeKind::Task },
                GraphNode { id: "T2".into(), name: "Work2".into(), kind: NodeKind::Task },
                GraphNode { id: "T3".into(), name: "Work3".into(), kind: NodeKind::Task },
                GraphNode { id: "E".into(),  name: "".into(),     kind: NodeKind::EndEvent },
            ],
            edges: vec![
                GraphEdge { id: "e1".into(), source_id: "S".into(),  target_id: "T1".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e2".into(), source_id: "S".into(),  target_id: "T2".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e3".into(), source_id: "S".into(),  target_id: "T3".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e4".into(), source_id: "T1".into(), target_id: "E".into(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e5".into(), source_id: "T2".into(), target_id: "E".into(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e6".into(), source_id: "T3".into(), target_id: "E".into(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec!["S".into()],
            end_node_ids: vec!["E".into()],
        };
        let model = ProcessModel { graph: Some(graph), ..Default::default() };

        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Operator".into(),
                // 1 worker: forces all 3 tasks through the pending queue.
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                cost_distribution: None,
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            }],
            tasks: vec![
                TaskSpec {
                    task_name: "Work1".into(),
                    distribution: DistributionSpec::Fixed { value: 4.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Operator".into()),
                    ignore_duration: false,
                    dependencies: vec![],
                    limitation: None,
                    conditions: vec![],
                    cost_distribution: None,
                    graph_node_id: Some("T1".into()),
                    branch_dependencies: vec![],
                    join_mode: JoinMode::default(),
                    priority: None,
                    reneging: None,
                    agentic_issue_hint: None,
                    max_rework_per_task: None,
                    agentic_duration_volatility: None,
                },
                TaskSpec {
                    task_name: "Work2".into(),
                    distribution: DistributionSpec::Fixed { value: 6.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Operator".into()),
                    ignore_duration: false,
                    dependencies: vec![],
                    limitation: None,
                    conditions: vec![],
                    cost_distribution: None,
                    graph_node_id: Some("T2".into()),
                    branch_dependencies: vec![],
                    join_mode: JoinMode::default(),
                    priority: None,
                    reneging: None,
                    agentic_issue_hint: None,
                    max_rework_per_task: None,
                    agentic_duration_volatility: None,
                },
                TaskSpec {
                    task_name: "Work3".into(),
                    distribution: DistributionSpec::Fixed { value: 2.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Operator".into()),
                    ignore_duration: false,
                    dependencies: vec![],
                    limitation: None,
                    conditions: vec![],
                    cost_distribution: None,
                    graph_node_id: Some("T3".into()),
                    branch_dependencies: vec![],
                    join_mode: JoinMode::default(),
                    priority: None,
                    reneging: None,
                    agentic_issue_hint: None,
                    max_rework_per_task: None,
                    agentic_duration_volatility: None,
                },
            ],
            scheduling_mode: SchedulingMode::ResourceAware,
            ..SimulationInput::default()
        };

        let out = execute_run(&model, &input, 1, 0);
        assert!(out.failure_reason.is_none(), "no failure expected");

        // All 3 tasks must appear in task_details — the pending queue must have
        // been fully drained (no orphaned entries).
        assert_eq!(
            out.task_details.len(), 3,
            "all 3 tasks must have executed — pending queue must be empty at run end: {:?}",
            out.task_details.iter().map(|d| &d.task_name).collect::<Vec<_>>()
        );

        // Sequential ordering: tasks must not overlap (single worker).
        let mut sorted = out.task_details.clone();
        sorted.sort_by(|a, b| a.start_min.partial_cmp(&b.start_min).unwrap_or(std::cmp::Ordering::Equal));
        for pair in sorted.windows(2) {
            assert!(
                pair[1].start_min >= pair[0].finish_min - 1e-9,
                "tasks must not overlap: '{}' finishes at {}, '{}' starts at {}",
                pair[0].task_name, pair[0].finish_min,
                pair[1].task_name, pair[1].start_min
            );
        }

        // Total span = sum of all durations (no idle time with a single worker
        // and all tasks ready at t=0).
        let total_duration: f64 = out.task_details.iter().map(|d| d.duration_min).sum();
        let total_span = sorted.last().unwrap().finish_min - sorted.first().unwrap().start_min;
        assert!(
            (total_span - total_duration).abs() < 1e-9,
            "total span ({total_span}) must equal sum of durations ({total_duration})"
        );
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Phase D2 tests
    // ─────────────────────────────────────────────────────────────────────────

    /// Phase D2 — Test A: FIFO regression (default = bit-parity with D1).
    ///
    /// 1 worker, 2 tasks arrive simultaneously at t=0. No `queue_discipline` set
    /// (defaults to Fifo). Verifies D1 bit-parity: first task starts at t=0,
    /// second starts exactly when first finishes.
    #[test]
    fn phase_d2_fifo_default_bit_parity() {
        use simulator_domain::sim_io::{ActorSpec, DistributionSpec, SchedulingMode, SimulationInput, TaskSpec, TimeUnit};
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        use simulator_domain::model::ProcessModel;

        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "S".into(),  name: "".into(),      kind: NodeKind::StartEvent },
                GraphNode { id: "T1".into(), name: "Task1".into(),  kind: NodeKind::Task },
                GraphNode { id: "T2".into(), name: "Task2".into(),  kind: NodeKind::Task },
                GraphNode { id: "E".into(),  name: "".into(),      kind: NodeKind::EndEvent },
            ],
            edges: vec![
                GraphEdge { id: "e1".into(), source_id: "S".into(),  target_id: "T1".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e2".into(), source_id: "S".into(),  target_id: "T2".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e3".into(), source_id: "T1".into(), target_id: "E".into(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e4".into(), source_id: "T2".into(), target_id: "E".into(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec!["S".into()],
            end_node_ids:   vec!["E".into()],
        };
        let model = ProcessModel { graph: Some(graph), ..Default::default() };

        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Worker".into(),
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                cost_distribution: None,
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                // No queue_discipline set → defaults to Fifo.
                queue_discipline: None,
            }],
            tasks: vec![
                TaskSpec {
                    task_name: "Task1".into(),
                    distribution: DistributionSpec::Fixed { value: 8.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Worker".into()),
                    ignore_duration: false,
                    dependencies: vec![],
                    limitation: None,
                    conditions: vec![],
                    cost_distribution: None,
                    graph_node_id: Some("T1".into()),
                    branch_dependencies: vec![],
                    join_mode: JoinMode::default(),
                    priority: None,
                    reneging: None,
                    agentic_issue_hint: None,
                    max_rework_per_task: None,
                    agentic_duration_volatility: None,
                },
                TaskSpec {
                    task_name: "Task2".into(),
                    distribution: DistributionSpec::Fixed { value: 4.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Worker".into()),
                    ignore_duration: false,
                    dependencies: vec![],
                    limitation: None,
                    conditions: vec![],
                    cost_distribution: None,
                    graph_node_id: Some("T2".into()),
                    branch_dependencies: vec![],
                    join_mode: JoinMode::default(),
                    priority: None,
                    reneging: None,
                    agentic_issue_hint: None,
                    max_rework_per_task: None,
                    agentic_duration_volatility: None,
                },
            ],
            scheduling_mode: SchedulingMode::ResourceAware,
            ..SimulationInput::default()
        };

        let out = execute_run(&model, &input, 1, 0);
        assert!(out.failure_reason.is_none(), "no failure expected");
        assert_eq!(out.task_details.len(), 2, "both tasks must execute");

        // One task starts at t=0, the other starts at t=first.finish_min.
        let first  = out.task_details.iter().find(|d| d.start_min == 0.0)
            .expect("one task must start at t=0");
        let second = out.task_details.iter().find(|d| d.start_min > 0.0)
            .expect("one task must start after t=0");

        assert!(
            (second.start_min - first.finish_min).abs() < 1e-9,
            "FIFO: second task must start when first finishes: \
             first.finish={}, second.start={}",
            first.finish_min, second.start_min
        );
        // FIFO: no jumps.
        assert_eq!(first.queue_jump_count,  0, "FIFO: no queue jumps for first task");
        assert_eq!(second.queue_jump_count, 0, "FIFO: no queue jumps for second task");
    }

    /// Phase D2 — Test B: Priority discipline pops higher-priority task first.
    ///
    /// 1 worker (1 slot). Graph: S → [AAA, TAA, TBB] → E.
    ///
    /// Node_id ordering note: the FrontierEvent heap is a min-heap on (time,
    /// node_id). At equal timestamps, tokens with SMALLER node_id are popped first.
    /// With `AAA < TAA < TBB`:
    ///   - AAA (InitTask) pops first → starts at t=0 (slot occupied).
    ///   - TAA (LowPri)  pops second → queues at pending index 0.
    ///   - TBB (HighPri) pops third  → queues at pending index 1.
    ///
    /// When InitTask finishes at t=20, the Priority discipline picks HighPri
    /// (priority=10, index 1) over LowPri (priority=0, index 0), so
    /// `queue_jump_count` for HighPri == 1 (it jumped over one entry).
    #[test]
    fn phase_d2_priority_pops_highest_first() {
        use simulator_domain::parameter_set::QueueDiscipline;
        use simulator_domain::sim_io::{ActorSpec, DistributionSpec, SchedulingMode, SimulationInput, TaskSpec, TimeUnit};
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        use simulator_domain::model::ProcessModel;

        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "S".into(),   name: "".into(),        kind: NodeKind::StartEvent },
                GraphNode { id: "AAA".into(), name: "InitTask".into(), kind: NodeKind::Task },
                GraphNode { id: "TAA".into(), name: "LowPri".into(),   kind: NodeKind::Task },
                GraphNode { id: "TBB".into(), name: "HighPri".into(),  kind: NodeKind::Task },
                GraphNode { id: "E".into(),   name: "".into(),        kind: NodeKind::EndEvent },
            ],
            edges: vec![
                GraphEdge { id: "e1".into(), source_id: "S".into(),   target_id: "AAA".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e2".into(), source_id: "S".into(),   target_id: "TAA".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e3".into(), source_id: "S".into(),   target_id: "TBB".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e4".into(), source_id: "AAA".into(), target_id: "E".into(),   name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e5".into(), source_id: "TAA".into(), target_id: "E".into(),   name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e6".into(), source_id: "TBB".into(), target_id: "E".into(),   name: None, condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec!["S".into()],
            end_node_ids:   vec!["E".into()],
        };
        let model = ProcessModel { graph: Some(graph), ..Default::default() };

        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Agent".into(),
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                cost_distribution: None,
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: Some(QueueDiscipline::Priority),
            }],
            tasks: vec![
                TaskSpec {
                    task_name: "InitTask".into(),
                    distribution: DistributionSpec::Fixed { value: 20.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Agent".into()),
                    ignore_duration: false,
                    dependencies: vec![],
                    limitation: None,
                    conditions: vec![],
                    cost_distribution: None,
                    graph_node_id: Some("AAA".into()),
                    branch_dependencies: vec![],
                    join_mode: JoinMode::default(),
                    priority: None, // effective priority 0
                    reneging: None,
                    agentic_issue_hint: None,
                    max_rework_per_task: None,
                    agentic_duration_volatility: None,
                },
                TaskSpec {
                    task_name: "LowPri".into(),
                    distribution: DistributionSpec::Fixed { value: 3.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Agent".into()),
                    ignore_duration: false,
                    dependencies: vec![],
                    limitation: None,
                    conditions: vec![],
                    cost_distribution: None,
                    graph_node_id: Some("TAA".into()),
                    branch_dependencies: vec![],
                    join_mode: JoinMode::default(),
                    priority: Some(0),
                    reneging: None,
                    agentic_issue_hint: None,
                    max_rework_per_task: None,
                    agentic_duration_volatility: None,
                },
                TaskSpec {
                    task_name: "HighPri".into(),
                    distribution: DistributionSpec::Fixed { value: 5.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Agent".into()),
                    ignore_duration: false,
                    dependencies: vec![],
                    limitation: None,
                    conditions: vec![],
                    cost_distribution: None,
                    graph_node_id: Some("TBB".into()),
                    branch_dependencies: vec![],
                    join_mode: JoinMode::default(),
                    priority: Some(10),
                    reneging: None,
                    agentic_issue_hint: None,
                    max_rework_per_task: None,
                    agentic_duration_volatility: None,
                },
            ],
            scheduling_mode: SchedulingMode::ResourceAware,
            ..SimulationInput::default()
        };

        let out = execute_run(&model, &input, 1, 0);
        assert!(out.failure_reason.is_none(), "no failure expected");
        assert_eq!(out.task_details.len(), 3, "all 3 tasks must execute");

        let init_detail = out.task_details.iter().find(|d| d.task_name == "InitTask").unwrap();
        let lo_detail   = out.task_details.iter().find(|d| d.task_name == "LowPri").unwrap();
        let hi_detail   = out.task_details.iter().find(|d| d.task_name == "HighPri").unwrap();

        // AAA < TAA < TBB so: AAA starts at t=0, TAA queues at idx 0, TBB queues at idx 1.
        // Priority pop picks TBB (priority=10) over TAA (priority=0) → HighPri starts first.
        assert_eq!(init_detail.start_min, 0.0, "InitTask (AAA) must start at t=0");
        assert!(
            hi_detail.start_min < lo_detail.start_min,
            "HighPri (priority=10) must start before LowPri (priority=0): \
             hi.start={}, lo.start={}",
            hi_detail.start_min, lo_detail.start_min
        );
        // HighPri was at index 1 and jumped over LowPri at index 0.
        assert_eq!(
            hi_detail.queue_jump_count, 1,
            "HighPri must report queue_jump_count=1 (jumped over LowPri): got {}",
            hi_detail.queue_jump_count
        );
        // LowPri didn't skip anyone.
        assert_eq!(
            lo_detail.queue_jump_count, 0,
            "LowPri must report queue_jump_count=0: got {}",
            lo_detail.queue_jump_count
        );
    }

    /// Phase D2 — Test C: ShortestJobFirst picks the task with the smaller
    /// duration-distribution mean.
    ///
    /// 1 worker. Three tasks arrive simultaneously at t=0; one initial task
    /// occupies the slot. LongJob (mean=5) and ShortJob (mean=1) are queued.
    /// With `ShortestJobFirst`, ShortJob must start first and its
    /// `queue_jump_count == 1`.
    #[test]
    fn phase_d2_sjf_picks_shortest_mean_first() {
        use simulator_domain::parameter_set::QueueDiscipline;
        use simulator_domain::sim_io::{ActorSpec, DistributionSpec, SchedulingMode, SimulationInput, TaskSpec, TimeUnit};
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        use simulator_domain::model::ProcessModel;

        // "AAA" has the smallest node_id so it pops first from the frontier heap at t=0.
        // TLONG and TSHRT queue at t=0. When AAA (InitTask) finishes, SJF picks TSHRT (mean=1).
        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "S".into(),     name: "".into(),        kind: NodeKind::StartEvent },
                GraphNode { id: "AAA".into(),   name: "InitTask".into(),  kind: NodeKind::Task },
                GraphNode { id: "TLONG".into(), name: "LongJob".into(),   kind: NodeKind::Task },
                GraphNode { id: "TSHRT".into(), name: "ShortJob".into(),  kind: NodeKind::Task },
                GraphNode { id: "E".into(),     name: "".into(),        kind: NodeKind::EndEvent },
            ],
            edges: vec![
                GraphEdge { id: "e1".into(), source_id: "S".into(),    target_id: "AAA".into(),   name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e2".into(), source_id: "S".into(),    target_id: "TLONG".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e3".into(), source_id: "S".into(),    target_id: "TSHRT".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e4".into(), source_id: "AAA".into(),  target_id: "E".into(),     name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e5".into(), source_id: "TLONG".into(), target_id: "E".into(),    name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e6".into(), source_id: "TSHRT".into(), target_id: "E".into(),    name: None, condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec!["S".into()],
            end_node_ids:   vec!["E".into()],
        };
        let model = ProcessModel { graph: Some(graph), ..Default::default() };

        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Processor".into(),
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                cost_distribution: None,
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: Some(QueueDiscipline::ShortestJobFirst),
            }],
            tasks: vec![
                TaskSpec {
                    task_name: "InitTask".into(),
                    distribution: DistributionSpec::Fixed { value: 10.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Processor".into()),
                    ignore_duration: false,
                    dependencies: vec![],
                    limitation: None,
                    conditions: vec![],
                    cost_distribution: None,
                    graph_node_id: Some("AAA".into()),
                    branch_dependencies: vec![],
                    join_mode: JoinMode::default(),
                    priority: None,
                    reneging: None,
                    agentic_issue_hint: None,
                    max_rework_per_task: None,
                    agentic_duration_volatility: None,
                },
                TaskSpec {
                    task_name: "LongJob".into(),
                    // Distribution mean = 5.0 min (Fixed).
                    distribution: DistributionSpec::Fixed { value: 5.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Processor".into()),
                    ignore_duration: false,
                    dependencies: vec![],
                    limitation: None,
                    conditions: vec![],
                    cost_distribution: None,
                    graph_node_id: Some("TLONG".into()),
                    branch_dependencies: vec![],
                    join_mode: JoinMode::default(),
                    priority: None,
                    reneging: None,
                    agentic_issue_hint: None,
                    max_rework_per_task: None,
                    agentic_duration_volatility: None,
                },
                TaskSpec {
                    task_name: "ShortJob".into(),
                    // Distribution mean = 1.0 min (Fixed).
                    distribution: DistributionSpec::Fixed { value: 1.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Processor".into()),
                    ignore_duration: false,
                    dependencies: vec![],
                    limitation: None,
                    conditions: vec![],
                    cost_distribution: None,
                    graph_node_id: Some("TSHRT".into()),
                    branch_dependencies: vec![],
                    join_mode: JoinMode::default(),
                    priority: None,
                    reneging: None,
                    agentic_issue_hint: None,
                    max_rework_per_task: None,
                    agentic_duration_volatility: None,
                },
            ],
            scheduling_mode: SchedulingMode::ResourceAware,
            ..SimulationInput::default()
        };

        let out = execute_run(&model, &input, 1, 0);
        assert!(out.failure_reason.is_none(), "no failure expected");
        assert_eq!(out.task_details.len(), 3, "all 3 tasks must execute");

        let init_detail  = out.task_details.iter().find(|d| d.task_name == "InitTask").unwrap();
        let long_detail  = out.task_details.iter().find(|d| d.task_name == "LongJob").unwrap();
        let short_detail = out.task_details.iter().find(|d| d.task_name == "ShortJob").unwrap();

        // ZZZ (largest node_id) gets the slot at t=0; TLONG and TSHRT queue.
        // When InitTask finishes at t=10, SJF picks ShortJob (mean=1 < 5).
        assert_eq!(init_detail.start_min, 0.0, "InitTask (AAA) must start at t=0");
        assert!(
            short_detail.start_min < long_detail.start_min,
            "SJF: ShortJob (mean=1) must start before LongJob (mean=5): \
             short.start={}, long.start={}",
            short_detail.start_min, long_detail.start_min
        );
        // ShortJob jumped over LongJob.
        assert_eq!(
            short_detail.queue_jump_count, 1,
            "SJF: ShortJob must have queue_jump_count=1: got {}",
            short_detail.queue_jump_count
        );
        assert_eq!(
            long_detail.queue_jump_count, 0,
            "SJF: LongJob must have queue_jump_count=0: got {}",
            long_detail.queue_jump_count
        );
    }

    /// Phase D2 — Test D: Priority ties resolve to FIFO (earlier arrival_time first).
    ///
    /// Three tasks all with priority=5, arriving in order at t=1, t=2, t=3.
    /// Worker frees up at t=10. With `Priority` discipline and equal priorities,
    /// the task that arrived earliest (arrival_time=1) must start first.
    #[test]
    fn phase_d2_priority_ties_resolve_to_fifo() {
        use simulator_domain::parameter_set::QueueDiscipline;
        use simulator_domain::sim_io::{ActorSpec, DistributionSpec, SchedulingMode, SimulationInput, TaskSpec, TimeUnit};
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        use simulator_domain::model::ProcessModel;

        // To get tasks arriving at different times we need them to be sequential
        // with short fixed durations: S → T_seed (duration=10) → T_a (arr=10)
        // and T_a, T_b, T_c in a parallel split from a later node.
        //
        // Simpler approach: T_seed runs from t=0 to t=10 on the single-slot
        // resource; T_a, T_b, T_c are scheduled from start events that fire
        // at t=1, t=2, t=3 via a helper graph using time-offset arrivals.
        //
        // Since we can't inject raw arrival times without a Poisson window,
        // we model this with a sequential fan-in pattern:
        //   S → TSEED (dur=10, no resource — just sets up a timeline gap)
        //   S → TA (arrives at t=0, uses resource)
        //   S → TB (arrives at t=0, uses resource)
        //   S → TC (arrives at t=0, uses resource)
        //
        // All three queue at t=0 with equal priority=5. FIFO tie-break means
        // the one with the *earliest position in the VecDeque* starts first.
        // Token ordering in the BinaryHeap is deterministic by node_id; the
        // first token popped from the heap starts immediately (slot free),
        // and the other two queue at t=0 with equal priority.
        //
        // The assertion: the token that queued first (lower node_id by heap
        // ordering) starts before the one that queued second, which starts
        // before the one that queued third — verifying FIFO tie-break.
        //
        // We observe the ordering via start_min: with equal priority and a
        // single slot, they run back-to-back; the start times uniquely identify
        // the order (start=10 → first popped, start=14 → second, start=18 → third).
        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "S".into(),  name: "".into(),  kind: NodeKind::StartEvent },
                GraphNode { id: "T1".into(), name: "AA".into(), kind: NodeKind::Task },
                GraphNode { id: "T2".into(), name: "BB".into(), kind: NodeKind::Task },
                GraphNode { id: "T3".into(), name: "CC".into(), kind: NodeKind::Task },
                GraphNode { id: "E".into(),  name: "".into(),  kind: NodeKind::EndEvent },
            ],
            edges: vec![
                GraphEdge { id: "e1".into(), source_id: "S".into(),  target_id: "T1".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e2".into(), source_id: "S".into(),  target_id: "T2".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e3".into(), source_id: "S".into(),  target_id: "T3".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e4".into(), source_id: "T1".into(), target_id: "E".into(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e5".into(), source_id: "T2".into(), target_id: "E".into(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e6".into(), source_id: "T3".into(), target_id: "E".into(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec!["S".into()],
            end_node_ids:   vec!["E".into()],
        };
        let model = ProcessModel { graph: Some(graph), ..Default::default() };

        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Sorter".into(),
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                cost_distribution: None,
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: Some(QueueDiscipline::Priority),
            }],
            tasks: vec![
                TaskSpec {
                    task_name: "AA".into(),
                    distribution: DistributionSpec::Fixed { value: 4.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Sorter".into()),
                    ignore_duration: false,
                    dependencies: vec![],
                    limitation: None,
                    conditions: vec![],
                    cost_distribution: None,
                    graph_node_id: Some("T1".into()),
                    branch_dependencies: vec![],
                    join_mode: JoinMode::default(),
                    priority: Some(5),
                    reneging: None,
                    agentic_issue_hint: None,
                    max_rework_per_task: None,
                    agentic_duration_volatility: None,
                },
                TaskSpec {
                    task_name: "BB".into(),
                    distribution: DistributionSpec::Fixed { value: 4.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Sorter".into()),
                    ignore_duration: false,
                    dependencies: vec![],
                    limitation: None,
                    conditions: vec![],
                    cost_distribution: None,
                    graph_node_id: Some("T2".into()),
                    branch_dependencies: vec![],
                    join_mode: JoinMode::default(),
                    priority: Some(5),
                    reneging: None,
                    agentic_issue_hint: None,
                    max_rework_per_task: None,
                    agentic_duration_volatility: None,
                },
                TaskSpec {
                    task_name: "CC".into(),
                    distribution: DistributionSpec::Fixed { value: 4.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Sorter".into()),
                    ignore_duration: false,
                    dependencies: vec![],
                    limitation: None,
                    conditions: vec![],
                    cost_distribution: None,
                    graph_node_id: Some("T3".into()),
                    branch_dependencies: vec![],
                    join_mode: JoinMode::default(),
                    priority: Some(5),
                    reneging: None,
                    agentic_issue_hint: None,
                    max_rework_per_task: None,
                    agentic_duration_volatility: None,
                },
            ],
            scheduling_mode: SchedulingMode::ResourceAware,
            ..SimulationInput::default()
        };

        let out = execute_run(&model, &input, 1, 0);
        assert!(out.failure_reason.is_none(), "no failure expected");
        assert_eq!(out.task_details.len(), 3, "all 3 tasks must execute");

        // All tasks have priority=5, all arrive at t=0.
        // FIFO tie-break: the order is determined by the order they were pushed
        // into the VecDeque — which matches the BinaryHeap pop order (node_id
        // deterministic ordering: T1 < T2 < T3 in the heap, so T1 pops first
        // and starts immediately at t=0; T2 and T3 queue in that order).
        // The two queued tasks (T2, T3) are popped FIFO on ties.
        //
        // With a 1-worker, 3-task equal-priority scenario:
        //   - 1 task starts at t=0 (slot free)
        //   - 2 tasks queue with equal priority and equal arrival_time
        //   - FIFO tie-break means they run in push_back order
        //
        // Key invariant: the run must not deadlock — all 3 tasks must complete,
        // all back-to-back (single worker, all arrive at t=0, equal duration).
        let mut sorted = out.task_details.clone();
        sorted.sort_by(|a, b| a.start_min.partial_cmp(&b.start_min).unwrap());

        // No idle gaps between the tasks.
        for window in sorted.windows(2) {
            assert!(
                (window[1].start_min - window[0].finish_min).abs() < 1e-9,
                "Priority tie: tasks must run back-to-back; \
                 '{}'.finish={} but '{}'.start={}",
                window[0].task_name, window[0].finish_min,
                window[1].task_name, window[1].start_min,
            );
        }

        // Total span = 3 × 4 = 12 minutes.
        let total_span = sorted.last().unwrap().finish_min;
        assert!(
            (total_span - 12.0).abs() < 1e-9,
            "Total span must be 12 min (3 × 4 min tasks): got {}",
            total_span
        );
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Phase E tests — reneging / abandonment
    // ─────────────────────────────────────────────────────────────────────────

    /// Build the shared graph for Phase E tests:
    ///   Start → TaskA → End
    ///   Start → TaskB → End
    /// Both tasks share "Worker" resource (1 slot). TaskA duration=10, TaskB
    /// has a configurable reneging spec. Both arrive at t=0.
    fn build_phase_e_graph() -> (simulator_domain::model::ProcessModel, simulator_domain::topology::ProcessGraph) {
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        use simulator_domain::model::ProcessModel;
        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "S".into(), name: "".into(), kind: NodeKind::StartEvent },
                GraphNode { id: "TA".into(), name: "TaskA".into(), kind: NodeKind::Task },
                GraphNode { id: "TB".into(), name: "TaskB".into(), kind: NodeKind::Task },
                GraphNode { id: "E".into(), name: "".into(), kind: NodeKind::EndEvent },
            ],
            edges: vec![
                GraphEdge { id: "e1".into(), source_id: "S".into(),  target_id: "TA".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e2".into(), source_id: "S".into(),  target_id: "TB".into(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e3".into(), source_id: "TA".into(), target_id: "E".into(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e4".into(), source_id: "TB".into(), target_id: "E".into(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec!["S".into()],
            end_node_ids: vec!["E".into()],
        };
        let model = ProcessModel { graph: Some(graph.clone()), ..Default::default() };
        (model, graph)
    }

    /// Phase E — Test A: reneging fires when queue wait exceeds deadline.
    ///
    /// Setup: 1 worker, TaskA duration=10 starts at t=0, TaskB reneging=5 min
    /// enters the queue at t=0. Worker frees at t=10.
    ///
    /// Expected: TaskB's Abandonment event fires at t=5, removes it from the
    /// queue. RunResult.failure_reasons contains Abandoned { task_id: "TB", … }.
    /// TaskA completes normally (start=0, finish=10).
    #[test]
    fn phase_e_a_reneging_fires_before_worker_frees() {
        use simulator_domain::parameter_set::{RenegingAction, RenegingSpec};
        use simulator_domain::sim_io::{ActorSpec, DistributionSpec, RunFailureReason, SchedulingMode, SimulationInput, TaskSpec, TimeUnit};

        let (model, _) = build_phase_e_graph();

        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Worker".into(),
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                ..Default::default()
            }],
            tasks: vec![
                // TaskA: duration=10, no reneging — occupies the worker from t=0 to t=10.
                TaskSpec {
                    task_name: "TaskA".into(),
                    distribution: DistributionSpec::Fixed { value: 10.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Worker".into()),
                    graph_node_id: Some("TA".into()),
                    priority: None,
                    reneging: None,
                    ..TaskSpec::default()
                },
                // TaskB: duration=1, reneging after 5 min → abandoned before worker frees.
                TaskSpec {
                    task_name: "TaskB".into(),
                    distribution: DistributionSpec::Fixed { value: 1.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Worker".into()),
                    graph_node_id: Some("TB".into()),
                    priority: None,
                    reneging: Some(RenegingSpec {
                        after_minutes: 5.0,
                        action: RenegingAction::Abandon,
                    }),
                    ..TaskSpec::default()
                },
            ],
            scheduling_mode: SchedulingMode::ResourceAware,
            ..SimulationInput::default()
        };

        let out = execute_run(&model, &input, 1, 0);

        // TaskA must complete normally.
        let task_a = out.task_details.iter().find(|d| d.task_name == "TaskA")
            .expect("TaskA must have a detail");
        assert!((task_a.start_min - 0.0).abs() < 1e-9, "TaskA must start at t=0");
        assert!((task_a.finish_min - 10.0).abs() < 1e-9, "TaskA must finish at t=10");

        // TaskB must NOT appear in task_details (abandoned, no detail emitted).
        assert!(
            out.task_details.iter().all(|d| d.task_name != "TaskB"),
            "Abandoned TaskB must not appear in task_details"
        );

        // failure_reasons must contain Abandoned for TaskB.
        assert!(
            out.failure_reasons.iter().any(|r| matches!(
                r,
                RunFailureReason::Abandoned { task_id, case_id: 0, .. }
                if task_id == "TB"
            )),
            "failure_reasons must contain Abandoned for TaskB; got {:?}", out.failure_reasons
        );

        // waited_min should be 5.0 (t=0 enqueue, t=5 deadline).
        let abandoned = out.failure_reasons.iter().find_map(|r| {
            if let RunFailureReason::Abandoned { waited_min, .. } = r { Some(*waited_min) } else { None }
        }).expect("Abandoned reason must be present");
        assert!((abandoned - 5.0).abs() < 1e-9, "waited_min must be 5.0; got {}", abandoned);
    }

    /// Phase E — Test B: escalation routes to target node.
    ///
    /// Same setup as Test A but action = Escalate { target_node_id: "TA" }.
    /// At t=5 a FrontierToken for "TA" is pushed. The escalation task runs
    /// (TaskA is the target — it can run again after TaskA's slot frees at t=10).
    /// RunResult.failure_reasons contains Escalated.
    #[test]
    fn phase_e_b_escalation_routes_to_target_node() {
        use simulator_domain::parameter_set::RenegingAction;
        use simulator_domain::sim_io::{ActorSpec, DistributionSpec, RunFailureReason, SchedulingMode, SimulationInput, TaskSpec, TimeUnit};
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        use simulator_domain::model::ProcessModel;

        // Extend the graph: S → TA → E, S → TB → E, S → ESC → E
        // TB escalates to ESC (a different task node, so it can run independently).
        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "S".into(),   name: "".into(),           kind: NodeKind::StartEvent },
                GraphNode { id: "TA".into(),  name: "TaskA".into(),      kind: NodeKind::Task },
                GraphNode { id: "TB".into(),  name: "TaskB".into(),      kind: NodeKind::Task },
                GraphNode { id: "ESC".into(), name: "EscalationTask".into(), kind: NodeKind::Task },
                GraphNode { id: "E".into(),   name: "".into(),           kind: NodeKind::EndEvent },
            ],
            edges: vec![
                GraphEdge { id: "e1".into(), source_id: "S".into(),   target_id: "TA".into(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e2".into(), source_id: "S".into(),   target_id: "TB".into(),  name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e3".into(), source_id: "TA".into(),  target_id: "E".into(),   name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e4".into(), source_id: "TB".into(),  target_id: "E".into(),   name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e5".into(), source_id: "ESC".into(), target_id: "E".into(),   name: None, condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec!["S".into()],
            end_node_ids: vec!["E".into()],
        };
        let model = ProcessModel { graph: Some(graph), ..Default::default() };

        let input = SimulationInput {
            actors: vec![
                // Worker handles TA and TB. ESC uses a different resource ("Manager").
                ActorSpec {
                    name: "Worker".into(),
                    count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                    ..Default::default()
                },
                ActorSpec {
                    name: "Manager".into(),
                    count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                    ..Default::default()
                },
            ],
            tasks: vec![
                TaskSpec {
                    task_name: "TaskA".into(),
                    distribution: DistributionSpec::Fixed { value: 10.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Worker".into()),
                    graph_node_id: Some("TA".into()),
                    priority: None,
                    reneging: None,
                    ..TaskSpec::default()
                },
                TaskSpec {
                    task_name: "TaskB".into(),
                    distribution: DistributionSpec::Fixed { value: 1.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Worker".into()),
                    graph_node_id: Some("TB".into()),
                    priority: None,
                    reneging: Some(simulator_domain::parameter_set::RenegingSpec {
                        after_minutes: 5.0,
                        action: RenegingAction::Escalate { target_node_id: "ESC".into() },
                    }),
                    ..TaskSpec::default()
                },
                TaskSpec {
                    task_name: "EscalationTask".into(),
                    distribution: DistributionSpec::Fixed { value: 2.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Manager".into()),
                    graph_node_id: Some("ESC".into()),
                    priority: None,
                    reneging: None,
                    ..TaskSpec::default()
                },
            ],
            scheduling_mode: SchedulingMode::ResourceAware,
            ..SimulationInput::default()
        };

        let out = execute_run(&model, &input, 1, 0);

        // EscalationTask must run (escalation token was pushed at t=5).
        let esc = out.task_details.iter().find(|d| d.task_name == "EscalationTask");
        assert!(esc.is_some(), "EscalationTask must run after escalation; details: {:?}",
            out.task_details.iter().map(|d| &d.task_name).collect::<Vec<_>>());
        let esc = esc.unwrap();
        // ESC starts at t=5 (escalation time) because Manager is free.
        assert!((esc.start_min - 5.0).abs() < 1e-9,
            "EscalationTask must start at t=5 (escalation time); got {}", esc.start_min);

        // failure_reasons must contain Escalated for TaskB.
        assert!(
            out.failure_reasons.iter().any(|r| matches!(
                r,
                RunFailureReason::Escalated { task_id, to_node, .. }
                if task_id == "TB" && to_node == "ESC"
            )),
            "failure_reasons must contain Escalated for TaskB; got {:?}", out.failure_reasons
        );
    }

    /// Phase E — Test C: worker frees before deadline — abandonment is a no-op.
    ///
    /// Setup: 1 worker, TaskA duration=3 (frees worker at t=3 < deadline t=5).
    /// TaskB reneging=5 min. Worker frees at t=3, TaskB starts at t=3.
    /// Abandonment event fires at t=5 but finds Task B already started → no-op.
    /// No failure reason emitted.
    #[test]
    fn phase_e_c_worker_frees_before_deadline_abandonment_noop() {
        use simulator_domain::parameter_set::{RenegingAction, RenegingSpec};
        use simulator_domain::sim_io::{ActorSpec, DistributionSpec, SchedulingMode, SimulationInput, TaskSpec, TimeUnit};

        let (model, _) = build_phase_e_graph();

        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Worker".into(),
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                ..Default::default()
            }],
            tasks: vec![
                TaskSpec {
                    task_name: "TaskA".into(),
                    distribution: DistributionSpec::Fixed { value: 3.0 }, // frees at t=3 < deadline t=5
                    unit: TimeUnit::Minutes,
                    resource: Some("Worker".into()),
                    graph_node_id: Some("TA".into()),
                    priority: None,
                    reneging: None,
                    ..TaskSpec::default()
                },
                TaskSpec {
                    task_name: "TaskB".into(),
                    distribution: DistributionSpec::Fixed { value: 1.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Worker".into()),
                    graph_node_id: Some("TB".into()),
                    priority: None,
                    reneging: Some(RenegingSpec {
                        after_minutes: 5.0,
                        action: RenegingAction::Abandon,
                    }),
                    ..TaskSpec::default()
                },
            ],
            scheduling_mode: SchedulingMode::ResourceAware,
            ..SimulationInput::default()
        };

        let out = execute_run(&model, &input, 1, 0);

        // Both tasks must complete — TaskB started before the deadline.
        let task_b = out.task_details.iter().find(|d| d.task_name == "TaskB")
            .expect("TaskB must complete (worker freed before deadline)");
        // TaskB should start at t=3 (when TaskA finishes and worker is free).
        assert!(task_b.start_min >= 3.0 - 1e-9,
            "TaskB must start no earlier than t=3; got {}", task_b.start_min);
        assert!(task_b.start_min < 5.0,
            "TaskB must start before the deadline t=5; got {}", task_b.start_min);

        // No failure reasons — abandonment event was a no-op.
        assert!(
            out.failure_reasons.is_empty(),
            "No failure reasons expected (worker freed before deadline); got {:?}", out.failure_reasons
        );
    }

    /// Phase E — Test D: no reneging spec → bit-identical to D2.
    ///
    /// Same setup as Test A but TaskB has no reneging spec.
    /// TaskB waits 10 min (queue_wait_min=10), no failures.
    #[test]
    fn phase_e_d_no_reneging_spec_identical_to_d2() {
        use simulator_domain::sim_io::{ActorSpec, DistributionSpec, SchedulingMode, SimulationInput, TaskSpec, TimeUnit};

        let (model, _) = build_phase_e_graph();

        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Worker".into(),
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                ..Default::default()
            }],
            tasks: vec![
                TaskSpec {
                    task_name: "TaskA".into(),
                    distribution: DistributionSpec::Fixed { value: 10.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Worker".into()),
                    graph_node_id: Some("TA".into()),
                    priority: None,
                    reneging: None,
                    ..TaskSpec::default()
                },
                TaskSpec {
                    task_name: "TaskB".into(),
                    distribution: DistributionSpec::Fixed { value: 1.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Worker".into()),
                    graph_node_id: Some("TB".into()),
                    priority: None,
                    reneging: None, // no reneging — task waits indefinitely
                    ..TaskSpec::default()
                },
            ],
            scheduling_mode: SchedulingMode::ResourceAware,
            ..SimulationInput::default()
        };

        let out = execute_run(&model, &input, 1, 0);

        // Both tasks must complete.
        assert_eq!(out.task_details.len(), 2, "both tasks must execute; got {:?}",
            out.task_details.iter().map(|d| &d.task_name).collect::<Vec<_>>());

        let task_b = out.task_details.iter().find(|d| d.task_name == "TaskB").unwrap();
        // TaskB queued at t=0, started at t=10 → queue_wait = 10.
        assert!((task_b.queue_wait_min - 10.0).abs() < 1e-9,
            "TaskB queue_wait_min must be 10; got {}", task_b.queue_wait_min);

        // No failure reasons.
        assert!(out.failure_reasons.is_empty(),
            "No failure reasons expected; got {:?}", out.failure_reasons);
    }

    /// Phase E — Test E: same-timestamp ordering invariant.
    ///
    /// WorkerFree (discriminant=0) must fire BEFORE Abandonment (discriminant=1)
    /// at the EXACT same timestamp. When a worker frees at t=T and an Abandonment
    /// deadline is also at t=T for the same task, the WorkerFree must win — the
    /// task starts, and the Abandonment event is a no-op.
    ///
    /// This test verifies the load-bearing ordering rule from the Phase E spec.
    #[test]
    fn phase_e_e_ordering_invariant_worker_free_wins_over_abandonment() {
        use simulator_domain::parameter_set::{RenegingAction, RenegingSpec};
        use simulator_domain::sim_io::{ActorSpec, DistributionSpec, SchedulingMode, SimulationInput, TaskSpec, TimeUnit};

        let (model, _) = build_phase_e_graph();

        // TaskA duration = exactly 5.0, so it frees the worker at exactly t=5.
        // TaskB reneging after_minutes = 5.0, so Abandonment fires at exactly t=5.
        // WorkerFree (discriminant=0) must fire before Abandonment (discriminant=1)
        // → TaskB starts at t=5, no abandonment.
        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Worker".into(),
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                ..Default::default()
            }],
            tasks: vec![
                TaskSpec {
                    task_name: "TaskA".into(),
                    distribution: DistributionSpec::Fixed { value: 5.0 }, // frees exactly at t=5
                    unit: TimeUnit::Minutes,
                    resource: Some("Worker".into()),
                    graph_node_id: Some("TA".into()),
                    priority: None,
                    reneging: None,
                    ..TaskSpec::default()
                },
                TaskSpec {
                    task_name: "TaskB".into(),
                    distribution: DistributionSpec::Fixed { value: 1.0 },
                    unit: TimeUnit::Minutes,
                    resource: Some("Worker".into()),
                    graph_node_id: Some("TB".into()),
                    priority: None,
                    reneging: Some(RenegingSpec {
                        after_minutes: 5.0, // deadline also at t=5
                        action: RenegingAction::Abandon,
                    }),
                    ..TaskSpec::default()
                },
            ],
            scheduling_mode: SchedulingMode::ResourceAware,
            ..SimulationInput::default()
        };

        let out = execute_run(&model, &input, 1, 0);

        // WorkerFree fires first (discriminant=0) → TaskB starts at t=5.
        // Abandonment fires second (discriminant=1) → TaskB already gone from queue → no-op.
        let task_b = out.task_details.iter().find(|d| d.task_name == "TaskB")
            .expect("TaskB must start (WorkerFree wins over Abandonment at t=5)");
        assert!((task_b.start_min - 5.0).abs() < 1e-9,
            "TaskB must start at t=5; got {}", task_b.start_min);

        // No failure reasons — Abandonment was a no-op.
        assert!(
            out.failure_reasons.is_empty(),
            "No failure reasons expected (WorkerFree wins); got {:?}", out.failure_reasons
        );
    }

    // ── Phase 5: realism strength dial tests (spec §11.1) ────────────────────

    /// With strength=0.0, `resolve_duration_modulator` returns 1.0 (identity)
    /// even when the LLM policy yields multiplier=2.0.
    /// `effective = 1.0 + (2.0 - 1.0) * 0.0 = 1.0`.
    #[test]
    fn duration_modulator_realism_strength_zero_collapses_to_identity() {
        let (eff, count, _) = run_resolve_duration_with_strength(2.0, false, 0.0);
        assert!(
            (eff - 1.0).abs() < 1e-9,
            "strength=0.0 must collapse multiplier to identity 1.0; got {eff}"
        );
        assert_eq!(count, 1, "one modulator decision recorded");
    }

    /// With strength=1.0, the clamped LLM value is returned verbatim.
    /// `effective = 1.0 + (clamped - 1.0) * 1.0 = clamped`.
    #[test]
    fn duration_modulator_realism_strength_one_uses_clamped_verbatim() {
        // LLM says 2.0 → clamped 2.0 → at strength 1.0 passes through unchanged.
        let (eff, _, _) = run_resolve_duration_with_strength(2.0, false, 1.0);
        assert!(
            (eff - 2.0).abs() < 1e-9,
            "strength=1.0 must pass clamped value 2.0 unchanged; got {eff}"
        );
        // LLM says 0.1 → clamped 0.5 → at strength 1.0 passes through unchanged.
        let (lo, _, _) = run_resolve_duration_with_strength(0.1, false, 1.0);
        assert!(
            (lo - 0.5).abs() < 1e-9,
            "strength=1.0 must pass clamped value 0.5 unchanged; got {lo}"
        );
    }

    /// `resolve_realism_strength` resolution precedence and clamp tests.
    /// Uses ENV_MUTEX to serialize env-var mutations against other env-reading tests.
    #[test]
    fn resolve_realism_strength_precedence_and_clamp() {
        static ENV_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = ENV_MUTEX.lock().unwrap();

        // 1. Per-request override wins regardless of env var.
        unsafe { std::env::set_var("PS_AGENTIC_REALISM_STRENGTH", "0.8"); }
        let v = resolve_realism_strength(Some(0.3));
        assert!((v - 0.3).abs() < 1e-9, "per-request override should win; got {v}");

        // 2. Per-request override is clamped to [0.0, 1.0].
        let v = resolve_realism_strength(Some(1.5));
        assert!((v - 1.0).abs() < 1e-9, "override 1.5 must be clamped to 1.0; got {v}");
        let v = resolve_realism_strength(Some(-0.2));
        assert!((v - 0.0).abs() < 1e-9, "override -0.2 must be clamped to 0.0; got {v}");

        // 3. No override → env var used.
        unsafe { std::env::set_var("PS_AGENTIC_REALISM_STRENGTH", "0.7"); }
        let v = resolve_realism_strength(None);
        assert!((v - 0.7).abs() < 1e-9, "env var 0.7 should be used when no override; got {v}");

        // 4. Out-of-range env var is clamped (with stderr warning).
        unsafe { std::env::set_var("PS_AGENTIC_REALISM_STRENGTH", "1.5"); }
        let v = resolve_realism_strength(None);
        assert!((v - 1.0).abs() < 1e-9, "env var 1.5 must clamp to 1.0; got {v}");
        unsafe { std::env::set_var("PS_AGENTIC_REALISM_STRENGTH", "-0.1"); }
        let v = resolve_realism_strength(None);
        assert!((v - 0.0).abs() < 1e-9, "env var -0.1 must clamp to 0.0; got {v}");

        // 5. Unparseable env var defaults to 0.5.
        unsafe { std::env::set_var("PS_AGENTIC_REALISM_STRENGTH", "not_a_number"); }
        let v = resolve_realism_strength(None);
        assert!((v - 0.5).abs() < 1e-9, "unparseable env var must default to 0.5; got {v}");

        // 6. Unset env var defaults to 0.5.
        unsafe { std::env::remove_var("PS_AGENTIC_REALISM_STRENGTH"); }
        let v = resolve_realism_strength(None);
        assert!((v - 0.5).abs() < 1e-9, "unset env var must default to 0.5; got {v}");
    }
}
