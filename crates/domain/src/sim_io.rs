//! Simulation I/O types shared between the domain and all engine adapters.
//!
//! These types represent the pure request/response surface of the simulation:
//! what you put in (`SimulationInput`, `TaskSpec`, `ActorSpec`, etc.) and what
//! you get back (`SimulationOutput`, `RunResult`, `SummaryResult`, etc.).
//!
//! No infrastructure dependencies — safe to import from any crate.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

// ─────────────────────────────────────────────────────────────────────────────
// Phase C: weekly shift schedule types
// ─────────────────────────────────────────────────────────────────────────────

/// Phase C: day-of-week enum for shift schedules. Stored as a serde-tagged
/// snake_case string ("monday", "tuesday", ...) for human-readable JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Weekday {
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
    Sunday,
}

impl Weekday {
    /// 0-indexed day offset from Monday. Used by shift math to compute
    /// minutes-of-week.
    pub fn offset_from_monday(self) -> u32 {
        match self {
            Weekday::Monday => 0,
            Weekday::Tuesday => 1,
            Weekday::Wednesday => 2,
            Weekday::Thursday => 3,
            Weekday::Friday => 4,
            Weekday::Saturday => 5,
            Weekday::Sunday => 6,
        }
    }
}

/// Phase C: a single time window on one day of the week.
/// `start_min` and `end_min` are minutes-of-day in [0, 1440).
/// `start_min < end_min`; overnight windows must be split into two DayWindows
/// (e.g., "Tue 22:00-24:00" + "Wed 00:00-06:00").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DayWindow {
    pub day: Weekday,
    pub start_min: f64,
    pub end_min: f64,
}

/// Phase C: per-actor weekly schedule as a flat list of DayWindows.
/// `None` (or empty Vec) means "always available" — current behavior preserved.
pub type WeeklySchedule = Vec<DayWindow>;

// ─────────────────────────────────────────────────────────────────────────────
// Distribution / time-unit types
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub enum DistributionSpec {
    Fixed { value: f64 },
    Uniform { min: f64, max: f64 },
    Normal { mean: f64, stddev: f64 },
    Exponential { min: f64, max: f64, exponent: f64 },
}

#[derive(Debug, Clone, Copy)]
pub enum TimeUnit {
    Seconds,
    Minutes,
    Hours,
    Days,
}

