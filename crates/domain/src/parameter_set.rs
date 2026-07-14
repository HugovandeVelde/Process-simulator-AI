use std::collections::{HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::model::ProcessModel;
use crate::sim_io::{
    ActorSpec, DistributionSpec, IssueImpact, IssueSpec, SchedulingMode, SimulationInput,
    TaskLimitationKind, TaskLimitationSpec, TaskSpec, TimeCondition, TimeConditionEvent, TimeUnit,
};

// ---------------------------------------------------------------------------
// Canonical JSON types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Distribution {
    Fixed { value: f64 },
    Uniform { min: f64, max: f64 },
    Normal { mean: f64, stddev: f64 },
    Exponential {
        min: f64,
        max: f64,
        exponent: f64,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ImpactSpec {
    DelayMinutes { value: f64 },
    RestartTask,
    RestartFromTask { task_name: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IssueParam {
    pub chance_pct: f64,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub solution: Option<String>,
    pub impact: ImpactSpec,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitationKind {
    BatchSize,
    ParallelSlots,
    HourlyCapacity,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LimitationParam {
    pub kind: LimitationKind,
    pub label: String,
    pub value: f64,
    pub unit: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConditionParam {
    pub reference_task: String,
    /// `"started"` or `"completed"`
    pub event: String,
    pub delay_minutes: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub competing_task: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActorParam {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count_distribution: Option<Distribution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_distribution: Option<Distribution>,
    /// Phase C: per-actor weekly availability schedule.
    /// `None` = always available. Propagated to `ActorSpec` by `into_simulation_input`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub availability_weekly: Option<crate::sim_io::WeeklySchedule>,
    /// Phase D2: pop-order discipline for this actor's pending queue.
    /// `None` falls through to `Fifo` (the D1 default; bit-identical behavior).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_discipline: Option<QueueDiscipline>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskParam {
    pub task_name: String,
    pub duration: Distribution,
    #[serde(default = "default_unit")]
    pub unit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    #[serde(default)]
    pub ignore_duration: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_distribution: Option<Distribution>,
    #[serde(default)]
    pub dependencies: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limitation: Option<LimitationParam>,
    #[serde(default)]
    pub conditions: Vec<ConditionParam>,
    #[serde(default)]
    pub issues: Vec<IssueParam>,
    /// Stable BPMN node id (`GraphNode.id` in the model's `ProcessGraph`).
    /// `None` for markdown-only models. Populated by param-agents at parameter-generation
    /// time. Used by the graph executor to resolve TaskSpec lookups by id rather than
    /// by `task_name`, which BPMN allows to be empty or duplicated.
    #[serde(default)]
    pub graph_node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub branch_dependencies: Vec<GatewayBranchDep>,
    /// Per-task join semantics over `dependencies + branch_dependencies`.
    /// Defaults to `And` so existing parameter sets keep their historical
    /// "wait for all" behavior.
    #[serde(default, alias = "joinMode")]
    pub join_mode: JoinMode,
    /// Phase D2: pop-order priority within a resource's pending queue.
    /// Higher values are served first. Defaults to 0. Used only when the
    /// assigned actor's `queue_discipline` is `Priority`. Ignored for
    /// `Fifo` and `ShortestJobFirst`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i32>,
    /// Phase E: optional reneging deadline. When set, a task that enters the
    /// pending queue gets a `FrontierEvent::Abandonment` scheduled at
    /// `t_enqueue + after_minutes`. If the deadline fires while the task is
    /// still queued, it abandons or escalates per `action`. When `None`
    /// (default), no abandonment event is scheduled — behavior is unchanged
    /// from Phase D2 (infinite wait).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reneging: Option<RenegingSpec>,

    // ── Agentic emergent-variable hints (spec §4.3 / §5.3) ───────────────────
    // All three fields are agentic-only: the DES engine ignores them. They are
    // propagated to `TaskSpec` by `into_simulation_input` so the runtime graph
    // executor can read them (round-2 finding #1: `TaskParam`-only fields are
    // silently dropped before the engine runs).

    /// Per-task calibration prior for `QualityOutcome` decisions.
    /// `None` treated by the engine as `Medium` (~5% base rate).
    /// `#[serde(default)]` keeps existing saved parameter sets loading cleanly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agentic_issue_hint: Option<IssueLikelihoodHint>,
    /// Hard cap on how many times the engine may rework this task for a single
    /// case. `None` defaults to 2 at the engine call site. `#[serde(default)]`
    /// for backward compatibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rework_per_task: Option<u32>,
    /// Per-task calibration prior for `DurationModulator` decisions.
    /// `None` treated by the engine as `Low` (stay near 1.0 multiplier).
    /// `#[serde(default)]` for backward compatibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agentic_duration_volatility: Option<DurationVolatilityHint>,
}

impl Default for TaskParam {
    fn default() -> Self {
        Self {
            task_name: String::new(),
            duration: Distribution::Fixed { value: 0.0 },
            unit: default_unit(),
            resource: None,
            ignore_duration: false,
            cost_distribution: None,
            dependencies: Vec::new(),
            limitation: None,
            conditions: Vec::new(),
            issues: Vec::new(),
            graph_node_id: None,
            branch_dependencies: Vec::new(),
            join_mode: JoinMode::default(),
            priority: None,
            reneging: None,
            agentic_issue_hint: None,
            max_rework_per_task: None,
            agentic_duration_volatility: None,
        }
    }
}

fn default_unit() -> String {
    "minutes".to_string()
}

// ─────────────────────────────────────────────────────────────────────────────
// Agentic emergent-variable hint enums (spec
// docs/superpowers/specs/2026-05-26-agentic-emergent-variables.md §4.3 / §5.3)
// ─────────────────────────────────────────────────────────────────────────────

/// Per-task operator hint for the `QualityOutcome` LLM decision.
///
/// The LLM uses this as a calibration prior: "this task type rarely / sometimes
/// / often produces issues." The hint is the operator's domain knowledge baked
/// in at parameter-authoring time; the LLM adjusts based on runtime context.
///
/// `None` on `TaskParam` (or `TaskSpec`) is treated by the engine as `Medium`
/// (base rate ~5%). `Custom(f64)` is an explicit base-rate override in [0.0, 1.0].
///
/// Lives in `parameter_set` (alongside `TaskParam`) rather than `sim_io`
/// to avoid a circular dependency: `sim_io` → `parameter_set` would be a cycle.
/// `TaskSpec` re-uses it via `crate::parameter_set::IssueLikelihoodHint`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueLikelihoodHint {
    /// Base rate ~1%: task rarely produces issues in practice.
    Low,
    /// Base rate ~5%: task occasionally produces issues. Engine default when hint is absent.
    Medium,
    /// Base rate ~15%: task frequently produces issues.
    High,
    /// Explicit base rate in [0.0, 1.0]. The engine does not validate the range
    /// at parse time; values outside [0.0, 1.0] are clamped at the call site.
    Custom(f64),
}

/// Per-task operator hint for the `DurationModulator` LLM decision.
///
/// Guides how strongly the LLM is expected to deviate from the baseline
/// duration multiplier of 1.0. `None` on `TaskParam` / `TaskSpec` defaults
/// to `Low` — conservative, since duration modulation compounds across tasks.
///
/// Lives alongside `IssueLikelihoodHint` in `parameter_set` for the same
/// import-cycle reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DurationVolatilityHint {
    /// Multiplier expected to stay near 1.0. Engine default when hint is absent.
    Low,
    /// Moderate context-driven variance.
    Medium,
    /// Strong context sensitivity (e.g., creative or judgment-heavy work).
    High,
}

/// Phase G: shared selection strategy enum dispatched at two distinct sites:
///   - DES side: ResourceTimeline picks a worker slot from `Vec<f64>`.
///   - Agentic-fallback side: FallbackDecisionPolicy picks an actor name
///     from `Vec<String>` when the LLM is unavailable.
///
/// RoundRobin is supported at the DES site but rejected at the agentic site
/// (shared Arc across parallel runs makes the counter non-deterministic).
/// The composition layer demotes Agentic + RoundRobin → Random with an
/// stderr warning and a trace marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionPolicy {
    #[default]
    LeastLoaded,
    Random,
    RoundRobin,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ParameterSet {
    pub actors: Vec<ActorParam>,
    pub tasks: Vec<TaskParam>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub throughput_per_hour: Option<f64>,
    /// Phase B: opt-in simulation window in minutes. When `Some(w)`, each run
    /// becomes a continuous time window with a Poisson arrival stream of process
    /// instances (rate = `throughput_per_hour / 60` per minute). When `None`
    /// (default), exactly one process instance is emitted at t=0 — identical to
    /// pre-Phase-B behavior.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub simulation_window_minutes: Option<f64>,
    /// Gateway parameters keyed by `GraphNode.id`. Populated either by
    /// `synthesize_default_gateways` (Phase 2 bridge) or by the LLM agent
    /// (Phase 4). Empty for graph-less models.
    #[serde(default)]
    pub gateways: Vec<GatewayParam>,
    /// Phase G: deterministic selection policy. `None` defaults to LeastLoaded
    /// at runtime (bit-parity contract).
    #[serde(default)]
    pub worker_selection_policy: Option<SelectionPolicy>,
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

/// Indicates whether a field value was provided by the LLM/user, or was filled
/// in automatically by the deterministic fallback (`fill_defaults`).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)] // DefaultFilled is part of the public diagnostic API; not yet wired to all call sites
pub enum FallbackSource {
    /// Value was explicitly set (LLM output or user edit).
    Explicit,
    /// Value was injected by `fill_defaults` because the field was absent.
    DefaultFilled,
    /// Value is present but matches a known placeholder pattern (e.g. `fixed €0`
    /// cost for an internal-staff actor, or generic `uniform(1,3)` staffing).
    PlaceholderSuspected,
}

impl Default for FallbackSource {
    fn default() -> Self {
        FallbackSource::Explicit
    }
}

// ---------------------------------------------------------------------------
// Structured actionable gap
// ---------------------------------------------------------------------------

/// Category of an actionable validation defect.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GapKind {
    /// Actor or task is entirely absent from the parameter set.
    MissingEntity,
    /// A required field on a present entity is absent.
    MissingField,
    /// A field is present but carries an invalid value.
    InvalidValue,
    /// A field is present but matches a known generic/placeholder pattern.
    PlaceholderValue,
    /// An actor name does not match any canonical model actor.
    NameMismatch,
    /// A dependency cycle was detected.
    DependencyCycle,
    /// XOR gateway with `branches.is_empty()`.
    GatewayMissingBranches,
    /// `BranchParam.branch_id` not found in graph, or its source isn't this gateway.
    GatewayBranchEdgeInvalid,
    /// `BranchParam.target_node_id` doesn't match the resolved edge's `target_id`.
    GatewayBranchTargetMismatch,
    /// `BranchParam.target_node_id` not found in `ProcessGraph.nodes`.
    GatewayBranchTargetMissing,
    /// XOR gateway's `branches` don't cover every outgoing edge of the gateway exactly once.
    GatewayBranchCoverageMismatch,
    /// `max_iterations = Some(0)` or other invalid value.
    GatewayMaxIterationsInvalid,
    /// Two `TaskParam` entries share the same `graph_node_id`.
    DuplicateGraphNodeId,
    /// SCC with non-trivial loops has no exit edge.
    /// Reserved variant — documents API surface required by the spec; not yet
    /// emitted by `validate` (SCC validation lives in `topology` and is invoked
    /// upstream of parameter validation).
    #[allow(dead_code)]
    GatewayUnescapableLoop,
    /// `branch_dependencies` entry references a `gateway_id` that doesn't exist
    /// in the parameter set.
    BranchDepGatewayMissing,
    /// `branch_dependencies` entry's `branch_id` is not one of the named gateway's
    /// branches.
    BranchDepBranchMissing,
    /// `branch_dependencies` present but engine/model combo doesn't support them.
    /// Only the graph executor (DES + non-empty graph + non-empty gateways)
    /// honors `branch_dependencies`. The ABS engine and markdown-only models
    /// silently ignore them; the simulate handler returns this gap so the user
    /// sees an explicit error instead of wrong results.
    BranchDepEngineUnsupported,
    /// Gateway's `branch_dependencies` references a `gateway_id` that doesn't
    /// exist in the parameter set.
    GatewayDepGatewayMissing,
    /// Gateway's `branch_dependencies` references a `branch_id` that's not
    /// one of the named gateway's branches.
    GatewayDepBranchMissing,
    /// Gateway's `task_dependencies` references a task name that doesn't
    /// exist in the parameter set.
    GatewayDepTaskMissing,
    /// Gateway's `branch_dependencies` references the gateway itself
    /// (self-dependency would deadlock).
    GatewayDepSelfReference,
    /// Gateway has non-empty `branch_dependencies` or `task_dependencies` but
    /// engine/model combo doesn't support them. Same restriction as
    /// `BranchDepEngineUnsupported`: only DES + non-empty graph + non-empty
    /// gateways honors gateway runs-after.
    GatewayDepEngineUnsupported,
}

/// One actionable validation problem.  Every item in this list must be fixed
/// before `ValidationResult::complete` can be `true`.
#[derive(Debug, Clone, Serialize)]
pub struct ValidationGap {
    /// Stable dot-path identifier (used for repaired-field tracking across passes).
    pub path: String,
    /// Human-readable description suitable for LLM prompts and UI display.
    pub message: String,
    pub kind: GapKind,
}

#[derive(Debug, Clone, Default)]
pub struct ValidationResult {
    pub complete: bool,
    /// Canonical list of every actionable defect.  `complete` is derived from
    /// this list; `gap_summary()` and `missing_field_paths()` are too.
    pub gaps: Vec<ValidationGap>,
    // Legacy lists kept for UI backward-compat and secondary diagnostics.
    pub missing_tasks: Vec<String>,
    pub missing_actors: Vec<String>,
    pub tasks_missing_issues: Vec<String>,
    pub dependency_cycles: Vec<Vec<String>>,
    pub warnings: Vec<String>,
    pub actor_audits: Vec<ActorAudit>,
    pub task_audits: Vec<TaskAudit>,
    /// Actors present in the JSON whose names do not match any canonical actor
    /// name (from `expected_actor_names`). These are mapping mismatches — the
    /// LLM used a different name than the model expects.
    pub unknown_actor_names: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct ActorAudit {
    pub name: String,
    pub present: bool,
    pub count_distribution: bool,
    pub cost_distribution: bool,
    /// Provenance for the count_distribution value.
    pub count_source: FallbackSource,
    /// Provenance for the cost_distribution value.
    pub cost_source: FallbackSource,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct TaskAudit {
    pub task_name: String,
    pub present: bool,
    pub duration: bool,
    pub unit: bool,
    pub resource_assignment: bool,
    pub cost_distribution: bool,
    /// false when cost_distribution is Fixed with a non-zero value (invalid — use Normal or Uniform).
    pub cost_distribution_valid: bool,
    /// Provenance for the cost_distribution value.
    pub cost_source: FallbackSource,
    pub dependencies: bool,
    pub limitation: bool,
    pub conditions: bool,
    pub issues: bool,
    pub issue_count: usize,
    pub warnings: Vec<String>,
}

impl ValidationResult {
    /// One-line-per-gap human-readable summary of every actionable defect.
    /// Derived from the unified `gaps` list — suitable for LLM prompts.
    pub fn gap_summary(&self) -> String {
        self.gaps
            .iter()
            .map(|g| g.message.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Stable dot-path identifiers for every actionable defect.
    /// Used by the agent loop to track which gaps have been repaired.
    pub fn missing_field_paths(&self) -> Vec<String> {
        self.gaps.iter().map(|g| g.path.clone()).collect()
    }
}

pub fn normalize_name(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

pub fn expected_actor_names(model: &ProcessModel) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for name in model
        .participants
        .iter()
        .chain(model.pools_and_lanes.iter())
    {
        let normalized = normalize_name(name);
        if normalized.is_empty() || !seen.insert(normalized) {
            continue;
        }
        out.push(name.clone());
    }

    out
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GatewayKind {
    Exclusive,
    /// AND-join: all M incoming edges must carry a token before the join fires.
    Parallel,
    /// N-of-M join: the join fires as soon as any N of M incoming edges carry
    /// a token for the same case. "First N wins" — late-arriving tokens for a
    /// fired case are silently dropped via the `fired_cases` tombstone.
    /// Serialises as `{"parallel_n_of_m": {"n": 2}}` (serde external tag).
    ParallelNOfM { n: usize },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GatewayBranchDep {
    pub gateway_id: String,
    #[serde(alias = "edge_id")]
    pub branch_id: String,
}

/// Per-task join semantics for the predecessor list (`dependencies` +
/// `branch_dependencies`). `And` (the default) keeps the historical behavior:
/// task fires only when ALL listed predecessors are satisfied. `Or` fires the
/// task as soon as ANY one predecessor is satisfied; still-pending
/// predecessors keep running and their later completions are ignored for this
/// iteration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum JoinMode {
    #[default]
    And,
    Or,
}

/// Phase D2: pop-order discipline for a resource's pending queue.
///
/// Defaults to `Fifo` — bit-identical to the Phase D1 behavior.
/// `Priority` consults `TaskParam.priority` (higher wins; ties break on earlier
/// arrival_time). `ShortestJobFirst` consults the task's duration-distribution
/// mean (smaller wins; ties break on earlier arrival_time).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueDiscipline {
    #[default]
    Fifo,
    Priority,
    ShortestJobFirst,
}

// ─────────────────────────────────────────────────────────────────────────────
// Phase E: reneging types
// ─────────────────────────────────────────────────────────────────────────────

/// Phase E: action taken when a task abandons its queue after the reneging
/// deadline fires while it is still waiting for a free worker slot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RenegingAction {
    /// The case/token is discarded. A `RunFailureReason::Abandoned` record is
    /// emitted so callers know the case did not complete normally.
    Abandon,
    /// The token is rerouted to a different graph node (e.g., an escalation
    /// task or a different actor's queue). A new `FrontierEvent::TokenReady`
    /// is pushed for `target_node_id` at the abandonment time, preserving the
    /// original `case_id` and `iteration`.
    Escalate { target_node_id: String },
}

/// Phase E: how long a task instance is willing to wait in the pending queue
/// before giving up. `None` on `TaskParam` means no reneging — the task waits
/// indefinitely (current behavior, bit-identical to Phase D2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RenegingSpec {
    /// Maximum wait time in minutes. The `FrontierEvent::Abandonment` fires at
    /// `t_enqueue + after_minutes`.
    pub after_minutes: f64,
    /// What to do when the deadline fires and the task is still queued.
    pub action: RenegingAction,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BranchParam {
    /// Matches `GraphEdge.id` in the model's `ProcessGraph`. Identifies the
    /// outgoing branch of a gateway. (Older saved JSON used `edge_id`; serde
    /// alias preserves backwards compatibility.)
    #[serde(alias = "edge_id")]
    pub branch_id: String,
    /// Human-visible label from `GraphEdge.name` (e.g. "Yes" / "No"). `None` for unnamed flows.
    #[serde(alias = "edge_label")]
    pub branch_label: Option<String>,
    /// BPMN node id of the edge's target (matches `GraphNode.id`).
    pub target_node_id: String,
    /// Sampling weight in `[0.0, 1.0]`; per-gateway sums to 1.0 after `normalize`.
    pub probability: f64,
    /// Computed at validation time (NOT LLM-set). True iff this edge closes a cycle —
    /// see `topology::detect_loop_back_edges`.
    pub is_loop_back: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GatewayParam {
    /// Matches `GraphNode.id` in the model's `ProcessGraph`.
    pub gateway_id: String,
    pub gateway_name: String,
    pub kind: GatewayKind,
    /// Empty for `Parallel` gateways. For `Exclusive`, exactly one entry per outgoing edge.
    pub branches: Vec<BranchParam>,
    /// `Some(n)` when at least one branch has `is_loop_back = true`. `None` otherwise.
    pub max_iterations: Option<usize>,
    /// Gateway-branch outcomes that must fire (in the same iteration) before
    /// this gateway evaluates its routing decision. Honored only by the DES
    /// graph executor; ABS / markdown-only models reject non-empty values
    /// upstream via `GatewayDepEngineUnsupported`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub branch_dependencies: Vec<GatewayBranchDep>,
    /// Task names that must complete (in the same iteration) before this
    /// gateway evaluates its routing decision. Same engine restriction as
    /// `branch_dependencies`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub task_dependencies: Vec<String>,
}

/// Build `GatewayParam` entries directly from a `ProcessGraph` with uniform branch
/// probabilities. Bridge for Phase 2's executor before the Phase 4 LLM gateway agent
/// ships smarter values. Behavior:
/// - **ExclusiveGateway** and **Unsupported(_)**: emit one `BranchParam` per outgoing
///   edge. Probability = `1.0 / outdegree` (uniform). `is_loop_back` from SCC analysis.
///   `max_iterations = Some(10)` if any branch is loop-back, else `None`.
/// - **ParallelGateway**: emit `branches: vec![]`, `max_iterations: None`.
/// - Non-gateway nodes (Task, StartEvent, EndEvent, IntermediateEvent): skipped.
pub fn synthesize_default_gateways(graph: &crate::topology::ProcessGraph) -> Vec<GatewayParam> {
    use crate::topology::NodeKind;
    let loop_back_edges = crate::topology::detect_loop_back_edges(graph);

    let mut out = Vec::new();
    for node in &graph.nodes {
        let is_gateway_kind = matches!(
            node.kind,
            NodeKind::ExclusiveGateway | NodeKind::ParallelGateway | NodeKind::Unsupported(_)
        );
        if !is_gateway_kind {
            continue;
        }

        let kind = match node.kind {
            NodeKind::ParallelGateway => GatewayKind::Parallel,
            // ExclusiveGateway and Unsupported(_) both emit Exclusive.
            _ => GatewayKind::Exclusive,
        };

        let outgoing: Vec<&crate::topology::GraphEdge> = graph
            .edges
            .iter()
            .filter(|e| e.source_id == node.id)
            .collect();

        let branches = if matches!(kind, GatewayKind::Parallel | GatewayKind::ParallelNOfM { .. }) {
            Vec::new()
        } else if outgoing.is_empty() {
            Vec::new()
        } else {
            let weight = 1.0 / (outgoing.len() as f64);
            outgoing
                .iter()
                .map(|e| BranchParam {
                    branch_id: e.id.clone(),
                    branch_label: e.name.clone(),
                    target_node_id: e.target_id.clone(),
                    probability: weight,
                    is_loop_back: loop_back_edges.contains(&e.id),
                })
                .collect()
        };

        let any_loopback = branches.iter().any(|b| b.is_loop_back);
        let max_iterations = if any_loopback { Some(10) } else { None };

        out.push(GatewayParam {
            gateway_id: node.id.clone(),
            gateway_name: node.name.clone(),
            kind,
            branches,
            max_iterations,
            branch_dependencies: vec![],
            task_dependencies: vec![],
        });
    }
    out
}

/// Sanitise and renormalise one gateway's branches in place. Behaviour:
/// - For `Parallel`: clear any spurious branches (with a warning).
/// - For `Exclusive`: replace non-finite/negative branch probabilities with 0.0,
///   then renormalise to sum to 1.0 (tolerance ±0.001) or fall back to uniform
///   when the post-sanitise total is 0 or non-finite. Each transformation
///   emits a human-readable warning into `warnings`.
fn normalize_gateway_branches(gw: &mut GatewayParam, warnings: &mut Vec<String>) {
    match gw.kind {
        GatewayKind::Parallel | GatewayKind::ParallelNOfM { .. } => {
            if !gw.branches.is_empty() {
                warnings.push(format!(
                    "Parallel gateway '{}' had branches set; cleared.",
                    gw.gateway_id
                ));
                gw.branches.clear();
            }
        }
        GatewayKind::Exclusive => {
            sanitize_branch_probabilities(gw, warnings);
            renormalize_branch_probabilities(gw, warnings);
        }
    }
}

/// Reset any non-finite or negative branch probability on an Exclusive gateway
/// to 0.0, emitting a warning per-fix.
fn sanitize_branch_probabilities(gw: &mut GatewayParam, warnings: &mut Vec<String>) {
    for b in &mut gw.branches {
        if !b.probability.is_finite() || b.probability < 0.0 {
            warnings.push(format!(
                "Gateway '{}' branch '{}' had invalid probability ({}); reset to 0.",
                gw.gateway_id, b.branch_id, b.probability
            ));
            b.probability = 0.0;
        }
    }
}

/// After per-branch sanitise, force the remaining probabilities to sum to 1.0
/// or fall back to uniform when the total is 0 / non-finite.
fn renormalize_branch_probabilities(gw: &mut GatewayParam, warnings: &mut Vec<String>) {
    let total: f64 = gw.branches.iter().map(|b| b.probability).sum();
    if !total.is_finite() || total <= 0.0 {
        if !gw.branches.is_empty() {
            let uniform = 1.0 / (gw.branches.len() as f64);
            for b in &mut gw.branches {
                b.probability = uniform;
            }
            warnings.push(format!(
                "Gateway '{}' had invalid probability distribution; defaulted to uniform.",
                gw.gateway_id
            ));
        }
    } else if (total - 1.0).abs() > 0.001 {
        for b in &mut gw.branches {
            b.probability /= total;
        }
        warnings.push(format!(
            "Normalized branch probabilities for gateway '{}'.",
            gw.gateway_id
        ));
    }
}

/// Detect tasks that share the same `graph_node_id` and emit a `DuplicateGraphNodeId`
/// gap for each duplicated id. Multiple bindings into one node are an authoring
/// error — the executor would pick non-deterministically between them.
fn validate_duplicate_graph_node_ids(tasks: &[TaskParam], result: &mut ValidationResult) {
    use std::collections::HashMap as StdHashMap;
    let mut seen_ids: StdHashMap<String, usize> = StdHashMap::new();
    for tp in tasks {
        if let Some(gid) = &tp.graph_node_id {
            *seen_ids.entry(gid.clone()).or_insert(0) += 1;
        }
    }
    for (gid, count) in &seen_ids {
        if *count > 1 {
            result.gaps.push(ValidationGap {
                path: format!("tasks[*].graph_node_id == \"{}\"", gid),
                message: format!("Multiple tasks share graph_node_id \"{}\".", gid),
                kind: GapKind::DuplicateGraphNodeId,
            });
        }
    }
}

/// Graph-independent gateway sanity checks: empty branches and `max_iterations < 1`.
fn validate_gateway_basics(gw: &GatewayParam, result: &mut ValidationResult) {
    if matches!(gw.kind, GatewayKind::Exclusive) && gw.branches.is_empty() {
        result.gaps.push(ValidationGap {
            path: format!("gateways[\"{}\"].branches", gw.gateway_id),
            message: format!("Exclusive gateway '{}' has no branches.", gw.gateway_id),
            kind: GapKind::GatewayMissingBranches,
        });
    }
    if let Some(n) = gw.max_iterations {
        if n < 1 {
            result.gaps.push(ValidationGap {
                path: format!("gateways[\"{}\"].max_iterations", gw.gateway_id),
                message: format!("max_iterations must be >= 1; got {}.", n),
                kind: GapKind::GatewayMaxIterationsInvalid,
            });
        }
    }
    // N-of-M graph-independent check: n must be >= 1.
    if let GatewayKind::ParallelNOfM { n } = gw.kind {
        if n == 0 {
            result.gaps.push(ValidationGap {
                path: format!("gateway:{}:n_of_m", gw.gateway_id),
                message: format!("Gateway {}: N-of-M requires n >= 1.", gw.gateway_id),
                kind: GapKind::InvalidValue,
            });
        }
    }
}

/// Graph-aware gateway checks: per-branch edge resolution + (for XOR) coverage
/// match + (for N-of-M) n <= incoming edge count.
fn validate_gateway_against_graph(
    gw: &GatewayParam,
    graph: &crate::topology::ProcessGraph,
    result: &mut ValidationResult,
) {
    use std::collections::{HashMap as StdHashMap, HashSet as StdHashSet};
    let edges_by_id: StdHashMap<&str, &crate::topology::GraphEdge> =
        graph.edges.iter().map(|e| (e.id.as_str(), e)).collect();
    let node_ids: StdHashSet<&str> = graph.nodes.iter().map(|n| n.id.as_str()).collect();

    for b in &gw.branches {
        validate_gateway_branch(gw, b, &edges_by_id, &node_ids, result);
    }

    if matches!(gw.kind, GatewayKind::Exclusive) {
        validate_gateway_xor_coverage(gw, graph, result);
    }

    // N-of-M graph-aware check: n must not exceed the number of incoming edges.
    if let GatewayKind::ParallelNOfM { n } = gw.kind {
        let incoming_count = graph
            .edges
            .iter()
            .filter(|e| e.target_id == gw.gateway_id)
            .count();
        // Only emit this gap when n > 0 (n==0 is caught by validate_gateway_basics).
        if n > 0 && n > incoming_count {
            result.gaps.push(ValidationGap {
                path: format!("gateway:{}:n_of_m", gw.gateway_id),
                message: format!(
                    "Gateway {}: N-of-M requires n={} but only {} incoming edge(s).",
                    gw.gateway_id, n, incoming_count
                ),
                kind: GapKind::InvalidValue,
            });
        }
    }
}

/// Per-branch edge / target consistency check used by `validate_gateway_against_graph`.
fn validate_gateway_branch(
    gw: &GatewayParam,
    b: &BranchParam,
    edges_by_id: &std::collections::HashMap<&str, &crate::topology::GraphEdge>,
    node_ids: &std::collections::HashSet<&str>,
    result: &mut ValidationResult,
) {
    let edge = edges_by_id.get(b.branch_id.as_str()).copied();
    match edge {
        None => {
            result.gaps.push(ValidationGap {
                path: format!("gateways[\"{}\"].branches[\"{}\"]", gw.gateway_id, b.branch_id),
                message: format!("Branch branch_id '{}' not found in graph.", b.branch_id),
                kind: GapKind::GatewayBranchEdgeInvalid,
            });
        }
        Some(e) if e.source_id != gw.gateway_id => {
            result.gaps.push(ValidationGap {
                path: format!("gateways[\"{}\"].branches[\"{}\"]", gw.gateway_id, b.branch_id),
                message: format!(
                    "Branch edge '{}' is owned by gateway '{}', not '{}'.",
                    b.branch_id, e.source_id, gw.gateway_id
                ),
                kind: GapKind::GatewayBranchEdgeInvalid,
            });
        }
        Some(e) if e.target_id != b.target_node_id => {
            result.gaps.push(ValidationGap {
                path: format!("gateways[\"{}\"].branches[\"{}\"].target_node_id", gw.gateway_id, b.branch_id),
                message: format!(
                    "Branch target_node_id '{}' disagrees with edge target '{}'.",
                    b.target_node_id, e.target_id
                ),
                kind: GapKind::GatewayBranchTargetMismatch,
            });
        }
        Some(_) => {
            if !node_ids.contains(b.target_node_id.as_str()) {
                result.gaps.push(ValidationGap {
                    path: format!("gateways[\"{}\"].branches[\"{}\"].target_node_id", gw.gateway_id, b.branch_id),
                    message: format!("Branch target_node_id '{}' not in graph.nodes.", b.target_node_id),
                    kind: GapKind::GatewayBranchTargetMissing,
                });
            }
        }
    }
}

/// XOR coverage check: branches must include every outgoing edge of the gateway exactly once.
fn validate_gateway_xor_coverage(
    gw: &GatewayParam,
    graph: &crate::topology::ProcessGraph,
    result: &mut ValidationResult,
) {
    use std::collections::HashSet as StdHashSet;
    let outgoing_edge_ids: StdHashSet<&str> = graph
        .edges
        .iter()
        .filter(|e| e.source_id == gw.gateway_id)
        .map(|e| e.id.as_str())
        .collect();
    let branch_edge_ids: StdHashSet<&str> =
        gw.branches.iter().map(|b| b.branch_id.as_str()).collect();
    if outgoing_edge_ids != branch_edge_ids {
        result.gaps.push(ValidationGap {
            path: format!("gateways[\"{}\"].branches", gw.gateway_id),
            message: format!(
                "Branch coverage mismatch for gateway '{}': edges {:?} vs branches {:?}.",
                gw.gateway_id, outgoing_edge_ids, branch_edge_ids
            ),
            kind: GapKind::GatewayBranchCoverageMismatch,
        });
    }
}

/// Emit a warning per task with conditions when running in graph mode — graph-mode
/// conditions are deferred to a future release.
fn warn_task_conditions_in_graph_mode(tasks: &[TaskParam], result: &mut ValidationResult) {
    for tp in tasks {
        if !tp.conditions.is_empty() {
            result.warnings.push(format!(
                "Task '{}' has time conditions that are inactive in graph mode. \
                 Conditions in graph mode are deferred to a future release; the simulation will proceed without them.",
                tp.task_name
            ));
        }
    }
}

/// Walk every task's `branch_dependencies` and emit `BranchDepGatewayMissing`
/// or `BranchDepBranchMissing` gaps for references that don't resolve.
fn validate_task_branch_deps(
    tasks: &[TaskParam],
    gateways: &[GatewayParam],
    result: &mut ValidationResult,
) {
    for task in tasks {
        for bd in task.branch_dependencies.iter() {
            match gateways.iter().find(|g| g.gateway_id == bd.gateway_id) {
                None => result.gaps.push(ValidationGap {
                    path: format!(
                        "tasks[\"{}\"].branch_dependencies[\"{}\"].gateway_id",
                        task.task_name, bd.gateway_id
                    ),
                    message: format!(
                        "Task '{}' has branch_dependency referencing gateway '{}', which does not exist.",
                        task.task_name, bd.gateway_id
                    ),
                    kind: GapKind::BranchDepGatewayMissing,
                }),
                Some(gw) if !gw.branches.iter().any(|b| b.branch_id == bd.branch_id) => {
                    result.gaps.push(ValidationGap {
                        path: format!(
                            "tasks[\"{}\"].branch_dependencies[\"{}\"].branch_id",
                            task.task_name, bd.branch_id
                        ),
                        message: format!(
                            "Task '{}' branch_dependency on gateway '{}' references edge '{}', which is not one of that gateway's branches.",
                            task.task_name, bd.gateway_id, bd.branch_id
                        ),
                        kind: GapKind::BranchDepBranchMissing,
                    });
                }
                Some(_) => {}
            }
        }
    }
}

/// Walk every gateway's `branch_dependencies` and emit
/// `GatewayDepSelfReference`, `GatewayDepGatewayMissing`, or
/// `GatewayDepBranchMissing` gaps for references that don't resolve. Returns
/// each entry as a single gap (first failure wins per branch_dep) so a fully-
/// broken dep doesn't pile up redundant gaps.
fn check_gateway_branch_dep(
    gw: &GatewayParam,
    bd: &GatewayBranchDep,
    gateways: &[GatewayParam],
) -> Option<ValidationGap> {
    if bd.gateway_id == gw.gateway_id {
        return Some(ValidationGap {
            path: format!(
                "gateways[\"{}\"].branch_dependencies[\"{}\"]",
                gw.gateway_id, bd.branch_id
            ),
            message: format!(
                "Gateway '{}' cannot have a branch_dependency on itself.",
                gw.gateway_id
            ),
            kind: GapKind::GatewayDepSelfReference,
        });
    }
    let target = gateways.iter().find(|g| g.gateway_id == bd.gateway_id);
    match target {
        None => Some(ValidationGap {
            path: format!(
                "gateways[\"{}\"].branch_dependencies[\"{}\"].gateway_id",
                gw.gateway_id, bd.gateway_id
            ),
            message: format!(
                "Gateway '{}' has branch_dependency referencing gateway '{}', which does not exist.",
                gw.gateway_id, bd.gateway_id
            ),
            kind: GapKind::GatewayDepGatewayMissing,
        }),
        Some(t) if !t.branches.iter().any(|b| b.branch_id == bd.branch_id) => Some(ValidationGap {
            path: format!(
                "gateways[\"{}\"].branch_dependencies[\"{}\"].branch_id",
                gw.gateway_id, bd.branch_id
            ),
            message: format!(
                "Gateway '{}' branch_dependency on gateway '{}' references branch '{}', which is not one of that gateway's branches.",
                gw.gateway_id, bd.gateway_id, bd.branch_id
            ),
            kind: GapKind::GatewayDepBranchMissing,
        }),
        Some(_) => None,
    }
}

/// Walk every gateway's `branch_dependencies` and `task_dependencies` and
/// emit gaps for references that don't resolve.
fn validate_gateway_runs_after_deps(
    gateways: &[GatewayParam],
    tasks: &[TaskParam],
    result: &mut ValidationResult,
) {
    let task_names: std::collections::HashSet<&str> =
        tasks.iter().map(|t| t.task_name.as_str()).collect();
    for gw in gateways.iter() {
        for bd in gw.branch_dependencies.iter() {
            if let Some(gap) = check_gateway_branch_dep(gw, bd, gateways) {
                result.gaps.push(gap);
            }
        }
        for dep_name in gw.task_dependencies.iter() {
            if !task_names.contains(dep_name.as_str()) {
                result.gaps.push(ValidationGap {
                    path: format!(
                        "gateways[\"{}\"].task_dependencies[\"{}\"]",
                        gw.gateway_id, dep_name
                    ),
                    message: format!(
                        "Gateway '{}' has task_dependency on task '{}', which does not exist.",
                        gw.gateway_id, dep_name
                    ),
                    kind: GapKind::GatewayDepTaskMissing,
                });
            }
        }
    }
}

impl ParameterSet {
    /// Mutating fix-up pass: sanitises and renormalises gateway probabilities,
    /// coerces invalid Parallel-gateway state. Returns a list of human-readable
    /// warning strings describing what was changed. Should be called BEFORE
    /// `validate` and BEFORE `into_simulation_input`.
    ///
    /// Behaviour:
    /// - Each `BranchParam.probability` must be finite and `>= 0.0`. Non-finite
    ///   or negative values are reset to `0.0` with a warning.
    /// - Each XOR gateway's branches are renormalised to sum to 1.0 (tolerance ±0.001).
    ///   If after sanitisation the total is 0 or non-finite, falls back to uniform.
    /// - A `Parallel` gateway with `!branches.is_empty()` has its branches cleared.
    pub fn normalize(&mut self) -> Vec<String> {
        let mut warnings: Vec<String> = Vec::new();
        for gw in &mut self.gateways {
            normalize_gateway_branches(gw, &mut warnings);
        }
        warnings
    }

    pub fn validate(&self, model: &ProcessModel) -> ValidationResult {
        self.validate_for_engine(model, crate::engine_kind::SimulationEngineKind::Des)
    }

    /// Engine-aware validation.
    ///
    /// When `engine` is `Agentic`, gaps for missing/excess `issues` and
    /// non-null `limitation` are suppressed. Those fields are produced at
    /// runtime by the agentic policies; expecting them from the param-gen
    /// pipeline would cause unnecessary retry loops.
    ///
    /// For all other engines (`Des`) this is identical to `validate()`.
    pub fn validate_for_engine(
        &self,
        model: &ProcessModel,
        engine: crate::engine_kind::SimulationEngineKind,
    ) -> ValidationResult {
        let mut result = ValidationResult::default();
        let all_task_names = build_all_task_names(model, &self.tasks);
        result.actor_audits = build_actor_audits(model, &self.actors, &mut result.missing_actors);
        result.task_audits = build_task_audits(
            model,
            &self.tasks,
            &all_task_names,
            &mut result.missing_tasks,
            &mut result.tasks_missing_issues,
            &mut result.warnings,
        );
        result.dependency_cycles = detect_dependency_cycles(&self.tasks);
        result.unknown_actor_names = collect_unknown_actor_names(model, &self.actors);
        // Build the single authoritative gap list; complete and helper methods
        // are derived from it rather than from the individual sub-lists.
        result.gaps = collect_all_gaps(&result);

        // Gateway validation gaps and warnings. Pushed after `collect_all_gaps`
        // because that function returns a fresh vec that would otherwise
        // overwrite anything appended earlier.
        self.validate_gateways(model, &mut result);

        // For the agentic engine: suppress issues/limitation gaps and clear the
        // tasks_missing_issues list. The fields are unused at runtime; leaving
        // these gaps in would cause the retry loop to spin for no benefit.
        if engine == crate::engine_kind::SimulationEngineKind::Agentic {
            result
                .gaps
                .retain(|gap| !is_issues_or_limitation_gap(gap));
            result.tasks_missing_issues.clear();
        }

        result.complete = result.gaps.is_empty();
        result
    }

    /// Gateway-specific validation: duplicate graph_node_id detection,
    /// per-gateway/per-branch checks, and graph-mode condition warnings.
    fn validate_gateways(&self, model: &ProcessModel, result: &mut ValidationResult) {
        validate_duplicate_graph_node_ids(&self.tasks, result);

        let graph_opt = model.graph.as_ref();
        for gw in &self.gateways {
            validate_gateway_basics(gw, result);
            if let Some(graph) = graph_opt {
                validate_gateway_against_graph(gw, graph, result);
            }
        }

        if model.graph.is_some() {
            warn_task_conditions_in_graph_mode(&self.tasks, result);
        }

        validate_task_branch_deps(&self.tasks, &self.gateways, result);
        validate_gateway_runs_after_deps(&self.gateways, &self.tasks, result);
    }

    // ------------------------------------------------------------------
    // Deterministic fallback filler
    // ------------------------------------------------------------------

    /// Fill missing actors/tasks and incomplete fields with deterministic
    /// defaults, while optionally skipping canonical entities that should stay
    /// absent.
    ///
    /// Used by the agent loop to respect validator-approved removals.
    /// Tests that want the old "fill everything" behavior can pass empty skip
    /// sets.
    ///
    /// Like the old `fill_defaults`, but skips adding default actors/tasks whose
    /// normalized name appears in the corresponding skip set.  Used by the
    /// agent loop to respect validator-approved removals.
    pub fn fill_defaults_excluding(
        &mut self,
        model: &ProcessModel,
        skip_actors: &HashSet<String>,
        skip_tasks: &HashSet<String>,
        engine: crate::engine_kind::SimulationEngineKind,
    ) {
        let existing_tasks: HashSet<String> = self
            .tasks
            .iter()
            .map(|t| normalize_name(&t.task_name))
            .collect();
        let existing_actors: HashSet<String> = self
            .actors
            .iter()
            .map(|a| normalize_name(&a.name))
            .collect();

        for task in &model.tasks {
            let norm = normalize_name(&task.name);
            if !existing_tasks.contains(&norm) && !skip_tasks.contains(&norm) {
                self.tasks.push(default_task_param(&task.name, engine));
            }
        }

        for actor in expected_actor_names(model) {
            let norm = normalize_name(&actor);
            if !existing_actors.contains(&norm) && !skip_actors.contains(&norm) {
                self.actors.push(default_actor_param(actor));
            }
        }

        for actor in &mut self.actors {
            fill_actor_defaults(actor);
        }

        for task in &mut self.tasks {
            fill_task_defaults(task, engine);
        }
    }

    // ------------------------------------------------------------------
    // Conversion to SimulationInput
    // ------------------------------------------------------------------

    /// Convert a `ParameterSet` into the engine's `SimulationInput`.
    ///
    /// # Engine boundary — agentic strip
    ///
    /// When `engine` is `Agentic`, every task's `issues` and `limitation` are
    /// forced to empty/None before building `SimulationInput`. This is the
    /// load-bearing backstop: if a caller loads a DES-era saved ParameterSet
    /// (with full issues/limitations already baked in) and then runs it under
    /// the agentic engine, those static values must not fire at runtime. The
    /// source `ParameterSet` struct is consumed but not mutated — the strip
    /// happens only on the engine-input side of this boundary.
    pub fn into_simulation_input(
        self,
        scheduling_mode: SchedulingMode,
        engine: crate::engine_kind::SimulationEngineKind,
    ) -> SimulationInput {
        let is_agentic = engine == crate::engine_kind::SimulationEngineKind::Agentic;

        let actors: Vec<ActorSpec> = self
            .actors
            .into_iter()
            .map(|a| ActorSpec {
                name: a.name,
                count_distribution: a.count_distribution.map(to_engine_distribution),
                cost_distribution: a.cost_distribution.map(to_engine_distribution),
                // Phase 3 shift-calendar fields: not yet exposed in ParameterSet JSON;
                // default to None. P3.2 will wire these when the pace trigger lands.
                shift_start_minutes: None,
                shift_duration_minutes: None,
                // Phase C: propagate weekly availability schedule if present.
                availability_weekly: a.availability_weekly,
                // Phase D2: propagate queue discipline.
                queue_discipline: a.queue_discipline,
            })
            .collect();

        let mut tasks = Vec::new();
        let mut issues = Vec::new();

        for tp in self.tasks {
            let task_name = tp.task_name;

            // Agentic engine: issues are produced at runtime by the agentic
            // policies — do not forward any static issues baked into the
            // ParameterSet (e.g. from a DES-era saved session loaded under the
            // agentic engine). DES engine: forward as normal.
            if !is_agentic {
                for ip in tp.issues {
                    issues.push(IssueSpec {
                        task_name: task_name.clone(),
                        chance_pct: ip.chance_pct,
                        description: ip.description,
                        solution: ip.solution,
                        impact: to_engine_impact(ip.impact),
                    });
                }
            }

            // Agentic engine: limitation is handled at runtime; strip it here.
            let limitation = if is_agentic {
                None
            } else {
                tp.limitation.map(to_engine_limitation)
            };

            tasks.push(TaskSpec {
                task_name,
                distribution: to_engine_distribution(tp.duration),
                unit: parse_time_unit(&tp.unit),
                resource: tp.resource,
                ignore_duration: tp.ignore_duration,
                dependencies: tp.dependencies,
                limitation,
                conditions: tp.conditions.into_iter().map(to_engine_condition).collect(),
                cost_distribution: tp.cost_distribution.map(to_engine_distribution),
                graph_node_id: tp.graph_node_id,
                branch_dependencies: tp.branch_dependencies,
                join_mode: tp.join_mode,
                // Phase D2: propagate task priority.
                priority: tp.priority,
                // Phase E: propagate reneging spec.
                reneging: tp.reneging,
                // Agentic emergent-variable hints (round-2 finding #1): propagate
                // from TaskParam so the graph executor can read them off TaskSpec.
                agentic_issue_hint: tp.agentic_issue_hint,
                max_rework_per_task: tp.max_rework_per_task,
                agentic_duration_volatility: tp.agentic_duration_volatility,
            });
        }

        SimulationInput {
            actors,
            tasks,
            issues,
            throughput_per_hour: self.throughput_per_hour,
            scheduling_mode,
            actor_task_affinity: None, // populated by web.rs before ABS engine runs
            gateways: self.gateways,
            base_seed: 1, // default; web.rs may override when Phase 6 exposes this in the UI
            agentic_gateway_mode: None,         // per-request override; populated by web.rs
            agentic_refusal_enabled: None,      // per-request override; populated by web.rs
            agentic_pace_enabled: None,         // per-request override; populated by web.rs
            agentic_narration_enabled: None,    // per-request override; populated by web.rs
            agentic_num_ctx: None,              // per-request override; populated by web.rs
            agentic_think_budget: None,         // per-request override; populated by web.rs
            agentic_realism_strength: None,     // per-request override; populated by web.rs
            simulation_window_minutes: self.simulation_window_minutes,
            worker_selection_policy: self.worker_selection_policy,
        }
    }
}

// ---------------------------------------------------------------------------
// JSON extraction from LLM response
// ---------------------------------------------------------------------------

/// Extract the first JSON object from LLM output. Handles ```json fences and bare `{...}`.
pub fn extract_json_from_llm_response(text: &str) -> Option<String> {
    if let Some(json_str) = extract_fenced_json_block(text, "```json", false) {
        return Some(json_str);
    }
    if let Some(json_str) = extract_fenced_json_block(text, "```", true) {
        return Some(json_str);
    }
    extract_bare_json_object(text)
}

fn extract_fenced_json_block(text: &str, marker: &str, skip_language_line: bool) -> Option<String> {
    let start = text.find(marker)?;
    let after_fence = start + marker.len();
    let content_start = if skip_language_line {
        text[after_fence..]
            .find('\n')
            .map(|i| after_fence + i + 1)
            .unwrap_or(after_fence)
    } else {
        after_fence
    };
    let end = text[content_start..].find("```")?;
    let json_str = text[content_start..content_start + end].trim();
    if json_str.is_empty() {
        return None;
    }
    if !skip_language_line || json_str.starts_with('{') {
        return Some(json_str.to_string());
    }
    None
}

fn extract_bare_json_object(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let start = text.find('{')?;
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escape_next = false;

    for (i, &b) in bytes[start..].iter().enumerate() {
        if escape_next {
            escape_next = false;
            continue;
        }
        match b {
            b'\\' if in_string => escape_next = true,
            b'"' => in_string = !in_string,
            b'{' if !in_string => depth += 1,
            b'}' if !in_string => {
                depth -= 1;
                if depth == 0 {
                    let end = start + i + 1;
                    return Some(text[start..end].to_string());
                }
            }
            _ => {}
        }
    }
    None
}

/// Parse a ParameterSet from a JSON string with a helpful error.
pub fn parse_parameter_set(json_str: &str) -> Result<ParameterSet, serde_json::Error> {
    match serde_json::from_str(json_str) {
        Ok(parsed) => Ok(parsed),
        Err(_) => {
            let value: Value = serde_json::from_str(json_str)?;
            Ok(coerce_parameter_set(&value))
        }
    }
}

// ---------------------------------------------------------------------------
// Schema description for prompt embedding
// ---------------------------------------------------------------------------

/// Engine-aware dispatcher for the embedded JSON schema text.
///
/// Callers should prefer this over the bare `json_schema_description()` so that
/// engine-specific variants propagate automatically.
pub fn json_schema_description_for_engine(
    engine: crate::engine_kind::SimulationEngineKind,
) -> &'static str {
    if engine == crate::engine_kind::SimulationEngineKind::Agentic {
        json_schema_description_agentic()
    } else {
        json_schema_description()
    }
}

pub fn json_schema_description() -> &'static str {
    r#"The output must be a single JSON object with the following structure (no markdown, no commentary outside the JSON):

{
  "actors": [
    {
      "name": "string — exact role name from Roles & Lanes",
      "count_distribution": { "type": "uniform", "min": number, "max": number },
      "cost_distribution": { "type": "fixed", "value": number }
    }
  ],
  "tasks": [
    {
      "task_name": "string — exact task name from Tasks list",
      "duration": { "type": "normal", "mean": number, "stddev": number },
      "unit": "minutes | seconds | hours | days",
      "resource": "string — exact role name from Roles & Lanes, or null if automated",
      "ignore_duration": false,
      "cost_distribution": { "type": "fixed", "value": number },
      "dependencies": ["Exact Task Name", "Another Task Name"],
      "limitation": null | {
        "kind": "batch_size | parallel_slots | hourly_capacity",
        "label": "string — constraint label",
        "value": number (positive),
        "unit": "string — unit of measurement",
        "reason": "string — why this limit exists"
      },
      "conditions": [],
      "issues": [
        {
          "chance_pct": number (0-100),
          "description": "string — what can go wrong",
          "solution": "string — corrective action",
          "impact": { "type": "delay_minutes", "value": number } | { "type": "restart_task" } | { "type": "restart_from_task", "task_name": "exact predecessor task name" }
        }
      ]
    }
  ],
  "throughput_per_hour": number | null
}

Distribution types allowed:
- { "type": "fixed", "value": number }
- { "type": "uniform", "min": number, "max": number }
- { "type": "normal", "mean": number, "stddev": number }
- { "type": "exponential", "min": number, "max": number, "exponent": number }  (bounded increasing; exponent >= 0; max >= min)

Rules:
- Every task from the Tasks list must appear exactly once.
- Every role from Roles & Lanes must appear exactly once in actors.
- Do not use object maps like "roles": {} or "tasks": {}; actors and tasks must be arrays.
- Each task must have 1-3 issues.
- Dependencies must reference exact task names from the Tasks list. Use an empty array for entry tasks.
- Task duration: "normal" or "uniform" always. "fixed" only when duration is 0 (instant event).
- Task cost_distribution: "normal" or "uniform" required. "fixed" is only valid for value 0 (no material cost). Fixed non-zero is not allowed and will fail validation.
- Actor count_distribution: "fixed" or "uniform" only — never "normal" (headcount must be a whole number).
- Actor cost_distribution: use "normal" or "uniform" for employees (hourly salary in €); "fixed" 0 only for external/customer roles.
- All numeric values must be positive (except cost which can be 0).
- Issue impact types: "delay_minutes" adds extra time, "restart_task" replays the current task from scratch, "restart_from_task" replays from a direct predecessor (task_name must be an exact name from the task's dependencies array).
- throughput_per_hour: rate of new process instances per hour. Used in two ways: (1) feeds task_limitation_delay_min for tasks with capacity limitations; (2) when simulation_window_minutes is set (Phase B), determines the Poisson arrival rate of process instances in each run window. Actor counts come from actor.count_distribution, not from this field."#
}

/// Schema variant for the agentic engine.
///
/// Identical to `json_schema_description()` except:
/// - The `issues` array and `limitation` object are omitted from the task schema.
/// - The "Each task must have 1-3 issues" rule is removed.
///
/// The agentic engine surfaces issues and limitations dynamically at runtime via
/// refusal/pace/narration policies; baking static values into the ParameterSet is
/// wasted work that triggers unnecessary retry loops.
fn json_schema_description_agentic() -> &'static str {
    r#"The output must be a single JSON object with the following structure (no markdown, no commentary outside the JSON):

{
  "actors": [
    {
      "name": "string — exact role name from Roles & Lanes",
      "count_distribution": { "type": "uniform", "min": number, "max": number },
      "cost_distribution": { "type": "fixed", "value": number }
    }
  ],
  "tasks": [
    {
      "task_name": "string — exact task name from Tasks list",
      "duration": { "type": "normal", "mean": number, "stddev": number },
      "unit": "minutes | seconds | hours | days",
      "resource": "string — exact role name from Roles & Lanes, or null if automated",
      "ignore_duration": false,
      "cost_distribution": { "type": "fixed", "value": number },
      "dependencies": ["Exact Task Name", "Another Task Name"],
      "limitation": null,
      "conditions": [],
      "issues": []
    }
  ],
  "throughput_per_hour": number | null
}

Distribution types allowed:
- { "type": "fixed", "value": number }
- { "type": "uniform", "min": number, "max": number }
- { "type": "normal", "mean": number, "stddev": number }
- { "type": "exponential", "min": number, "max": number, "exponent": number }  (bounded increasing; exponent >= 0; max >= min)

Rules:
- Every task from the Tasks list must appear exactly once.
- Every role from Roles & Lanes must appear exactly once in actors.
- Do not use object maps like "roles": {} or "tasks": {}; actors and tasks must be arrays.
- Set `issues: []` and `limitation: null` for every task (agentic engine handles these at runtime).
- Dependencies must reference exact task names from the Tasks list. Use an empty array for entry tasks.
- Task duration: "normal" or "uniform" always. "fixed" only when duration is 0 (instant event).
- Task cost_distribution: "normal" or "uniform" required. "fixed" is only valid for value 0 (no material cost). Fixed non-zero is not allowed and will fail validation.
- Actor count_distribution: "fixed" or "uniform" only — never "normal" (headcount must be a whole number).
- Actor cost_distribution: use "normal" or "uniform" for employees (hourly salary in €); "fixed" 0 only for external/customer roles.
- All numeric values must be positive (except cost which can be 0).
- throughput_per_hour: rate of new process instances per hour. Used in two ways: (1) feeds task_limitation_delay_min for tasks with capacity limitations; (2) when simulation_window_minutes is set (Phase B), determines the Poisson arrival rate of process instances in each run window. Actor counts come from actor.count_distribution, not from this field."#
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Returns `true` when the gap path refers to a task's `issues` or
/// `limitation` field — used by the agentic-engine gap suppressor.
fn is_issues_or_limitation_gap(gap: &ValidationGap) -> bool {
    // Paths look like "task:<name>:issues" or "task:<name>:limitation_non_positive"
    if let Some(rest) = gap.path.strip_prefix("task:") {
        // rest is "<name>:<field_suffix>"
        if let Some(field_part) = rest.split(':').nth(1) {
            return field_part == "issues" || field_part.starts_with("limitation");
        }
    }
    false
}

fn validate_distribution(dist: &Distribution, task: &str, field: &str) -> Option<String> {
    match dist {
        Distribution::Fixed { value } if *value < 0.0 => Some(format!(
            "Task '{task}' {field}: fixed value {value} is negative"
        )),
        Distribution::Uniform { min, max } if min > max => Some(format!(
            "Task '{task}' {field}: uniform min ({min}) > max ({max})"
        )),
        Distribution::Normal { stddev, .. } if *stddev < 0.0 => {
            Some(format!(
                "Task '{task}' {field}: stddev ({stddev}) is negative"
            ))
        }
        Distribution::Exponential { min, max, .. } if max < min => Some(format!(
            "Task '{task}' {field}: exponential max ({max}) < min ({min})"
        )),
        Distribution::Exponential { exponent, .. } if *exponent < 0.0 => Some(format!(
            "Task '{task}' {field}: exponential exponent ({exponent}) is negative"
        )),
        _ => None,
    }
}

fn detect_dependency_cycles(tasks: &[TaskParam]) -> Vec<Vec<String>> {
    let (adj, mut in_degree) = build_dependency_graph(tasks);
    let visited = count_topological_visits(&adj, &mut in_degree);
    if visited == tasks.len() {
        return Vec::new();
    }
    vec![collect_cycle_names(tasks, &in_degree)]
}

fn build_all_task_names(model: &ProcessModel, tasks: &[TaskParam]) -> HashSet<String> {
    model
        .tasks
        .iter()
        .map(|t| normalize_name(&t.name))
        .chain(tasks.iter().map(|t| normalize_name(&t.task_name)))
        .collect()
}

fn build_actor_audits(
    model: &ProcessModel,
    actors: &[ActorParam],
    missing_actors: &mut Vec<String>,
) -> Vec<ActorAudit> {
    expected_actor_names(model)
        .into_iter()
        .map(|actor_name| {
            let audit = build_actor_audit(&actor_name, actors);
            if !audit.present {
                missing_actors.push(actor_name);
            }
            audit
        })
        .collect()
}

fn build_actor_audit(actor_name: &str, actors: &[ActorParam]) -> ActorAudit {
    let maybe_actor = actors
        .iter()
        .find(|a| normalize_name(&a.name) == normalize_name(actor_name));
    let mut audit = ActorAudit {
        name: actor_name.to_string(),
        present: maybe_actor.is_some(),
        ..Default::default()
    };
    if let Some(actor) = maybe_actor {
        audit.count_distribution = actor.count_distribution.is_some();
        audit.cost_distribution = actor.cost_distribution.is_some();
        audit.cost_source = actor_cost_source(actor_name, actor.cost_distribution.as_ref());
        audit.count_source = actor_count_source(actor.count_distribution.as_ref());
    }
    audit
}

/// Returns true when the role name looks like a customer / external party that
/// legitimately has zero cost from the process-owner's perspective.
fn is_customer_or_external_role(name: &str) -> bool {
    let lower = name.to_lowercase();
    [
        "customer", "client", "buyer", "patient", "visitor", "guest", "user", "external",
        "supplier", "vendor",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

/// Returns `PlaceholderSuspected` when the cost is `fixed €0` for an internal
/// actor (i.e. one that is NOT a known customer/external role).
fn actor_cost_source(actor_name: &str, dist: Option<&Distribution>) -> FallbackSource {
    match dist {
        Some(Distribution::Fixed { value }) if *value == 0.0 => {
            if is_customer_or_external_role(actor_name) {
                FallbackSource::Explicit
            } else {
                FallbackSource::PlaceholderSuspected
            }
        }
        _ => FallbackSource::Explicit,
    }
}

/// Returns `PlaceholderSuspected` when count is exactly `uniform(1, 3)` —
/// the canonical generic fallback inserted by `fill_actor_defaults`.
fn actor_count_source(dist: Option<&Distribution>) -> FallbackSource {
    match dist {
        Some(Distribution::Uniform { min, max }) if *min == 1.0 && *max == 3.0 => {
            FallbackSource::PlaceholderSuspected
        }
        _ => FallbackSource::Explicit,
    }
}

fn build_task_audits(
    model: &ProcessModel,
    tasks: &[TaskParam],
    all_task_names: &HashSet<String>,
    missing_tasks: &mut Vec<String>,
    tasks_missing_issues: &mut Vec<String>,
    warnings: &mut Vec<String>,
) -> Vec<TaskAudit> {
    model
        .tasks
        .iter()
        .map(|model_task| {
            let audit = build_task_audit(
                model_task,
                tasks,
                all_task_names,
                tasks_missing_issues,
                warnings,
            );
            if !audit.present {
                missing_tasks.push(model_task.name.clone());
            }
            audit
        })
        .collect()
}

fn build_task_audit(
    model_task: &crate::model::ProcessElement,
    tasks: &[TaskParam],
    all_task_names: &HashSet<String>,
    tasks_missing_issues: &mut Vec<String>,
    warnings: &mut Vec<String>,
) -> TaskAudit {
    let maybe_task = tasks
        .iter()
        .find(|t| normalize_name(&t.task_name) == normalize_name(&model_task.name));
    let mut audit = TaskAudit {
        task_name: model_task.name.clone(),
        present: maybe_task.is_some(),
        cost_distribution_valid: true,
        ..Default::default()
    };
    if let Some(task) = maybe_task {
        populate_task_audit(
            &mut audit,
            task,
            all_task_names,
            tasks_missing_issues,
            warnings,
        );
    }
    audit
}

fn populate_task_audit(
    audit: &mut TaskAudit,
    task: &TaskParam,
    all_task_names: &HashSet<String>,
    tasks_missing_issues: &mut Vec<String>,
    warnings: &mut Vec<String>,
) {
    audit.duration = true;
    audit.unit = !task.unit.trim().is_empty();
    audit.resource_assignment = true;
    audit.cost_distribution = task.cost_distribution.is_some();
    audit.cost_distribution_valid = is_task_cost_valid(task);
    audit.cost_source = task_cost_source(task);
    audit.dependencies = true;
    audit.limitation = true;
    audit.conditions = true;
    audit.issue_count = task.issues.len();
    audit.issues = (1..=3).contains(&task.issues.len());

    collect_issue_count_warnings(audit, task, tasks_missing_issues, warnings);
    collect_issue_impact_warnings(audit, task, all_task_names, warnings);
    collect_distribution_warnings(audit, task, warnings);
    collect_limitation_warnings(audit, task, warnings);
    collect_dependency_warnings(audit, task, all_task_names, warnings);
}

/// Returns false when the task cost distribution is Fixed with a non-zero value.
/// Fixed €0 is allowed (no material cost). Normal and Uniform are always valid.
fn is_task_cost_valid(task: &TaskParam) -> bool {
    match task.cost_distribution.as_ref() {
        Some(Distribution::Fixed { value }) => *value == 0.0,
        _ => true,
    }
}

/// Returns `PlaceholderSuspected` when the task has a staffed resource but its
/// cost distribution is `fixed €0`, which is the generic fallback value.
fn task_cost_source(task: &TaskParam) -> FallbackSource {
    let has_resource = task
        .resource
        .as_deref()
        .map(|r| !r.trim().is_empty())
        .unwrap_or(false);
    match task.cost_distribution.as_ref() {
        Some(Distribution::Fixed { value }) if *value == 0.0 && has_resource => {
            FallbackSource::PlaceholderSuspected
        }
        _ => FallbackSource::Explicit,
    }
}

fn collect_issue_count_warnings(
    audit: &mut TaskAudit,
    task: &TaskParam,
    tasks_missing_issues: &mut Vec<String>,
    warnings: &mut Vec<String>,
) {
    if task.issues.is_empty() {
        tasks_missing_issues.push(task.task_name.clone());
    }
    if task.issues.len() > 3 {
        push_audit_warning(
            audit,
            warnings,
            format!(
                "Task '{}' has {} issues (maximum is 3)",
                task.task_name,
                task.issues.len()
            ),
        );
    }
}

fn collect_issue_impact_warnings(
    audit: &mut TaskAudit,
    task: &TaskParam,
    all_task_names: &HashSet<String>,
    warnings: &mut Vec<String>,
) {
    let dep_norms: HashSet<String> = task
        .dependencies
        .iter()
        .map(|d| normalize_name(d))
        .collect();
    let task_norm = normalize_name(&task.task_name);

    for issue in &task.issues {
        if let ImpactSpec::RestartFromTask { ref task_name } = issue.impact {
            let target_norm = normalize_name(task_name);
            if target_norm.is_empty() {
                push_audit_warning(
                    audit,
                    warnings,
                    format!(
                        "Task '{}' has restart_from_task impact with empty task name",
                        task.task_name
                    ),
                );
            } else if target_norm == task_norm {
                push_audit_warning(
                    audit,
                    warnings,
                    format!(
                        "Task '{}' has restart_from_task targeting itself — use restart_task instead",
                        task.task_name
                    ),
                );
            } else if !all_task_names.contains(&target_norm) {
                push_audit_warning(
                    audit,
                    warnings,
                    format!(
                        "Task '{}' has restart_from_task targeting unknown task '{}'",
                        task.task_name, task_name
                    ),
                );
            } else if !dep_norms.contains(&target_norm) {
                push_audit_warning(
                    audit,
                    warnings,
                    format!(
                        "Task '{}' has restart_from_task targeting '{}' which is not a direct predecessor",
                        task.task_name, task_name
                    ),
                );
            }
        }
    }
}

fn collect_distribution_warnings(
    audit: &mut TaskAudit,
    task: &TaskParam,
    warnings: &mut Vec<String>,
) {
    if let Some(w) = validate_distribution(&task.duration, &task.task_name, "duration") {
        push_audit_warning(audit, warnings, w);
    }
    if let Some(cost) = task.cost_distribution.as_ref() {
        if let Some(w) = validate_distribution(cost, &task.task_name, "cost") {
            push_audit_warning(audit, warnings, w);
        }
    }
}

fn collect_limitation_warnings(
    audit: &mut TaskAudit,
    task: &TaskParam,
    warnings: &mut Vec<String>,
) {
    if let Some(lim) = task.limitation.as_ref() {
        if lim.value <= 0.0 {
            push_audit_warning(
                audit,
                warnings,
                format!(
                    "Task '{}' has non-positive limitation value {}",
                    task.task_name, lim.value
                ),
            );
        }
    }
}

fn collect_dependency_warnings(
    audit: &mut TaskAudit,
    task: &TaskParam,
    all_task_names: &HashSet<String>,
    warnings: &mut Vec<String>,
) {
    let task_norm = normalize_name(&task.task_name);
    for dep in &task.dependencies {
        let dep_norm = normalize_name(dep);
        if dep_norm == task_norm {
            push_audit_warning(
                audit,
                warnings,
                format!("Task '{}' has a self-dependency", task.task_name),
            );
        } else if !all_task_names.contains(&dep_norm) {
            push_audit_warning(
                audit,
                warnings,
                format!(
                    "Task '{}' depends on unknown task '{}'",
                    task.task_name, dep
                ),
            );
        }
    }
}

fn push_audit_warning(audit: &mut TaskAudit, warnings: &mut Vec<String>, message: String) {
    audit.warnings.push(message.clone());
    warnings.push(message);
}

fn collect_unknown_actor_names(model: &ProcessModel, actors: &[ActorParam]) -> Vec<String> {
    let canonical: HashSet<String> = expected_actor_names(model)
        .into_iter()
        .map(|n| normalize_name(&n))
        .collect();
    actors
        .iter()
        .filter(|a| !canonical.contains(&normalize_name(&a.name)))
        .map(|a| a.name.clone())
        .collect()
}

/// Build the single authoritative set of actionable gaps from all validation
/// sub-results.  `ValidationResult::complete` and both helper methods are
/// derived exclusively from this list.
fn collect_all_gaps(result: &ValidationResult) -> Vec<ValidationGap> {
    let mut gaps: Vec<ValidationGap> = result
        .actor_audits
        .iter()
        .flat_map(actor_audit_gaps)
        .collect();
    for name in &result.unknown_actor_names {
        gaps.push(actor_mismatch_gap(name));
    }
    gaps.extend(result.task_audits.iter().flat_map(task_audit_gaps));
    for cycle in &result.dependency_cycles {
        gaps.push(ValidationGap {
            path: format!("dependency_cycle:{}", cycle.join("_")),
            message: format!("Dependency cycle detected: {}", cycle.join(" → ")),
            kind: GapKind::DependencyCycle,
        });
    }
    gaps
}

fn actor_audit_gaps(audit: &ActorAudit) -> Vec<ValidationGap> {
    if !audit.present {
        return vec![ValidationGap {
            path: format!("actor:{}:entire_actor", audit.name),
            message: format!("Actor '{}' is missing from the parameter set", audit.name),
            kind: GapKind::MissingEntity,
        }];
    }
    let mut gaps = Vec::new();
    if !audit.count_distribution {
        gaps.push(ValidationGap {
            path: format!("actor:{}:count_distribution", audit.name),
            message: format!("Actor '{}' missing count_distribution", audit.name),
            kind: GapKind::MissingField,
        });
    }
    if !audit.cost_distribution {
        gaps.push(ValidationGap {
            path: format!("actor:{}:cost_distribution", audit.name),
            message: format!("Actor '{}' missing cost_distribution", audit.name),
            kind: GapKind::MissingField,
        });
    }
    if audit.count_source == FallbackSource::PlaceholderSuspected {
        gaps.push(ValidationGap {
            path: format!("actor:{}:count_distribution:placeholder", audit.name),
            message: format!(
                "Placeholder suspected — Actor '{}' count_distribution is generic \
                 uniform(1,3); provide a role-specific staffing distribution",
                audit.name
            ),
            kind: GapKind::PlaceholderValue,
        });
    }
    if audit.cost_source == FallbackSource::PlaceholderSuspected {
        gaps.push(ValidationGap {
            path: format!("actor:{}:cost_distribution:placeholder", audit.name),
            message: format!(
                "Placeholder suspected — Actor '{}' cost_distribution is fixed €0 for an \
                 internal role; provide a realistic hourly cost",
                audit.name
            ),
            kind: GapKind::PlaceholderValue,
        });
    }
    gaps
}

fn actor_mismatch_gap(name: &str) -> ValidationGap {
    ValidationGap {
        path: format!("actor:{name}:name_mismatch"),
        message: format!(
            "Actor name '{name}' does not match any canonical actor — rename to match exactly"
        ),
        kind: GapKind::NameMismatch,
    }
}

fn task_audit_gaps(audit: &TaskAudit) -> Vec<ValidationGap> {
    if !audit.present {
        return vec![ValidationGap {
            path: format!("task:{}:entire_task", audit.task_name),
            message: format!(
                "Task '{}' is missing from the parameter set",
                audit.task_name
            ),
            kind: GapKind::MissingEntity,
        }];
    }
    let mut gaps = Vec::new();
    if !audit.unit {
        gaps.push(ValidationGap {
            path: format!("task:{}:unit", audit.task_name),
            message: format!("Task '{}' missing time unit", audit.task_name),
            kind: GapKind::MissingField,
        });
    }
    if !audit.cost_distribution {
        gaps.push(ValidationGap {
            path: format!("task:{}:cost_distribution", audit.task_name),
            message: format!("Task '{}' missing cost_distribution", audit.task_name),
            kind: GapKind::MissingField,
        });
    }
    if !audit.cost_distribution_valid {
        gaps.push(ValidationGap {
            path: format!(
                "task:{}:cost_distribution:fixed_nonzero_invalid",
                audit.task_name
            ),
            message: format!(
                "Task '{}' cost_distribution is fixed non-zero — use Normal or Uniform; \
                 fixed €0 is only valid when there is no material cost",
                audit.task_name
            ),
            kind: GapKind::InvalidValue,
        });
    }
    if audit.cost_source == FallbackSource::PlaceholderSuspected {
        gaps.push(ValidationGap {
            path: format!("task:{}:cost_distribution:placeholder", audit.task_name),
            message: format!(
                "Placeholder suspected — Task '{}' cost_distribution is fixed €0 for a \
                 staffed task; provide a realistic cost distribution",
                audit.task_name
            ),
            kind: GapKind::PlaceholderValue,
        });
    }
    if !audit.issues {
        gaps.push(ValidationGap {
            path: format!("task:{}:issues", audit.task_name),
            message: format!(
                "Task '{}' has {} issue(s) — needs 1–3",
                audit.task_name, audit.issue_count
            ),
            kind: if audit.issue_count == 0 {
                GapKind::MissingField
            } else {
                GapKind::InvalidValue
            },
        });
    }
    // Warning-level defects: invalid distributions, bad restart targets,
    // non-positive limitations, unknown/self dependencies.
    // "Too many issues" is already covered by !audit.issues above.
    for warning in &audit.warnings {
        if !warning.contains("issues (maximum is 3)") {
            gaps.push(ValidationGap {
                path: warning_gap_path(&audit.task_name, warning),
                message: warning.clone(),
                kind: GapKind::InvalidValue,
            });
        }
    }
    gaps
}

/// Map a task-audit warning string to a stable, readable gap path.
fn warning_gap_path(task_name: &str, warning: &str) -> String {
    let lower = warning.to_lowercase();
    let category = if lower.contains("restart_from_task") {
        "issue_impact_restart_from_task"
    } else if lower.contains("non-positive limitation") {
        "limitation_non_positive"
    } else if lower.contains("self-dependency") {
        "dependency_self"
    } else if lower.contains("depends on unknown") {
        "dependency_unknown"
    } else if lower.contains("stddev")
        || lower.contains("uniform min")
        || lower.contains("is negative")
    {
        "distribution_params_invalid"
    } else {
        "warning"
    };
    format!("task:{task_name}:{category}")
}

fn default_issue_param() -> IssueParam {
    IssueParam {
        chance_pct: 5.0,
        description: "Unexpected delay".to_string(),
        solution: Some("Investigate and resolve".to_string()),
        impact: ImpactSpec::DelayMinutes { value: 5.0 },
    }
}

fn coerce_parameter_set(value: &Value) -> ParameterSet {
    ParameterSet {
        actors: extract_actor_params(value),
        tasks: extract_task_params(value),
        throughput_per_hour: extract_throughput(value),
        gateways: Vec::new(),
        simulation_window_minutes: None,
        worker_selection_policy: None,
    }
}

fn extract_actor_params(value: &Value) -> Vec<ActorParam> {
    if let Some(items) = value
        .get("actors")
        .and_then(Value::as_array)
        .or_else(|| value.get("resources").and_then(Value::as_array))
    {
        return items.iter().filter_map(coerce_actor_param).collect();
    }

    extract_actor_params_from_map(value)
}

fn coerce_actor_param(value: &Value) -> Option<ActorParam> {
    let name = string_field(value, &["name"])?;
    Some(ActorParam {
        name,
        count_distribution: distribution_field(
            value,
            &[
                "count_distribution",
                "countDistribution",
                "count",
                "worker_count",
                "workerCount",
            ],
        ),
        cost_distribution: distribution_field(
            value,
            &[
                "cost_distribution",
                "costDistribution",
                "cost",
                "cost_per_hour",
                "costPerHour",
            ],
        ),
        availability_weekly: None,
        queue_discipline: None,
    })
}

fn extract_task_params(value: &Value) -> Vec<TaskParam> {
    if let Some(items) = value.get("tasks").and_then(Value::as_array) {
        return items.iter().filter_map(coerce_task_param).collect();
    }

    value
        .get("tasks")
        .and_then(Value::as_object)
        .map(|tasks| {
            tasks
                .iter()
                .filter_map(|(task_name, task_value)| {
                    coerce_task_param_with_fallback_name(task_value, Some(task_name))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn coerce_task_param(value: &Value) -> Option<TaskParam> {
    coerce_task_param_with_fallback_name(value, None)
}

fn coerce_task_param_with_fallback_name(
    value: &Value,
    fallback_name: Option<&str>,
) -> Option<TaskParam> {
    let task_name = string_field(value, &["task_name", "task", "name"])
        .or_else(|| fallback_name.map(ToString::to_string))?;
    let duration = distribution_field(
        value,
        &["duration", "duration_distribution", "distribution"],
    )
    .unwrap_or(Distribution::Fixed { value: 10.0 });
    let unit = string_field(value, &["unit", "time_unit", "timeUnit"]).unwrap_or_else(default_unit);
    let resource = extract_task_resource(value);
    let ignore_duration =
        bool_field(value, &["ignore_duration", "ignoreDuration"]).unwrap_or(false);
    let cost_distribution = distribution_field(
        value,
        &[
            "cost_distribution",
            "costDistribution",
            "task_cost",
            "taskCost",
            "cost",
        ],
    );
    let dependencies = string_list_field(value, &["dependencies"]);
    let limitation = value
        .get("limitation")
        .or_else(|| value.get("limitations"))
        .and_then(coerce_limitation_param);
    let conditions = value
        .get("conditions")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(coerce_condition_param).collect())
        .unwrap_or_default();
    let issues = value
        .get("issues")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(coerce_issue_param).collect())
        .unwrap_or_default();
    let join_mode = string_field(value, &["join_mode", "joinMode"])
        .map(|s| match s.to_ascii_lowercase().as_str() {
            "or" => JoinMode::Or,
            _ => JoinMode::And,
        })
        .unwrap_or_default();

    Some(TaskParam {
        task_name,
        duration,
        unit,
        resource,
        ignore_duration,
        cost_distribution,
        dependencies,
        limitation,
        conditions,
        issues,
        graph_node_id: None,
        branch_dependencies: Vec::new(),
        join_mode,
        priority: None,
        reneging: None,
        agentic_issue_hint: None,
        max_rework_per_task: None,
        agentic_duration_volatility: None,
    })
}

fn extract_task_resource(value: &Value) -> Option<String> {
    if let Some(resource) = string_field(value, &["resource", "role"]) {
        return Some(resource);
    }
    value
        .get("resources")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

fn coerce_limitation_param(value: &Value) -> Option<LimitationParam> {
    value.as_object()?;
    let kind = match string_field(value, &["kind"])?
        .to_ascii_lowercase()
        .as_str()
    {
        "batch_size" | "batchsize" => LimitationKind::BatchSize,
        "parallel_slots" | "parallelslots" => LimitationKind::ParallelSlots,
        "hourly_capacity" | "hourlycapacity" => LimitationKind::HourlyCapacity,
        _ => return None,
    };
    Some(LimitationParam {
        kind,
        label: value
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        value: number_field(value, &["value"]).unwrap_or(1.0),
        unit: value
            .get("unit")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        reason: value
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    })
}

fn coerce_condition_param(value: &Value) -> Option<ConditionParam> {
    Some(ConditionParam {
        reference_task: string_field(value, &["reference_task", "refTask"])?,
        event: string_field(value, &["event"]).unwrap_or_else(|| "completed".to_string()),
        delay_minutes: number_field(value, &["delay_minutes", "value"]).unwrap_or(0.0),
        competing_task: string_field(value, &["competing_task", "competing"]),
    })
}

fn coerce_issue_param(value: &Value) -> Option<IssueParam> {
    Some(IssueParam {
        chance_pct: number_field(value, &["chance_pct", "chance", "probability"]).unwrap_or(0.0),
        description: string_field(value, &["description"])?,
        solution: string_field(value, &["solution"]),
        impact: coerce_impact_spec(value.get("impact"))
            .unwrap_or(ImpactSpec::DelayMinutes { value: 5.0 }),
    })
}

fn coerce_impact_spec(value: Option<&Value>) -> Option<ImpactSpec> {
    let impact = value?;
    if let Ok(parsed) = serde_json::from_value::<ImpactSpec>(impact.clone()) {
        return Some(parsed);
    }
    let impact_type = string_field(impact, &["type", "impactType"])?;
    if impact_type.eq_ignore_ascii_case("restart_from_task") {
        let task_name = string_field(impact, &["task_name", "taskName"]).unwrap_or_default();
        return Some(ImpactSpec::RestartFromTask { task_name });
    }
    if impact_type.eq_ignore_ascii_case("restart_task")
        || impact_type.eq_ignore_ascii_case("restart")
    {
        return Some(ImpactSpec::RestartTask);
    }
    Some(ImpactSpec::DelayMinutes {
        value: number_field(impact, &["value", "delay_minutes", "delayMinutes"]).unwrap_or(5.0),
    })
}

fn extract_throughput(value: &Value) -> Option<f64> {
    number_field(
        value,
        &["throughput_per_hour", "throughputPerHour", "throughput"],
    )
}

fn extract_actor_params_from_map(value: &Value) -> Vec<ActorParam> {
    ["roles", "actors", "resources"]
        .iter()
        .find_map(|key| value.get(*key).and_then(Value::as_object))
        .map(|actors| {
            actors
                .iter()
                .filter_map(|(name, actor_value)| {
                    coerce_actor_param_from_map_entry(name, actor_value)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn coerce_actor_param_from_map_entry(name: &str, value: &Value) -> Option<ActorParam> {
    Some(ActorParam {
        name: name.to_string(),
        count_distribution: distribution_field(value, &["worker_count", "workerCount", "count"]),
        cost_distribution: distribution_field(
            value,
            &["cost_per_hour", "costPerHour", "cost_distribution", "cost"],
        ),
        availability_weekly: None,
        queue_discipline: None,
    })
}

fn distribution_field(value: &Value, keys: &[&str]) -> Option<Distribution> {
    keys.iter()
        .find_map(|key| value.get(*key))
        .and_then(coerce_distribution)
}

fn coerce_distribution(value: &Value) -> Option<Distribution> {
    if let Ok(parsed) = serde_json::from_value::<Distribution>(value.clone()) {
        return Some(parsed);
    }
    if let Some(number) = value.as_f64() {
        return Some(Distribution::Fixed { value: number });
    }
    value.as_object()?;
    if let Some(distribution_type) = string_field(value, &["type"]) {
        return coerce_distribution_from_type(&distribution_type, value);
    }
    if let (Some(min), Some(max)) = (number_field(value, &["min"]), number_field(value, &["max"])) {
        if (min - max).abs() < f64::EPSILON {
            return Some(Distribution::Fixed { value: min });
        }
        return Some(Distribution::Uniform { min, max });
    }
    if let (Some(mean), Some(stddev)) = (
        number_field(value, &["mean"]),
        number_field(value, &["stddev", "std", "std_dev"]),
    ) {
        if stddev > 0.0 {
            return Some(Distribution::Normal { mean, stddev });
        }
        return Some(Distribution::Fixed { value: mean });
    }
    number_field(value, &["value", "mean"]).map(|number| Distribution::Fixed { value: number })
}

fn coerce_distribution_from_type(distribution_type: &str, value: &Value) -> Option<Distribution> {
    match distribution_type.to_ascii_lowercase().as_str() {
        "fixed" => {
            number_field(value, &["value", "mean"]).map(|v| Distribution::Fixed { value: v })
        }
        "uniform" => Some(Distribution::Uniform {
            min: number_field(value, &["min"])?,
            max: number_field(value, &["max"])?,
        }),
        "normal" => Some(Distribution::Normal {
            mean: number_field(value, &["mean"])?,
            stddev: number_field(value, &["stddev", "std", "std_dev"])?,
        }),
        "exponential" => {
            if let Some(exponent) = number_field(value, &["exponent"]) {
                // New canonical shape: {min, max, exponent}
                Some(Distribution::Exponential {
                    min: number_field(value, &["min"]).unwrap_or(0.0),
                    max: number_field(value, &["max"]).unwrap_or(0.0),
                    exponent,
                })
            } else if let Some(mean) = number_field(value, &["mean"]) {
                // Legacy shape: {mean} or {min, mean} — normalize to bounded form
                let legacy_min = number_field(value, &["min"]).unwrap_or(0.0);
                let tail_mean = (mean - legacy_min).max(0.0);
                Some(Distribution::Exponential {
                    min: legacy_min,
                    max: legacy_min + 4.0 * tail_mean,
                    exponent: 2.0,
                })
            } else {
                None
            }
        }
        _ => None,
    }
}

fn string_field(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|key| value.get(*key))
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

fn number_field(value: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter()
        .find_map(|key| value.get(*key))
        .and_then(|field| field.as_f64().or_else(|| field.as_i64().map(|n| n as f64)))
}

fn bool_field(value: &Value, keys: &[&str]) -> Option<bool> {
    keys.iter()
        .find_map(|key| value.get(*key))
        .and_then(Value::as_bool)
}

fn string_list_field(value: &Value, keys: &[&str]) -> Vec<String> {
    keys.iter()
        .find_map(|key| value.get(*key))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn default_task_param(task_name: &str, engine: crate::engine_kind::SimulationEngineKind) -> TaskParam {
    // Phase A: agentic engine surfaces issues dynamically at runtime via the
    // refusal / pace / narration policies. For agentic mode we MUST leave the
    // issues array empty here; otherwise the deterministic "Unexpected delay"
    // fallback issue leaks into the ParameterSet (and into the UI) even though
    // `into_simulation_input` strips it before the engine sees it.
    let issues = match engine {
        crate::engine_kind::SimulationEngineKind::Agentic => Vec::new(),
        _ => vec![default_issue_param()],
    };
    TaskParam {
        task_name: task_name.to_string(),
        duration: Distribution::Fixed { value: 10.0 },
        unit: "minutes".to_string(),
        resource: None,
        ignore_duration: false,
        cost_distribution: Some(Distribution::Fixed { value: 0.0 }),
        dependencies: Vec::new(),
        limitation: None,
        conditions: Vec::new(),
        issues,
        graph_node_id: None,
        branch_dependencies: Vec::new(),
        join_mode: JoinMode::default(),
        priority: None,
        reneging: None,
        agentic_issue_hint: None,
        max_rework_per_task: None,
        agentic_duration_volatility: None,
    }
}

fn default_actor_param(name: String) -> ActorParam {
    let (count_dist, cost_dist) = fallback_actor_distributions(&name);
    ActorParam {
        name,
        count_distribution: Some(count_dist),
        cost_distribution: Some(cost_dist),
        availability_weekly: None,
        queue_discipline: None,
    }
}

fn fill_actor_defaults(actor: &mut ActorParam) {
    if actor.count_distribution.is_none() || actor.cost_distribution.is_none() {
        let (count_dist, cost_dist) = fallback_actor_distributions(&actor.name);
        if actor.count_distribution.is_none() {
            actor.count_distribution = Some(count_dist);
        }
        if actor.cost_distribution.is_none() {
            actor.cost_distribution = Some(cost_dist);
        }
    }
}

/// Produce role-aware fallback distributions for an actor.
///
/// Customer / external roles are treated as unpaid participants from the
/// process-owner's perspective:
///   - count: fixed 1  (no staffing headcount applies)
///   - cost:  fixed €0 (customer time is not an internal cost)
///
/// Internal staff roles receive a slightly varied staffing range and a
/// non-zero placeholder cost that flags the field for LLM completion:
///   - count: uniform(1, 2)  (narrower than the old generic 1–3)
///   - cost:  fixed €25      (clearly non-zero, prompts realistic override)
fn fallback_actor_distributions(name: &str) -> (Distribution, Distribution) {
    if is_customer_or_external_role(name) {
        (
            Distribution::Fixed { value: 1.0 },
            Distribution::Fixed { value: 0.0 },
        )
    } else {
        (
            Distribution::Uniform { min: 1.0, max: 2.0 },
            Distribution::Fixed { value: 25.0 },
        )
    }
}

fn fill_task_defaults(task: &mut TaskParam, engine: crate::engine_kind::SimulationEngineKind) {
    if task.unit.trim().is_empty() {
        task.unit = "minutes".to_string();
    }
    if task.cost_distribution.is_none() {
        task.cost_distribution = Some(Distribution::Fixed { value: 0.0 });
    }
    // Phase A: in agentic mode, issues are runtime-emitted by refusal / pace /
    // narration policies — do NOT inject a deterministic "Unexpected delay"
    // fallback into the ParameterSet (it would otherwise show up in the UI).
    if task.issues.is_empty()
        && engine != crate::engine_kind::SimulationEngineKind::Agentic
    {
        task.issues.push(default_issue_param());
    }
    if task.issues.len() > 3 {
        task.issues.truncate(3);
    }
}

fn build_dependency_graph(tasks: &[TaskParam]) -> (Vec<Vec<usize>>, Vec<u32>) {
    let name_to_idx: HashMap<String, usize> = tasks
        .iter()
        .enumerate()
        .map(|(i, t)| (normalize_name(&t.task_name), i))
        .collect();

    let mut in_degree = vec![0u32; tasks.len()];
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); tasks.len()];
    for (i, task) in tasks.iter().enumerate() {
        for dep in &task.dependencies {
            if let Some(&j) = name_to_idx.get(&normalize_name(dep)) {
                adj[j].push(i);
                in_degree[i] += 1;
            }
        }
    }
    (adj, in_degree)
}

fn count_topological_visits(adj: &[Vec<usize>], in_degree: &mut [u32]) -> usize {
    let mut queue: VecDeque<usize> = in_degree
        .iter()
        .enumerate()
        .filter_map(|(i, &deg)| (deg == 0).then_some(i))
        .collect();
    let mut visited = 0usize;
    while let Some(node) = queue.pop_front() {
        visited += 1;
        for &next in &adj[node] {
            in_degree[next] -= 1;
            if in_degree[next] == 0 {
                queue.push_back(next);
            }
        }
    }
    visited
}

fn collect_cycle_names(tasks: &[TaskParam], in_degree: &[u32]) -> Vec<String> {
    in_degree
        .iter()
        .enumerate()
        .filter(|(_, deg)| **deg > 0)
        .map(|(i, _)| tasks[i].task_name.clone())
        .collect()
}

fn to_engine_distribution(d: Distribution) -> DistributionSpec {
    match d {
        Distribution::Fixed { value } => DistributionSpec::Fixed { value },
        Distribution::Uniform { min, max } => DistributionSpec::Uniform { min, max },
        Distribution::Normal { mean, stddev } => DistributionSpec::Normal { mean, stddev },
        Distribution::Exponential { min, max, exponent } => {
            DistributionSpec::Exponential { min, max, exponent }
        }
    }
}

fn to_engine_impact(i: ImpactSpec) -> IssueImpact {
    match i {
        ImpactSpec::DelayMinutes { value } => IssueImpact::DelayMinutes(value),
        ImpactSpec::RestartTask => IssueImpact::RestartTask,
        ImpactSpec::RestartFromTask { task_name } => IssueImpact::RestartFromTask { task_name },
    }
}

fn to_engine_limitation(l: LimitationParam) -> TaskLimitationSpec {
    TaskLimitationSpec {
        kind: match l.kind {
            LimitationKind::BatchSize => TaskLimitationKind::BatchSize,
            LimitationKind::ParallelSlots => TaskLimitationKind::ParallelSlots,
            LimitationKind::HourlyCapacity => TaskLimitationKind::HourlyCapacity,
        },
        label: l.label,
        value: l.value,
        unit: l.unit,
        reason: l.reason,
    }
}

fn to_engine_condition(c: ConditionParam) -> TimeCondition {
    TimeCondition {
        reference_task: c.reference_task,
        event: match c.event.to_lowercase().as_str() {
            "started" => TimeConditionEvent::Started,
            _ => TimeConditionEvent::Completed,
        },
        delay_minutes: c.delay_minutes,
        competing_task: c.competing_task,
    }
}

fn parse_time_unit(s: &str) -> TimeUnit {
    match s.to_lowercase().as_str() {
        "seconds" | "second" | "sec" => TimeUnit::Seconds,
        "hours" | "hour" | "hr" => TimeUnit::Hours,
        "days" | "day" => TimeUnit::Days,
        _ => TimeUnit::Minutes,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ProcessElement, ProcessModel};

    fn test_model() -> ProcessModel {
        ProcessModel {
            participants: vec!["Customer".to_string()],
            tasks: vec![
                ProcessElement {
                    name: "Take Order".to_string(),
                    element_type: "Task".to_string(),
                },
                ProcessElement {
                    name: "Bake Pizza".to_string(),
                    element_type: "Task".to_string(),
                },
                ProcessElement {
                    name: "Deliver Order".to_string(),
                    element_type: "Task".to_string(),
                },
            ],
            pools_and_lanes: vec!["Chef".to_string(), "Driver".to_string()],
            ..ProcessModel::default()
        }
    }

    fn complete_parameter_set() -> ParameterSet {
        ParameterSet {
            actors: vec![
                ActorParam {
                    name: "Customer".to_string(),
                    count_distribution: Some(Distribution::Uniform { min: 1.0, max: 5.0 }),
                    cost_distribution: Some(Distribution::Fixed { value: 0.0 }),
                    availability_weekly: None,
                    queue_discipline: None,
                },
                ActorParam {
                    name: "Chef".to_string(),
                    count_distribution: Some(Distribution::Uniform { min: 1.0, max: 2.0 }),
                    cost_distribution: Some(Distribution::Fixed { value: 25.0 }),
                    availability_weekly: None,
                    queue_discipline: None,
                },
                ActorParam {
                    name: "Driver".to_string(),
                    count_distribution: Some(Distribution::Uniform { min: 2.0, max: 4.0 }),
                    cost_distribution: Some(Distribution::Fixed { value: 15.0 }),
                    availability_weekly: None,
                    queue_discipline: None,
                },
            ],
            tasks: vec![
                TaskParam {
                    task_name: "Take Order".to_string(),
                    duration: Distribution::Uniform { min: 2.0, max: 5.0 },
                    unit: "minutes".to_string(),
                    resource: Some("Chef".to_string()),
                    ignore_duration: false,
                    cost_distribution: Some(Distribution::Normal {
                        mean: 10.0,
                        stddev: 2.0,
                    }),
                    dependencies: Vec::new(),
                    limitation: None,
                    conditions: Vec::new(),
                    issues: vec![IssueParam {
                        chance_pct: 3.0,
                        description: "Wrong order taken".to_string(),
                        solution: Some("Confirm with customer".to_string()),
                        impact: ImpactSpec::DelayMinutes { value: 2.0 },
                    }],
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
                        stddev: 1.5,
                    },
                    unit: "minutes".to_string(),
                    resource: Some("Chef".to_string()),
                    ignore_duration: false,
                    cost_distribution: Some(Distribution::Normal {
                        mean: 2.5,
                        stddev: 0.5,
                    }),
                    dependencies: vec!["Take Order".to_string()],
                    limitation: Some(LimitationParam {
                        kind: LimitationKind::BatchSize,
                        label: "Oven capacity".to_string(),
                        value: 4.0,
                        unit: "pizzas per batch".to_string(),
                        reason: "Single oven fits four".to_string(),
                    }),
                    conditions: Vec::new(),
                    issues: vec![IssueParam {
                        chance_pct: 5.0,
                        description: "Oven malfunction".to_string(),
                        solution: Some("Switch to backup oven".to_string()),
                        impact: ImpactSpec::DelayMinutes { value: 10.0 },
                    }],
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
                    task_name: "Deliver Order".to_string(),
                    duration: Distribution::Uniform {
                        min: 10.0,
                        max: 30.0,
                    },
                    unit: "minutes".to_string(),
                    resource: Some("Driver".to_string()),
                    ignore_duration: false,
                    cost_distribution: Some(Distribution::Uniform { min: 1.0, max: 5.0 }),
                    dependencies: vec!["Bake Pizza".to_string()],
                    limitation: None,
                    conditions: Vec::new(),
                    issues: vec![IssueParam {
                        chance_pct: 8.0,
                        description: "Traffic delay".to_string(),
                        solution: Some("Reroute".to_string()),
                        impact: ImpactSpec::DelayMinutes { value: 15.0 },
                    }],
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
            throughput_per_hour: Some(8.0),
            gateways: Vec::new(),
            simulation_window_minutes: None,
            worker_selection_policy: None,
        }
    }

    // -- Serde roundtrip --

    #[test]
    fn distribution_serde_roundtrip() {
        let variants: Vec<Distribution> = vec![
            Distribution::Fixed { value: 5.0 },
            Distribution::Uniform {
                min: 1.0,
                max: 10.0,
            },
            Distribution::Normal {
                mean: 5.0,
                stddev: 1.0,
            },
            Distribution::Exponential { min: 1.0, max: 8.0, exponent: 2.0 },
        ];
        for dist in &variants {
            let json = serde_json::to_string(dist).unwrap();
            let back: Distribution = serde_json::from_str(&json).unwrap();
            let json2 = serde_json::to_string(&back).unwrap();
            assert_eq!(json, json2, "roundtrip failed for {json}");
        }
    }

    #[test]
    fn exponential_legacy_mean_only_normalizes_to_bounded_shape() {
        // Old shape: {type: "exponential", mean: 5.0} -> min=0, max=20, exponent=2
        let json = r#"{"type":"exponential","mean":5.0}"#;
        let dist = coerce_distribution_from_type("exponential", &serde_json::from_str(json).unwrap());
        match dist.unwrap() {
            Distribution::Exponential { min, max, exponent } => {
                assert_eq!(min, 0.0);
                assert_eq!(max, 20.0); // 4 * mean
                assert_eq!(exponent, 2.0);
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn exponential_legacy_min_mean_normalizes() {
        // Old shape: {type: "exponential", min: 2, mean: 7} -> min=2, max=2+4*5=22, exponent=2
        let json = r#"{"type":"exponential","min":2.0,"mean":7.0}"#;
        let dist = coerce_distribution_from_type("exponential", &serde_json::from_str(json).unwrap());
        match dist.unwrap() {
            Distribution::Exponential { min, max, exponent } => {
                assert_eq!(min, 2.0);
                assert_eq!(max, 22.0); // 2 + 4 * (7 - 2) = 22
                assert_eq!(exponent, 2.0);
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn exponential_max_less_than_min_fails_validation() {
        let dist = Distribution::Exponential { min: 5.0, max: 3.0, exponent: 2.0 };
        let warn = validate_distribution(&dist, "T", "duration");
        assert!(warn.is_some());
        assert!(warn.unwrap().contains("max"));
    }

    #[test]
    fn exponential_negative_exponent_fails_validation() {
        let dist = Distribution::Exponential { min: 0.0, max: 10.0, exponent: -1.0 };
        let warn = validate_distribution(&dist, "T", "duration");
        assert!(warn.is_some());
        assert!(warn.unwrap().contains("exponent"));
    }

    #[test]
    fn exponential_max_equals_min_passes_validation() {
        let dist = Distribution::Exponential { min: 5.0, max: 5.0, exponent: 2.0 };
        let warn = validate_distribution(&dist, "T", "duration");
        assert!(warn.is_none());
    }

    #[test]
    fn exponential_zero_exponent_passes_validation() {
        let dist = Distribution::Exponential { min: 1.0, max: 10.0, exponent: 0.0 };
        let warn = validate_distribution(&dist, "T", "duration");
        assert!(warn.is_none());
    }

    #[test]
    fn parameter_set_serde_roundtrip() {
        let ps = complete_parameter_set();
        let json = serde_json::to_string_pretty(&ps).unwrap();
        let back: ParameterSet = serde_json::from_str(&json).unwrap();
        let json2 = serde_json::to_string_pretty(&back).unwrap();
        assert_eq!(json, json2);
    }

    #[test]
    fn parse_parameter_set_accepts_legacy_loose_json_shape() {
        let json = r#"{
          "resources": [
            { "name": "Chef", "tasks": ["Bake Pizza"] },
            { "name": "Driver", "tasks": ["Deliver Order"] }
          ],
          "tasks": [
            {
              "name": "Bake Pizza",
              "duration": 30,
              "cost": { "mean": 6 },
              "dependencies": ["Take Order"],
              "resources": ["Chef"]
            },
            {
              "name": "Deliver Order",
              "duration": 20,
              "cost": { "mean": 3 },
              "dependencies": ["Bake Pizza"],
              "resources": ["Driver"]
            }
          ]
        }"#;

        let parsed = parse_parameter_set(json).unwrap();
        assert_eq!(parsed.actors.len(), 2);
        assert_eq!(parsed.tasks.len(), 2);
        assert_eq!(parsed.tasks[0].task_name, "Bake Pizza");
        assert_eq!(parsed.tasks[0].resource.as_deref(), Some("Chef"));
        assert!(matches!(
            parsed.tasks[0].duration,
            Distribution::Fixed { value } if (value - 30.0).abs() < f64::EPSILON
        ));
        assert!(matches!(
            parsed.tasks[0].cost_distribution,
            Some(Distribution::Fixed { value }) if (value - 6.0).abs() < f64::EPSILON
        ));
    }

    #[test]
    fn parse_parameter_set_accepts_role_and_task_object_maps() {
        let json = r#"{
          "roles": {
            "Pizza Customer": {
              "worker_count": { "min": 1, "max": 1 },
              "cost_per_hour": 15
            },
            "delivery boy": {
              "worker_count": { "min": 1, "max": 3 },
              "cost_per_hour": 12
            }
          },
          "tasks": {
            "Order a pizza": {
              "task_cost": { "mean": 2, "std_dev": 0.5 },
              "duration": { "mean": 2, "std_dev": 0.5 },
              "resource": "Pizza Customer"
            },
            "Deliver the pizza": {
              "task_cost": { "mean": 5, "std_dev": 0.5 },
              "duration": { "mean": 20, "std_dev": 5 },
              "role": "delivery boy"
            }
          },
          "throughput_per_hour": 25
        }"#;

        let parsed = parse_parameter_set(json).unwrap();
        assert_eq!(parsed.actors.len(), 2);
        assert_eq!(parsed.tasks.len(), 2);
        assert_eq!(parsed.throughput_per_hour, Some(25.0));

        let customer = parsed
            .actors
            .iter()
            .find(|actor| actor.name == "Pizza Customer")
            .unwrap();
        assert!(matches!(
            customer.count_distribution,
            Some(Distribution::Fixed { value }) if (value - 1.0).abs() < f64::EPSILON
        ));
        assert!(matches!(
            customer.cost_distribution,
            Some(Distribution::Fixed { value }) if (value - 15.0).abs() < f64::EPSILON
        ));

        let deliver = parsed
            .tasks
            .iter()
            .find(|task| task.task_name == "Deliver the pizza")
            .unwrap();
        assert_eq!(deliver.resource.as_deref(), Some("delivery boy"));
        assert!(matches!(
            deliver.duration,
            Distribution::Normal { mean, stddev }
                if (mean - 20.0).abs() < f64::EPSILON
                    && (stddev - 5.0).abs() < f64::EPSILON
        ));
        assert!(matches!(
            deliver.cost_distribution,
            Some(Distribution::Normal { mean, stddev })
                if (mean - 5.0).abs() < f64::EPSILON
                    && (stddev - 0.5).abs() < f64::EPSILON
        ));
    }

    #[test]
    fn parse_parameter_set_keeps_incomplete_object_map_tasks_for_validation() {
        let json = r#"{
          "roles": {
            "Chef": { "worker_count": { "min": 1, "max": 2 }, "cost_per_hour": 18 }
          },
          "tasks": {
            "Bake Pizza": {
              "duration": { "mean": 15, "std_dev": 2 }
            }
          }
        }"#;

        let parsed = parse_parameter_set(json).unwrap();
        assert_eq!(parsed.tasks.len(), 1);
        assert_eq!(parsed.tasks[0].task_name, "Bake Pizza");
        assert!(parsed.tasks[0].cost_distribution.is_none());
        assert!(parsed.tasks[0].issues.is_empty());
    }

    // -- Validation --

    #[test]
    fn validate_complete_set_passes() {
        let ps = complete_parameter_set();
        let result = ps.validate(&test_model());
        assert!(
            result.complete,
            "expected complete: {}",
            result.gap_summary()
        );
    }

    #[test]
    fn validate_missing_task() {
        let mut ps = complete_parameter_set();
        ps.tasks.retain(|t| t.task_name != "Deliver Order");
        let result = ps.validate(&test_model());
        assert!(!result.complete);
        assert!(result.missing_tasks.contains(&"Deliver Order".to_string()));
    }

    #[test]
    fn validate_missing_actor() {
        let mut ps = complete_parameter_set();
        ps.actors.retain(|a| a.name != "Driver");
        let result = ps.validate(&test_model());
        assert!(!result.complete);
        assert!(result.missing_actors.contains(&"Driver".to_string()));
    }

    #[test]
    fn validate_missing_participant_actor() {
        let mut ps = complete_parameter_set();
        ps.actors.retain(|a| a.name != "Customer");
        let result = ps.validate(&test_model());
        assert!(!result.complete);
        assert!(result.missing_actors.contains(&"Customer".to_string()));
    }

    #[test]
    fn validate_missing_issues() {
        let mut ps = complete_parameter_set();
        ps.tasks[0].issues.clear();
        let result = ps.validate(&test_model());
        assert!(!result.complete);
        assert!(result
            .tasks_missing_issues
            .contains(&"Take Order".to_string()));
    }

    #[test]
    fn validate_dependency_cycle() {
        let mut ps = complete_parameter_set();
        // Create cycle: Take Order -> Deliver Order and Deliver Order -> Take Order
        ps.tasks[0].dependencies = vec!["Deliver Order".to_string()];
        ps.tasks[2].dependencies = vec!["Take Order".to_string()];
        let result = ps.validate(&test_model());
        assert!(!result.dependency_cycles.is_empty());
    }

    #[test]
    fn validate_self_dependency() {
        let mut ps = complete_parameter_set();
        ps.tasks[0].dependencies = vec!["Take Order".to_string()];
        let result = ps.validate(&test_model());
        assert!(
            result
                .warnings
                .iter()
                .any(|w| w.contains("self-dependency")),
            "expected self-dependency warning"
        );
    }

    #[test]
    fn validate_unknown_dependency() {
        let mut ps = complete_parameter_set();
        ps.tasks[0].dependencies = vec!["Nonexistent Task".to_string()];
        let result = ps.validate(&test_model());
        assert!(
            result.warnings.iter().any(|w| w.contains("unknown task")),
            "expected unknown task warning"
        );
    }

    #[test]
    fn validate_negative_stddev_warns() {
        let mut ps = complete_parameter_set();
        ps.tasks[1].duration = Distribution::Normal {
            mean: 12.0,
            stddev: -1.0,
        };
        let result = ps.validate(&test_model());
        assert!(
            result.warnings.iter().any(|w| w.contains("negative")),
            "expected negative stddev warning"
        );
    }

    // -- fill_defaults --

    #[test]
    fn fill_defaults_adds_missing_tasks_and_actors() {
        let mut ps = ParameterSet {
            actors: Vec::new(),
            tasks: Vec::new(),
            throughput_per_hour: None,
            gateways: Vec::new(),
            simulation_window_minutes: None,
            worker_selection_policy: None,
        };
        let model = test_model();
        ps.fill_defaults_excluding(
            &model,
            &HashSet::new(),
            &HashSet::new(),
            crate::engine_kind::SimulationEngineKind::Des,
        );

        assert_eq!(ps.tasks.len(), 3);
        assert_eq!(ps.actors.len(), 3);
        for task in &ps.tasks {
            assert!(
                !task.issues.is_empty(),
                "task '{}' should have default issue",
                task.task_name
            );
        }
    }

    #[test]
    fn expected_actor_names_includes_participants_and_lanes_without_duplicates() {
        let mut model = test_model();
        model.participants.push("Chef".to_string());
        let actors = expected_actor_names(&model);
        assert_eq!(actors, vec!["Customer", "Chef", "Driver"]);
    }

    #[test]
    fn fill_defaults_adds_issues_to_existing_empty_task() {
        let mut ps = complete_parameter_set();
        ps.tasks[0].issues.clear();
        ps.fill_defaults_excluding(
            &test_model(),
            &HashSet::new(),
            &HashSet::new(),
            crate::engine_kind::SimulationEngineKind::Des,
        );
        assert!(!ps.tasks[0].issues.is_empty());
    }

    #[test]
    fn fill_defaults_does_not_add_issues_when_engine_is_agentic() {
        // Phase A correctness: in agentic mode `fill_task_defaults` must NOT
        // inject the fallback issue when a task's issues array is empty. The
        // agentic engine emits issues at runtime via refusal/pace/narration
        // policies; a static "Unexpected delay" placeholder leaking through
        // fill_defaults would (a) show up in the UI and (b) double up with the
        // runtime issues.
        //
        // Note: fill_defaults_excluding does NOT strip pre-existing issues —
        // that's `into_simulation_input`'s job. So we only assert on the
        // task whose issues we cleared.
        let mut ps = complete_parameter_set();
        ps.tasks[0].issues.clear();
        let cleared_task_name = ps.tasks[0].task_name.clone();
        ps.fill_defaults_excluding(
            &test_model(),
            &HashSet::new(),
            &HashSet::new(),
            crate::engine_kind::SimulationEngineKind::Agentic,
        );
        assert!(
            ps.tasks[0].issues.is_empty(),
            "agentic mode must NOT inject default issues into the cleared task; \
             task '{cleared_task_name}' has {} issue(s)",
            ps.tasks[0].issues.len()
        );
    }

    #[test]
    fn fill_defaults_does_not_add_issues_for_newly_created_tasks_in_agentic() {
        // Same correctness as above, but exercises the `default_task_param`
        // path (tasks fully missing from the input ParameterSet) instead of
        // the `fill_task_defaults` path.
        let mut ps = ParameterSet {
            actors: Vec::new(),
            tasks: Vec::new(),
            throughput_per_hour: None,
            gateways: Vec::new(),
            simulation_window_minutes: None,
            worker_selection_policy: None,
        };
        let model = test_model();
        ps.fill_defaults_excluding(
            &model,
            &HashSet::new(),
            &HashSet::new(),
            crate::engine_kind::SimulationEngineKind::Agentic,
        );
        assert!(!ps.tasks.is_empty(), "test_model has tasks; defaults should have created them");
        for task in &ps.tasks {
            assert!(
                task.issues.is_empty(),
                "agentic-mode default_task_param must NOT inject issues; task '{}' has {} issue(s)",
                task.task_name,
                task.issues.len()
            );
        }
    }

    // -- into_simulation_input --

    #[test]
    fn into_simulation_input_converts_correctly() {
        let ps = complete_parameter_set();
        let input = ps.into_simulation_input(SchedulingMode::ResourceAware, crate::engine_kind::SimulationEngineKind::Des);

        assert_eq!(input.actors.len(), 3);
        assert_eq!(input.tasks.len(), 3);
        assert_eq!(input.issues.len(), 3);
        assert_eq!(input.throughput_per_hour, Some(8.0));
        assert_eq!(input.scheduling_mode, SchedulingMode::ResourceAware);

        let bake = input
            .tasks
            .iter()
            .find(|t| t.task_name == "Bake Pizza")
            .unwrap();
        assert_eq!(bake.dependencies, vec!["Take Order"]);
        assert!(bake.limitation.is_some());
        assert_eq!(bake.resource.as_deref(), Some("Chef"));
    }

    // -- extract_json_from_llm_response --

    #[test]
    fn extract_json_from_fenced_block() {
        let text = "Here is the output:\n```json\n{\"actors\": []}\n```\nDone.";
        let json = extract_json_from_llm_response(text).unwrap();
        assert_eq!(json, "{\"actors\": []}");
    }

    #[test]
    fn extract_json_from_generic_fence() {
        let text = "```\n{\"tasks\": []}\n```";
        let json = extract_json_from_llm_response(text).unwrap();
        assert_eq!(json, "{\"tasks\": []}");
    }

    #[test]
    fn extract_json_from_bare_braces() {
        let text = "Sure! {\"actors\": [{\"name\": \"Chef\"}]} Hope that helps.";
        let json = extract_json_from_llm_response(text).unwrap();
        assert_eq!(json, "{\"actors\": [{\"name\": \"Chef\"}]}");
    }

    #[test]
    fn extract_json_handles_nested_braces() {
        let text = r#"{"a": {"b": {"c": 1}}}"#;
        let json = extract_json_from_llm_response(text).unwrap();
        assert_eq!(json, text);
    }

    #[test]
    fn extract_json_returns_none_for_no_json() {
        assert!(extract_json_from_llm_response("No JSON here").is_none());
    }

    #[test]
    fn extract_json_generic_fence_without_json_object_falls_through_to_none() {
        // Generic fence (skip_language_line=true) whose content isn't a JSON
        // object → that branch returns None; no bare braces either → overall None.
        let text = "```\njust some prose, no braces\n```";
        assert!(extract_json_from_llm_response(text).is_none());
    }

    #[test]
    fn extract_json_empty_fenced_block_is_none() {
        // Empty ```json fence → json_str.is_empty() branch → None.
        let text = "```json\n\n```";
        assert!(extract_json_from_llm_response(text).is_none());
    }

    #[test]
    fn extract_bare_json_ignores_braces_inside_strings() {
        // A `}` inside a string value must not prematurely close the object.
        let text = r#"prefix {"a": "has a } brace"} suffix"#;
        let json = extract_json_from_llm_response(text).unwrap();
        assert_eq!(json, r#"{"a": "has a } brace"}"#);
    }

    #[test]
    fn extract_bare_json_handles_escaped_quote_in_string() {
        // Escaped quote must not flip the in-string state.
        let text = r#"{"a": "x\"y"}"#;
        let json = extract_json_from_llm_response(text).unwrap();
        assert_eq!(json, text);
    }

    #[test]
    fn extract_bare_json_unterminated_object_is_none() {
        assert!(extract_json_from_llm_response(r#"{"a": 1"#).is_none());
    }

    // -- validate_distribution --

    #[test]
    fn validate_distribution_flags_each_invalid_shape() {
        assert!(validate_distribution(&Distribution::Fixed { value: -1.0 }, "T", "duration").is_some());
        assert!(validate_distribution(&Distribution::Uniform { min: 5.0, max: 2.0 }, "T", "duration").is_some());
        assert!(validate_distribution(&Distribution::Normal { mean: 1.0, stddev: -0.5 }, "T", "duration").is_some());
        assert!(validate_distribution(&Distribution::Exponential { min: 5.0, max: 2.0, exponent: 2.0 }, "T", "duration").is_some());
        assert!(validate_distribution(&Distribution::Exponential { min: 1.0, max: 9.0, exponent: -1.0 }, "T", "duration").is_some());
        // Valid distributions return None.
        assert!(validate_distribution(&Distribution::Fixed { value: 3.0 }, "T", "duration").is_none());
        assert!(validate_distribution(&Distribution::Uniform { min: 1.0, max: 9.0 }, "T", "duration").is_none());
    }

    // -- actor-role classifiers --

    #[test]
    fn is_customer_or_external_role_matches_keywords() {
        for n in ["Customer", "the CLIENT", "external auditor", "Supplier Co", "Patient"] {
            assert!(is_customer_or_external_role(n), "{n}");
        }
        assert!(!is_customer_or_external_role("Chef"));
        assert!(!is_customer_or_external_role("Kitchen Staff"));
    }

    #[test]
    fn actor_cost_source_suspects_zero_cost_for_internal_actors_only() {
        let zero = Distribution::Fixed { value: 0.0 };
        // Internal actor with €0 fixed → suspected placeholder.
        assert_eq!(actor_cost_source("Chef", Some(&zero)), FallbackSource::PlaceholderSuspected);
        // External/customer with €0 fixed → explicit (customers legitimately cost nothing).
        assert_eq!(actor_cost_source("Customer", Some(&zero)), FallbackSource::Explicit);
        // Non-zero cost → explicit.
        let paid = Distribution::Fixed { value: 50.0 };
        assert_eq!(actor_cost_source("Chef", Some(&paid)), FallbackSource::Explicit);
        // No distribution → explicit.
        assert_eq!(actor_cost_source("Chef", None), FallbackSource::Explicit);
    }

    #[test]
    fn actor_count_source_flags_canonical_uniform_1_3_fallback() {
        let canonical = Distribution::Uniform { min: 1.0, max: 3.0 };
        assert_eq!(actor_count_source(Some(&canonical)), FallbackSource::PlaceholderSuspected);
        let other = Distribution::Uniform { min: 2.0, max: 5.0 };
        assert_eq!(actor_count_source(Some(&other)), FallbackSource::Explicit);
        assert_eq!(actor_count_source(None), FallbackSource::Explicit);
    }

    // -- actor_audit_gaps / task_audit_gaps --

    fn kinds(gaps: &[ValidationGap]) -> Vec<GapKind> {
        gaps.iter().map(|g| g.kind.clone()).collect()
    }

    #[test]
    fn actor_audit_gaps_absent_actor_yields_single_missing_entity() {
        let audit = ActorAudit { name: "Chef".into(), present: false, ..Default::default() };
        let gaps = actor_audit_gaps(&audit);
        assert_eq!(gaps.len(), 1);
        assert_eq!(gaps[0].kind, GapKind::MissingEntity);
    }

    #[test]
    fn actor_audit_gaps_present_actor_flags_each_defect() {
        // Present but missing both distributions and both sources suspected.
        let audit = ActorAudit {
            name: "Chef".into(),
            present: true,
            count_distribution: false,
            cost_distribution: false,
            count_source: FallbackSource::PlaceholderSuspected,
            cost_source: FallbackSource::PlaceholderSuspected,
            warnings: vec![],
        };
        let gaps = actor_audit_gaps(&audit);
        // Two MissingField + two PlaceholderValue.
        assert_eq!(
            kinds(&gaps),
            vec![
                GapKind::MissingField,
                GapKind::MissingField,
                GapKind::PlaceholderValue,
                GapKind::PlaceholderValue
            ]
        );
    }

    #[test]
    fn actor_audit_gaps_clean_actor_has_no_gaps() {
        let audit = ActorAudit {
            name: "Chef".into(),
            present: true,
            count_distribution: true,
            cost_distribution: true,
            count_source: FallbackSource::Explicit,
            cost_source: FallbackSource::Explicit,
            warnings: vec![],
        };
        assert!(actor_audit_gaps(&audit).is_empty());
    }

    #[test]
    fn task_audit_gaps_absent_task_yields_single_missing_entity() {
        let audit = TaskAudit { task_name: "Bake".into(), present: false, ..Default::default() };
        let gaps = task_audit_gaps(&audit);
        assert_eq!(gaps.len(), 1);
        assert_eq!(gaps[0].kind, GapKind::MissingEntity);
    }

    #[test]
    fn task_audit_gaps_present_task_flags_each_defect() {
        let audit = TaskAudit {
            task_name: "Bake".into(),
            present: true,
            unit: false,
            cost_distribution: false,
            cost_distribution_valid: false,
            cost_source: FallbackSource::PlaceholderSuspected,
            issues: false,
            issue_count: 0, // → MissingField kind for the issues gap
            warnings: vec!["bad restart target".into()],
            ..Default::default()
        };
        let gaps = task_audit_gaps(&audit);
        let ks = kinds(&gaps);
        // unit + cost_distribution missing, cost invalid, placeholder, issues
        // (MissingField since count==0), plus a warning-derived InvalidValue.
        assert!(ks.contains(&GapKind::MissingField));
        assert!(ks.contains(&GapKind::InvalidValue));
        assert!(ks.contains(&GapKind::PlaceholderValue));
        // The warning produced its own gap.
        assert!(gaps.iter().any(|g| g.message.contains("bad restart target")));
    }

    #[test]
    fn task_audit_gaps_too_many_issues_uses_invalid_value_and_skips_max_warning() {
        let audit = TaskAudit {
            task_name: "Bake".into(),
            present: true,
            unit: true,
            cost_distribution: true,
            cost_distribution_valid: true,
            cost_source: FallbackSource::Explicit,
            issues: false,
            issue_count: 5, // → InvalidValue kind (too many, not missing)
            // This warning is the "too many issues" message → must be skipped
            // in the warning loop (already covered by the issues gap).
            warnings: vec!["Task has 5 issues (maximum is 3)".into()],
            ..Default::default()
        };
        let gaps = task_audit_gaps(&audit);
        // The issues gap is InvalidValue (count > 0).
        assert!(gaps.iter().any(|g| g.path.ends_with(":issues") && g.kind == GapKind::InvalidValue));
        // The "(maximum is 3)" warning is NOT turned into a separate gap.
        assert!(!gaps.iter().any(|g| g.message.contains("maximum is 3")));
    }

    // -- RestartFromTask serde --

    #[test]
    fn impact_spec_restart_from_task_serde_roundtrip() {
        let spec = ImpactSpec::RestartFromTask {
            task_name: "Bake Pizza".to_string(),
        };
        let json = serde_json::to_string(&spec).unwrap();
        assert_eq!(
            json,
            r#"{"type":"restart_from_task","task_name":"Bake Pizza"}"#
        );
        let back: ImpactSpec = serde_json::from_str(&json).unwrap();
        let json2 = serde_json::to_string(&back).unwrap();
        assert_eq!(json, json2);
    }

    // -- RestartFromTask coercion --

    #[test]
    fn coerce_impact_spec_restart_from_task() {
        let value: Value = serde_json::json!({
            "type": "restart_from_task",
            "task_name": "Bake"
        });
        let result = coerce_impact_spec(Some(&value));
        assert!(matches!(
            result,
            Some(ImpactSpec::RestartFromTask { task_name }) if task_name == "Bake"
        ));
    }

    // -- RestartFromTask validation --

    #[test]
    fn validate_restart_from_task_valid_predecessor() {
        let mut ps = complete_parameter_set();
        // "Bake Pizza" depends on "Take Order", so restart_from_task targeting "Take Order" is valid.
        ps.tasks[1].issues.push(IssueParam {
            chance_pct: 10.0,
            description: "Must redo from order".to_string(),
            solution: None,
            impact: ImpactSpec::RestartFromTask {
                task_name: "Take Order".to_string(),
            },
        });
        let result = ps.validate(&test_model());
        assert!(
            !result
                .warnings
                .iter()
                .any(|w| w.contains("restart_from_task")),
            "valid predecessor should not produce restart_from_task warnings, got: {:?}",
            result.warnings
        );
    }

    #[test]
    fn validate_restart_from_task_unknown_task() {
        let mut ps = complete_parameter_set();
        ps.tasks[1].issues.push(IssueParam {
            chance_pct: 10.0,
            description: "Must redo from ghost".to_string(),
            solution: None,
            impact: ImpactSpec::RestartFromTask {
                task_name: "Nonexistent Task".to_string(),
            },
        });
        let result = ps.validate(&test_model());
        assert!(
            result
                .warnings
                .iter()
                .any(|w| w.contains("restart_from_task") && w.contains("unknown task")),
            "expected unknown task warning, got: {:?}",
            result.warnings
        );
    }

    #[test]
    fn validate_restart_from_task_non_predecessor() {
        let mut ps = complete_parameter_set();
        // "Bake Pizza" depends on "Take Order" but NOT "Deliver Order".
        ps.tasks[1].issues.push(IssueParam {
            chance_pct: 10.0,
            description: "Must redo from delivery".to_string(),
            solution: None,
            impact: ImpactSpec::RestartFromTask {
                task_name: "Deliver Order".to_string(),
            },
        });
        let result = ps.validate(&test_model());
        assert!(
            result
                .warnings
                .iter()
                .any(|w| w.contains("restart_from_task") && w.contains("not a direct predecessor")),
            "expected non-predecessor warning, got: {:?}",
            result.warnings
        );
    }

    #[test]
    fn validate_restart_from_task_self_target() {
        let mut ps = complete_parameter_set();
        ps.tasks[1].issues.push(IssueParam {
            chance_pct: 10.0,
            description: "Self restart".to_string(),
            solution: None,
            impact: ImpactSpec::RestartFromTask {
                task_name: "Bake Pizza".to_string(),
            },
        });
        let result = ps.validate(&test_model());
        assert!(
            result
                .warnings
                .iter()
                .any(|w| w.contains("restart_from_task") && w.contains("targeting itself")),
            "expected self-target warning, got: {:?}",
            result.warnings
        );
    }

    #[test]
    fn gateway_param_round_trips_through_serde_json() {
        let p = GatewayParam {
            gateway_id: "Gateway_X".to_string(),
            gateway_name: "Decide".to_string(),
            kind: GatewayKind::Exclusive,
            branches: vec![
                BranchParam {
                    branch_id: "F_yes".to_string(),
                    branch_label:Some("yes".to_string()),
                    target_node_id: "T1".to_string(),
                    probability: 0.7,
                    is_loop_back: false,
                },
                BranchParam {
                    branch_id: "F_no".to_string(),
                    branch_label:Some("no".to_string()),
                    target_node_id: "T2".to_string(),
                    probability: 0.3,
                    is_loop_back: true,
                },
            ],
            max_iterations: Some(5),
            branch_dependencies: vec![],
            task_dependencies: vec![],
        };
        let json = serde_json::to_string(&p).expect("serialise");
        let back: GatewayParam = serde_json::from_str(&json).expect("deserialise");
        assert_eq!(back.gateway_id, "Gateway_X");
        assert_eq!(back.kind, GatewayKind::Exclusive);
        assert_eq!(back.branches.len(), 2);
        assert!((back.branches[0].probability - 0.7).abs() < 1e-9);
        assert_eq!(back.branches[1].is_loop_back, true);
        assert_eq!(back.max_iterations, Some(5));
    }

    #[test]
    fn parallel_gateway_param_has_empty_branches_in_normal_use() {
        let p = GatewayParam {
            gateway_id: "Gateway_P".to_string(),
            gateway_name: "Split".to_string(),
            kind: GatewayKind::Parallel,
            branches: vec![],
            max_iterations: None,
            branch_dependencies: vec![],
            task_dependencies: vec![],
        };
        assert_eq!(p.kind, GatewayKind::Parallel);
        assert!(p.branches.is_empty());
    }

    #[test]
    fn parameter_set_default_has_empty_gateways() {
        let ps = ParameterSet::default();
        assert!(ps.gateways.is_empty());
    }

    #[test]
    fn parameter_set_round_trips_with_gateways() {
        let ps = ParameterSet {
            gateways: vec![GatewayParam {
                gateway_id: "GW".to_string(),
                gateway_name: "Decide".to_string(),
                kind: GatewayKind::Exclusive,
                branches: vec![],
                max_iterations: None,
            branch_dependencies: vec![],
            task_dependencies: vec![],
            }],
            ..Default::default()
        };
        let json = serde_json::to_string(&ps).expect("ser");
        let back: ParameterSet = serde_json::from_str(&json).expect("de");
        assert_eq!(back.gateways.len(), 1);
        assert_eq!(back.gateways[0].gateway_id, "GW");
    }

    #[test]
    fn task_param_graph_node_id_propagates_to_task_spec() {
        let mut ps = ParameterSet::default();
        ps.tasks.push(TaskParam {
            task_name: "BakePizza".to_string(),
            graph_node_id: Some("Activity_Bake".to_string()),
            ..Default::default()
        });
        let input = ps.into_simulation_input(SchedulingMode::ResourceAware, crate::engine_kind::SimulationEngineKind::Des);
        assert_eq!(input.tasks.len(), 1);
        assert_eq!(input.tasks[0].graph_node_id.as_deref(), Some("Activity_Bake"));
    }

    #[test]
    fn task_param_graph_node_id_default_none() {
        let tp = TaskParam::default();
        assert!(tp.graph_node_id.is_none());
    }

    #[test]
    fn simulation_input_carries_gateways() {
        let mut ps = ParameterSet::default();
        ps.gateways.push(GatewayParam {
            gateway_id: "GW1".to_string(),
            gateway_name: "Decide".to_string(),
            kind: GatewayKind::Exclusive,
            branches: vec![],
            max_iterations: None,
            branch_dependencies: vec![],
            task_dependencies: vec![],
        });
        let input = ps.into_simulation_input(SchedulingMode::ResourceAware, crate::engine_kind::SimulationEngineKind::Des);
        assert_eq!(input.gateways.len(), 1);
        assert_eq!(input.gateways[0].gateway_id, "GW1");
    }

    #[test]
    fn synthesize_default_gateways_emits_uniform_xor_branches() {
        use crate::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "GW".to_string(), name: "Decide".to_string(), kind: NodeKind::ExclusiveGateway },
                GraphNode { id: "T1".to_string(), name: "Task1".to_string(), kind: NodeKind::Task },
                GraphNode { id: "T2".to_string(), name: "Task2".to_string(), kind: NodeKind::Task },
            ],
            edges: vec![
                GraphEdge { id: "F1".to_string(), source_id: "GW".to_string(), target_id: "T1".to_string(), name: Some("yes".to_string()), condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "F2".to_string(), source_id: "GW".to_string(), target_id: "T2".to_string(), name: Some("no".to_string()),  condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec![],
            end_node_ids: vec![],
        };
        let gateways = synthesize_default_gateways(&graph);
        assert_eq!(gateways.len(), 1);
        let gw = &gateways[0];
        assert_eq!(gw.gateway_id, "GW");
        assert_eq!(gw.kind, GatewayKind::Exclusive);
        assert_eq!(gw.branches.len(), 2);
        assert!((gw.branches[0].probability - 0.5).abs() < 1e-9);
        assert!((gw.branches[1].probability - 0.5).abs() < 1e-9);
        // No loop-back edges → max_iterations remains None.
        assert_eq!(gw.max_iterations, None);
    }

    #[test]
    fn synthesize_default_gateways_sets_max_iter_when_loopback_present() {
        use crate::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        // Graph: GW → A; GW → B; B → GW (B→GW is a loop-back edge).
        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "GW".to_string(), name: "".to_string(), kind: NodeKind::ExclusiveGateway },
                GraphNode { id: "A".to_string(),  name: "".to_string(), kind: NodeKind::Task },
                GraphNode { id: "B".to_string(),  name: "".to_string(), kind: NodeKind::Task },
            ],
            edges: vec![
                GraphEdge { id: "F1".to_string(), source_id: "GW".to_string(), target_id: "A".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "F2".to_string(), source_id: "GW".to_string(), target_id: "B".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "F3".to_string(), source_id: "B".to_string(),  target_id: "GW".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec![],
            end_node_ids: vec![],
        };
        let gateways = synthesize_default_gateways(&graph);
        let gw = gateways.iter().find(|g| g.gateway_id == "GW").expect("GW present");
        assert_eq!(gw.branches.len(), 2);
        let f2_branch = gw.branches.iter().find(|b| b.branch_id == "F2").unwrap();
        assert!(f2_branch.is_loop_back, "F2 reaches B which reaches GW — loop-back");
        assert_eq!(gw.max_iterations, Some(10));
    }

    #[test]
    fn synthesize_default_gateways_handles_unsupported_as_xor_equal_weights() {
        use crate::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "GW".to_string(), name: "".to_string(), kind: NodeKind::Unsupported("eventBasedGateway".to_string()) },
                GraphNode { id: "T1".to_string(), name: "".to_string(), kind: NodeKind::Task },
                GraphNode { id: "T2".to_string(), name: "".to_string(), kind: NodeKind::Task },
            ],
            edges: vec![
                GraphEdge { id: "F1".to_string(), source_id: "GW".to_string(), target_id: "T1".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "F2".to_string(), source_id: "GW".to_string(), target_id: "T2".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec![],
            end_node_ids: vec![],
        };
        let gateways = synthesize_default_gateways(&graph);
        assert_eq!(gateways.len(), 1);
        // Unsupported gateways are emitted as Exclusive with uniform weights.
        assert_eq!(gateways[0].kind, GatewayKind::Exclusive);
        assert_eq!(gateways[0].branches.len(), 2);
    }

    #[test]
    fn synthesize_default_gateways_emits_parallel_with_empty_branches() {
        use crate::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "GW".to_string(), name: "".to_string(), kind: NodeKind::ParallelGateway },
                GraphNode { id: "T1".to_string(), name: "".to_string(), kind: NodeKind::Task },
                GraphNode { id: "T2".to_string(), name: "".to_string(), kind: NodeKind::Task },
            ],
            edges: vec![
                GraphEdge { id: "F1".to_string(), source_id: "GW".to_string(), target_id: "T1".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "F2".to_string(), source_id: "GW".to_string(), target_id: "T2".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec![],
            end_node_ids: vec![],
        };
        let gateways = synthesize_default_gateways(&graph);
        assert_eq!(gateways.len(), 1);
        assert_eq!(gateways[0].kind, GatewayKind::Parallel);
        assert!(gateways[0].branches.is_empty());
        assert_eq!(gateways[0].max_iterations, None);
    }

    #[test]
    fn normalize_renormalizes_drifted_probabilities() {
        let mut ps = ParameterSet::default();
        ps.gateways.push(GatewayParam {
            gateway_id: "GW".to_string(),
            gateway_name: "".to_string(),
            kind: GatewayKind::Exclusive,
            branches: vec![
                BranchParam { branch_id: "F1".to_string(), branch_label:None, target_node_id: "T1".to_string(), probability: 0.4, is_loop_back: false },
                BranchParam { branch_id: "F2".to_string(), branch_label:None, target_node_id: "T2".to_string(), probability: 0.4, is_loop_back: false },
            ],
            max_iterations: None,
            branch_dependencies: vec![],
            task_dependencies: vec![],
        });
        let warnings = ps.normalize();
        let total: f64 = ps.gateways[0].branches.iter().map(|b| b.probability).sum();
        assert!((total - 1.0).abs() < 1e-9, "probabilities renormalised to sum 1.0");
        assert!(warnings.iter().any(|w| w.contains("Normalized")), "warning emitted");
    }

    #[test]
    fn normalize_clamps_negative_and_nan_probabilities_to_zero() {
        let mut ps = ParameterSet::default();
        ps.gateways.push(GatewayParam {
            gateway_id: "GW".to_string(),
            gateway_name: "".to_string(),
            kind: GatewayKind::Exclusive,
            branches: vec![
                BranchParam { branch_id: "F1".to_string(), branch_label:None, target_node_id: "T1".to_string(), probability: -0.5, is_loop_back: false },
                BranchParam { branch_id: "F2".to_string(), branch_label:None, target_node_id: "T2".to_string(), probability: f64::NAN, is_loop_back: false },
                BranchParam { branch_id: "F3".to_string(), branch_label:None, target_node_id: "T3".to_string(), probability: 0.6, is_loop_back: false },
            ],
            max_iterations: None,
            branch_dependencies: vec![],
            task_dependencies: vec![],
        });
        let _ = ps.normalize();
        // Negative and NaN sanitised to 0; remaining 0.6 renormalised to 1.0.
        assert_eq!(ps.gateways[0].branches[0].probability, 0.0);
        assert_eq!(ps.gateways[0].branches[1].probability, 0.0);
        assert!((ps.gateways[0].branches[2].probability - 1.0).abs() < 1e-9);
    }

    #[test]
    fn normalize_falls_back_to_uniform_when_all_probs_zero() {
        let mut ps = ParameterSet::default();
        ps.gateways.push(GatewayParam {
            gateway_id: "GW".to_string(),
            gateway_name: "".to_string(),
            kind: GatewayKind::Exclusive,
            branches: vec![
                BranchParam { branch_id: "F1".to_string(), branch_label:None, target_node_id: "T1".to_string(), probability: 0.0, is_loop_back: false },
                BranchParam { branch_id: "F2".to_string(), branch_label:None, target_node_id: "T2".to_string(), probability: 0.0, is_loop_back: false },
            ],
            max_iterations: None,
            branch_dependencies: vec![],
            task_dependencies: vec![],
        });
        let warnings = ps.normalize();
        assert!((ps.gateways[0].branches[0].probability - 0.5).abs() < 1e-9);
        assert!((ps.gateways[0].branches[1].probability - 0.5).abs() < 1e-9);
        assert!(warnings.iter().any(|w| w.contains("invalid probability") || w.contains("uniform")));
    }

    #[test]
    fn normalize_clears_branches_on_parallel_gateway() {
        let mut ps = ParameterSet::default();
        ps.gateways.push(GatewayParam {
            gateway_id: "GW".to_string(),
            gateway_name: "".to_string(),
            kind: GatewayKind::Parallel,
            // Hostile input: branches populated on a Parallel gateway.
            branches: vec![BranchParam { branch_id: "F1".to_string(), branch_label:None, target_node_id: "T1".to_string(), probability: 0.5, is_loop_back: false }],
            max_iterations: None,
            branch_dependencies: vec![],
            task_dependencies: vec![],
        });
        let warnings = ps.normalize();
        assert!(ps.gateways[0].branches.is_empty(), "branches cleared on Parallel");
        assert!(warnings.iter().any(|w| w.contains("Parallel") || w.contains("parallel")));
    }

    #[test]
    fn validate_is_immutable_after_normalize_split() {
        // The split is the contract: validate(&self) does not need &mut self.
        let ps = ParameterSet::default();
        let model = crate::model::ProcessModel::default();
        let _result = ps.validate(&model);
        // Compiles: validate still takes &self.
    }

    #[test]
    fn validate_flags_missing_branches_on_xor() {
        let mut ps = ParameterSet::default();
        ps.gateways.push(GatewayParam {
            gateway_id: "GW".to_string(),
            gateway_name: "".to_string(),
            kind: GatewayKind::Exclusive,
            branches: vec![],
            max_iterations: None,
            branch_dependencies: vec![],
            task_dependencies: vec![],
        });
        let model = crate::model::ProcessModel::default();
        let result = ps.validate(&model);
        assert!(result.gaps.iter().any(|g| matches!(g.kind, GapKind::GatewayMissingBranches)));
    }

    #[test]
    fn validate_flags_invalid_max_iterations() {
        let mut ps = ParameterSet::default();
        ps.gateways.push(GatewayParam {
            gateway_id: "GW".to_string(),
            gateway_name: "".to_string(),
            kind: GatewayKind::Exclusive,
            branches: vec![BranchParam { branch_id: "F".to_string(), branch_label:None, target_node_id: "T".to_string(), probability: 1.0, is_loop_back: false }],
            max_iterations: Some(0),
            branch_dependencies: vec![],
            task_dependencies: vec![],
        });
        let model = crate::model::ProcessModel::default();
        let result = ps.validate(&model);
        assert!(result.gaps.iter().any(|g| matches!(g.kind, GapKind::GatewayMaxIterationsInvalid)));
    }

    #[test]
    fn validate_flags_duplicate_graph_node_id_on_tasks() {
        let mut ps = ParameterSet::default();
        ps.tasks.push(TaskParam { task_name: "A".to_string(), graph_node_id: Some("Activity_X".to_string()), ..Default::default() });
        ps.tasks.push(TaskParam { task_name: "B".to_string(), graph_node_id: Some("Activity_X".to_string()), ..Default::default() });
        let model = crate::model::ProcessModel::default();
        let result = ps.validate(&model);
        assert!(result.gaps.iter().any(|g| matches!(g.kind, GapKind::DuplicateGraphNodeId)));
    }

    #[test]
    fn validate_warns_on_task_conditions_in_graph_mode() {
        let mut ps = ParameterSet::default();
        ps.tasks.push(TaskParam {
            task_name: "T".to_string(),
            conditions: vec![ConditionParam {
                reference_task: "Other".to_string(),
                event: "completed".to_string(),
                delay_minutes: 5.0,
                competing_task: None,
            }],
            ..Default::default()
        });
        // graph-equipped model:
        let model = crate::model::ProcessModel {
            graph: Some(crate::topology::ProcessGraph {
                nodes: vec![],
                edges: vec![],
                start_node_ids: vec![],
                end_node_ids: vec![],
            }),
            ..Default::default()
        };
        let result = ps.validate(&model);
        assert!(
            result.warnings.iter().any(|w| w.contains("inactive in graph mode")),
            "graph-mode model with task conditions should emit warning, got {:?}",
            result.warnings
        );
    }

    #[test]
    fn task_param_branch_deps_default_empty_when_absent() {
        // Backward compat: existing JSON without branch_dependencies still parses.
        let json = r#"{
            "task_name": "T",
            "duration": {"type": "fixed", "value": 1.0},
            "dependencies": ["A", "B"]
        }"#;
        let tp: TaskParam = serde_json::from_str(json).expect("parses");
        assert_eq!(tp.task_name, "T");
        assert_eq!(tp.dependencies, vec!["A".to_string(), "B".to_string()]);
        assert!(tp.branch_dependencies.is_empty());
    }

    #[test]
    fn task_param_branch_deps_legacy_edge_id_alias_loads_into_branch_id() {
        // Pre-rename JSON used `edge_id`; the serde alias on
        // `GatewayBranchDep.branch_id` keeps that wire shape loading.
        let json = r#"{
            "task_name": "T",
            "duration": {"type": "fixed", "value": 1.0},
            "dependencies": ["A"],
            "branch_dependencies": [{"gateway_id": "G1", "edge_id": "E_yes"}]
        }"#;
        let tp: TaskParam = serde_json::from_str(json).expect("parses");
        assert_eq!(tp.branch_dependencies.len(), 1);
        assert_eq!(tp.branch_dependencies[0].gateway_id, "G1");
        assert_eq!(tp.branch_dependencies[0].branch_id, "E_yes");

        // Serialization writes the new canonical name, not the legacy alias.
        let serialized = serde_json::to_string(&tp).expect("serializes");
        assert!(serialized.contains("\"branch_id\":\"E_yes\""));
        assert!(!serialized.contains("\"edge_id\""));
    }

    #[test]
    fn branch_param_legacy_edge_id_and_edge_label_aliases_load_into_branch_fields() {
        // Pre-rename JSON used `edge_id` / `edge_label` on BranchParam; the
        // serde aliases keep that wire shape loading.
        let json = r#"{
            "edge_id": "F_yes",
            "edge_label": "Yes",
            "target_node_id": "T1",
            "probability": 0.7,
            "is_loop_back": false
        }"#;
        let bp: BranchParam = serde_json::from_str(json).expect("parses with legacy keys");
        assert_eq!(bp.branch_id, "F_yes");
        assert_eq!(bp.branch_label.as_deref(), Some("Yes"));

        // Serialization writes the new canonical names.
        let serialized = serde_json::to_string(&bp).expect("serializes");
        assert!(serialized.contains("\"branch_id\":\"F_yes\""));
        assert!(serialized.contains("\"branch_label\":\"Yes\""));
        assert!(!serialized.contains("\"edge_id\""));
        assert!(!serialized.contains("\"edge_label\""));
    }

    #[test]
    fn task_param_branch_deps_omitted_when_empty() {
        // skip_serializing_if = "Vec::is_empty" keeps wire payloads clean.
        let tp = TaskParam {
            task_name: "T".into(),
            ..Default::default()
        };
        let serialized = serde_json::to_string(&tp).expect("serializes");
        assert!(!serialized.contains("branch_dependencies"));
    }

    // ------------------------------------------------------------------
    // P1.2: branch_dependencies validation gaps
    // ------------------------------------------------------------------

    #[test]
    fn validate_branch_dep_missing_gateway_populates_gap() {
        let mut ps = ParameterSet::default();
        ps.tasks.push(TaskParam {
            task_name: "T1".into(),
            branch_dependencies: vec![GatewayBranchDep {
                gateway_id: "DoesNotExist".into(),
                branch_id: "Some_edge".into(),
            }],
            ..Default::default()
        });
        // ps.gateways is empty — "DoesNotExist" cannot be found.

        let model = ProcessModel::default();
        let result = ps.validate(&model);
        let bd_gap = result
            .gaps
            .iter()
            .find(|g| matches!(g.kind, GapKind::BranchDepGatewayMissing))
            .expect("should have BranchDepGatewayMissing gap");
        assert!(
            bd_gap.message.contains("DoesNotExist"),
            "message should mention the missing gateway id, got: {}",
            bd_gap.message
        );
        assert!(
            bd_gap.path.contains("\"T1\""),
            "path should reference task by name, got: {}",
            bd_gap.path
        );
        assert!(
            bd_gap.path.contains("\"DoesNotExist\""),
            "path should reference the missing gateway_id, got: {}",
            bd_gap.path
        );
    }

    #[test]
    fn validate_branch_dep_missing_edge_populates_gap() {
        let mut ps = ParameterSet::default();
        // Add a real gateway with one branch — edge "E_yes", not "E_does_not_exist".
        ps.gateways.push(GatewayParam {
            gateway_id: "G1".to_string(),
            gateway_name: "Decide".to_string(),
            kind: GatewayKind::Exclusive,
            branches: vec![BranchParam {
                branch_id: "E_yes".to_string(),
                branch_label:Some("Yes".to_string()),
                target_node_id: "T_target".to_string(),
                probability: 1.0,
                is_loop_back: false,
            }],
            max_iterations: None,
            branch_dependencies: vec![],
            task_dependencies: vec![],
        });
        ps.tasks.push(TaskParam {
            task_name: "T1".into(),
            branch_dependencies: vec![GatewayBranchDep {
                gateway_id: "G1".into(),
                branch_id: "E_does_not_exist".into(),
            }],
            ..Default::default()
        });

        let model = ProcessModel::default();
        let result = ps.validate(&model);
        let bd_gap = result
            .gaps
            .iter()
            .find(|g| matches!(g.kind, GapKind::BranchDepBranchMissing))
            .expect("should have BranchDepBranchMissing gap");
        assert!(
            bd_gap.message.contains("E_does_not_exist"),
            "message should mention the missing edge id, got: {}",
            bd_gap.message
        );
        assert!(
            bd_gap.path.contains("\"T1\""),
            "path should reference task by name, got: {}",
            bd_gap.path
        );
        assert!(
            bd_gap.path.contains("\"E_does_not_exist\""),
            "path should reference the missing branch_id, got: {}",
            bd_gap.path
        );
    }

    #[test]
    fn validate_branch_dep_valid_combo_no_gap() {
        let mut ps = ParameterSet::default();
        ps.gateways.push(GatewayParam {
            gateway_id: "G1".to_string(),
            gateway_name: "Decide".to_string(),
            kind: GatewayKind::Exclusive,
            branches: vec![BranchParam {
                branch_id: "E_yes".to_string(),
                branch_label:Some("Yes".to_string()),
                target_node_id: "T_target".to_string(),
                probability: 1.0,
                is_loop_back: false,
            }],
            max_iterations: None,
            branch_dependencies: vec![],
            task_dependencies: vec![],
        });
        ps.tasks.push(TaskParam {
            task_name: "T1".into(),
            branch_dependencies: vec![GatewayBranchDep {
                gateway_id: "G1".into(),
                branch_id: "E_yes".into(),
            }],
            ..Default::default()
        });

        let model = ProcessModel::default();
        let result = ps.validate(&model);
        let bd_gaps: Vec<_> = result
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
            bd_gaps.is_empty(),
            "no branch-dep gaps for valid combo, but found: {:?}",
            bd_gaps.iter().map(|g| &g.message).collect::<Vec<_>>()
        );
    }

    #[test]
    fn task_param_to_simulation_input_copies_branch_dependencies() {
        let mut ps = ParameterSet::default();
        ps.tasks.push(TaskParam {
            task_name: "T1".into(),
            dependencies: vec!["A".into()],
            branch_dependencies: vec![GatewayBranchDep {
                gateway_id: "G1".into(),
                branch_id: "E_yes".into(),
            }],
            ..Default::default()
        });

        let input = ps.into_simulation_input(SchedulingMode::ResourceAware, crate::engine_kind::SimulationEngineKind::Des);
        assert_eq!(input.tasks.len(), 1);
        let task_spec = &input.tasks[0];
        assert_eq!(task_spec.task_name, "T1");
        assert_eq!(task_spec.dependencies, vec!["A".to_string()]);
        assert_eq!(task_spec.branch_dependencies.len(), 1);
        assert_eq!(task_spec.branch_dependencies[0].gateway_id, "G1");
        assert_eq!(task_spec.branch_dependencies[0].branch_id, "E_yes");
    }

    // ── join_mode (Phase 1 of per-task AND/OR join semantics) ───────────────

    #[test]
    fn join_mode_default_is_and() {
        let tp = TaskParam::default();
        assert_eq!(tp.join_mode, JoinMode::And);
    }

    #[test]
    fn join_mode_absent_from_json_deserializes_to_and() {
        // Saved sessions written before Phase 1 have no join_mode field; they
        // must continue to load and behave as AND-mode.
        let json = r#"{
            "actors": [],
            "tasks": [
                {"task_name": "T", "duration": {"type": "fixed", "value": 5.0}}
            ]
        }"#;
        let ps = parse_parameter_set(json).expect("parse");
        assert_eq!(ps.tasks[0].join_mode, JoinMode::And);
    }

    #[test]
    fn join_mode_round_trips_through_serde() {
        let ps = ParameterSet {
            tasks: vec![TaskParam {
                task_name: "T_or".to_string(),
                duration: Distribution::Fixed { value: 5.0 },
                join_mode: JoinMode::Or,
                ..Default::default()
            }],
            ..Default::default()
        };
        let json = serde_json::to_string(&ps).unwrap();
        let back = parse_parameter_set(&json).expect("round-trip parse");
        assert_eq!(back.tasks[0].join_mode, JoinMode::Or);
    }

    #[test]
    fn join_mode_lenient_coerce_accepts_snake_and_camel_case() {
        // The lenient coercer is reached when strict serde fails (e.g., extra
        // unknown keys at the top of a hand-written JSON). It must accept both
        // snake_case and camelCase keys for `join_mode`, just like
        // `ignore_duration` / `ignoreDuration`.
        let json_snake = r#"{
            "unknown_root_key": "force_lenient_path",
            "actors": [],
            "tasks": [
                {"task_name": "T", "duration": {"type": "fixed", "value": 5.0}, "join_mode": "or"}
            ]
        }"#;
        let ps_snake = parse_parameter_set(json_snake).expect("parse snake");
        assert_eq!(ps_snake.tasks[0].join_mode, JoinMode::Or);

        let json_camel = r#"{
            "unknown_root_key": "force_lenient_path",
            "actors": [],
            "tasks": [
                {"task_name": "T", "duration": {"type": "fixed", "value": 5.0}, "joinMode": "or"}
            ]
        }"#;
        let ps_camel = parse_parameter_set(json_camel).expect("parse camel");
        assert_eq!(ps_camel.tasks[0].join_mode, JoinMode::Or);
    }

    #[test]
    fn join_mode_lenient_coerce_unknown_value_defaults_to_and() {
        // Defensive: a malformed `join_mode` value should not break parsing.
        // It silently falls back to the default (`And`).
        let json = r#"{
            "unknown_root_key": "force_lenient_path",
            "actors": [],
            "tasks": [
                {"task_name": "T", "duration": {"type": "fixed", "value": 5.0}, "join_mode": "wild"}
            ]
        }"#;
        let ps = parse_parameter_set(json).expect("parse");
        assert_eq!(ps.tasks[0].join_mode, JoinMode::And);
    }

    #[test]
    fn join_mode_propagates_into_task_spec() {
        // ParameterSet → SimulationInput conversion (`into_simulation_input`)
        // must carry join_mode through to TaskSpec — Phase 2 needs this for
        // the executor to honor OR-mode.
        let ps = ParameterSet {
            tasks: vec![
                TaskParam {
                    task_name: "T_and".to_string(),
                    duration: Distribution::Fixed { value: 5.0 },
                    join_mode: JoinMode::And,
                    ..Default::default()
                },
                TaskParam {
                    task_name: "T_or".to_string(),
                    duration: Distribution::Fixed { value: 5.0 },
                    join_mode: JoinMode::Or,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let input = ps.into_simulation_input(SchedulingMode::ResourceAware, crate::engine_kind::SimulationEngineKind::Des);
        assert_eq!(input.tasks[0].join_mode, JoinMode::And);
        assert_eq!(input.tasks[1].join_mode, JoinMode::Or);
    }

    // ── Phase A: engine-aware schema, validator, engine boundary ─────────────

    #[test]
    fn json_schema_description_agentic_excludes_issues_and_limitation() {
        use crate::engine_kind::SimulationEngineKind;

        let agentic = json_schema_description_for_engine(SimulationEngineKind::Agentic);
        let agentic_lower = agentic.to_lowercase();

        // The agentic schema must NOT mention "issues" or "limitation" as a
        // required output field, and must NOT include the "1-3 issues" rule.
        assert!(
            !agentic_lower.contains("1-3 issues"),
            "agentic schema must not mandate 1-3 issues"
        );
        // "limitation": null should appear (we show what to output), but the
        // mandatory "check for realistic bottlenecks" instruction must be absent.
        assert!(
            !agentic_lower.contains("check for realistic bottlenecks"),
            "agentic schema must not instruct bottleneck checking"
        );
        // "issues": [] is explicitly shown in the schema — it IS present as an
        // empty array instruction, but the "Each task must have 1-3 issues" rule
        // is absent.
        assert!(
            !agentic_lower.contains("each task must have 1-3"),
            "agentic schema must not include each-task-must-have-1-3-issues rule"
        );

        let des = json_schema_description_for_engine(SimulationEngineKind::Des);
        let des_lower = des.to_lowercase();

        // The DES schema MUST include the issues and limitation fields plus the rule.
        assert!(
            des_lower.contains("issues"),
            "des schema must mention issues"
        );
        assert!(
            des_lower.contains("1-3 issues"),
            "des schema must include 1-3 issues rule"
        );
        assert!(
            des_lower.contains("limitation"),
            "des schema must mention limitation"
        );
    }

    #[test]
    fn validate_for_engine_agentic_does_not_emit_issues_gap() {
        use crate::engine_kind::SimulationEngineKind;

        // Build a task with empty issues (normally an error in DES mode).
        let model = test_model();
        let mut ps = complete_parameter_set();
        for t in &mut ps.tasks {
            t.issues.clear();
        }

        // DES: should emit issues gap for every task.
        let des_result = ps.validate_for_engine(&model, SimulationEngineKind::Des);
        assert!(
            des_result.gaps.iter().any(|g| g.path.contains(":issues")),
            "DES validation must flag tasks with empty issues"
        );
        assert!(!des_result.tasks_missing_issues.is_empty());

        // Agentic: must NOT emit any issues gap and tasks_missing_issues must be empty.
        let agentic_result = ps.validate_for_engine(&model, SimulationEngineKind::Agentic);
        assert!(
            !agentic_result.gaps.iter().any(|g| g.path.contains(":issues")),
            "agentic validation must not flag empty issues"
        );
        assert!(
            agentic_result.tasks_missing_issues.is_empty(),
            "tasks_missing_issues must be empty for agentic engine"
        );
    }

    #[test]
    fn validate_for_engine_agentic_does_not_emit_limitation_gap() {
        use crate::engine_kind::SimulationEngineKind;

        // Build a task with a non-positive limitation value (normally a warning/gap).
        let model = test_model();
        let mut ps = complete_parameter_set();
        for t in &mut ps.tasks {
            t.limitation = Some(LimitationParam {
                kind: LimitationKind::BatchSize,
                label: "Bad".to_string(),
                value: -1.0,  // invalid — should gap in DES, suppressed in Agentic
                unit: "units".to_string(),
                reason: "test".to_string(),
            });
        }

        let des_result = ps.validate_for_engine(&model, SimulationEngineKind::Des);
        assert!(
            des_result.gaps.iter().any(|g| g.path.contains("limitation")),
            "DES validation must flag invalid limitation values"
        );

        let agentic_result = ps.validate_for_engine(&model, SimulationEngineKind::Agentic);
        assert!(
            !agentic_result.gaps.iter().any(|g| g.path.contains("limitation")),
            "agentic validation must not flag limitation gaps"
        );
    }

    #[test]
    fn into_simulation_input_agentic_strips_issues_and_limitation() {
        use crate::engine_kind::SimulationEngineKind;

        // Use complete_parameter_set which has issues and limitations.
        let ps = complete_parameter_set();
        assert!(!ps.tasks.is_empty());
        assert!(ps.tasks.iter().any(|t| !t.issues.is_empty()));
        assert!(ps.tasks.iter().any(|t| t.limitation.is_some()));

        let input = ps.into_simulation_input(
            SchedulingMode::ResourceAware,
            SimulationEngineKind::Agentic,
        );

        // All tasks: issues must be stripped (empty IssueSpec list in top-level issues).
        assert!(
            input.issues.is_empty(),
            "agentic engine boundary must strip all task issues"
        );

        // All tasks: limitation must be None.
        for t in &input.tasks {
            assert!(
                t.limitation.is_none(),
                "agentic engine boundary must strip limitation for task '{}'",
                t.task_name
            );
        }
    }

    #[test]
    fn into_simulation_input_des_preserves_issues_and_limitation() {
        use crate::engine_kind::SimulationEngineKind;

        let ps = complete_parameter_set();
        let input = ps.into_simulation_input(
            SchedulingMode::ResourceAware,
            SimulationEngineKind::Des,
        );

        assert!(
            !input.issues.is_empty(),
            "DES engine must preserve issues"
        );
        assert!(
            input.tasks.iter().any(|t| t.limitation.is_some()),
            "DES engine must preserve limitations"
        );
    }

    // -----------------------------------------------------------------------
    // Phase F — N-of-M validation gap tests
    // -----------------------------------------------------------------------

    /// Build a minimal ProcessModel that has a ProcessGraph with a gateway
    /// whose incoming edges have the given count.
    fn model_with_n_of_m_gateway(incoming_count: usize, n: usize) -> (ProcessModel, ParameterSet) {
        use crate::model::ProcessModel;
        use crate::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};

        // Build nodes: Start + <incoming_count> task nodes + the join gateway.
        let join_id = "PGW_join".to_string();
        let mut nodes: Vec<GraphNode> = vec![];
        let mut edges: Vec<GraphEdge> = vec![];

        nodes.push(GraphNode { id: join_id.clone(), name: "Join".to_string(), kind: NodeKind::ParallelGateway });

        for i in 0..incoming_count {
            let task_id = format!("Task_{}", i);
            let edge_id = format!("Edge_{}", i);
            nodes.push(GraphNode { id: task_id.clone(), name: task_id.clone(), kind: NodeKind::Task });
            edges.push(GraphEdge {
                id: edge_id,
                source_id: task_id,
                target_id: join_id.clone(),
                name: None,
                condition_expression: None,
                is_default: false,
                is_message_flow: false,
            });
        }

        let graph = ProcessGraph {
            nodes,
            edges,
            start_node_ids: vec![],
            end_node_ids: vec![],
        };

        let model = ProcessModel {
            graph: Some(graph),
            ..ProcessModel::default()
        };

        let ps = ParameterSet {
            gateways: vec![GatewayParam {
                gateway_id: join_id,
                gateway_name: "Join".to_string(),
                kind: GatewayKind::ParallelNOfM { n },
                branches: vec![],
                max_iterations: None,
                branch_dependencies: vec![],
                task_dependencies: vec![],
            }],
            ..ParameterSet::default()
        };

        (model, ps)
    }

    #[test]
    fn validate_rejects_n_of_m_with_n_exceeding_incoming() {
        // Gateway has 2 incoming edges; n=5 must produce an InvalidValue gap.
        let (model, ps) = model_with_n_of_m_gateway(2, 5);
        let result = ps.validate(&model);
        let gap = result
            .gaps
            .iter()
            .find(|g| g.path.contains("n_of_m"))
            .expect("expected an n_of_m gap");
        assert!(
            matches!(gap.kind, GapKind::InvalidValue),
            "expected InvalidValue, got {:?}",
            gap.kind
        );
        assert!(gap.message.contains("5"), "message should mention n=5: {}", gap.message);
        assert!(gap.message.contains("2"), "message should mention incoming=2: {}", gap.message);
    }

    #[test]
    fn validate_rejects_n_of_m_with_n_zero() {
        // n=0 is always invalid regardless of incoming count.
        let (model, ps) = model_with_n_of_m_gateway(3, 0);
        let result = ps.validate(&model);
        let gap = result
            .gaps
            .iter()
            .find(|g| g.path.contains("n_of_m"))
            .expect("expected an n_of_m gap for n=0");
        assert!(matches!(gap.kind, GapKind::InvalidValue));
        assert!(
            gap.message.contains("n >= 1") || gap.message.contains("n=0"),
            "message should indicate n must be >= 1: {}",
            gap.message
        );
    }

    #[test]
    fn validate_accepts_n_of_m_when_n_within_range() {
        // Gateway has 3 incoming edges; n=2 is valid — no n_of_m gap.
        let (model, ps) = model_with_n_of_m_gateway(3, 2);
        let result = ps.validate(&model);
        let n_of_m_gap = result.gaps.iter().find(|g| g.path.contains("n_of_m"));
        assert!(
            n_of_m_gap.is_none(),
            "n=2 with 3 incoming edges should produce no n_of_m gap, got: {:?}",
            n_of_m_gap
        );
    }

    // ── Agentic emergent-variable hint round-trip guard (spec Phase 1 §7 / §12) ─
    //
    // Asserts that the three per-task hint fields survive the
    // `ParameterSet → SimulationInput` conversion performed by
    // `into_simulation_input`. Without this test a field added only to
    // `TaskParam` would silently vanish before the engine runs (round-2 finding #1).

    #[test]
    fn agentic_hint_fields_survive_into_simulation_input_round_trip() {
        let mut ps = ParameterSet::default();
        ps.tasks.push(TaskParam {
            task_name: "Review".into(),
            duration: Distribution::Fixed { value: 10.0 },
            unit: "minutes".into(),
            agentic_issue_hint: Some(IssueLikelihoodHint::High),
            max_rework_per_task: Some(3),
            agentic_duration_volatility: Some(DurationVolatilityHint::Medium),
            ..TaskParam::default()
        });

        // Use DES engine so the conversion path is the standard one;
        // the agentic flag only affects issues/limitations stripping, not hints.
        let input = ps.into_simulation_input(
            SchedulingMode::ResourceAware,
            crate::engine_kind::SimulationEngineKind::Des,
        );

        assert_eq!(input.tasks.len(), 1, "one task must be present after conversion");
        let ts = &input.tasks[0];

        assert!(
            matches!(ts.agentic_issue_hint, Some(IssueLikelihoodHint::High)),
            "agentic_issue_hint should be High after round-trip, got {:?}",
            ts.agentic_issue_hint
        );
        assert_eq!(
            ts.max_rework_per_task,
            Some(3),
            "max_rework_per_task should be 3 after round-trip"
        );
        assert!(
            matches!(ts.agentic_duration_volatility, Some(DurationVolatilityHint::Medium)),
            "agentic_duration_volatility should be Medium after round-trip, got {:?}",
            ts.agentic_duration_volatility
        );
    }

    #[test]
    fn agentic_hint_fields_default_to_none_when_absent() {
        // A TaskParam with no hint fields set should produce a TaskSpec with all
        // three hints as None — the engine then applies its documented defaults.
        let mut ps = ParameterSet::default();
        ps.tasks.push(TaskParam {
            task_name: "Simple Task".into(),
            duration: Distribution::Fixed { value: 5.0 },
            unit: "minutes".into(),
            ..TaskParam::default()
        });

        let input = ps.into_simulation_input(
            SchedulingMode::ResourceAware,
            crate::engine_kind::SimulationEngineKind::Des,
        );
        let ts = &input.tasks[0];

        assert!(ts.agentic_issue_hint.is_none(), "issue hint absent on TaskParam → None on TaskSpec");
        assert!(ts.max_rework_per_task.is_none(), "max_rework absent on TaskParam → None on TaskSpec");
        assert!(
            ts.agentic_duration_volatility.is_none(),
            "duration volatility absent on TaskParam → None on TaskSpec"
        );
    }
}
