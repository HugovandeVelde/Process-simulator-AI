//! Agentic Simulation engine.
//!
//! Task assignment is unconditionally LLM-driven at dispatch time via
//! `dispatch_task_with_policy` inside the graph executor (Phase 2C).
//! The legacy `WeightedComposite` planning path was removed in the Phase 2C
//! cleanup follow-up; `PS_AGENTIC_TASK_ASSIGNMENT` is no longer read.
//!
//! v2 hooks reserved (field exists, not yet used in routing):
//!   - `AgentState.fatigue: f64`
//!   - `AgentState.recent_partners: Vec<String>`
//!   - `FatiguePolicy`, `HandoffAffinityPolicy` — documented placeholders

use std::borrow::Cow;
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures::stream::StreamExt;

use simulator_domain::model::ProcessModel;
#[cfg(test)]
use simulator_domain::parameter_set::JoinMode;
use simulator_domain::sim_io::{
    AgenticActorTrace, AgenticDecisions, ActorSpec, RunResult, SimulationInput,
    SimulationOutput, SummaryResult,
};
use simulator_domain::ports::{ProgressCallback, SimulationEngine, SimulationEngineKind};
// The domain-level DecisionPolicy for LLM gateway decisions.
use simulator_domain::ports::{DecisionMode, DecisionPolicy};
use crate::sim_engine::run_single_with_seed;
use crate::decision_stats::DecisionStats;
use crate::trace_export::{SimulationMetadata, TraceExporter};

// ─────────────────────────────────────────────────────────────────────────────
// Agent state
// ─────────────────────────────────────────────────────────────────────────────

/// Per-actor runtime state during one agentic Monte Carlo run.
#[derive(Debug, Clone)]
pub struct AgentState {
    pub name: String,
    /// Tasks currently queued for this actor (names).
    pub queue: Vec<String>,
    /// Clock time at which this actor becomes free.
    pub free_at: f64,
    /// Total work time accumulated (minutes).
    #[allow(dead_code)]
    pub work_time: f64,
    /// Number of times a peer pulled work to this actor via load balancing.
    pub pulled_from_peers: u32,
    // ── v2 hooks (reserved — not used in v1 scoring) ─────────────────────
    /// Worker fatigue factor in [0.0, 1.0].  Always 0.0 in v1.
    #[allow(dead_code)]
    pub fatigue: f64,
    /// Names of recent collaboration partners for handoff affinity.  Empty in v1.
    #[allow(dead_code)]
    pub recent_partners: Vec<String>,
    /// Ring of the last ≤10 task names completed by this actor (oldest first).
    /// Populated during the post-execution pass in `run_single_iteration`.
    /// Consumed by P2C.B's `dispatch_task_with_policy`; unused in this commit.
    #[allow(dead_code)]
    pub recent_completions: VecDeque<String>,
    /// Phase 3.2: SlowDown's effect — when present, the NEXT task completion's
    /// fatigue gain is multiplied by this factor. Reset to None after use so
    /// only the single task immediately following a SlowDown is affected.
    pub pending_fatigue_modifier: Option<f64>,
}

impl AgentState {
    fn new(name: String) -> Self {
        Self {
            name,
            queue: Vec::new(),
            free_at: 0.0,
            work_time: 0.0,
            pulled_from_peers: 0,
            fatigue: 0.0,
            recent_partners: Vec::new(),
            recent_completions: VecDeque::new(),
            pending_fatigue_modifier: None,
        }
    }