impl TimeUnit {
    pub fn to_minutes(self, value: f64) -> f64 {
        match self {
            TimeUnit::Seconds => value / 60.0,
            TimeUnit::Minutes => value,
            TimeUnit::Hours => value * 60.0,
            TimeUnit::Days => value * 24.0 * 60.0,
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Issue / limitation types
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub enum IssueImpact {
    DelayMinutes(f64),
    RestartTask,
    /// Replay from a predecessor task: add one sampled run of the named task
    /// plus one fresh retry of the current task.
    RestartFromTask {
        task_name: String,
    },
}

#[derive(Debug, Clone)]
pub struct IssueSpec {
    pub task_name: String,
    pub chance_pct: f64,
    pub description: String,
    pub solution: Option<String>,
    pub impact: IssueImpact,
}

#[derive(Debug, Clone)]
pub enum TaskLimitationKind {
    BatchSize,
    ParallelSlots,
    HourlyCapacity,
}

#[derive(Debug, Clone)]
pub struct TaskLimitationSpec {
    pub kind: TaskLimitationKind,
    pub label: String,
    pub value: f64,
    pub unit: String,
    pub reason: String,
}

// ─────────────────────────────────────────────────────────────────────────────
// Time-condition types
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeConditionEvent {
    Started,
    Completed,
}

#[derive(Debug, Clone)]
pub struct TimeCondition {
    pub reference_task: String,
    pub event: TimeConditionEvent,
    pub delay_minutes: f64,
    /// If set, the condition (and thus the task) is skipped when this task finishes
    /// before the condition would fire.
    pub competing_task: Option<String>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Task / actor specs (simulation input building blocks)
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct TaskSpec {
    pub task_name: String,
    pub distribution: DistributionSpec,
    pub unit: TimeUnit,
    pub resource: Option<String>,
    pub ignore_duration: bool,
    pub dependencies: Vec<String>,
    pub limitation: Option<TaskLimitationSpec>,
    pub conditions: Vec<TimeCondition>,
    pub cost_distribution: Option<DistributionSpec>,
    /// BPMN node id (mirrors `TaskParam.graph_node_id`). Used by `GraphExecutor`
    /// for id-based TaskSpec lookup. `None` for markdown-only models — engine
    /// falls back to `task_name` lookup in that case.
    pub graph_node_id: Option<String>,
    /// Gateway branch conditions that must fire before this task can execute.
    /// Mirrors `TaskParam.branch_dependencies`. Used by `GraphExecutor` to
    /// enforce branch-dependency scheduling.
    pub branch_dependencies: Vec<crate::parameter_set::GatewayBranchDep>,
    /// Per-task join semantics over `dependencies + branch_dependencies`.
    /// Mirrors `TaskParam.join_mode`. Honored by `GraphExecutor` in the CF
    /// (condition-fired) path. `And` (default) preserves historical behavior.
    pub join_mode: crate::parameter_set::JoinMode,
    /// Phase D2: pop-order priority within a resource's pending queue.
    /// Higher values are served first. Defaults to 0 when `None`. Used only
    /// when the actor's `queue_discipline` is `Priority`.
    pub priority: Option<i32>,
    /// Phase E: optional reneging deadline. When set, a task that enters the
    /// pending queue gets a `FrontierEvent::Abandonment` scheduled at
    /// `t_enqueue + after_minutes`. `None` (default) = no reneging — task
    /// waits indefinitely (bit-identical to Phase D2 behavior).
    pub reneging: Option<crate::parameter_set::RenegingSpec>,

    // ── Agentic emergent-variable hints (spec §4.3 / §5.3, round-2 finding #1) ─
    // These mirror the same-named fields on `TaskParam` and are propagated by
    // `ParameterSet::into_simulation_input`. The graph executor reads hints off
    // `TaskSpec` — fields that exist only on `TaskParam` are silently dropped
    // at conversion time and never reach the engine.

    /// Per-task calibration prior for `QualityOutcome` decisions. `None`
    /// treated as `Medium` (~5% base rate). `#[serde(default)]` for compat.
    pub agentic_issue_hint: Option<crate::parameter_set::IssueLikelihoodHint>,
    /// Hard cap on rework re-enqueues per case for this task. `None` →
    /// engine default of 2. `#[serde(default)]` for compat.
    pub max_rework_per_task: Option<u32>,
    /// Per-task calibration prior for `DurationModulator` decisions. `None`
    /// treated as `Low`. `#[serde(default)]` for compat.
    pub agentic_duration_volatility: Option<crate::parameter_set::DurationVolatilityHint>,
}

impl Default for TaskSpec {
    fn default() -> Self {
        TaskSpec {
            task_name: String::new(),
            distribution: DistributionSpec::Fixed { value: 0.0 },
            unit: TimeUnit::Minutes,
            resource: None,
            ignore_duration: false,
            dependencies: Vec::new(),
            limitation: None,
            conditions: Vec::new(),
            cost_distribution: None,
            graph_node_id: None,
            branch_dependencies: Vec::new(),
            join_mode: crate::parameter_set::JoinMode::default(),
            priority: None,
            reneging: None,
            agentic_issue_hint: None,
            max_rework_per_task: None,
            agentic_duration_volatility: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ActorSpec {
    pub name: String,
    pub count_distribution: Option<DistributionSpec>,
    pub cost_distribution: Option<DistributionSpec>,

    // ── Phase 3: shift-calendar fields (F3p3.calendar_fields) ───────────────

    /// Phase 3: optional shift start offset in minutes from midnight (or from
    /// an arbitrary epoch — the engine only cares about the modular arithmetic).
    /// When `None`, fatigue accumulates indefinitely without shift-boundary resets
    /// and `shift_position` is always 0.0.
    pub shift_start_minutes: Option<f64>,
    /// Phase 3: shift duration in minutes. Used together with
    /// `shift_start_minutes` to compute `shift_position`:
    /// `(clock - shift_start) / shift_duration`, clamped to [0.0, 1.0].
    /// When `None` (or `Some(0.0)`), fatigue resets and shift position are skipped.
    pub shift_duration_minutes: Option<f64>,

    // ── Phase C: weekly availability schedule ────────────────────────────────

    /// Phase C: per-actor weekly availability. `None` = always available.
    /// When set, ResourceTimeline.reserve() snaps task starts into the schedule
    /// and defers tasks whose duration would cross a shift-end boundary.
    pub availability_weekly: Option<WeeklySchedule>,

    // ── Phase D2: pending-queue discipline ───────────────────────────────────

    /// Phase D2: pop-order discipline for this actor's pending queue.
    /// `None` / `Fifo` = FIFO (D1 default; bit-identical behavior).
    pub queue_discipline: Option<crate::parameter_set::QueueDiscipline>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Scheduling mode
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SchedulingMode {
    /// Resource-aware scheduling: actor counts control parallelism and queue wait.
    #[default]
    ResourceAware,
    /// Legacy scheduling: actor counts only affect limitation delay math.
    Legacy,
}

impl std::fmt::Display for SchedulingMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SchedulingMode::ResourceAware => write!(f, "resource-aware"),
            SchedulingMode::Legacy => write!(f, "legacy"),
        }
    }
}

impl std::str::FromStr for SchedulingMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "resource-aware" | "resource_aware" | "resourceaware" => {
                Ok(SchedulingMode::ResourceAware)
            }
            "legacy" => Ok(SchedulingMode::Legacy),
            other => Err(format!(
                "unknown scheduling mode '{other}'; expected 'resource-aware' or 'legacy'"
            )),
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Affinity types (needed by SimulationInput)
// ─────────────────────────────────────────────────────────────────────────────

/// Precomputed affinity for agentic skill scoring.
///
/// Outer key: actor_name. Inner key: task_name. Value: cosine similarity in
/// [-1.0, 1.0] (practically [0.0, 1.0] for language embeddings).
///
/// `None` in `SimulationInput.actor_task_affinity` means the embedder was
/// unavailable. The agentic engine records this as `fallback_to_role_eligibility`
/// in telemetry. The legacy `SkillMatchPolicy` scorer (removed in Phase 2C)
/// used this map; Phase 3+ may reintroduce scoring that consumes it.
pub type ActorTaskAffinity = HashMap<String, HashMap<String, AffinityScore>>;

/// An affinity value with provenance information.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AffinityScore {
    pub score: f64,
    pub source: AffinitySource,
}

/// How the affinity value was obtained.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AffinitySource {
    /// v1: cosine similarity between actor-name and task-name embeddings.
    Computed,
    /// v2: user-tuned in the parameter editor. Reserved; not yet implemented.
    UserOverride,
}

// ─────────────────────────────────────────────────────────────────────────────
// SimulationInput
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct SimulationInput {
    pub actors: Vec<ActorSpec>,
    pub tasks: Vec<TaskSpec>,
    pub issues: Vec<IssueSpec>,
    pub throughput_per_hour: Option<f64>,
    pub scheduling_mode: SchedulingMode,
    /// Precomputed actor-task affinity map for agentic skill scoring.
    /// `None` means the embedder was unavailable; the agentic engine will fall back to
    /// binary role-name eligibility. Always `None` for DES runs.
    pub actor_task_affinity: Option<ActorTaskAffinity>,
    /// Gateway parameters used by `GraphExecutor` (graph mode). Empty in legacy
    /// (topo-sort) mode.
    pub gateways: Vec<crate::parameter_set::GatewayParam>,
    /// Seed for the per-run RNG mix. Defaults to 1 for backward compat.
    /// Different seeds produce different Monte Carlo realizations.
    pub base_seed: u64,
    /// Mode for the agentic engine's gateway LLM calls. `None` falls back to
    /// `PS_AGENTIC_GATEWAY_MODE_DEFAULT` env var, then to `ThinkOn`. Ignored
    /// by DES; ignored by AgenticEngine on non-graph models.
    pub agentic_gateway_mode: Option<crate::ports::DecisionMode>,

    // ── Phase 3: per-request feature-flag overrides ──────────────────────────

    /// Phase 3: per-request override for `PS_AGENTIC_REFUSAL_ENABLED`.
    /// `None` falls back to the env var; `Some(true/false)` wins over it.
    /// Default OFF for backward compatibility.
    pub agentic_refusal_enabled: Option<bool>,
    /// Phase 3: per-request override for `PS_AGENTIC_PACE_ENABLED`.
    /// `None` falls back to the env var; `Some(true/false)` wins over it.
    /// Default OFF for backward compatibility.
    pub agentic_pace_enabled: Option<bool>,
    /// Phase 3: per-request override for `PS_AGENTIC_NARRATION_ENABLED`.
    /// `None` falls back to the env var; `Some(true/false)` wins over it.
    /// Default OFF for backward compatibility.
    pub agentic_narration_enabled: Option<bool>,

    // ── Phase 6: per-request num_ctx / num_predict overrides ─────────────────

    /// Phase 6: per-request override for `PS_AGENTIC_NUM_CTX`. `None` falls
    /// back to the policy's env-var-resolved default. Applies to both
    /// Mode A and Mode B (the context window is mode-agnostic).
    pub agentic_num_ctx: Option<u32>,
    /// Phase 6: per-request override for `PS_AGENTIC_THINK_BUDGET`. `None`
    /// falls back. **Mode B only** — Mode A's hardcoded `MODE_A_NUM_PREDICT`
    /// (256) is intentionally unaffected.
    pub agentic_think_budget: Option<u32>,

    // ── Phase 5 (emergent-variables): realism strength dial ──────────────────

    /// Phase 5: per-request override for `PS_AGENTIC_REALISM_STRENGTH`.
    /// Range `[0.0, 1.0]`. `None` falls back to the env var (default `0.5`).
    /// - `0.0` → both `DurationModulator` and `QualityOutcome` collapse to
    ///   identity (multiplier=1.0, no issues ever fire).
    /// - `1.0` → full LLM judgment honored (still subject to engine clamps).
    pub agentic_realism_strength: Option<f64>,

    // ── Phase B: opt-in arrival stream ───────────────────────────────────────

    /// Phase B: when `Some(w)`, each graph-executor run simulates a
    /// `[0, w)` minute window with a Poisson arrival stream of process
    /// instances. Rate = `throughput_per_hour / 60` per minute.
    /// `None` (default) preserves the single-case-at-t=0 behavior.
    pub simulation_window_minutes: Option<f64>,

    /// Phase G: deterministic worker-slot selection policy for the DES engine.
    /// `None` defaults to LeastLoaded (bit-parity with pre-Phase-G behavior).
    pub worker_selection_policy: Option<crate::parameter_set::SelectionPolicy>,
}

impl Default for SimulationInput {
    fn default() -> Self {
        SimulationInput {
            actors: Vec::new(),
            tasks: Vec::new(),
            issues: Vec::new(),
            throughput_per_hour: None,
            scheduling_mode: SchedulingMode::default(),
            actor_task_affinity: None,
            gateways: Vec::new(),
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
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Run result types
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum Verdict {
    #[default]
    Smooth,
    MinorIssues,
    MajorIssues,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Verdict::Smooth => "✅ Smooth",
            Verdict::MinorIssues => "⚠️ Minor issues",
            Verdict::MajorIssues => "❌ Major issues",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum RunFailureReason {
    /// XOR gateway hit `max_iterations` and was forced to its fallback edge.
    CapHit { gateway_id: String },
    /// XOR gateway has all-loopback outgoing edges (defensive runtime guard;
    /// validation should catch this earlier via `GapKind::GatewayUnescapableLoop`).
    UnescapableLoop { gateway_id: String },
    /// Parallel-join finished a run with at least one incoming-edge queue still
    /// non-empty — i.e., a token never arrived. Caused by malformed BPMN
    /// (XOR-upstream-of-AND-join), unsupported-gateway approximation that
    /// dropped a branch, or a programmer bug in upstream graph construction.
    Deadlock { gateway_id: String },
    /// Phase E: a task abandoned the pending queue after its reneging deadline
    /// expired. `waited_min` is the actual wait (deadline_time - enqueue_time).
    Abandoned { task_id: String, case_id: u32, waited_min: f64 },
    /// Phase E: a task reneged and was rerouted to a different graph node.
    /// `to_node` is the `target_node_id` from the `RenegingAction::Escalate`.
    Escalated { task_id: String, case_id: u32, to_node: String },
    /// Defense-in-depth (post-rework follow-up): a single run produced more task
    /// instances than the configured budget. Almost always indicates a structural
    /// cycle in the BPMN graph that the per-gateway `max_iterations` cap can't see
    /// (e.g., a direct loop `A → B → A` without an XOR gateway between).
    /// Configurable via env var `PS_RUN_TASK_BUDGET` (default 50_000).
    TaskBudgetExceeded { count: usize, budget: usize },
}

/// Per-gateway loop-iteration statistics. All fields refer to *visit counts*
/// per run (e.g., a gateway visited 3 times in a run contributes one sample
/// of value 3). Reported in run-aggregate space, not per-visit space.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct IterationStats {
    pub min: f64,
    pub max: f64,
    pub p50: f64,
    pub p95: f64,
    pub mean: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewayRunDetail {
    pub gateway_id: String,
    pub gateway_name: String,
    /// Loop iteration index (1-based) at the time of this visit.
    pub iteration: usize,
    #[serde(alias = "edge_taken")]
    pub branch_taken: String,
    #[serde(alias = "edge_label")]
    pub branch_label: Option<String>,
    pub arrival_time_min: f64,
    /// True on the visit that triggered the cap-hit fallback.
    pub cap_hit: bool,
}

fn default_loop_iteration() -> usize {
    1
}

fn default_duration_modulator_avg() -> f64 {
    1.0
}

// ─────────────────────────────────────────────────────────────────────────────
// Agentic emergent-variable decision payload types (Phase 1 of spec
// docs/superpowers/specs/2026-05-26-agentic-emergent-variables.md)
// ─────────────────────────────────────────────────────────────────────────────

/// LLM response for a `DecisionKind::QualityOutcome` call.
///
/// The LLM returns the *probability* that the task instance produced an issue;
/// the **engine** performs the per-case `Bernoulli(issue_probability × realism_strength)`
/// roll (Phase 2+). Caching this probability is safe: two cases sharing a cache
/// bucket still get independent occurrence outcomes via different RNG draws.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QualityOutcomeDecision {
    /// LLM's estimated probability this task instance has an issue, in [0.0, 1.0].
    pub issue_probability: f64,
    /// Free-text label for the issue kind (e.g., "Customer documentation incomplete").
    /// `None` when `issue_probability` is very low and the LLM sees no plausible issue.
    pub issue_kind: Option<String>,
    pub category: IssueCategory,
    pub severity: Severity,
    /// Additional delay in minutes added to the downstream enqueue time when
    /// the engine's Bernoulli roll fires an issue. 0.0 when no delay applies.
    /// Ignored entirely when the roll does not fire.
    pub added_delay_min: f64,
    /// `graph_node_id` of the task to rework to (Phase 2 ancestor-path check).
    /// `None` = issue with delay only, no rework re-enqueue.
    pub rework_to: Option<String>,
    /// ~1-sentence LLM reasoning summary for telemetry / trace export.
    pub reasoning_summary: String,
}

/// LLM response for a `DecisionKind::DurationModulator` call.
///
/// The engine clamps `multiplier` to `[0.5, 2.0]` after applying the realism
/// strength dial (Phase 5). `1.0` = baseline (no adjustment). Fallback returns
/// `multiplier: 1.0` (identity).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DurationModulatorDecision {
    /// Scaling factor for the sampled task duration. Engine-clamped to `[0.5, 2.0]`.
    pub multiplier: f64,
    /// ~1-sentence LLM reasoning summary for telemetry / trace export.
    pub reasoning_summary: String,
}

/// Classification of a quality issue. `#[serde(rename_all = "snake_case")]`
/// matches the JSON schema in the spec (§4.2) and the LLM prompt output format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueCategory {
    None,
    Data,
    Process,
    Resource,
    External,
}

/// Severity of a quality issue. `#[serde(rename_all = "snake_case")]` matches
/// the JSON schema in the spec (§4.2) and the LLM prompt output format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Low,
    Medium,
    High,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRunDetail {
    pub task_name: String,
    pub start_min: f64,
    pub duration_min: f64,
    pub finish_min: f64,
    pub issue_hits: usize,
    pub limitation_delay_min: f64,
    pub skipped: bool,
    pub resource_name: Option<String>,
    pub queue_wait_min: f64,
    pub labor_cost: f64,
    pub task_cost: f64,
    /// 1 for non-loop tasks; ≥1 within loops (counts which iteration this run is).
    /// Defaults to 1 when not populated by the graph executor.
    #[serde(default = "default_loop_iteration")]
    pub loop_iteration: usize,
    /// Process-instance (case) identity. `Some(0)` for all graph-executor runs
    /// in Phase 0a (single-case simulations). `None` for the legacy topo-sort
    /// DES path (`sim_engine.rs`) which has no concept of case identity.
    /// `#[serde(default)]` keeps older saved-session JSON loading cleanly.
    #[serde(default)]
    pub case_id: Option<u32>,
    /// Phase C: time spent waiting for the next shift window when the task's
    /// earliest start fell outside the assigned worker's schedule. Zero when
    /// the worker has no schedule (always-available). Distinct from
    /// queue_wait_min, which measures only "all workers busy" waits.
    #[serde(default)]
    pub total_shift_wait_min: f64,
    /// Phase D2: how many lower-priority (or longer) pending tasks this task
    /// was popped ahead of. 0 for FIFO and for tasks that did not queue at all
    /// (immediate start when the worker was free). Useful for diagnosing
    /// contention patterns and validating discipline behavior.
    #[serde(default)]
    pub queue_jump_count: usize,
    /// Agentic spec Phase 1 (finding #5): BPMN node id of the task that produced
    /// this run detail. Populated by the graph executor at completion time; `None`
    /// for topo-sort DES runs (which have no graph node identity). Used for
    /// telemetry display and (Phase 2) rework ancestor-path checks.
    /// `#[serde(default)]` keeps older saved-session JSON loading cleanly.
    #[serde(default)]
    pub graph_node_id: Option<String>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Phase E: TaskSpec reneging field (re-exported from parameter_set)
// ─────────────────────────────────────────────────────────────────────────────
// RenegingSpec and RenegingAction are defined in crate::parameter_set and
// re-used here via the existing pattern (GatewayBranchDep, JoinMode, etc.).

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RunResult {
    pub run_index: usize,
    /// Window makespan — wall-clock time at which the LAST in-flight case finished
    /// its last task in this run. When `simulation_window_minutes` is None (default),
    /// this is just the single case's cycle time (legacy semantics, unchanged).
    /// When arrival streams are active, see `case_cycle_times_min_completed_only` for
    /// per-case timings.
    pub total_duration_min: f64,
    pub issue_count: usize,
    pub limitation_hits: usize,
    pub limitation_delay_min: f64,
    pub bottleneck_task: String,
    pub verdict: Verdict,
    pub task_details: Vec<TaskRunDetail>,
    pub total_queue_wait_min: f64,
    pub tasks_with_queueing: usize,
    pub labor_cost: f64,
    pub task_cost: f64,
    pub total_cost: f64,
    #[serde(default)]
    pub gateway_visits: Vec<GatewayRunDetail>,
    #[serde(default)]
    pub failure_reason: Option<RunFailureReason>,
    /// Phase E: all reneging-related failure records for this run.
    /// `failure_reason` holds the primary failure (first non-reneging, or first
    /// abandonment if no gateway failure occurred). `failure_reasons` is additive
    /// — `#[serde(default)]` keeps backward-compat with pre-E JSON. For runs
    /// with no reneging tasks this vec is always empty, preserving D2 bit-parity.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failure_reasons: Vec<RunFailureReason>,

    // ── Phase B: per-case output ──────────────────────────────────────────────

    /// Phase B: per-case cycle time keyed by case_id. Populated only for cases
    /// whose last task finished by window end. Empty when simulation_window_minutes
    /// is None (single-case behavior).
    #[serde(default)]
    pub case_cycle_times_min_completed_only: BTreeMap<u32, f64>,
    /// Phase B: total cases launched in this run's window. None when arrival
    /// streams are not in use.
    #[serde(default)]
    pub arrivals_in_window: Option<usize>,
    /// Phase B: cases whose last task finished by window end.
    #[serde(default)]
    pub arrivals_completed_in_window: Option<usize>,
    /// Phase B: cases launched but whose last task did NOT finish by window end.
    /// Always 0 when arrival streams are not in use.
    #[serde(default)]
    pub cases_still_in_flight_at_window_end: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SummaryResult {
    pub min_duration_min: f64,
    pub max_duration_min: f64,
    pub avg_duration_min: f64,
    pub error_run_rate_pct: f64,
    pub avg_limitation_delay_min: f64,
    pub runs_with_limitations_pct: f64,
    pub verdict_counts: HashMap<Verdict, usize>,
    pub bottleneck_counts: HashMap<String, usize>,
    pub avg_queue_wait_min: f64,
    pub runs_with_queueing_pct: f64,
    pub resource_utilization: HashMap<String, f64>,
    pub min_labor_cost: f64,
    pub max_labor_cost: f64,
    pub avg_labor_cost: f64,
    pub min_task_cost: f64,
    pub max_task_cost: f64,
    pub avg_task_cost: f64,
    pub min_total_cost: f64,
    pub max_total_cost: f64,
    pub avg_total_cost: f64,
    /// gateway_id → branch_id → take rate (in [0.0, 1.0]).
    #[serde(default)]
    pub gateway_branch_rates: std::collections::HashMap<String, std::collections::HashMap<String, f64>>,
    /// gateway_id → loop-iteration statistics across runs.
    #[serde(default)]
    pub gateway_iteration_stats: std::collections::HashMap<String, IterationStats>,
    /// % of runs that failed for ANY gateway reason (cap-hit, unescapable loop, …).
    #[serde(default)]
    pub gateway_failure_run_rate_pct: f64,
    /// reason ("cap_hit" / "unescapable_loop") → count of runs.
    #[serde(default)]
    pub gateway_failures_by_reason: std::collections::HashMap<String, u32>,
    /// gateway_id → count of runs whose failure was attributable to that gateway.
    #[serde(default)]
    pub gateway_failures_by_gateway: std::collections::HashMap<String, u32>,

    // ── Phase B: per-case aggregation across runs ─────────────────────────────

    /// Phase B: min cycle time across all completed cases across all runs.
    /// `None` when arrival streams are not in use.
    #[serde(default)]
    pub min_case_cycle_time_min: Option<f64>,
    /// Phase B: max cycle time across all completed cases across all runs.
    /// `None` when arrival streams are not in use.
    #[serde(default)]
    pub max_case_cycle_time_min: Option<f64>,
    /// Phase B: mean cycle time across all completed cases across all runs.
    /// `None` when arrival streams are not in use.
    #[serde(default)]
    pub avg_case_cycle_time_min: Option<f64>,
    /// Phase B: p95 cycle time across all completed cases across all runs.
    /// `None` when arrival streams are not in use.
    #[serde(default)]
    pub p95_case_cycle_time_min: Option<f64>,
    /// Phase B: total completed cases summed across all runs.
    #[serde(default)]
    pub total_cases_completed_across_runs: usize,
    /// Phase B: total still-in-flight cases summed across all runs.
    #[serde(default)]
    pub total_cases_still_in_flight_across_runs: usize,
}

// ─────────────────────────────────────────────────────────────────────────────
// Agentic engine output
// ─────────────────────────────────────────────────────────────────────────────

/// Agentic-engine metrics attached to `SimulationOutput` when the agentic engine ran.
///
/// DES leaves `SimulationOutput.agentic_decisions` as `None`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgenticDecisions {
    /// Variance of per-actor utilization fractions across the run (0 = perfectly equal).
    pub utilization_variance: f64,
    /// Average skill-match score across all task assignments.
    pub skill_match_score_avg: f64,
    /// Total number of times the load-balancing policy moved work between actors.
    pub peer_pull_events: u32,
    /// `true` when the embedder was unavailable and skill match fell back to
    /// binary role-name eligibility.
    pub fallback_to_role_eligibility: bool,
    /// Per-actor traces for deeper inspection.
    pub per_actor: Vec<AgenticActorTrace>,

    // --- LLM-decision telemetry (Phase 1 of agentic engine) ---
    /// true after any DecisionPolicy error caused a fallback to parameter-set
    /// branch probabilities.
    #[serde(default)]
    pub fallback_to_static_gateway_probs: bool,
    /// Total LLM calls (includes fallbacks). Invariant:
    /// `llm_decision_count == decision_traces.len() + decision_traces_dropped`.
    #[serde(default)]
    pub llm_decision_count: u32,
    /// Sum of all per-call latencies, including those whose trace was capped out.
    #[serde(default)]
    pub llm_latency_ms_total: u64,
    #[serde(default)]
    pub mode_b_count: u32,
    /// Count of decisions made in Mode A (think_off). F1.5p3.mode_a_count from
    /// pass-3 codex review: pass-1 omitted this because Phase 1 had no Mode A,
    /// but Phase 1.5 makes it user-selectable.
    #[serde(default)]
    pub mode_a_count: u32,
    /// Ollama model used for decisions (e.g., "gemma4:e4b").
    #[serde(default)]
    pub model_used: String,
    /// Resolved gateway mode for this simulation ("think_on" | "think_off");
    /// empty string for DES runs. F1.5p3.mode_a_count + F1.5.2 from codex pass-2/3:
    /// surfaces the mode even when decision_traces is empty (e.g. cap=0).
    #[serde(default)]
    pub resolved_agentic_mode: String,
    /// true iff `decision_traces` was capped by PS_AGENTIC_TRACE_LIMIT.
    #[serde(default)]
    pub decision_traces_truncated: bool,
    /// Count of decisions that fired but whose trace was not appended.
    #[serde(default)]
    pub decision_traces_dropped: u32,
    /// Per-decision telemetry, capped at PS_AGENTIC_TRACE_LIMIT (default 1000).
    #[serde(default)]
    pub decision_traces: Vec<crate::ports::DecisionTrace>,

    // --- Phase 3 narration output ---
    /// Phase 3: end-of-simulation LLM-generated narration text.
    ///
    /// `None` when `PS_AGENTIC_NARRATION_ENABLED` is off (or
    /// `agentic_narration_enabled` is not `Some(true)`) or when the LLM call
    /// failed (graceful degrade — fallback returns empty text, which is then
    /// treated as absent). Also `None` for DES runs.
    #[serde(default)]
    pub narration_text: Option<String>,

    // --- Decision-cache telemetry (Phase 2B) ---
    /// Number of decisions served from cache (no LLM call made).
    #[serde(default)]
    pub cache_hit_count: u32,
    /// Number of decisions that required an LLM call (cache miss or cold).
    #[serde(default)]
    pub cache_miss_count: u32,
    /// Sum of `cache_original_latency_ms` across all cache hits — represents
    /// the total wall-clock time the cache saved by short-circuiting LLM calls.
    #[serde(default)]
    pub cache_total_latency_saved_ms: u64,

    // --- Agentic emergent-variable telemetry (Phase 1 types, Phase 2 wiring) ---
    // Counters aggregate across all Monte Carlo runs. Read by the agentic panel
    // in `static/simulation.js` (~line 1251). Not on RunResult — drill-down is
    // a future follow-up (spec §7).

    /// Total `QualityOutcome` LLM calls fired (including fallbacks). Phase 2
    /// increments this at each decision call site.
    #[serde(default)]
    pub quality_outcome_count: u32,
    /// Subset of `quality_outcome_count` where the engine's Bernoulli roll
    /// fired *and* a rework re-enqueue was performed. Phase 2 only.
    #[serde(default)]
    pub quality_outcome_rework_count: u32,
    /// Mean of effective `DurationModulator` multipliers across all runs. `1.0`
    /// when no `DurationModulator` calls have fired (identity default). Phase 3
    /// updates this; Phase 1 initialises it to 1.0 so the UI renders a sensible
    /// baseline without requiring an engine-wired call.
    ///
    /// `#[serde(default = "...")]` with a helper fn is needed because
    /// `#[serde(default)]` gives 0.0 for f64, but 1.0 is the identity value.
    #[serde(default = "default_duration_modulator_avg")]
    pub duration_modulator_avg: f64,
    /// Count of `QualityOutcome` decisions that fell back to the identity
    /// (issue_probability 0.0) because the LLM was unavailable or returned
    /// malformed output.
    #[serde(default)]
    pub quality_outcome_fallbacks: u32,
    /// Count of `DurationModulator` decisions that fell back to multiplier 1.0.
    #[serde(default)]
    pub duration_modulator_fallbacks: u32,

    // --- Token-counting telemetry (cloud-API cost estimation) ---
    // "Projected, ignore cache": every decision is counted at its representative
    // token cost (real on a miss, replayed from the cache entry on a hit), so
    // the figures estimate what a cloud LLM would be billed without caching.
    /// Total projected input (prompt) tokens across all simulator LLM
    /// decisions, summed over every Monte Carlo run.
    #[serde(default)]
    pub sim_input_tokens_total: u64,
    /// Total projected output (generated) tokens across all simulator LLM
    /// decisions, summed over every Monte Carlo run.
    #[serde(default)]
    pub sim_output_tokens_total: u64,
    /// Median projected input tokens for a single Monte Carlo run. 0 when no
    /// LLM decisions fired (DES engine or non-graph model).
    #[serde(default)]
    pub sim_input_tokens_per_run_median: u64,
    /// Median projected output tokens for a single Monte Carlo run.
    #[serde(default)]
    pub sim_output_tokens_per_run_median: u64,
}

/// Per-actor Monte Carlo averages from an agentic simulation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgenticActorTrace {
    pub actor_name: String,
    pub avg_tasks_completed: f64,
    pub avg_skill_match_score: f64,
    pub avg_idle_seconds: f64,
    pub avg_pulled_from_peers: f64,
}

// ─────────────────────────────────────────────────────────────────────────────
// SimulationOutput
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct SimulationOutput {
    pub runs: Vec<RunResult>,
    pub summary: SummaryResult,
    /// Agentic-engine output metrics. `None` for DES runs.
    pub agentic_decisions: Option<AgenticDecisions>,
    /// Number of runs originally requested (`n_runs`). Equals `runs.len()` for a
    /// normal completion; greater than `runs.len()` when the run was cancelled
    /// mid-flight. `0` on legacy/default-constructed values — renderers treat
    /// `0` as "fall back to `runs.len()`" so the total never reads as zero.
    pub requested_runs: usize,
    /// `true` when the simulation stopped early because its `CancelToken` was
    /// set. Drives the "stopped after X/N runs — partial results" banner.
    pub was_cancelled: bool,
}

// ─────────────────────────────────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// Verify that JSON produced before Phase B (no new fields) deserializes
    /// cleanly into `RunResult` with all Phase B fields at their defaults.
    #[test]
    fn run_result_legacy_json_deserialises_without_phase_b_fields() {
        let json = r#"{
            "run_index": 1,
            "total_duration_min": 42.5,
            "issue_count": 0,
            "limitation_hits": 0,
            "limitation_delay_min": 0.0,
            "bottleneck_task": "Bake",
            "verdict": "Smooth",
            "task_details": [],
            "total_queue_wait_min": 0.0,
            "tasks_with_queueing": 0,
            "labor_cost": 10.0,
            "task_cost": 5.0,
            "total_cost": 15.0
        }"#;
        let run: RunResult = serde_json::from_str(json)
            .expect("legacy RunResult JSON should deserialise successfully");
        assert_eq!(run.total_duration_min, 42.5);
        // Phase B fields must default cleanly.
        assert!(run.case_cycle_times_min_completed_only.is_empty(),
            "legacy JSON: case_cycle_times_min_completed_only should be empty");
        assert!(run.arrivals_in_window.is_none(),
            "legacy JSON: arrivals_in_window should be None");
        assert!(run.arrivals_completed_in_window.is_none(),
            "legacy JSON: arrivals_completed_in_window should be None");
        assert_eq!(run.cases_still_in_flight_at_window_end, 0,
            "legacy JSON: cases_still_in_flight_at_window_end should be 0");
    }

    #[test]
    fn time_unit_to_minutes_converts_each_unit() {
        assert_eq!(TimeUnit::Seconds.to_minutes(120.0), 2.0);
        assert_eq!(TimeUnit::Minutes.to_minutes(7.5), 7.5);
        assert_eq!(TimeUnit::Hours.to_minutes(2.0), 120.0);
        assert_eq!(TimeUnit::Days.to_minutes(1.0), 1440.0);
    }

    #[test]
    fn weekday_offset_from_monday_is_zero_indexed() {
        assert_eq!(Weekday::Monday.offset_from_monday(), 0);
        assert_eq!(Weekday::Tuesday.offset_from_monday(), 1);
        assert_eq!(Weekday::Wednesday.offset_from_monday(), 2);
        assert_eq!(Weekday::Thursday.offset_from_monday(), 3);
        assert_eq!(Weekday::Friday.offset_from_monday(), 4);
        assert_eq!(Weekday::Saturday.offset_from_monday(), 5);
        assert_eq!(Weekday::Sunday.offset_from_monday(), 6);
    }

    #[test]
    fn scheduling_mode_display_round_trips_through_from_str() {
        use std::str::FromStr;
        assert_eq!(SchedulingMode::ResourceAware.to_string(), "resource-aware");
        assert_eq!(SchedulingMode::Legacy.to_string(), "legacy");

        // FromStr accepts several spellings + is case/whitespace tolerant.
        for s in ["resource-aware", "resource_aware", "ResourceAware", "  RESOURCE-AWARE "] {
            assert_eq!(SchedulingMode::from_str(s).unwrap(), SchedulingMode::ResourceAware);
        }
        assert_eq!(SchedulingMode::from_str("legacy").unwrap(), SchedulingMode::Legacy);

        // Unknown value yields a descriptive error.
        let err = SchedulingMode::from_str("turbo").unwrap_err();
        assert!(err.contains("unknown scheduling mode 'turbo'"));
    }

    #[test]
    fn verdict_label_covers_all_variants() {
        assert_eq!(Verdict::Smooth.label(), "✅ Smooth");
        assert_eq!(Verdict::MinorIssues.label(), "⚠️ Minor issues");
        assert_eq!(Verdict::MajorIssues.label(), "❌ Major issues");
    }
}