    /// Push a completed task name into the ring buffer, capping at 10 entries.
    ///
    /// When the buffer is already at capacity (10), the oldest entry is dropped
    /// from the front before the new one is appended to the back. This keeps
    /// insertion O(1) via VecDeque's amortized push_back / pop_front.
    pub fn push_completion(&mut self, task_name: String) {
        if self.recent_completions.len() >= 10 {
            self.recent_completions.pop_front();
        }
        self.recent_completions.push_back(task_name);
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Agentic engine
// ─────────────────────────────────────────────────────────────────────────────

/// Agentic Simulation engine.
///
/// Uses a `DecisionPolicy` (the domain-port) to route XOR gateway decisions via
/// the LLM when running a graph-equipped model. Falls back to probabilistic
/// DES sampling when the policy returns an error (via `FallbackDecisionPolicy`).
///
/// No `Default` impl — there is no sensible zero-value for `decision_policy`.
/// Accidental no-policy construction would silently produce an engine that can
/// never query the LLM, hiding wiring bugs (F3 from pass-7 codex review).
pub struct AgenticEngine {
    decision_policy: Arc<dyn DecisionPolicy>,
    trace_limit: usize,
}

impl AgenticEngine {
    /// Construct an `AgenticEngine` with the given decision policy and trace cap.
    pub fn new(decision_policy: Arc<dyn DecisionPolicy>, trace_limit: usize) -> Self {
        Self { decision_policy, trace_limit }
    }
}

impl SimulationEngine for AgenticEngine {
    fn run_with_progress(
        &self,
        model: &ProcessModel,
        input: &SimulationInput,
        n_runs: usize,
        progress: Option<ProgressCallback>,
        cancel: Option<simulator_domain::ports::CancelToken>,
    ) -> SimulationOutput {
        run_abs_with_policy(
            model,
            input,
            n_runs,
            Arc::clone(&self.decision_policy),
            self.trace_limit,
            progress,
            cancel,
        )
    }

    fn kind(&self) -> SimulationEngineKind {
        SimulationEngineKind::Agentic
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Mode resolution
// ─────────────────────────────────────────────────────────────────────────────

/// Resolve a decision mode from a `think_on`/`think_off` env var.
///
/// Unset → `default`. Unrecognised values emit a stderr warning and fall back
/// to `default` (the env-var coercion pattern used across this codebase).
pub(crate) fn resolve_mode_env(env_key: &str, default: DecisionMode) -> DecisionMode {
    match std::env::var(env_key) {
        Err(_) => default,
        Ok(raw) => match raw.trim().to_ascii_lowercase().as_str() {
            "think_off" => DecisionMode::ThinkOff,
            "think_on" => DecisionMode::ThinkOn,
            other => {
                let fallback = match default {
                    DecisionMode::ThinkOff => "think_off",
                    DecisionMode::ThinkOn => "think_on",
                };
                eprintln!(
                    "[agentic] WARNING: unrecognised {env_key}={other:?} \
                     (expected \"think_on\" or \"think_off\"); falling back to {fallback}"
                );
                default
            }
        },
    }
}

/// Resolves the gateway decision mode for a simulation run.
///
/// Priority order:
/// 1. `input.agentic_gateway_mode` (per-request override)
/// 2. `PS_AGENTIC_GATEWAY_MODE_DEFAULT` env var ("think_on" | "think_off")
/// 3. `DecisionMode::ThinkOn` (safe default)
fn resolve_gateway_mode(input: &SimulationInput) -> DecisionMode {
    input
        .agentic_gateway_mode
        .unwrap_or_else(|| resolve_mode_env("PS_AGENTIC_GATEWAY_MODE_DEFAULT", DecisionMode::ThinkOn))
}

// ─────────────────────────────────────────────────────────────────────────────
// Phase 3 — feature-flag resolvers
// ─────────────────────────────────────────────────────────────────────────────

/// Resolve a per-request boolean flag with an env-var fallback.
///
/// Priority: `per_request` (when `Some`) → truthy env var ("on"/"true"/"1") →
/// `false` (safe default).
fn resolve_bool_flag(per_request: Option<bool>, env_key: &str) -> bool {
    per_request.unwrap_or_else(|| {
        std::env::var(env_key)
            .ok()
            .map(|s| matches!(s.trim().to_lowercase().as_str(), "on" | "true" | "1"))
            .unwrap_or(false)
    })
}

/// Resolve whether the task-refusal LLM surface is enabled for this simulation.
pub(crate) fn refusal_enabled(input: &SimulationInput) -> bool {
    resolve_bool_flag(input.agentic_refusal_enabled, "PS_AGENTIC_REFUSAL_ENABLED")
}

/// Resolve whether the pace/fatigue LLM surface is enabled for this simulation.
pub(crate) fn pace_enabled(input: &SimulationInput) -> bool {
    resolve_bool_flag(input.agentic_pace_enabled, "PS_AGENTIC_PACE_ENABLED")
}

/// Resolve whether the end-of-simulation narration LLM surface is enabled.
pub(crate) fn narration_enabled(input: &SimulationInput) -> bool {
    resolve_bool_flag(input.agentic_narration_enabled, "PS_AGENTIC_NARRATION_ENABLED")
}

/// Resolves the task-assignment decision mode (Phase 2C.B).
///
/// `PS_AGENTIC_TASK_MODE_DEFAULT` env var → `DecisionMode::ThinkOff` (default —
/// snap decisions; simpler reasoning surface than gateway routing per spec §6).
pub(crate) fn resolve_task_mode() -> DecisionMode {
    resolve_mode_env("PS_AGENTIC_TASK_MODE_DEFAULT", DecisionMode::ThinkOff)
}

/// When `PS_AGENTIC_DEBUG` is truthy, emit phase markers to stderr so operators
/// can see how far an agentic run gets before stalling (pairs with the
/// `[ollama-bridge]` logs in adapters-llm). Cheap string compare per call site.
fn agentic_debug() -> bool {
    std::env::var("PS_AGENTIC_DEBUG")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"))
        .unwrap_or(false)
}

// ─────────────────────────────────────────────────────────────────────────────
// Parallel concurrency resolution
// ─────────────────────────────────────────────────────────────────────────────

/// Resolve the maximum parallel run concurrency for the agentic Monte Carlo loop.
///
/// **Defaults to 1 (serial).** The parallel run loop runs each iteration on a
/// `spawn_blocking` thread, and the decision policy's sync→async bridge
/// (`tokio::task::block_in_place` + `Handle::block_on`) is only valid on a
/// runtime *worker* thread — nesting it inside `spawn_blocking` deadlocks the
/// moment a real (non-fallback) Ollama call waits on the IO driver. This stayed
/// hidden while LLM responses failed fast (e.g. the markdown-fence parse bug)
/// and surfaced as a hard hang once calls began succeeding. Until the parallel
/// bridge is reworked, serial is the correct default: the serial loop runs each
/// iteration on the worker thread that invoked the engine, where `block_in_place`
/// is valid.
///
/// `PS_AGENTIC_RUN_PARALLEL` remains an explicit opt-in (e.g. for the eventual
/// reworked path or for workloads where every call falls back). Values > 1 emit
/// a stderr warning because of the known deadlock above.
fn resolve_run_parallel() -> usize {
    if let Some(v) = std::env::var("PS_AGENTIC_RUN_PARALLEL")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
    {
        return v.max(1);
    }
    // Default: align with Ollama's parallel slot count, capped at 4. Parallelism
    // is across RUNS (not within a run). Safe now that Ollama HTTP runs on the
    // dedicated bridge runtime (see OllamaDecisionPolicy::call_ollama_async) —
    // the parallel loop's block_on no longer waits on the ambient IO driver.
    // Set PS_AGENTIC_RUN_PARALLEL=1 to force serial.
    let ollama_p = std::env::var("OLLAMA_NUM_PARALLEL")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(4);
    ollama_p.min(4).max(1)
}

// ─────────────────────────────────────────────────────────────────────────────
// Per-run iteration output (carries ABS metric contributions alongside RunResult)
// ─────────────────────────────────────────────────────────────────────────────

/// Everything produced by a single Monte Carlo iteration that needs to be merged
/// back into the engine-level aggregators. Separating this from `RunResult` lets
/// both the serial and the parallel run loop return the same data shape without
/// sharing mutable state mid-flight.
struct IterationOutput {
    run_result: RunResult,
    /// Per-run contributions to engine-level ABS metric aggregators.
    /// peer_pull_events and executed_skill_score_sum default to 0 post-removal;
    /// Phase 3+ may revive richer metrics.
    peer_pull_events: u32,
    /// (actor_name, tasks_completed, skill_score_sum, idle_seconds, pulled_from_peers)
    actor_contributions: Vec<(String, u32, f64, f64, u32)>,
    executed_skill_score_sum: f64,
    executed_task_count: u32,
    local_stats: DecisionStats,
}

// ─────────────────────────────────────────────────────────────────────────────
// Core agentic Monte Carlo loop
// ─────────────────────────────────────────────────────────────────────────────

/// Agentic Monte Carlo loop with LLM gateway decision routing (Phase 1 + 2A).
///
/// Agentic-first dispatch: every model runs through
/// `graph_executor::execute_run_with_decision_policy` so the per-task LLM
/// hooks (assignment, refusal, pace, quality, duration) always fire.
/// - Models with a real BPMN graph use it directly (XOR gateways routed by
///   the LLM when gateway params exist).
/// - Models without a graph (markdown-only / manual) get a minimal graph
///   synthesized from the parameter-set tasks once per simulation (see
///   `simulator_domain::graph_synthesis`). No gateway params are synthesized,
///   so gateway routing only happens when real gateways exist.
/// - `run_single_with_seed` (legacy DES sub-run, no LLM) remains reachable
///   only via the `PS_GATEWAY_ENGINE=off` kill-switch or when the input has
///   no tasks at all (synthesis returns `None`).
///
/// Phase 2A: when a tokio multi-thread runtime is active AND `n_runs > 1` AND
/// `max_concurrency > 1`, iterations execute concurrently via
/// `futures::stream::buffer_unordered`. Results are sorted by `run_idx` after
/// completion so the output is bit-identical to the serial path for the same
/// `(base_seed, run_idx)` pair.
///
/// When no tokio runtime is active (sync `#[test]` contexts), falls back to
/// the serial Phase 1 loop so existing tests continue to work without any
/// tokio runtime requirement.
fn run_abs_with_policy(
    model: &ProcessModel,
    input: &SimulationInput,
    n_runs: usize,
    decision_policy: Arc<dyn DecisionPolicy>,
    trace_limit: usize,
    progress: Option<ProgressCallback>,
    cancel: Option<simulator_domain::ports::CancelToken>,
) -> SimulationOutput {
    let n = n_runs.max(1);
    // `fallback_to_role_eligibility` reflects whether the embedder was skipped —
    // the field is still populated by web.rs when an embedding model is configured.
    // The agentic engine no longer uses the affinity map itself (removed with
    // WeightedComposite in Phase 2C cleanup), but the flag is preserved for telemetry.
    let fallback = input.actor_task_affinity.is_none();

    if input.actors.is_empty() {
        return empty_abs_output(fallback);
    }

    // Agentic-first: models without a BPMN graph get a minimal executable
    // graph synthesized from the parameter-set tasks, once per simulation,
    // so every iteration runs the graph executor (and with it all per-task
    // LLM hooks). Borrowed when a real graph exists — zero clone cost on the
    // BPMN path. Cancellation threading below is untouched: this block runs
    // before loop dispatch and adds no blocking points.
    let effective_model: Cow<'_, ProcessModel> = if model.graph.is_some() {
        Cow::Borrowed(model)
    } else if let Some((synth, diag)) =
        simulator_domain::graph_synthesis::synthesize_graph_from_tasks_with_diagnostics(
            &input.tasks,
        )
    {
        if agentic_debug() {
            eprintln!(
                "[agentic] synthesized graph: nodes={} edges={} unknown_deps={} \
                 cyclic_degraded={} dup_names={} ignored_branch_deps={}",
                synth.nodes.len(),
                synth.edges.len(),
                diag.unknown_dependencies.len(),
                diag.cyclic_tasks_degraded.len(),
                diag.duplicate_task_names.len(),
                diag.ignored_branch_dependencies.len(),
            );
        }
        let mut synthesized_model = model.clone();
        synthesized_model.graph = Some(synth);
        Cow::Owned(synthesized_model)
    } else {
        // No tasks → nothing to synthesize; the legacy sub-run handles it.
        Cow::Borrowed(model)
    };
    let model = &*effective_model;

    // Resolve gateway mode once for this entire simulation.
    let resolved_mode = resolve_gateway_mode(input);

    // Phase 2A: detect tokio runtime. No runtime (sync test path) → serial.
    let max_concurrency = resolve_run_parallel();
    let runtime_available = tokio::runtime::Handle::try_current().is_ok();
    let use_parallel = max_concurrency > 1 && runtime_available && n > 1;

    // Phase 5: construct the trace exporter once per simulation when
    // PS_AGENTIC_TRACE_EXPORT_DIR is set. Wrap in Arc<Mutex> so it can be
    // shared across parallel worker threads without copying.
    // Errors opening the file are silently ignored — a missing or
    // unwriteable export dir must not crash the simulation.
    let exporter: Option<Arc<Mutex<TraceExporter>>> = std::env::var("PS_AGENTIC_TRACE_EXPORT_DIR")
        .ok()
        .filter(|d| !d.trim().is_empty())
        .and_then(|d| {
            let metadata = SimulationMetadata {
                model_name: std::env::var("PS_AGENTIC_MODEL")
                    .unwrap_or_else(|_| "<unnamed>".into()),
                // parameter_set_hash: straightforward access not available here;
                // "n/a" is acceptable for Phase 5 — add a real hash in a follow-up
                // if consumers require it for cross-run matching.
                parameter_set_hash: "n/a".into(),
                n_runs,
                env_snapshot: serde_json::json!({
                    "PS_AGENTIC_MODEL": std::env::var("PS_AGENTIC_MODEL").unwrap_or_default(),
                    "PS_AGENTIC_NUM_CTX": std::env::var("PS_AGENTIC_NUM_CTX").unwrap_or_default(),
                    "PS_AGENTIC_GATEWAY_MODE_DEFAULT": std::env::var("PS_AGENTIC_GATEWAY_MODE_DEFAULT").unwrap_or_default(),
                }),
            };
            TraceExporter::open_for_simulation(&d, metadata).ok()
        })
        .map(|e| Arc::new(Mutex::new(e)));

    // Clone the Arc so we can use it for the post-run narration call after
    // the parallel/serial loop (which may move the original Arc).
    let policy_for_narration = Arc::clone(&decision_policy);

    // Execute all iterations — parallel or serial.
    let indexed: Vec<(usize, IterationOutput)> = if use_parallel {
        run_loop_parallel(
            model, input, n, max_concurrency, trace_limit,
            decision_policy, resolved_mode, exporter.clone(), progress,
            cancel.clone(),
        )
    } else {
        run_loop_serial(
            model, input, n, trace_limit,
            &*decision_policy, resolved_mode, exporter.clone(), progress,
            cancel.clone(),
        )
    };

    // Cooperative cancellation: the loops above stop early when the token is
    // set. The token latches (never un-sets), so reading it after the loop is a
    // reliable "was this run cancelled?" signal. `completed_runs` (= indexed
    // length) becomes the denominator for every per-actor average below so a
    // partial run is not diluted by runs that never executed.
    let was_cancelled = simulator_domain::ports::is_cancelled(&cancel);
    let completed_runs = indexed.len();

    // Merge results — both paths return (run_idx, IterationOutput) sorted by run_idx.
    let mut all_runs: Vec<RunResult> = Vec::with_capacity(n);
    // Phase 5: attach the exporter to global_stats so the narration trace
    // (recorded via global_stats.record() in consult_narration_policy) also
    // streams to disk before finalise() is called.
    let mut global_stats = if let Some(exp) = exporter.clone() {
        DecisionStats::new(trace_limit).with_exporter(exp)
    } else {
        DecisionStats::new(trace_limit)
    };
    let mut total_peer_pull_events: u32 = 0;
    let mut total_skill_score_sum: f64 = 0.0;
    let mut total_task_assignments: u32 = 0;

    let mut actor_tasks_completed: BTreeMap<String, u32> = BTreeMap::new();
    let mut actor_skill_score_sum: BTreeMap<String, f64> = BTreeMap::new();
    let mut actor_idle_time_sum: BTreeMap<String, f64> = BTreeMap::new();
    let mut actor_pulled_from_peers: BTreeMap<String, u32> = BTreeMap::new();

    for actor in &input.actors {
        actor_tasks_completed.insert(actor.name.clone(), 0);
        actor_skill_score_sum.insert(actor.name.clone(), 0.0);
        actor_idle_time_sum.insert(actor.name.clone(), 0.0);
        actor_pulled_from_peers.insert(actor.name.clone(), 0);
    }

    for (_idx, iter_out) in indexed {
        total_peer_pull_events += iter_out.peer_pull_events;
        total_skill_score_sum += iter_out.executed_skill_score_sum;
        total_task_assignments += iter_out.executed_task_count;

        for (name, completed, skill_sum, idle_secs, pulls) in iter_out.actor_contributions {
            *actor_tasks_completed.entry(name.clone()).or_insert(0) += completed;
            *actor_skill_score_sum.entry(name.clone()).or_insert(0.0) += skill_sum;
            *actor_idle_time_sum.entry(name.clone()).or_insert(0.0) += idle_secs;
            *actor_pulled_from_peers.entry(name.clone()).or_insert(0) += pulls;
        }

        global_stats.merge(iter_out.local_stats);
        all_runs.push(iter_out.run_result);
    }

    // Sort decision_traces by (run_idx, seq_in_run) for deterministic output.
    global_stats.traces.sort_by_key(|t| (t.run_idx.unwrap_or(u32::MAX), t.seq_in_run.unwrap_or(u32::MAX)));

    // Summarize.
    let summary = crate::sim_engine::summarize_runs_pub(&all_runs);
    let utilization_variance = compute_utilization_variance(&all_runs, &input.actors);
    let avg_skill = if total_task_assignments > 0 {
        total_skill_score_sum / total_task_assignments as f64
    } else {
        0.0
    };

    // Per-run averages divide by the number of runs that actually completed,
    // NOT the requested `n` — otherwise a cancelled run dilutes every average by
    // the runs that never executed (Codex finding #3). `max(1)` guards the
    // zero-completed-runs case (cancelled before any run finished); the sums are
    // all 0 there anyway, so the averages correctly read as 0.
    let run_denominator = completed_runs.max(1) as f64;
    let per_actor: Vec<AgenticActorTrace> = input
        .actors
        .iter()
        .map(|a| {
            let n_completed = *actor_tasks_completed.get(&a.name).unwrap_or(&0);
            let skill_sum = *actor_skill_score_sum.get(&a.name).unwrap_or(&0.0);
            let idle_sum = *actor_idle_time_sum.get(&a.name).unwrap_or(&0.0);
            let pulls = *actor_pulled_from_peers.get(&a.name).unwrap_or(&0);
            let avg_skill_score =
                if n_completed > 0 { skill_sum / n_completed as f64 } else { 0.0 };
            AgenticActorTrace {
                actor_name: a.name.clone(),
                avg_tasks_completed: n_completed as f64 / run_denominator,
                avg_skill_match_score: avg_skill_score,
                avg_idle_seconds: idle_sum / run_denominator,
                avg_pulled_from_peers: pulls as f64 / run_denominator,
            }
        })
        .collect();

    // Phase 3.3: build a condensed simulation summary and call the narration surface
    // once at the end — opt-in via PS_AGENTIC_NARRATION_ENABLED or
    // input.agentic_narration_enabled.
    let all_runs_summary = serde_json::json!({
        "n_runs": all_runs.len(),
        "avg_duration_min": summary.avg_duration_min,
        "gateway_decisions": global_stats.llm_decision_count,
        "fallback_count": global_stats.fallback_count,
        "cache_hit_count": global_stats.cache_hit_count,
        "actor_summaries": per_actor.iter().map(|a| serde_json::json!({
            "name": a.actor_name,
            "avg_tasks_completed": a.avg_tasks_completed,
            "avg_idle_seconds": a.avg_idle_seconds,
        })).collect::<Vec<_>>(),
    });

    let narration_text: Option<String> = if narration_enabled(input) {
        consult_narration_policy(
            &*policy_for_narration,
            trace_limit,
            &mut global_stats,
            model,
            &all_runs_summary,
        )
    } else {
        None
    };

    // Phase 5: flush the export file. Called after narration so the narration
    // trace (recorded via global_stats.record()) is also flushed.
    if let Some(exp) = &exporter {
        let _ = exp.lock().expect("exporter").finalise();
    }

    // Token-counting: per-run medians are taken over the per-run projected
    // totals collected during merge (narration, recorded on global_stats after
    // merge, is intentionally excluded — it is not a per-run cost).
    let per_run_token_medians = global_stats.per_run_token_medians();

    let agentic_decisions = AgenticDecisions {
        utilization_variance,
        skill_match_score_avg: avg_skill,
        peer_pull_events: total_peer_pull_events,
        fallback_to_role_eligibility: fallback,
        per_actor,
        // LLM-decision telemetry from merged DecisionStats:
        decision_traces: global_stats.traces,
        decision_traces_truncated: global_stats.traces_truncated,
        decision_traces_dropped: global_stats.traces_dropped,
        llm_decision_count: global_stats.llm_decision_count,
        llm_latency_ms_total: global_stats.llm_latency_ms_total,
        mode_b_count: global_stats.mode_b_count,
        mode_a_count: global_stats.mode_a_count,
        fallback_to_static_gateway_probs: global_stats.fallback_count > 0,
        // Decision-cache telemetry (Phase 2B):
        cache_hit_count: global_stats.cache_hit_count,
        cache_miss_count: global_stats.cache_miss_count,
        cache_total_latency_saved_ms: global_stats.cache_total_latency_saved_ms,
        model_used: std::env::var("PS_AGENTIC_MODEL")
            .unwrap_or_else(|_| "gemma4:e4b".into()),
        resolved_agentic_mode: match resolved_mode {
            DecisionMode::ThinkOn => "think_on".into(),
            DecisionMode::ThinkOff => "think_off".into(),
        },
        // Phase 3.3: populated above when narration is enabled.
        narration_text,
        // Agentic emergent-variable aggregate telemetry (Phase 1 types, Phase 2/3 wiring).
        // Phase 2: quality_outcome_* populated from merged DecisionStats.
        // Phase 3: duration_modulator_* derived from merged DecisionStats. The
        // average is sum/count over all modulator decisions across runs; 1.0
        // (identity) when none fired, so the field reads as "no modulation".
        quality_outcome_count: global_stats.quality_outcome_count,
        quality_outcome_rework_count: global_stats.quality_outcome_rework_count,
        duration_modulator_avg: if global_stats.duration_modulator_count > 0 {
            global_stats.duration_modulator_sum / global_stats.duration_modulator_count as f64
        } else {
            1.0
        },
        quality_outcome_fallbacks: global_stats.quality_outcome_fallbacks,
        duration_modulator_fallbacks: global_stats.duration_modulator_fallbacks,
        // Token-counting (cost estimation). Totals are projected (cache-ignored)
        // sums; the medians are over per-Monte-Carlo-run projected totals.
        sim_input_tokens_total: global_stats.projected_input_tokens,
        sim_output_tokens_total: global_stats.projected_output_tokens,
        sim_input_tokens_per_run_median: per_run_token_medians.0,
        sim_output_tokens_per_run_median: per_run_token_medians.1,
    };

    SimulationOutput {
        runs: all_runs,
        summary,
        agentic_decisions: Some(agentic_decisions),
        requested_runs: n,
        was_cancelled,
    }
}

/// Phase 3.3: build a condensed summary of all Monte Carlo runs, then call the
/// `DecisionPolicy` once with `DecisionKind::TraceNarration`. Returns `Some(text)`
/// on success, `None` on failure or when the response is empty/whitespace.
///
/// A `DecisionTrace` is recorded into `stats` regardless of outcome so the
/// telemetry pipeline captures the attempt even when the narration falls back.
/// `narration_text` on `AgenticDecisions` is set independently from the trace.
fn consult_narration_policy(
    policy: &dyn DecisionPolicy,
    _trace_limit: usize,
    stats: &mut DecisionStats,
    model: &ProcessModel,
    summary: &serde_json::Value,
) -> Option<String> {
    use simulator_domain::ports::{
        Decision, DecisionContext, DecisionKind, DecisionMode,
    };

    let mut rng = crate::sim_engine::seed_rng_for_run(0, 0);
    let mut decision_ctx = DecisionContext {
        iteration: 0,
        clock: 0.0,
        mode: DecisionMode::ThinkOff, // narration defaults to Mode A
        model,
        state_snapshot: summary.clone(),
        rng: &mut rng,
        fallback_branch_probs: &[],
        num_ctx_override: None,
        num_predict_override: None,
    };

    let kind = DecisionKind::TraceNarration { simulation_summary: summary.clone() };
    match policy.decide(&mut decision_ctx, kind) {
        Ok((Decision::Narration { text }, trace)) => {
            stats.record(trace);
            if text.trim().is_empty() { None } else { Some(text) }
        }
        Ok((_, trace)) => {
            // Unexpected decision variant — record trace for telemetry, return None.
            stats.record(trace);
            None
        }
        Err(_) => None, // FallbackDecisionPolicy absorbs errors; defensive path
    }
}

/// Serial run loop — used when no tokio runtime is active (sync test paths) or
/// when `max_concurrency <= 1`. Identical to Phase 1 behavior: each iteration
/// runs synchronously in sequence.
///
/// Returns `(run_idx, IterationOutput)` sorted by `run_idx` (natural order).
fn run_loop_serial(
    model: &ProcessModel,
    input: &SimulationInput,
    n: usize,
    trace_limit: usize,
    decision_policy: &dyn DecisionPolicy,
    resolved_mode: DecisionMode,
    exporter: Option<Arc<Mutex<TraceExporter>>>,
    progress: Option<ProgressCallback>,
    cancel: Option<simulator_domain::ports::CancelToken>,
) -> Vec<(usize, IterationOutput)> {
    let mut results = Vec::with_capacity(n);
    for run_idx in 1..=n {
        // Cooperative cancellation: check before starting each run so a run in
        // progress always finishes and the returned set covers completed runs only.
        if simulator_domain::ports::is_cancelled(&cancel) {
            break;
        }
        let iter_out = run_single_iteration(
            model, input, run_idx, trace_limit,
            decision_policy, resolved_mode, exporter.clone(),
        );
        results.push((run_idx, iter_out));
        if let Some(cb) = progress.as_ref() {
            if is_agentic_progress_tick(run_idx, n) {
                cb(run_idx);
            }
        }
    }
    results
}

/// Same throttle rule as `sim_engine::is_progress_tick` — duplicated here as a
/// private helper rather than re-exported to keep `sim_engine`'s API surface
/// minimal. Reports every `max(1, n/100)` runs and always on the final run.
fn is_agentic_progress_tick(completed: usize, n: usize) -> bool {
    let step = (n / 100).max(1);
    completed == n || completed % step == 0
}

/// Parallel run loop — used when a multi-thread tokio runtime is active AND
/// `n_runs > 1` AND `max_concurrency > 1`.
///
/// Uses `block_in_place + buffer_unordered + spawn_blocking + inner block_in_place`
/// (the composition validated in `crates/engines/tests/async_bridge_spike.rs`).
///
/// Per-worker `DecisionStats` are bounded at `trace_limit / max_concurrency`
/// (F2A.3 cap). After all workers complete, results are sorted by `run_idx` so
/// `output.runs[i]` matches serial output exactly (F2A.2).
fn run_loop_parallel(
    model: &ProcessModel,
    input: &SimulationInput,
    n: usize,
    max_concurrency: usize,
    trace_limit: usize,
    policy_arc: Arc<dyn DecisionPolicy>,
    resolved_mode: DecisionMode,
    exporter: Option<Arc<Mutex<TraceExporter>>>,
    progress: Option<ProgressCallback>,
    cancel: Option<simulator_domain::ports::CancelToken>,
) -> Vec<(usize, IterationOutput)> {
    let per_worker_trace_cap = (trace_limit / max_concurrency.max(1)).max(1);

    // Build cloneable data for the workers.
    // `model` and `input` are borrowed; clone into Arcs for cross-thread sharing.
    // Affinity is derived from input per worker via input_arc.
    let model_arc = Arc::new(model.clone());
    let input_arc = Arc::new(input.clone());

    // Shared counter so out-of-order parallel completions can report a
    // monotonic "done" number to the progress callback.
    let completed_counter = Arc::new(AtomicUsize::new(0));

    let mut indexed: Vec<(usize, IterationOutput)> = tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async {
            futures::stream::iter(1..=n)
                .map(|run_idx| {
                    let policy = Arc::clone(&policy_arc);
                    let model_c = Arc::clone(&model_arc);
                    let input_c = Arc::clone(&input_arc);
                    let exp_c = exporter.clone();
                    let counter = Arc::clone(&completed_counter);
                    let progress_for_future = progress.clone();
                    let cancel_c = cancel.clone();
                    async move {
                        // Cooperative cancellation: `buffer_unordered` pulls at
                        // most `max_concurrency` futures at a time, so once the
                        // token is set, futures polled afterwards skip their work
                        // (return None) while already-running ones finish — i.e.
                        // "don't start more, drain in-flight". Skipped runs are
                        // filtered out below.
                        if simulator_domain::ports::is_cancelled(&cancel_c) {
                            return None;
                        }
                        let iter_out = tokio::task::spawn_blocking(move || {
                            run_single_iteration(
                                &model_c, &input_c,
                                run_idx, per_worker_trace_cap,
                                &*policy, resolved_mode, exp_c,
                            )
                        })
                        .await
                        .expect("spawn_blocking joined");
                        let completed = counter.fetch_add(1, Ordering::Relaxed) + 1;
                        if let Some(cb) = progress_for_future.as_ref() {
                            if is_agentic_progress_tick(completed, n) {
                                cb(completed);
                            }
                        }
                        Some((run_idx, iter_out))
                    }
                })
                .buffer_unordered(max_concurrency)
                .filter_map(|opt| async move { opt })
                .collect::<Vec<_>>()
                .await
        })
    });

    // F2A.2: sort by run_idx so output.runs[i] matches serial output bit-for-bit.
    indexed.sort_by_key(|(i, _)| *i);
    indexed
}

/// Execute a single Monte Carlo iteration for `run_idx`.
///
/// This is the shared work unit called from both `run_loop_serial` and
/// `run_loop_parallel`. It owns its own `DecisionStats` bounded at
/// `local_trace_cap`, which the caller merges into the global stats.
///
/// Task assignment is unconditionally runtime LLM-driven (Phase 2C).
fn run_single_iteration(
    model: &ProcessModel,
    input: &SimulationInput,
    run_idx: usize,
    local_trace_cap: usize,
    decision_policy: &dyn DecisionPolicy,
    resolved_mode: DecisionMode,
    exporter: Option<Arc<Mutex<TraceExporter>>>,
) -> IterationOutput {
    if agentic_debug() {
        eprintln!("[agentic] run {run_idx}: start (initializing agent state)");
    }
    // Initialize per-actor agent state for queue tracking and recent_completions.
    let mut agents: BTreeMap<String, AgentState> =
        input.actors.iter().map(|a| (a.name.clone(), AgentState::new(a.name.clone()))).collect();

    // Runtime mode: resource stays as-is on tasks; the graph executor's
    // dispatch_task_with_policy assigns actors at task-fire time.
    let agentic_input = SimulationInput {
        actors: input.actors.clone(),
        tasks: input.tasks.clone(),
        issues: input.issues.clone(),
        throughput_per_hour: input.throughput_per_hour,
        scheduling_mode: input.scheduling_mode,
        actor_task_affinity: None,
        gateways: input.gateways.clone(),
        base_seed: input.base_seed,
        agentic_gateway_mode: input.agentic_gateway_mode,
        agentic_refusal_enabled: input.agentic_refusal_enabled,
        agentic_pace_enabled: input.agentic_pace_enabled,
        agentic_narration_enabled: input.agentic_narration_enabled,
        agentic_num_ctx: input.agentic_num_ctx,
        agentic_think_budget: input.agentic_think_budget,
        agentic_realism_strength: input.agentic_realism_strength,
        simulation_window_minutes: input.simulation_window_minutes,
        worker_selection_policy: input.worker_selection_policy,
    };

    // Phase 5: attach the exporter to local_stats so every decision in this
    // iteration streams to disk via record(). The exporter Arc is shared across
    // all iterations — no per-iteration file is created.
    let mut local_stats = if let Some(exp) = exporter {
        DecisionStats::new(local_trace_cap).with_exporter(exp)
    } else {
        DecisionStats::new(local_trace_cap)
    };

    // Agentic-first dispatch: any graph — real BPMN or synthesized upstream in
    // `run_abs_with_policy` — runs the graph executor, where every per-task
    // LLM hook (assignment, refusal, pace, quality, duration) is wired.
    // `should_use_graph_executor` (shared with the DES engine) intentionally
    // requires gateways, so it is not used here. The legacy DES sub-run
    // remains reachable only via the PS_GATEWAY_ENGINE kill-switch or when
    // no graph could be synthesized (input had no tasks).
    let used_graph_executor = std::env::var("PS_GATEWAY_ENGINE").as_deref() != Ok("off")
        && model.graph.is_some();
    if agentic_debug() {
        eprintln!(
            "[agentic] run {run_idx}: dispatch used_graph_executor={used_graph_executor} \
             (graph={}, gateways={}) — executing now",
            model.graph.is_some(),
            agentic_input.gateways.len(),
        );
    }
    let run_result = if used_graph_executor {
        let task_mode = resolve_task_mode();
        let runtime = Some(crate::graph_executor::RuntimeState {
            agents: &mut agents,
            clock: 0.0,
            task_mode,
        });

        let exec_out = crate::graph_executor::execute_run_with_decision_policy(
            model,
            &agentic_input,
            agentic_input.base_seed,
            run_idx,
            decision_policy,
            &mut local_stats,
            resolved_mode,
            runtime,
        );
        crate::sim_engine::build_run_result_from_executor_output(run_idx, exec_out)
    } else {
        // Kill-switch (PS_GATEWAY_ENGINE=off) or no tasks to synthesize a
        // graph from: legacy DES sub-run, no LLM decisions.
        run_single_with_seed(model, &agentic_input, run_idx)
    };
    if agentic_debug() {
        eprintln!("[agentic] run {run_idx}: execution returned ({} task details)", run_result.task_details.len());
    }

    // Compute per-actor metric contributions for this iteration.
    // skill_match_score_avg and peer_pull_events default to 0 post-removal;
    // Phase 3+ may revive richer metrics if needed.
    let mut actor_busy_minutes: BTreeMap<String, f64> = BTreeMap::new();

    for name in agents.keys() {
        actor_busy_minutes.insert(name.clone(), 0.0);
    }

    // task_details are ordered by finish_min (graph executor emits them in
    // topological/temporal order), so iterating them in order gives a
    // chronologically correct recent_completions ring for P2C.B.
    for detail in &run_result.task_details {
        if detail.skipped {
            continue;
        }
        let Some(actor_name) = detail.resource_name.as_ref() else {
            continue;
        };
        *actor_busy_minutes.entry(actor_name.clone()).or_insert(0.0) += detail.duration_min;

        // Populate recent_completions so P2C.B can inspect queue history at
        // dispatch time.
        if let Some(agent) = agents.get_mut(actor_name) {
            agent.push_completion(detail.task_name.clone());

            // Phase 3: accumulate fatigue per task completion (default 0.05).
            // On the graph-executor path (used_graph_executor=true), fatigue is
            // already accumulated per-dispatch inside graph_executor::handle_task_token
            // (which has access to the live AgentState via RuntimeState). On the
            // legacy DES sub-run path, accumulate here since no RuntimeState exists.
            if !used_graph_executor {
                let mut fatigue_delta: f64 = std::env::var("PS_AGENTIC_FATIGUE_PER_TASK")
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0.05);
                if let Some(modifier) = agent.pending_fatigue_modifier.take() {
                    fatigue_delta *= modifier;
                }
                agent.fatigue = (agent.fatigue + fatigue_delta).min(1.0);
            }
        }
    }

    let total_time = run_result.total_duration_min;

    // Build per-actor contributions: (name, tasks_completed, skill_sum, idle_secs, pulls)
    // skill_sum is 0.0 post-removal (no scorer populates it); Phase 3+ may revive.
    let actor_contributions: Vec<(String, u32, f64, f64, u32)> = agents
        .iter()
        .map(|(name, state)| {
            let busy_min = actor_busy_minutes.get(name).copied().unwrap_or(0.0);
            let idle_secs = (total_time - busy_min).max(0.0) * 60.0;

            let tasks_completed: u32 = run_result
                .task_details
                .iter()
                .filter(|d| !d.skipped)
                .filter(|d| d.resource_name.as_deref() == Some(name.as_str()))
                .count() as u32;

            (name.clone(), tasks_completed, 0.0_f64, idle_secs, state.pulled_from_peers)
        })
        .collect();

    IterationOutput {
        run_result,
        peer_pull_events: 0,
        actor_contributions,
        executed_skill_score_sum: 0.0,
        executed_task_count: 0,
        local_stats,
    }
}

/// Compute variance of per-actor utilization fractions.
///
/// Utilization = actor_busy_time / total_simulation_time.
/// We approximate busy time from task details where resource_name matches.
fn compute_utilization_variance(runs: &[RunResult], actors: &[ActorSpec]) -> f64 {
    if runs.is_empty() || actors.is_empty() {
        return 0.0;
    }

    let actor_utilizations: Vec<f64> = actors
        .iter()
        .map(|actor| actor_utilization_fraction(runs, &actor.name))
        .collect();

    statistical_variance(&actor_utilizations)
}

/// Fraction of total simulation time that `actor_name` was busy across all runs.
fn actor_utilization_fraction(runs: &[RunResult], actor_name: &str) -> f64 {
    let mut total_busy = 0.0_f64;
    let mut total_time = 0.0_f64;

    for run in runs {
        for detail in &run.task_details {
            let matches_actor = detail
                .resource_name
                .as_deref()
                .map(|r| r.eq_ignore_ascii_case(actor_name))
                .unwrap_or(false);
            if matches_actor && !detail.skipped {
                total_busy += detail.duration_min;
            }
        }
        total_time += run.total_duration_min;
    }

    if total_time > 0.0 { total_busy / total_time } else { 0.0 }
}

fn statistical_variance(values: &[f64]) -> f64 {
    if values.len() < 2 {
        return 0.0;
    }
    let mean = values.iter().sum::<f64>() / values.len() as f64;
    let sum_sq: f64 = values.iter().map(|v| (v - mean).powi(2)).sum();
    sum_sq / values.len() as f64
}

fn empty_abs_output(fallback: bool) -> SimulationOutput {
    use std::collections::HashMap;

    let summary = SummaryResult {
        min_duration_min: 0.0,
        max_duration_min: 0.0,
        avg_duration_min: 0.0,
        error_run_rate_pct: 0.0,
        avg_limitation_delay_min: 0.0,
        runs_with_limitations_pct: 0.0,
        verdict_counts: HashMap::new(),
        bottleneck_counts: HashMap::new(),
        avg_queue_wait_min: 0.0,
        runs_with_queueing_pct: 0.0,
        resource_utilization: HashMap::new(),
        min_labor_cost: 0.0,
        max_labor_cost: 0.0,
        avg_labor_cost: 0.0,
        min_task_cost: 0.0,
        max_task_cost: 0.0,
        avg_task_cost: 0.0,
        min_total_cost: 0.0,
        max_total_cost: 0.0,
        avg_total_cost: 0.0,
        gateway_branch_rates: HashMap::new(),
        gateway_iteration_stats: HashMap::new(),
        gateway_failure_run_rate_pct: 0.0,
        gateway_failures_by_reason: HashMap::new(),
        gateway_failures_by_gateway: HashMap::new(),
        min_case_cycle_time_min: None,
        max_case_cycle_time_min: None,
        avg_case_cycle_time_min: None,
        p95_case_cycle_time_min: None,
        total_cases_completed_across_runs: 0,
        total_cases_still_in_flight_across_runs: 0,
    };

    SimulationOutput {
        runs: Vec::new(),
        summary,
        agentic_decisions: Some(AgenticDecisions {
            fallback_to_role_eligibility: fallback,
            ..Default::default()
        }),
        ..Default::default()
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use simulator_domain::model::ProcessElement;
    use simulator_domain::ports::{
        Decision, DecisionContext, DecisionError, DecisionKind, DecisionTrace,
    };
    use simulator_domain::sim_io::{DistributionSpec, TaskRunDetail, TaskSpec, TimeCondition, TimeConditionEvent, TimeUnit};

    // ── Helpers ──────────────────────────────────────────────────────────────

    /// A decision policy that always fails — causes FallbackDecisionPolicy to
    /// fall back to probabilistic sampling, matching DES behaviour.
    /// Used to construct `AgenticEngine` in tests that don't exercise LLM decisions.
    struct AlwaysFailPolicy;
    impl simulator_domain::ports::DecisionPolicy for AlwaysFailPolicy {
        fn decide(
            &self,
            _ctx: &mut DecisionContext<'_>,
            _kind: DecisionKind,
        ) -> Result<(Decision, DecisionTrace), DecisionError> {
            Err(DecisionError::LlmUnavailable("test placeholder".into()))
        }
    }

    /// Construct an `AgenticEngine` suitable for tests that don't exercise LLM decisions.
    fn make_engine() -> AgenticEngine {
        AgenticEngine::new(
            Arc::new(crate::fallback_decision::FallbackDecisionPolicy::new(
                Arc::new(AlwaysFailPolicy),
            )),
            1000,
        )
    }

    fn fixed_task(name: &str, resource: Option<&str>) -> TaskSpec {
        TaskSpec {
            task_name: name.to_string(),
            distribution: DistributionSpec::Fixed { value: 10.0 },
            unit: TimeUnit::Minutes,
            resource: resource.map(|s| s.to_string()),
            ignore_duration: false,
            dependencies: Vec::new(),
            limitation: None,
            conditions: Vec::new(),
            cost_distribution: None,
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

    /// Builds a task with a Normal distribution so per-run RNG variation
    /// produces different durations across runs. Used to verify Monte Carlo
    /// stochastic sampling — Fixed distributions produce identical runs by
    /// design and would mask seed-related bugs.
    fn normal_task(name: &str, resource: Option<&str>) -> TaskSpec {
        TaskSpec {
            task_name: name.to_string(),
            distribution: DistributionSpec::Normal { mean: 30.0, stddev: 8.0 },
            unit: TimeUnit::Minutes,
            resource: resource.map(|s| s.to_string()),
            ignore_duration: false,
            dependencies: Vec::new(),
            limitation: None,
            conditions: Vec::new(),
            cost_distribution: None,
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

    fn actor(name: &str) -> ActorSpec {
        ActorSpec {
            name: name.to_string(),
            count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
            cost_distribution: None,
            shift_start_minutes: None,
            shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
        }
    }

    fn model_with_tasks(names: &[&str]) -> ProcessModel {
        ProcessModel {
            tasks: names
                .iter()
                .map(|name| ProcessElement {
                    name: name.to_string(),
                    element_type: "Task".to_string(),
                })
                .collect(),
            ..ProcessModel::default()
        }
    }

    // ── Core tests ───────────────────────────────────────────────────────────

    #[test]
    fn agentic_run_is_deterministic_under_same_seed() {
        let model = model_with_tasks(&["TaskA", "TaskB"]);
        let input = SimulationInput {
            actors: vec![actor("Alice"), actor("Bob")],
            tasks: vec![
                fixed_task("TaskA", Some("Alice")),
                fixed_task("TaskB", Some("Bob")),
            ],
            ..SimulationInput::default()
        };
        let engine = make_engine();
        let out1 = engine.run(&model, &input, 5);
        let out2 = engine.run(&model, &input, 5);

        // Compare run durations (byte-identical check via f64 equality is fine
        // since we're comparing deterministic outputs from the same seed).
        for (r1, r2) in out1.runs.iter().zip(out2.runs.iter()) {
            assert_eq!(
                r1.total_duration_min, r2.total_duration_min,
                "run {} duration differs",
                r1.run_index
            );
        }
        assert_eq!(
            out1.agentic_decisions.as_ref().map(|e| e.peer_pull_events),
            out2.agentic_decisions.as_ref().map(|e| e.peer_pull_events),
        );
    }

    #[test]
    fn agentic_cancel_before_any_run_returns_empty_cancelled() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let model = model_with_tasks(&["TaskA", "TaskB"]);
        let input = SimulationInput {
            actors: vec![actor("Alice"), actor("Bob")],
            tasks: vec![
                fixed_task("TaskA", Some("Alice")),
                fixed_task("TaskB", Some("Bob")),
            ],
            ..SimulationInput::default()
        };
        let engine = make_engine();
        // Token already set → the loop breaks before the first run.
        let cancel: simulator_domain::ports::CancelToken = Arc::new(AtomicBool::new(true));
        cancel.store(true, Ordering::Relaxed);
        let out = engine.run_with_progress(&model, &input, 5, None, Some(Arc::clone(&cancel)));

        assert!(out.runs.is_empty(), "no run should complete when pre-cancelled");
        assert!(out.was_cancelled, "output must be flagged cancelled");
        assert_eq!(out.requested_runs, 5, "requested_runs preserves the original N");
        // Per-actor averages must be finite (denominator guarded against 0).
        for a in &out.agentic_decisions.as_ref().unwrap().per_actor {
            assert!(a.avg_tasks_completed.is_finite());
            assert_eq!(a.avg_tasks_completed, 0.0);
        }
    }

    #[test]
    fn agentic_cancel_after_first_run_returns_partial_aggregate() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let model = model_with_tasks(&["TaskA", "TaskB"]);
        let input = SimulationInput {
            actors: vec![actor("Alice"), actor("Bob")],
            tasks: vec![
                fixed_task("TaskA", Some("Alice")),
                fixed_task("TaskB", Some("Bob")),
            ],
            ..SimulationInput::default()
        };
        let engine = make_engine();
        let cancel: simulator_domain::ports::CancelToken = Arc::new(AtomicBool::new(false));
        // Flip the token from the progress callback after the first run completes
        // (serial path fires the callback once per run for small N). This proves
        // "some completed, then stopped" — the partial-aggregation path.
        let cancel_for_cb = Arc::clone(&cancel);
        let progress: ProgressCallback = Arc::new(move |_done: usize| {
            cancel_for_cb.store(true, Ordering::Relaxed);
        });
        let out = engine.run_with_progress(&model, &input, 5, Some(progress), Some(Arc::clone(&cancel)));

        assert!(out.was_cancelled, "output must be flagged cancelled");
        assert_eq!(out.requested_runs, 5);
        assert!(
            !out.runs.is_empty() && out.runs.len() < 5,
            "expected a partial run set (0 < len < 5), got {}",
            out.runs.len()
        );
        // Averages divide by completed runs, not the requested 5 — so a per-actor
        // average must not be diluted toward zero by the runs that never ran.
        let per_actor = &out.agentic_decisions.as_ref().unwrap().per_actor;
        for a in per_actor {
            assert!(a.avg_tasks_completed.is_finite());
            assert!(a.avg_idle_seconds.is_finite());
        }
    }

    #[test]
    fn agentic_produces_within_output_variance_when_n_runs_gt_1() {
        // Bug regression: previously the agentic engine called run_monte_carlo with
        // hardcoded n=1 inside its outer loop, so every iteration reused
        // run_idx=1 as the RNG seed and produced byte-identical clones. This
        // pins the contract that n_runs > 1 produces stochastically-distinct
        // runs (different durations under non-fixed distributions) while
        // preserving cross-call determinism.
        let model = model_with_tasks(&["TaskA", "TaskB"]);
        let input = SimulationInput {
            actors: vec![actor("Alice"), actor("Bob")],
            tasks: vec![
                normal_task("TaskA", Some("Alice")),
                normal_task("TaskB", Some("Bob")),
            ],
            ..SimulationInput::default()
        };
        let engine = make_engine();
        let n = 10;
        let output = engine.run(&model, &input, n);

        assert_eq!(output.runs.len(), n, "engine must return exactly n_runs runs");

        // Core assertion: not all durations are identical. With a Normal
        // distribution and unique seeds, variance must be > 0.
        let durations: Vec<f64> = output.runs.iter().map(|r| r.total_duration_min).collect();
        let first = durations[0];
        assert!(
            durations.iter().any(|d| (*d - first).abs() > f64::EPSILON),
            "all {n} runs produced identical duration {first} — seed is not varying per iteration"
        );

        // Cross-call determinism still holds (no regression on existing guarantee).
        let output2 = engine.run(&model, &input, n);
        for (a, b) in output.runs.iter().zip(output2.runs.iter()) {
            assert!(
                (a.total_duration_min - b.total_duration_min).abs() < f64::EPSILON,
                "two calls with same input must produce identical run-by-run output"
            );
        }
    }

    #[test]
    fn equal_score_sort_tiebreaks_by_string_key_ascending() {
        // Two score entries with equal scores should sort by the string key as
        // the deterministic fallback (for actor names or task names, depending
        // on the call site).
        let mut scores: Vec<(String, f64)> = vec![
            ("ZZZ".to_string(), 0.5),
            ("AAA".to_string(), 0.5),
        ];
        scores.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });
        assert_eq!(scores[0].0, "AAA", "lower string key should win tie-break");
    }

    #[test]
    fn agentic_with_zero_actors_returns_empty_run() {
        let model = model_with_tasks(&["TaskA"]);
        let input = SimulationInput {
            actors: vec![],
            tasks: vec![fixed_task("TaskA", None)],
            ..SimulationInput::default()
        };
        let engine = make_engine();
        let output = engine.run(&model, &input, 3);
        assert!(output.runs.is_empty(), "zero actors should produce no runs");
        assert!(
            output.agentic_decisions.is_some(),
            "agentic_decisions should still be populated"
        );
    }

    #[test]
    fn agentic_decisions_present_iff_engine_is_agentic() {
        let model = model_with_tasks(&["TaskA"]);
        let input = SimulationInput {
            actors: vec![actor("Alice")],
            tasks: vec![fixed_task("TaskA", Some("Alice"))],
            ..SimulationInput::default()
        };

        // Agentic engine → agentic_decisions present.
        let agentic_engine = make_engine();
        let agentic_out = agentic_engine.run(&model, &input, 1);
        assert!(agentic_out.agentic_decisions.is_some(), "Agentic engine should have agentic_decisions");

        // DES engine → agentic_decisions absent.
        let des_engine = crate::sim_engine::DesEngine;
        let des_out = des_engine.run(&model, &input, 1);
        assert!(des_out.agentic_decisions.is_none(), "DES should not have agentic_decisions");
    }

    #[test]
    fn fallback_flag_set_when_affinity_is_none() {
        let model = model_with_tasks(&["TaskA"]);
        let input = SimulationInput {
            actors: vec![actor("Alice")],
            tasks: vec![fixed_task("TaskA", Some("Alice"))],
            actor_task_affinity: None, // no affinity → fallback
            ..SimulationInput::default()
        };
        let engine = make_engine();
        let output = engine.run(&model, &input, 1);
        let decisions = output.agentic_decisions.expect("agentic_decisions should be present");
        assert!(
            decisions.fallback_to_role_eligibility,
            "fallback flag should be true when affinity is None"
        );
    }

    #[test]
    fn agentic_traces_count_executed_tasks_and_report_idle_seconds() {
        // Agentic-first: this md-only model runs on a synthesized graph, where
        // TimeConditions survive only as ordering edges — competing-task skips
        // are a DES-sub-run feature (covered by the kill-switch integration
        // test in crates/app/tests/agentic_kill_switch.rs). Both tasks execute
        // here, ordered B-after-A by the dependency edge.
        let model = model_with_tasks(&["A", "B"]);
        let task_a = fixed_task("A", Some("Worker"));
        let mut task_b = fixed_task("B", Some("Worker"));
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
            actor_task_affinity: None,
            ..SimulationInput::default()
        };

        let output = make_engine().run(&model, &input, 2);
        for run in &output.runs {
            let a = run
                .task_details
                .iter()
                .find(|d| d.task_name == "A")
                .expect("task A executed");
            let b = run
                .task_details
                .iter()
                .find(|d| d.task_name == "B")
                .expect("task B executed");
            assert!(!a.skipped && !b.skipped, "both tasks execute on the graph path");
            assert!(
                b.start_min >= a.finish_min,
                "dependency edge must order B after A (B start {} < A finish {})",
                b.start_min,
                a.finish_min
            );
        }

        let decisions = output.agentic_decisions.expect("agentic engine should emit decisions");
        let worker = decisions
            .per_actor
            .iter()
            .find(|trace| trace.actor_name == "Worker")
            .expect("worker trace should be present");
        assert!((worker.avg_tasks_completed - 2.0).abs() < 1e-9);
        // Post-removal: skill scores default to 0.0 (no scorer populates them).
        assert!(
            worker.avg_skill_match_score.abs() < 1e-9,
            "skill match score defaults to 0 post-WeightedComposite removal"
        );
        assert!(
            worker.avg_idle_seconds.abs() < 1e-9,
            "worker spent the full 10-minute run busy, so idle seconds should be zero"
        );
        assert_eq!(worker.avg_pulled_from_peers, 0.0);
        // Post-removal: global skill average is 0.0.
        assert!(
            decisions.skill_match_score_avg.abs() < 1e-9,
            "global skill average defaults to 0 post-WeightedComposite removal"
        );
    }

    #[test]
    fn agentic_clones_gateways_into_inner_simulation_input() {
        use simulator_domain::parameter_set::{GatewayKind, GatewayParam};
        use simulator_domain::sim_io::SimulationInput;

        // Synthetic input with one gateway. Rest of the input is minimal.
        let input = SimulationInput {
            gateways: vec![GatewayParam {
                gateway_id: "GW1".to_string(),
                gateway_name: "Decide".to_string(),
                kind: GatewayKind::Exclusive,
                branches: vec![],
                max_iterations: None,
                branch_dependencies: vec![],
                task_dependencies: vec![],
            }],
            ..Default::default()
        };
        // We can't run the full agentic engine without a populated model, but we can
        // assert the clone path: simulate the agentic engine's inner step.
        let inner_input = SimulationInput {
            actors: input.actors.clone(),
            tasks: input.tasks.clone(),
            issues: input.issues.clone(),
            throughput_per_hour: input.throughput_per_hour,
            scheduling_mode: input.scheduling_mode,
            actor_task_affinity: None,
            gateways: input.gateways.clone(),
            base_seed: input.base_seed,
            agentic_gateway_mode: input.agentic_gateway_mode,
            agentic_refusal_enabled: input.agentic_refusal_enabled,
            agentic_pace_enabled: input.agentic_pace_enabled,
            agentic_narration_enabled: input.agentic_narration_enabled,
            agentic_num_ctx: input.agentic_num_ctx,
            agentic_think_budget: input.agentic_think_budget,
            agentic_realism_strength: input.agentic_realism_strength,
            simulation_window_minutes: input.simulation_window_minutes,
            worker_selection_policy: input.worker_selection_policy,
        };
        assert_eq!(inner_input.gateways.len(), 1);
        assert_eq!(inner_input.gateways[0].gateway_id, "GW1");
    }

    // ── Graph-fixture helpers (reused by the 5 gateway-dispatch tests) ────────

    use simulator_domain::parameter_set::{BranchParam, GatewayKind, GatewayParam};
    use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};

    /// Build a graph-equipped model with two sequential XOR gateways:
    ///
    ///   Start → T1 → G1(XOR) → Yes → T_yes → G2(XOR) → A → End
    ///                         → No  → End
    ///                                          → B → End
    ///
    /// With `FakeDecisionPolicy::new(vec!["Yes", "A"])` this produces exactly
    /// 2 LLM calls per run (one per gateway).
    fn two_gateway_model_and_input() -> (ProcessModel, SimulationInput) {
        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "S".into(),       name: "Start".into(),  kind: NodeKind::StartEvent },
                GraphNode { id: "T1".into(),      name: "T1".into(),     kind: NodeKind::Task },
                GraphNode { id: "G1".into(),       name: "Decide".into(), kind: NodeKind::ExclusiveGateway },
                GraphNode { id: "T_yes".into(),   name: "T_yes".into(),  kind: NodeKind::Task },
                GraphNode { id: "G2".into(),       name: "Second".into(), kind: NodeKind::ExclusiveGateway },
                GraphNode { id: "T_a".into(),     name: "T_a".into(),    kind: NodeKind::Task },
                GraphNode { id: "T_b".into(),     name: "T_b".into(),    kind: NodeKind::Task },
                GraphNode { id: "T_no".into(),    name: "T_no".into(),   kind: NodeKind::Task },
                GraphNode { id: "End".into(),     name: "End".into(),    kind: NodeKind::EndEvent },
            ],
            edges: vec![
                GraphEdge { id: "e0".into(), source_id: "S".into(),     target_id: "T1".into(),    name: None,              condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e1".into(), source_id: "T1".into(),    target_id: "G1".into(),    name: None,              condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e_yes".into(), source_id: "G1".into(), target_id: "T_yes".into(), name: Some("Yes".into()), condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e_no".into(),  source_id: "G1".into(), target_id: "T_no".into(),  name: Some("No".into()),  condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e2".into(), source_id: "T_yes".into(), target_id: "G2".into(),   name: None,              condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e_a".into(), source_id: "G2".into(),   target_id: "T_a".into(),  name: Some("A".into()),  condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e_b".into(), source_id: "G2".into(),   target_id: "T_b".into(),  name: Some("B".into()),  condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e3".into(), source_id: "T_a".into(),   target_id: "End".into(),  name: None,              condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e4".into(), source_id: "T_b".into(),   target_id: "End".into(),  name: None,              condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "e5".into(), source_id: "T_no".into(),  target_id: "End".into(),  name: None,              condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec!["S".into()],
            end_node_ids:   vec!["End".into()],
        };

        let model = ProcessModel {
            graph: Some(graph),
            tasks: vec![
                ProcessElement { name: "T1".into(),    element_type: "Task".into() },
                ProcessElement { name: "T_yes".into(), element_type: "Task".into() },
                ProcessElement { name: "T_a".into(),   element_type: "Task".into() },
                ProcessElement { name: "T_b".into(),   element_type: "Task".into() },
                ProcessElement { name: "T_no".into(),  element_type: "Task".into() },
            ],
            ..ProcessModel::default()
        };

        use simulator_domain::sim_io::{ActorSpec, DistributionSpec, TaskSpec, TimeUnit};
        let make_task = |name: &str, node_id: &str| TaskSpec {
            task_name: name.to_string(),
            graph_node_id: Some(node_id.to_string()),
            distribution: DistributionSpec::Fixed { value: 5.0 },
            unit: TimeUnit::Minutes,
            resource: None,
            ignore_duration: false,
            dependencies: Vec::new(),
            limitation: None,
            conditions: Vec::new(),
            cost_distribution: None,
            branch_dependencies: Vec::new(),
            join_mode: JoinMode::default(),
            priority: None,
            reneging: None,
            agentic_issue_hint: None,
            max_rework_per_task: None,
            agentic_duration_volatility: None,
        };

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
            tasks: vec![
                make_task("T1",    "T1"),
                make_task("T_yes", "T_yes"),
                make_task("T_a",   "T_a"),
                make_task("T_b",   "T_b"),
                make_task("T_no",  "T_no"),
            ],
            gateways: vec![
                GatewayParam {
                    gateway_id:   "G1".into(),
                    gateway_name: "Decide".into(),
                    kind: GatewayKind::Exclusive,
                    branches: vec![
                        BranchParam { branch_id: "e_yes".into(), branch_label: Some("Yes".into()), target_node_id: "T_yes".into(), probability: 0.5, is_loop_back: false },
                        BranchParam { branch_id: "e_no".into(),  branch_label: Some("No".into()),  target_node_id: "T_no".into(),  probability: 0.5, is_loop_back: false },
                    ],
                    max_iterations: None,
                    branch_dependencies: vec![],
                    task_dependencies: vec![],
                },
                GatewayParam {
                    gateway_id:   "G2".into(),
                    gateway_name: "Second".into(),
                    kind: GatewayKind::Exclusive,
                    branches: vec![
                        BranchParam { branch_id: "e_a".into(), branch_label: Some("A".into()), target_node_id: "T_a".into(), probability: 0.5, is_loop_back: false },
                        BranchParam { branch_id: "e_b".into(), branch_label: Some("B".into()), target_node_id: "T_b".into(), probability: 0.5, is_loop_back: false },
                    ],
                    max_iterations: None,
                    branch_dependencies: vec![],
                    task_dependencies: vec![],
                },
            ],
            ..SimulationInput::default()
        };

        (model, input)
    }

    // ── Tests §8.1 #2 ────────────────────────────────────────────────────────

    /// §8.1 #2 — engine calls decide once per exclusive gateway, never for task
    /// assignments (Phase 1 keeps deterministic task assignment).
    #[test]
    fn agentic_engine_calls_decide_per_exclusive_gateway() {
        let (model, input) = two_gateway_model_and_input();

        let fake = Arc::new(crate::test_support::FakeDecisionPolicy::new(vec![
            "Yes".into(),
            "A".into(),
        ]));
        let policy: Arc<dyn simulator_domain::ports::DecisionPolicy> = Arc::new(
            crate::fallback_decision::FallbackDecisionPolicy::new(fake.clone()),
        );
        let engine = AgenticEngine::new(policy, 1000);
        let out = engine.run(&model, &input, 1);

        let dec = out.agentic_decisions.expect("agentic_decisions populated");
        // Phase 2: llm_decision_count still counts only gateway + assignment calls.
        // QualityOutcome calls are counted separately in quality_outcome_count.
        assert_eq!(dec.llm_decision_count, 2, "one gateway call per exclusive gateway");
        assert_eq!(dec.mode_b_count, 2, "gateway decisions are Mode B (ThinkOn default)");
        // Phase 2: the FakeDecisionPolicy is called for quality outcome too (returns
        // identity, no issue fires). Total calls = 2 gateways + N task completions.
        // The log still shows gateways for gateway calls; quality outcome targets are task ids.
        let log = fake.call_log();
        let gateway_calls: Vec<_> = log.iter().filter(|(t, _)| t == "G1" || t == "G2").collect();
        assert_eq!(gateway_calls.len(), 2, "exactly 2 gateway policy calls");
    }

    // ── Tests §8.1 #3 ────────────────────────────────────────────────────────

    /// §8.1 #3 — engine completes without panic for each `DecisionError` variant;
    /// fallback flag and trace labels match.
    #[test]
    fn agentic_engine_falls_back_on_each_error_variant() {
        let (model, input) = two_gateway_model_and_input();

        let cases = [
            (
                DecisionError::LlmUnavailable("test".into()),
                "llm_unavailable",
            ),
            (
                DecisionError::MalformedResponse("bad".into()),
                "malformed",
            ),
            (
                DecisionError::InvalidLlmOutput { got: "X".into(), expected: vec!["Yes".into()] },
                "out_of_set",
            ),
            (
                DecisionError::ContextExhausted,
                "context_exhausted",
            ),
            (
                DecisionError::OutputBudgetExhausted,
                "output_exhausted",
            ),
            (
                DecisionError::BudgetExhausted,
                "budget_exhausted",
            ),
        ];

        for (err, expected_label) in cases {
            let broken = Arc::new(crate::test_support::BrokenDecisionPolicy::new(err));
            let policy: Arc<dyn simulator_domain::ports::DecisionPolicy> = Arc::new(
                crate::fallback_decision::FallbackDecisionPolicy::new(broken.clone()),
            );
            let engine = AgenticEngine::new(policy, 1000);
            // Must not panic.
            let out = engine.run(&model, &input, 1);
            let dec = out.agentic_decisions.expect("agentic_decisions populated");

            assert!(
                dec.fallback_to_static_gateway_probs,
                "broken policy for '{expected_label}' must set fallback flag"
            );
            for trace in &dec.decision_traces {
                assert!(
                    trace.fallback_used,
                    "all traces must have fallback_used=true for '{expected_label}'"
                );
                assert_eq!(
                    trace.fallback_reason.as_deref(),
                    Some(expected_label),
                    "fallback_reason must match error variant"
                );
            }
        }
    }

    // ── Tests §8.1 #3 (determinism) ──────────────────────────────────────────

    /// §8.1 #3 — same seed produces bit-identical run output under fallback.
    /// Proves M1: per-run RNG isolation.
    #[test]
    fn agentic_engine_determinism_same_seed_produces_same_output_under_fallback() {
        let (model, input) = two_gateway_model_and_input();

        let make_broken_engine = || {
            let broken = Arc::new(crate::test_support::BrokenDecisionPolicy::new(
                DecisionError::LlmUnavailable("test".into()),
            ));
            let policy: Arc<dyn simulator_domain::ports::DecisionPolicy> = Arc::new(
                crate::fallback_decision::FallbackDecisionPolicy::new(broken),
            );
            AgenticEngine::new(policy, 1000)
        };

        let out_a = make_broken_engine().run(&model, &input, 3);
        let out_b = make_broken_engine().run(&model, &input, 3);

        assert_eq!(out_a.runs.len(), out_b.runs.len());
        for (ra, rb) in out_a.runs.iter().zip(out_b.runs.iter()) {
            // Field-by-field comparison via JSON roundtrip exposes any subtle Eq differences.
            let ja = serde_json::to_value(ra).unwrap();
            let jb = serde_json::to_value(rb).unwrap();
            assert_eq!(ja, jb, "run {} not bit-identical across calls with same seed", ra.run_index);
        }
    }

    // ── Tests §8.1 #4 (agentic-first revision) ───────────────────────────────

    /// Agentic-first: a non-graph model gets a synthesized graph and runs the
    /// graph executor — the executor-only output fields prove the path taken.
    /// (The original zero-LLM fallback assertion lives on as the kill-switch
    /// integration test in crates/app/tests/agentic_kill_switch.rs, where
    /// setting PS_GATEWAY_ENGINE=off cannot race other threads of this binary.)
    #[test]
    fn agentic_engine_on_non_graph_model_synthesizes_and_runs_executor() {
        let model = model_with_tasks(&["TaskA", "TaskB"]);
        let input = SimulationInput {
            actors: vec![actor("Alice")],
            tasks: vec![
                fixed_task("TaskA", Some("Alice")),
                fixed_task("TaskB", Some("Alice")),
            ],
            ..SimulationInput::default()
        };

        // FakeDecisionPolicy with no responses: gateway routing never fires
        // (no gateways are synthesized), and quality/duration consults return
        // identity without consuming a response.
        let fake = Arc::new(crate::test_support::FakeDecisionPolicy::new(vec![]));
        let policy: Arc<dyn simulator_domain::ports::DecisionPolicy> = Arc::new(
            crate::fallback_decision::FallbackDecisionPolicy::new(fake.clone()),
        );
        let engine = AgenticEngine::new(policy, 1000);
        let out = engine.run(&model, &input, 1);

        assert_eq!(out.runs.len(), 1, "non-graph model produces one run");
        let run = &out.runs[0];
        assert_eq!(run.task_details.len(), 2, "both tasks execute");
        for detail in &run.task_details {
            // case_id and graph_node_id are executor-only fields — the legacy
            // DES sub-run leaves them None. Synthetic node ids prove the
            // synthesized graph (not a real BPMN one) was walked.
            assert!(detail.case_id.is_some(), "executor path stamps case_id");
            let node_id = detail
                .graph_node_id
                .as_deref()
                .expect("executor path stamps graph_node_id");
            assert!(
                node_id.starts_with("__synth_task_"),
                "expected synthetic node id, got {node_id}"
            );
        }
        // Listed-order chain: TaskA before TaskB.
        assert_eq!(run.task_details[0].task_name, "TaskA");
        assert_eq!(run.task_details[1].task_name, "TaskB");
        assert!(
            out.agentic_decisions.is_some(),
            "agentic_decisions populated on the synthesized path"
        );
    }

    // ── Tests §8.1 #6 (cap-stress) ───────────────────────────────────────────

    /// §8.1 #6 — cap-stress: with 100 runs × 2 gateways = 200 LLM calls,
    /// `trace_limit: 5` drops 195 traces but keeps counters accurate.
    #[test]
    fn agentic_engine_cap_stress_drops_traces_keeps_counters() {
        let (model, input) = two_gateway_model_and_input();

        // 100 runs × 2 gateways = 200 decisions.
        // Supply 200 canned responses (alternating Yes/A pairs).
        let responses: Vec<String> = (0..100)
            .flat_map(|_| vec!["Yes".to_string(), "A".to_string()])
            .collect();

        let fake = Arc::new(crate::test_support::FakeDecisionPolicy::new(responses));
        let policy: Arc<dyn simulator_domain::ports::DecisionPolicy> = Arc::new(
            crate::fallback_decision::FallbackDecisionPolicy::new(fake.clone()),
        );
        let engine = AgenticEngine::new(policy, /* trace_limit */ 5);
        let out = engine.run(&model, &input, 100);

        let dec = out.agentic_decisions.expect("agentic_decisions populated");

        assert_eq!(dec.llm_decision_count, 200, "100 runs × 2 gateways = 200 LLM calls");
        assert_eq!(dec.decision_traces.len(), 5, "trace_limit=5 keeps only 5 traces");
        assert!(dec.decision_traces_truncated, "truncated flag must be set");
        assert_eq!(dec.decision_traces_dropped, 195, "200 - 5 = 195 dropped");

        // F1 invariant: llm_decision_count == decision_traces.len() + decision_traces_dropped
        assert_eq!(
            dec.llm_decision_count as usize,
            dec.decision_traces.len() + dec.decision_traces_dropped as usize,
            "F1 invariant violated"
        );
    }

    // ── Tests for push_completion cap (P2C.A) ────────────────────────────────

    /// `push_completion` must cap the ring at 10 entries (oldest-first eviction).
    #[test]
    fn push_completion_caps_at_10_entries() {
        let mut a = AgentState::new("Alice".into());
        for i in 0..15 {
            a.push_completion(format!("task-{}", i));
        }
        assert_eq!(a.recent_completions.len(), 10);
        // Oldest dropped (task-0 … task-4), newest retained.
        assert_eq!(a.recent_completions.front().map(|s| s.as_str()), Some("task-5"));
        assert_eq!(a.recent_completions.back().map(|s| s.as_str()), Some("task-14"));
    }

    // ── Phase 3 foundation tests ─────────────────────────────────────────────

    /// P3.0: PaceAction::HandOff must carry the target_actor and round-trip
    /// through serde without data loss. The JSON key is "hand_off" (snake_case).
    #[test]
    fn pace_action_handoff_carries_target_serializes_correctly() {
        use simulator_domain::ports::PaceAction;

        let action = PaceAction::HandOff { target_actor: "Alice".into() };
        let json = serde_json::to_string(&action).expect("serialize PaceAction::HandOff");
        // Must contain the target_actor and the snake_case variant tag.
        assert!(json.contains("hand_off"), "JSON must contain hand_off key: {json}");
        assert!(json.contains("Alice"), "JSON must contain target_actor: {json}");
        let back: PaceAction = serde_json::from_str(&json).expect("deserialize PaceAction::HandOff");
        assert_eq!(back, action, "HandOff round-trips through JSON");
    }

    /// P3.0: fatigue accumulates per `push_completion` call (with the engine's
    /// fatigue logic) and caps at 1.0 after many completions.
    #[test]
    fn fatigue_caps_at_one_after_many_completions() {
        let mut a = AgentState::new("Bob".into());
        // Each call simulates the engine's accumulation with default delta 0.05.
        let delta = 0.05_f64;
        for i in 0..200 {
            a.push_completion(format!("task-{i}"));
            a.fatigue = (a.fatigue + delta).min(1.0);
        }
        // After 200 completions × 0.05 = 10.0 → capped at 1.0.
        assert!(
            (a.fatigue - 1.0).abs() < f64::EPSILON,
            "fatigue must be capped at 1.0, got {}",
            a.fatigue
        );
    }

    /// P3.0: `AgenticDecisions.narration_text` round-trips through serde when present.
    #[test]
    fn agentic_decisions_narration_text_round_trips_when_present() {
        use simulator_domain::sim_io::AgenticDecisions;

        let decisions = AgenticDecisions {
            narration_text: Some("The contract review loop fired 3 times.".into()),
            ..AgenticDecisions::default()
        };
        let json = serde_json::to_string(&decisions).expect("serialize AgenticDecisions");
        assert!(
            json.contains("narration_text"),
            "serialized JSON must contain narration_text field"
        );
        let back: AgenticDecisions =
            serde_json::from_str(&json).expect("deserialize AgenticDecisions");
        assert_eq!(
            back.narration_text,
            Some("The contract review loop fired 3 times.".into()),
            "narration_text must survive JSON round-trip"
        );
    }

    // ─────────────────── pure helper coverage ───────────────────
    // These need no process env, so they're race-free against the integration
    // tests above (which call run() and read several PS_AGENTIC_* env vars).

    #[test]
    fn is_agentic_progress_tick_fires_on_step_and_completion() {
        // n=1000 → step = 1000/100 = 10.
        assert!(is_agentic_progress_tick(0, 1000)); // 0 % 10 == 0
        assert!(is_agentic_progress_tick(10, 1000));
        assert!(!is_agentic_progress_tick(5, 1000));
        assert!(is_agentic_progress_tick(1000, 1000)); // completed == n
        // n=50 → step = max(0,1) = 1 → every tick fires.
        assert!(is_agentic_progress_tick(7, 50));
        assert!(is_agentic_progress_tick(50, 50));
    }

    #[test]
    fn statistical_variance_handles_small_and_spread_inputs() {
        assert_eq!(statistical_variance(&[]), 0.0);
        assert_eq!(statistical_variance(&[3.0]), 0.0); // len < 2
        assert_eq!(statistical_variance(&[1.0, 1.0]), 0.0); // no spread
        // [0, 2]: mean 1, sum_sq = 1 + 1 = 2, /2 = 1.0
        assert_eq!(statistical_variance(&[0.0, 2.0]), 1.0);
    }

    fn util_detail(resource: Option<&str>, duration: f64, skipped: bool) -> TaskRunDetail {
        TaskRunDetail {
            task_name: "t".into(),
            start_min: 0.0,
            duration_min: duration,
            finish_min: duration,
            issue_hits: 0,
            limitation_delay_min: 0.0,
            skipped,
            resource_name: resource.map(|r| r.to_string()),
            queue_wait_min: 0.0,
            labor_cost: 0.0,
            task_cost: 0.0,
            loop_iteration: 1,
            case_id: None,
            total_shift_wait_min: 0.0,
            queue_jump_count: 0,
            graph_node_id: None,
        }
    }

    #[test]
    fn actor_utilization_fraction_counts_matching_unskipped_only() {
        let run = RunResult {
            total_duration_min: 100.0,
            task_details: vec![
                util_detail(Some("Alice"), 40.0, false), // counts
                util_detail(Some("alice"), 10.0, false), // case-insensitive match
                util_detail(Some("Alice"), 99.0, true),  // skipped → excluded
                util_detail(Some("Bob"), 30.0, false),   // different actor
                util_detail(None, 5.0, false),           // no resource → excluded
            ],
            ..Default::default()
        };
        let frac = actor_utilization_fraction(&[run], "Alice");
        assert!((frac - 0.5).abs() < 1e-9, "50 busy / 100 total, got {frac}");
        // total_time == 0 → 0.0 guard.
        assert_eq!(actor_utilization_fraction(&[], "Alice"), 0.0);
    }

    #[test]
    fn compute_utilization_variance_guards_empty_inputs() {
        let run = RunResult { total_duration_min: 10.0, ..Default::default() };
        assert_eq!(compute_utilization_variance(&[], &[actor("A")]), 0.0);
        assert_eq!(compute_utilization_variance(&[run], &[]), 0.0);
    }

    #[test]
    fn resolve_gateway_mode_honours_per_request_field() {
        // Per-request Some wins without consulting env (race-free).
        let mut input = SimulationInput::default();
        input.agentic_gateway_mode = Some(DecisionMode::ThinkOff);
        assert_eq!(resolve_gateway_mode(&input), DecisionMode::ThinkOff);
        input.agentic_gateway_mode = Some(DecisionMode::ThinkOn);
        assert_eq!(resolve_gateway_mode(&input), DecisionMode::ThinkOn);
    }

    #[test]
    fn phase3_flags_honour_per_request_fields() {
        // Per-request Some(bool) short-circuits before any env read.
        let mut input = SimulationInput::default();
        input.agentic_refusal_enabled = Some(true);
        input.agentic_pace_enabled = Some(false);
        input.agentic_narration_enabled = Some(true);
        assert!(refusal_enabled(&input));
        assert!(!pace_enabled(&input));
        assert!(narration_enabled(&input));

        input.agentic_refusal_enabled = Some(false);
        assert!(!refusal_enabled(&input));
    }
}
