use std::collections::{BTreeMap, HashMap, HashSet};

use simulator_domain::model::ProcessModel;
use simulator_domain::parameter_set::{JoinMode, SelectionPolicy};
use simulator_domain::ports::engine::ProgressCallback;
use simulator_domain::sim_io::{
    DistributionSpec, IssueImpact, IssueSpec, IterationStats,
    RunFailureReason, RunResult, SchedulingMode, SimulationInput, SimulationOutput, SummaryResult,
    TaskLimitationKind, TaskLimitationSpec, TaskRunDetail, TaskSpec,
    TimeConditionEvent, TimeUnit, Verdict, WeeklySchedule,
};

use crate::shifts::{fits_within_shift, next_in_shift_after, window_end_containing};

/// Returns true when `completed` is a tick the progress callback should fire
/// on. Emits every `max(1, n_runs/100)` runs and always on the final run,
/// matching the throttle cadence used by `precompute_progress` in `web.rs`.
/// Caps SSE traffic at ~100 events regardless of total run count.
fn is_progress_tick(completed: usize, n_runs: usize) -> bool {
    let step = (n_runs / 100).max(1);
    completed == n_runs || completed % step == 0
}

fn default_task_spec(task_name: &str) -> TaskSpec {
    TaskSpec {
        task_name: task_name.to_string(),
        distribution: DistributionSpec::Fixed { value: 10.0 },
        unit: TimeUnit::Minutes,
        resource: None,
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

fn build_task_map(input: &SimulationInput) -> HashMap<String, TaskSpec> {
    let mut task_map = HashMap::new();
    for task in &input.tasks {
        task_map.insert(normalize_name(&task.task_name), task.clone());
    }
    task_map
}

fn build_issue_map(input: &SimulationInput) -> HashMap<String, Vec<IssueSpec>> {
    let mut issues_map: HashMap<String, Vec<IssueSpec>> = HashMap::new();
    for issue in &input.issues {
        issues_map
            .entry(normalize_name(&issue.task_name))
            .or_default()
            .push(issue.clone());
    }
    issues_map
}

fn build_execution_plan(model: &ProcessModel, task_map: &HashMap<String, TaskSpec>) -> Vec<String> {
    let mut pending: Vec<String> = model.tasks.iter().map(|task| task.name.clone()).collect();
    let mut scheduled: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut ordered = Vec::with_capacity(pending.len());

    while !pending.is_empty() {
        let mut progress = false;
        let mut next_pending = Vec::new();

        for task_name in pending {
            let task_key = normalize_name(&task_name);
            let spec = task_map
                .get(&task_key)
                .cloned()
                .unwrap_or_else(|| default_task_spec(&task_name));
            let ready = spec
                .dependencies
                .iter()
                .map(|dep| normalize_name(dep))
                .all(|dep_key| dep_key.is_empty() || scheduled.contains(&dep_key))
                && spec
                    .conditions
                    .iter()
                    .filter_map(|c| c.competing_task.as_ref())
                    .map(|comp| normalize_name(comp))
                    .all(|k| k.is_empty() || scheduled.contains(&k));

            if ready {
                scheduled.insert(task_key);
                ordered.push(task_name);
                progress = true;
            } else {
                next_pending.push(task_name);
            }
        }

        if !progress {
            ordered.extend(next_pending);
            break;
        }

        pending = next_pending;
    }

    ordered
}

fn apply_issue_impact(
    duration_min: &mut f64,
    issue: &IssueSpec,
    spec: &TaskSpec,
    task_map: &HashMap<String, TaskSpec>,
    rng: &mut DeterministicRng,
) {
    match &issue.impact {
        IssueImpact::DelayMinutes(delay) => {
            *duration_min += delay.max(0.0);
        }
        IssueImpact::RestartTask => {
            let retry = sample_distribution(&spec.distribution, rng).max(0.0);
            *duration_min += spec.unit.to_minutes(retry);
        }
        IssueImpact::RestartFromTask { task_name } => {
            // Sample the predecessor task's duration once, then retry current task once.
            let pred_key = normalize_name(task_name);
            if let Some(pred_spec) = task_map.get(&pred_key) {
                let pred_dur = sample_distribution(&pred_spec.distribution, rng).max(0.0);
                *duration_min += pred_spec.unit.to_minutes(pred_dur);
            }
            let retry = sample_distribution(&spec.distribution, rng).max(0.0);
            *duration_min += spec.unit.to_minutes(retry);
        }
    }
}

fn sample_task_duration(spec: &TaskSpec, rng: &mut DeterministicRng) -> f64 {
    let mut sampled = sample_distribution(&spec.distribution, rng);
    if !sampled.is_finite() {
        sampled = 0.0;
    }
    spec.unit.to_minutes(sampled.max(0.0))
}

fn effective_capacity_per_hour(
    limitation: &TaskLimitationSpec,
    base_duration_min: f64,
) -> Option<f64> {
    let value = limitation.value;
    if value <= 0.0 {
        return None;
    }

    let duration = base_duration_min.max(0.01);
    let capacity = match limitation.kind {
        TaskLimitationKind::HourlyCapacity => value,
        TaskLimitationKind::BatchSize | TaskLimitationKind::ParallelSlots => {
            value * (60.0 / duration)
        }
    };

    if capacity.is_finite() && capacity > 0.0 {
        Some(capacity)
    } else {
        None
    }
}

fn task_limitation_delay_min(
    limitation: Option<&TaskLimitationSpec>,
    throughput_per_hour: Option<f64>,
    base_duration_min: f64,
    worker_count: Option<f64>,
) -> f64 {
    let Some(limitation) = limitation else {
        return 0.0;
    };
    let throughput = throughput_per_hour.unwrap_or(0.0);
    if throughput <= 0.0 {
        return 0.0;
    }

    // Cap effective throughput by what the assigned workers can actually handle.
    // If the task has N workers each taking `base_duration_min` minutes, the
    // maximum throughput they can sustain is N * (60 / duration) per hour.
    // The limitation only binds if it restricts below this worker-based rate.
    let effective_throughput = if let Some(workers) = worker_count {
        if workers > 0.0 && base_duration_min > 0.0 {
            let worker_capacity = workers * (60.0 / base_duration_min);
            throughput.min(worker_capacity)
        } else {
            throughput
        }
    } else {
        throughput
    };

    if effective_throughput <= 0.0 {
        return 0.0;
    }

    let Some(capacity_per_hour) = effective_capacity_per_hour(limitation, base_duration_min) else {
        return 0.0;
    };
    if effective_throughput <= capacity_per_hour {
        return 0.0;
    }
    let overload_ratio = effective_throughput / capacity_per_hour;
    base_duration_min * (overload_ratio - 1.0)
}

/// Apply limitation delay to duration and update hit counters.
/// Returns the delay that was added (0.0 if none).
fn apply_task_limitation(
    spec: &TaskSpec,
    throughput_per_hour: Option<f64>,
    base_duration_min: f64,
    worker_count: Option<f64>,
    duration_min: &mut f64,
    limitation_hits: &mut usize,
    total_limitation_delay: &mut f64,
) -> f64 {
    let delay = task_limitation_delay_min(
        spec.limitation.as_ref(),
        throughput_per_hour,
        base_duration_min,
        worker_count,
    );
    if delay > 0.0 {
        *duration_min += delay;
        *limitation_hits += 1;
        *total_limitation_delay += delay;
    }
    delay
}

/// Simulate issue rolls for a task.  Returns the number of issues that triggered.
fn apply_issues(
    task_key: &str,
    issues_map: &HashMap<String, Vec<IssueSpec>>,
    spec: &TaskSpec,
    task_map: &HashMap<String, TaskSpec>,
    duration_min: &mut f64,
    issue_count: &mut usize,
    rng: &mut DeterministicRng,
) -> usize {
    let Some(task_issues) = issues_map.get(task_key) else {
        return 0;
    };
    let mut hits = 0usize;
    for issue in task_issues {
        let chance = (issue.chance_pct / 100.0).clamp(0.0, 1.0);
        if rng.next_f64() > chance {
            continue;
        }
        *issue_count += 1;
        hits += 1;
        apply_issue_impact(duration_min, issue, spec, task_map, rng);
    }
    hits
}

fn is_all_deps_skipped(spec: &TaskSpec, skipped: &HashSet<String>) -> bool {
    !spec.dependencies.is_empty()
        && spec
            .dependencies
            .iter()
            .filter(|d| !d.trim().is_empty())
            .all(|d| skipped.contains(&normalize_name(d)))
}

fn should_skip_due_to_competing(
    spec: &TaskSpec,
    start_times: &HashMap<String, f64>,
    finish_times: &HashMap<String, f64>,
) -> bool {
    spec.conditions.iter().any(|c| {
        let Some(ref comp) = c.competing_task else {
            return false;
        };
        let ref_time = match c.event {
            TimeConditionEvent::Started => {
                start_times.get(&normalize_name(&c.reference_task)).copied()
            }
            TimeConditionEvent::Completed => finish_times
                .get(&normalize_name(&c.reference_task))
                .copied(),
        };
        let Some(ref_t) = ref_time else {
            return false;
        };
        let Some(&comp_finish) = finish_times.get(&normalize_name(comp)) else {
            return false;
        };
        comp_finish < ref_t + c.delay_minutes
    })
}

fn compute_condition_earliest(
    spec: &TaskSpec,
    start_times: &HashMap<String, f64>,
    finish_times: &HashMap<String, f64>,
) -> f64 {
    spec.conditions
        .iter()
        .filter_map(|c| {
            let ref_time = match c.event {
                TimeConditionEvent::Started => {
                    start_times.get(&normalize_name(&c.reference_task)).copied()
                }
                TimeConditionEvent::Completed => finish_times
                    .get(&normalize_name(&c.reference_task))
                    .copied(),
            };
            ref_time.map(|t| t + c.delay_minutes)
        })
        .fold(0.0f64, f64::max)
}

// Only capture per-task details for the first N runs to cap memory for large simulations.
const DETAIL_CAPTURE_LIMIT: usize = 200;

pub(crate) struct TaskComputation {
    pub(crate) task_start: f64,
    pub(crate) finish_time: f64,
    pub(crate) base_finish_time: f64,
    pub(crate) scheduled_duration: f64,
    pub(crate) task_issue_hits: usize,
    pub(crate) task_limit_delay: f64,
    pub(crate) queue_wait: f64,
    /// Phase C: additional wait due to shift-schedule snapping.
    /// Always 0.0 on the legacy DES topo path (only graph mode uses shift math).
    pub(crate) shift_wait: f64,
    pub(crate) resource_name: Option<String>,
    pub(crate) labor_cost: f64,
    pub(crate) task_cost: f64,
    /// Phase D1: index of the worker slot that was reserved. `None` when no
    /// resource timeline was used (no assigned resource, or no contention path).
    /// Populated only when `use_shift_schedule=true` (graph mode). Used by the
    /// graph executor to push a matching `WorkerFree` event with the exact slot
    /// that was reserved, for deterministic heap tie-breaking.
    pub(crate) reserved_slot_idx: Option<usize>,
}

/// Sample actor counts once per run from their distributions.
/// Non-fixed distributions are sampled using the run's RNG, rounded to integer, clamped to min 1.
pub(crate) fn sample_actor_counts(
    input: &SimulationInput,
    rng: &mut DeterministicRng,
) -> HashMap<String, f64> {
    input
        .actors
        .iter()
        .filter_map(|actor| {
            let dist = actor.count_distribution.as_ref()?;
            let raw = sample_distribution(dist, rng);
            let count = raw.round().max(1.0);
            Some((actor.name.to_lowercase(), count))
        })
        .collect()
}

/// Legacy behavior: only Fixed distributions are used (no sampling).
fn build_actor_counts_legacy(input: &SimulationInput) -> HashMap<String, f64> {
    input
        .actors
        .iter()
        .filter_map(|actor| {
            let count = match &actor.count_distribution {
                Some(DistributionSpec::Fixed { value }) => *value,
                _ => return None,
            };
            if count > 0.0 {
                Some((actor.name.to_lowercase(), count))
            } else {
                None
            }
        })
        .collect()
}

/// Phase G: pure worker-slot picker per the active SelectionPolicy.
/// `slots` is the `next_free_time` for each worker; the picker returns
/// an index. `rng` is the per-run DeterministicRng (used by Random).
/// `rr_counter` is per-resource, per-run state (used by RoundRobin).
///
/// Bit-parity guarantee: with `SelectionPolicy::LeastLoaded` (the default),
/// the result is identical to `min_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(Equal))`
/// including the first-index tie-break.
pub(crate) fn select_worker_idx(
    slots: &[f64],
    policy: SelectionPolicy,
    rng: &mut DeterministicRng,
    rr_counter: &mut usize,
) -> usize {
    use std::cmp::Ordering;
    if slots.is_empty() {
        return 0;
    }
    match policy {
        SelectionPolicy::LeastLoaded => slots
            .iter()
            .enumerate()
            .min_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(Ordering::Equal))
            .map(|(i, _)| i)
            .unwrap_or(0),
        SelectionPolicy::Random => {
            let n = slots.len();
            ((rng.next_f64() * n as f64) as usize).min(n - 1)
        }
        SelectionPolicy::RoundRobin => {
            let i = *rr_counter % slots.len();
            *rr_counter = rr_counter.wrapping_add(1);
            i
        }
    }
}

/// Per-resource worker availability timeline.
/// Each worker slot tracks when it becomes free (next-free timestamp).
pub(crate) struct ResourceTimeline {
    /// next-free timestamps for each worker slot, kept sorted ascending.
    worker_slots: Vec<f64>,
    /// Phase C: per-slot weekly schedule. Length == worker_slots.len().
    /// `None` means always available; preserves pre-Phase-C behavior exactly.
    worker_schedules: Vec<Option<WeeklySchedule>>,
}

impl ResourceTimeline {
    /// Create a timeline with `worker_count` slots and no schedule (always available).
    /// Preserves pre-Phase-C behavior bit-for-bit.
    pub(crate) fn new(worker_count: usize) -> Self {
        let count = worker_count.max(1);
        Self {
            worker_slots: vec![0.0; count],
            worker_schedules: vec![None; count],
        }
    }

    /// Phase D1: return the earliest time at which any worker slot is free.
    /// Used by the graph executor to decide whether a task token can start
    /// immediately or must be enqueued in `pending_by_resource`.
    pub(crate) fn earliest_free_time(&self) -> f64 {
        self.worker_slots
            .iter()
            .copied()
            .fold(f64::INFINITY, f64::min)
    }

    /// Create a timeline where all slots share the same optional weekly schedule.
    /// `schedule: None` is equivalent to `new(count)` (always available).
    pub(crate) fn new_with_schedule(count: usize, schedule: Option<WeeklySchedule>) -> Self {
        let count = count.max(1);
        let schedules = vec![schedule; count];
        Self {
            worker_slots: vec![0.0; count],
            worker_schedules: schedules,
        }
    }

    /// Reserve a worker starting no earlier than `earliest_start`.
    /// Returns (actual_start, queue_wait) where queue_wait = actual_start - earliest_start.
    /// Shift snapping is NOT applied here — use `reserve_with_shift_wait` for graph mode.
    pub(crate) fn reserve(&mut self, earliest_start: f64, duration: f64) -> (f64, f64) {
        // Find the worker that becomes free earliest.
        let (idx, &earliest_free) = self
            .worker_slots
            .iter()
            .enumerate()
            .min_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
            .unwrap(); // safe: worker_slots always has at least 1 element

        let actual_start = earliest_start.max(earliest_free);
        let queue_wait = (actual_start - earliest_start).max(0.0);
        self.worker_slots[idx] = actual_start + duration;
        (actual_start, queue_wait)
    }

    /// Reserve a worker starting no earlier than `earliest_start`, applying
    /// shift-schedule snapping for the picked slot.
    ///
    /// Returns `(actual_start, queue_wait, shift_wait)` where:
    /// - `queue_wait` = time waiting because all workers were busy (pre-Phase-C component)
    /// - `shift_wait` = additional time waiting for the next in-shift window
    ///
    /// When the slot has no schedule (`None`), `shift_wait` is always 0.0 and
    /// the result is bit-identical to `reserve()`.
    ///
    /// Phase D1: LeastLoaded thin wrapper around `reserve_with_shift_wait_indexed`.
    /// Direct callers should prefer `reserve_with_shift_wait_indexed` when they need
    /// the slot index for pushing a `WorkerFree` event.
    /// Phase G: always uses `LeastLoaded`; existing callers that only have shift-wait
    /// semantics don't need to thread a policy through.
    #[allow(dead_code)]
    pub(crate) fn reserve_with_shift_wait(
        &mut self,
        earliest_start: f64,
        duration: f64,
        rng: &mut DeterministicRng,
    ) -> (f64, f64, f64) {
        let (actual_start, queue_wait, shift_wait, _slot_idx) =
            self.reserve_with_shift_wait_indexed(earliest_start, duration, SelectionPolicy::LeastLoaded, rng, &mut 0);
        (actual_start, queue_wait, shift_wait)
    }

    /// Phase D1 / Phase G: same as `reserve_with_shift_wait` but also returns
    /// the slot index that was reserved. Used by the graph executor to push a
    /// `WorkerFree` event for the exact slot that was just allocated, enabling
    /// deterministic tie-breaking in the frontier's min-heap ordering.
    ///
    /// Phase G: the slot is picked by `policy` via `select_worker_idx`. With
    /// the default `LeastLoaded` policy the result is bit-identical to the
    /// pre-Phase-G behavior.
    pub(crate) fn reserve_with_shift_wait_indexed(
        &mut self,
        earliest_start: f64,
        duration: f64,
        policy: SelectionPolicy,
        rng: &mut DeterministicRng,
        rr_counter: &mut usize,
    ) -> (f64, f64, f64, usize) {
        // 1. Pick the slot according to the active selection policy.
        let idx = select_worker_idx(&self.worker_slots, policy, rng, rr_counter);
        let earliest_free = self.worker_slots[idx];

        let after_queue = earliest_start.max(earliest_free);
        let queue_wait = (after_queue - earliest_start).max(0.0);

        // 2. Apply shift snapping for the selected slot.
        let snapped_start = match self.worker_schedules[idx].as_ref() {
            None => {
                // No schedule: behave exactly like the old reserve().
                self.worker_slots[idx] = after_queue + duration;
                return (after_queue, queue_wait, 0.0, idx);
            }
            Some(schedule) => snap_to_shift(after_queue, duration, schedule),
        };

        let shift_wait = (snapped_start - after_queue).max(0.0);
        self.worker_slots[idx] = snapped_start + duration;
        (snapped_start, queue_wait, shift_wait, idx)
    }
}

/// Snap `start` forward into the schedule, then defer further if the task
/// duration would cross the shift-end boundary. Tries up to two shift windows
/// before giving up (edge case: duration > shift length).
fn snap_to_shift(start: f64, duration: f64, schedule: &WeeklySchedule) -> f64 {
    let snapped = next_in_shift_after(start, schedule);

    if fits_within_shift(snapped, duration, schedule) {
        return snapped;
    }

    // Task would cross the shift boundary. Defer to the start of the next window.
    let window_end = window_end_containing(snapped, schedule).unwrap_or(snapped);
    let next_window_start = next_in_shift_after(window_end, schedule);

    if fits_within_shift(next_window_start, duration, schedule) {
        return next_window_start;
    }

    // Duration exceeds even the next shift window (duration > shift length).
    // Accept the next window start and warn; the task will cross the boundary.
    // This is an edge case where the user's model is inconsistent.
    eprintln!(
        "[shifts] WARNING: task duration ({duration:.1} min) exceeds shift window length; \
         task will cross a shift boundary. Increase shift duration or reduce task duration."
    );
    next_window_start
}

fn dependency_finish_times(
    spec: &TaskSpec,
    finish_times: &HashMap<String, f64>,
    base_finish_times: &HashMap<String, f64>,
) -> (f64, f64) {
    let dependency_finish = spec
        .dependencies
        .iter()
        .filter_map(|dep| finish_times.get(&normalize_name(dep)).copied())
        .fold(0.0f64, f64::max);
    let dependency_base_finish = spec
        .dependencies
        .iter()
        .filter_map(|dep| base_finish_times.get(&normalize_name(dep)).copied())
        .fold(0.0f64, f64::max);
    (dependency_finish, dependency_base_finish)
}

fn should_skip_task_execution(
    spec: &TaskSpec,
    skipped_tasks: &HashSet<String>,
    start_times: &HashMap<String, f64>,
    finish_times: &HashMap<String, f64>,
) -> bool {
    is_all_deps_skipped(spec, skipped_tasks)
        || should_skip_due_to_competing(spec, start_times, finish_times)
}

fn record_skipped_task(
    task_name: String,
    task_key: String,
    dependency_finish: f64,
    dependency_base_finish: f64,
    capture_details: bool,
    skipped_tasks: &mut HashSet<String>,
    start_times: &mut HashMap<String, f64>,
    finish_times: &mut HashMap<String, f64>,
    base_finish_times: &mut HashMap<String, f64>,
    task_details: &mut Vec<TaskRunDetail>,
) {
    skipped_tasks.insert(task_key.clone());
    start_times.insert(task_key.clone(), dependency_finish);
    finish_times.insert(task_key.clone(), dependency_finish);
    base_finish_times.insert(task_key, dependency_base_finish);
    if capture_details {
        task_details.push(TaskRunDetail {
            task_name,
            start_min: dependency_finish,
            duration_min: 0.0,
            finish_min: dependency_finish,
            issue_hits: 0,
            limitation_delay_min: 0.0,
            skipped: true,
            resource_name: None,
            queue_wait_min: 0.0,
            labor_cost: 0.0,
            task_cost: 0.0,
            loop_iteration: 1,
            case_id: None,
            total_shift_wait_min: 0.0,
            queue_jump_count: 0,
            // DES topo-sort engine has no BPMN node identity.
            graph_node_id: None,
        });
    }
}

fn compute_task_execution(
    spec: &TaskSpec,
    task_key: &str,
    dependency_finish: f64,
    dependency_base_finish: f64,
    start_times: &HashMap<String, f64>,
    finish_times: &HashMap<String, f64>,
    actor_counts: &HashMap<String, f64>,
    actor_salary_distributions: &HashMap<String, DistributionSpec>,
    resource_timelines: &mut HashMap<String, ResourceTimeline>,
    use_resource_scheduling: bool,
    // Phase C: when `true`, use `reserve_with_shift_wait` (graph mode) instead
    // of `reserve` (legacy DES topo path). `false` preserves pre-Phase-C behavior.
    use_shift_schedule: bool,
    throughput_per_hour: Option<f64>,
    issues_map: &HashMap<String, Vec<IssueSpec>>,
    task_map: &HashMap<String, TaskSpec>,
    issue_count: &mut usize,
    limitation_hits: &mut usize,
    limitation_delay_min: &mut f64,
    rng: &mut DeterministicRng,
    // Phase G: worker selection policy and per-resource RoundRobin counters.
    // Legacy DES topo path passes LeastLoaded + empty HashMap.
    worker_policy: SelectionPolicy,
    rr_counters: &mut HashMap<String, usize>,
    // Agentic spec Phase 3: effective duration multiplier composed from the
    // SlowDown pace factor and the DurationModulator LLM decision, ALREADY
    // resolved + clamped by the caller. Applied to the sampled duration BEFORE
    // the worker-slot reservation so the resource timeline, finish_time, labor
    // cost, and WorkerFree event all agree (Codex finding #2). The legacy DES
    // topo path passes 1.0 (identity), preserving bit-identical behavior.
    duration_multiplier: f64,
) -> TaskComputation {
    let condition_earliest = compute_condition_earliest(spec, start_times, finish_times);
    let dependency_ready = dependency_finish.max(condition_earliest);

    let mut duration_min = sample_task_duration(spec, rng);
    let base_duration_min = duration_min;

    let resource_key = spec.resource.as_ref().map(|r| r.to_lowercase());
    let worker_count = resource_key
        .as_ref()
        .and_then(|r| actor_counts.get(r))
        .copied();

    let task_limit_delay = apply_task_limitation(
        spec,
        throughput_per_hour,
        base_duration_min,
        worker_count,
        &mut duration_min,
        limitation_hits,
        limitation_delay_min,
    );

    let task_issue_hits = apply_issues(
        task_key,
        issues_map,
        spec,
        task_map,
        &mut duration_min,
        issue_count,
        rng,
    );

    // Phase 3: apply the effective duration multiplier BEFORE reservation so
    // the slot reservation below, finish_time, labor cost, and the WorkerFree
    // event (in step_task) all derive from one modulated duration. When the
    // multiplier is 1.0 (DurationModulator off, no SlowDown), this is a no-op
    // and behavior is bit-identical to pre-spec.
    let (scheduled_duration, scheduled_base_duration) = if spec.ignore_duration {
        (0.0, 0.0)
    } else {
        (duration_min * duration_multiplier, base_duration_min)
    };

    // Resource-aware scheduling: reserve a worker slot from the resource timeline.
    // Graph mode uses reserve_with_shift_wait_indexed to apply Phase C shift snapping
    // and Phase G selection policy; legacy DES topo path uses reserve (shift_wait = 0.0).
    // Phase D1: graph mode returns the slot index too (for WorkerFree events).
    let (task_start, queue_wait, shift_wait, reserved_slot_idx) =
        if use_resource_scheduling && scheduled_duration > 0.0 {
            if let Some(ref key) = resource_key {
                if let Some(timeline) = resource_timelines.get_mut(key) {
                    if use_shift_schedule {
                        // Phase G: look up (or insert) the per-resource RoundRobin counter.
                        let rr_counter = rr_counters.entry(key.clone()).or_insert(0);
                        let (start, qw, sw, slot) =
                            timeline.reserve_with_shift_wait_indexed(dependency_ready, scheduled_duration, worker_policy, rng, rr_counter);
                        (start, qw, sw, Some(slot))
                    } else {
                        let (start, qw) = timeline.reserve(dependency_ready, scheduled_duration);
                        (start, qw, 0.0, None)
                    }
                } else {
                    (dependency_ready, 0.0, 0.0, None)
                }
            } else {
                (dependency_ready, 0.0, 0.0, None)
            }
        } else {
            (dependency_ready, 0.0, 0.0, None)
        };

    let finish_time = task_start + scheduled_duration;
    let base_finish_time = dependency_base_finish + scheduled_base_duration;

    // --- Cost sampling ---
    // Task cost: sample once per execution from the task's cost distribution.
    let task_cost = spec
        .cost_distribution
        .as_ref()
        .map(|d| sample_distribution(d, rng).max(0.0))
        .unwrap_or(0.0);

    // Labor cost: hourly_salary * (scheduled_duration / 60).
    // Only charged when there is an assigned resource with a salary distribution,
    // and the task has non-zero scheduled duration.
    let labor_cost = if scheduled_duration > 0.0 {
        resource_key
            .as_ref()
            .and_then(|r| actor_salary_distributions.get(r))
            .map(|d| {
                let hourly_rate = sample_distribution(d, rng).max(0.0);
                hourly_rate * (scheduled_duration / 60.0)
            })
            .unwrap_or(0.0)
    } else {
        0.0
    };

    TaskComputation {
        task_start,
        finish_time,
        base_finish_time,
        scheduled_duration,
        task_issue_hits,
        task_limit_delay,
        queue_wait,
        shift_wait,
        resource_name: spec.resource.clone(),
        labor_cost,
        task_cost,
        reserved_slot_idx,
    }
}

/// Seed a `DeterministicRng` for a single graph-mode run. Approximates the
/// seeding in `run_single_simulation` (golden-ratio constant + per-run
/// multiplier) but is **NOT** bit-for-bit identical: legacy XOR-mixes the
/// run_seed with the constant and ignores `base_seed`; this shim adds them
/// and folds in `base_seed`. Bit-parity tracked for Task 14 (engine
/// dispatch) — different engines having different streams is acceptable per
/// the cache-key 7-tuple in spec §3.3.
pub(crate) fn seed_rng_for_run(base_seed: u64, run_index: usize) -> DeterministicRng {
    let run_seed = (run_index as u64).wrapping_mul(0xA24B_AED4_963E_E407);
    DeterministicRng::new(
        base_seed
            .wrapping_add(0x9E37_79B9_7F4A_7C15u64)
            .wrapping_add(run_seed),
    )
}

/// Phase 0b: derive a separate RNG stream specifically for actor-count sampling
/// so enabling resource scheduling in graph mode doesn't shift the main per-run
/// RNG stream (which would change durations, issue rolls, branch sampling).
/// The fixed offset constant differs from `seed_rng_for_run`'s.
pub(crate) fn seed_actor_count_rng_for_run(base_seed: u64, run_index: usize) -> DeterministicRng {
    let run_seed = (run_index as u64).wrapping_mul(0xC6BC_2796_92B5_C831);
    DeterministicRng::new(
        base_seed
            .wrapping_add(0xACFE_5EAD_DEAD_BEEFu64)
            .wrapping_add(run_seed),
    )
}

/// Per-run resource state for graph mode (Phase 0b). Constructed once per run
/// from the actor-count sub-RNG; passed by &mut into compute_task_execution_for_graph
/// so the graph executor finally shares DES queueing mechanics.
pub(crate) struct RunResourceState {
    pub actor_counts: HashMap<String, f64>,
    pub timelines: HashMap<String, ResourceTimeline>,
    /// Phase G: per-resource RoundRobin counters. Lazily populated; entries
    /// grow on first use. The DES site uses this; the agentic fallback uses
    /// the per-run DecisionRng instead.
    pub(crate) rr_counters: HashMap<String, usize>,
    /// Actor name (lowercase) → hourly cost distribution, built once per run
    /// from `input.actors[].cost_distribution`. Graph mode previously hardcoded
    /// an empty map (Phase 0b placeholder), so agentic / gateway runs always
    /// reported zero labor cost. Now `compute_task_execution_for_graph` reads
    /// this so labor cost matches the DES path. Actors without a configured
    /// cost distribution are simply absent (zero labor cost for their tasks).
    pub(crate) actor_salary_distributions: HashMap<String, DistributionSpec>,
}

impl RunResourceState {
    pub(crate) fn new_for_run(input: &SimulationInput, base_seed: u64, run_index: usize) -> Self {
        let mut actor_rng = seed_actor_count_rng_for_run(base_seed, run_index);
        let actor_counts = sample_actor_counts(input, &mut actor_rng);

        // Build a name → schedule lookup so we can pass Phase C schedules to
        // each ResourceTimeline without a nested loop over `input.actors`.
        let schedule_by_name: HashMap<String, Option<WeeklySchedule>> = input
            .actors
            .iter()
            .map(|a| (a.name.to_lowercase(), a.availability_weekly.clone()))
            .collect();

        let timelines: HashMap<String, ResourceTimeline> = actor_counts
            .iter()
            .map(|(name, &count)| {
                let schedule = schedule_by_name.get(name).cloned().flatten();
                (name.clone(), ResourceTimeline::new_with_schedule(count as usize, schedule))
            })
            .collect();
        let actor_salary_distributions: HashMap<String, DistributionSpec> = input
            .actors
            .iter()
            .filter_map(|a| {
                a.cost_distribution
                    .as_ref()
                    .map(|d| (a.name.to_lowercase(), d.clone()))
            })
            .collect();

        Self { actor_counts, timelines, rr_counters: HashMap::new(), actor_salary_distributions }
    }
}

/// Adapter so `graph_executor` can drive `compute_task_execution` without
/// hand-assembling all of `compute_task_execution`'s private parameters.
/// Bypasses the legacy `dependency_finish_times` machinery — the caller
/// supplies `dependency_finish` directly from the token's arrival time.
///
/// Phase 0b: accepts `resource_state` containing per-run actor counts and
/// resource timelines so graph mode shares DES queueing mechanics.
pub(crate) fn compute_task_execution_for_graph(
    spec: &TaskSpec,
    dependency_finish: f64,
    dependency_base_finish: f64,
    input: &SimulationInput,
    rng: &mut DeterministicRng,
    resource_state: &mut RunResourceState,
    // Phase 3: effective duration multiplier (SlowDown × DurationModulator),
    // already resolved + clamped by the caller. 1.0 = identity.
    duration_multiplier: f64,
) -> TaskComputation {
    // Empty placeholder maps — graph mode does not consult conditions / legacy
    // start_times / finish_times. See spec §3.5 rule 4.
    let start_times: HashMap<String, f64> = HashMap::new();
    let finish_times: HashMap<String, f64> = HashMap::new();
    // Actor salary distributions are built once per run on `resource_state`
    // (from `input.actors[].cost_distribution`) so graph mode charges labor
    // cost the same way the DES path does. Empty entries → zero labor cost.
    let issues_map: HashMap<String, Vec<IssueSpec>> = HashMap::new();
    let task_map: HashMap<String, TaskSpec> = HashMap::new();
    let task_key = normalize_name(&spec.task_name);
    let mut issue_count: usize = 0;
    let mut limitation_hits: usize = 0;
    let mut limitation_delay_min: f64 = 0.0;

    // Phase G: resolve selection policy from SimulationInput, default LeastLoaded.
    let worker_policy = input.worker_selection_policy.unwrap_or_default();

    compute_task_execution(
        spec,
        &task_key,
        dependency_finish,
        dependency_base_finish,
        &start_times,
        &finish_times,
        &resource_state.actor_counts,
        &resource_state.actor_salary_distributions,
        &mut resource_state.timelines,
        /* use_resource_scheduling */ true,
        /* use_shift_schedule */ true,
        input.throughput_per_hour,
        &issues_map,
        &task_map,
        &mut issue_count,
        &mut limitation_hits,
        &mut limitation_delay_min,
        rng,
        worker_policy,
        &mut resource_state.rr_counters,
        duration_multiplier,
    )
}

/// A deterministic, RNG-free representative duration (in minutes) for a task's
/// distribution. Used ONLY to give the `DurationModulator` LLM prompt a sense
/// of the task's baseline magnitude (spec §5.4) — it must NOT consume the run
/// RNG, otherwise enabling the LLM call would perturb the simulation's random
/// stream and break reproducibility relative to the duration-off path. This is
/// also cache-friendly (§6.2 buckets the baseline): the value is constant per
/// task, so identical contexts share a cache entry. Deliberately an estimate,
/// not the per-run sample.
pub(crate) fn distribution_representative_minutes(spec: &TaskSpec) -> f64 {
    let raw = match &spec.distribution {
        DistributionSpec::Fixed { value } => *value,
        DistributionSpec::Uniform { min, max } => (min + max) / 2.0,
        DistributionSpec::Normal { mean, .. } => *mean,
        // For the bounded-exponential shape, the midpoint is a reasonable
        // informational baseline for the prompt.
        DistributionSpec::Exponential { min, max, .. } => (min + max) / 2.0,
    };
    spec.unit.to_minutes(raw.max(0.0))
}

fn apply_task_execution(
    task_name: String,
    task_key: String,
    spec: &TaskSpec,
    capture_details: bool,
    computation: TaskComputation,
    start_times: &mut HashMap<String, f64>,
    finish_times: &mut HashMap<String, f64>,
    base_finish_times: &mut HashMap<String, f64>,
    total_duration: &mut f64,
    base_total_duration: &mut f64,
    per_task_duration: &mut HashMap<String, f64>,
    task_details: &mut Vec<TaskRunDetail>,
) {
    start_times.insert(task_key.clone(), computation.task_start);
    finish_times.insert(task_key.clone(), computation.finish_time);
    base_finish_times.insert(task_key, computation.base_finish_time);

    *total_duration = (*total_duration).max(computation.finish_time);
    *base_total_duration = (*base_total_duration).max(computation.base_finish_time);
    if !spec.ignore_duration {
        *per_task_duration.entry(task_name.clone()).or_insert(0.0) +=
            computation.scheduled_duration;
    }

    if capture_details {
        task_details.push(TaskRunDetail {
            task_name,
            start_min: computation.task_start,
            duration_min: computation.scheduled_duration,
            finish_min: computation.finish_time,
            issue_hits: computation.task_issue_hits,
            limitation_delay_min: computation.task_limit_delay,
            skipped: false,
            resource_name: computation.resource_name.clone(),
            queue_wait_min: computation.queue_wait,
            labor_cost: computation.labor_cost,
            task_cost: computation.task_cost,
            loop_iteration: 1,
            case_id: None,
            // Legacy DES topo path: shift_wait is always 0.0 (compute_task_execution
            // passes use_shift_schedule=false for this path).
            total_shift_wait_min: computation.shift_wait,
            queue_jump_count: 0,
            // DES topo-sort engine has no BPMN node identity.
            graph_node_id: None,
        });
    }
}

fn run_single_simulation(
    model: &ProcessModel,
    input: &SimulationInput,
    task_map: &HashMap<String, TaskSpec>,
    issues_map: &HashMap<String, Vec<IssueSpec>>,
    run_idx: usize,
) -> RunResult {
    let run_seed = (run_idx as u64).wrapping_mul(0xA24B_AED4_963E_E407);
    let mut rng = DeterministicRng::new(0x9E37_79B9_7F4A_7C15u64 ^ run_seed);

    let use_resource_scheduling = input.scheduling_mode == SchedulingMode::ResourceAware;

    // Sample actor counts from distributions (or use legacy fixed-only path).
    let actor_counts = if use_resource_scheduling {
        sample_actor_counts(input, &mut rng)
    } else {
        build_actor_counts_legacy(input)
    };

    // Build per-resource worker availability timelines.
    let mut resource_timelines: HashMap<String, ResourceTimeline> = actor_counts
        .iter()
        .map(|(name, &count)| (name.clone(), ResourceTimeline::new(count as usize)))
        .collect();

    // Build actor salary (cost) distribution lookup keyed by lowercase name.
    let actor_salary_distributions: HashMap<String, DistributionSpec> = input
        .actors
        .iter()
        .filter_map(|a| {
            a.cost_distribution
                .as_ref()
                .map(|d| (a.name.to_lowercase(), d.clone()))
        })
        .collect();

    let mut total_duration = 0.0f64;
    let mut issue_count = 0usize;
    let mut limitation_hits = 0usize;
    let mut limitation_delay_min = 0.0f64;
    let mut base_total_duration = 0.0f64;
    let mut per_task_duration: HashMap<String, f64> = HashMap::new();
    let mut start_times: HashMap<String, f64> = HashMap::new();
    let mut finish_times: HashMap<String, f64> = HashMap::new();
    let mut base_finish_times: HashMap<String, f64> = HashMap::new();
    let capture_details = run_idx <= DETAIL_CAPTURE_LIMIT;
    let mut task_details: Vec<TaskRunDetail> = Vec::new();
    let mut skipped_tasks: HashSet<String> = HashSet::new();
    let mut total_queue_wait = 0.0f64;
    let mut tasks_with_queueing = 0usize;
    let mut run_labor_cost = 0.0f64;
    let mut run_task_cost = 0.0f64;

    for task_name in build_execution_plan(model, task_map) {
        let task_key = normalize_name(&task_name);
        let spec = task_map
            .get(&task_key)
            .cloned()
            .unwrap_or_else(|| default_task_spec(&task_name));
        let (dependency_finish, dependency_base_finish) =
            dependency_finish_times(&spec, &finish_times, &base_finish_times);

        if should_skip_task_execution(&spec, &skipped_tasks, &start_times, &finish_times) {
            record_skipped_task(
                task_name,
                task_key,
                dependency_finish,
                dependency_base_finish,
                capture_details,
                &mut skipped_tasks,
                &mut start_times,
                &mut finish_times,
                &mut base_finish_times,
                &mut task_details,
            );
            continue;
        }

        let computation = compute_task_execution(
            &spec,
            &task_key,
            dependency_finish,
            dependency_base_finish,
            &start_times,
            &finish_times,
            &actor_counts,
            &actor_salary_distributions,
            &mut resource_timelines,
            use_resource_scheduling,
            /* use_shift_schedule */ false, // legacy DES topo path does not honor Phase C shifts
            input.throughput_per_hour,
            issues_map,
            task_map,
            &mut issue_count,
            &mut limitation_hits,
            &mut limitation_delay_min,
            &mut rng,
            // Phase G: legacy DES topo path always uses LeastLoaded; RR counters not applicable.
            SelectionPolicy::LeastLoaded,
            &mut HashMap::new(),
            // Phase 3: DES path never modulates duration — identity multiplier.
            1.0,
        );

        total_queue_wait += computation.queue_wait;
        if computation.queue_wait > 0.0 {
            tasks_with_queueing += 1;
        }
        run_labor_cost += computation.labor_cost;
        run_task_cost += computation.task_cost;

        apply_task_execution(
            task_name,
            task_key,
            &spec,
            capture_details,
            computation,
            &mut start_times,
            &mut finish_times,
            &mut base_finish_times,
            &mut total_duration,
            &mut base_total_duration,
            &mut per_task_duration,
            &mut task_details,
        );
    }

    let bottleneck_task = per_task_duration
        .into_iter()
        .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(task, _)| task)
        .unwrap_or_else(|| "(none)".to_string());

    // Legacy DES topo-sort path doesn't track failure_reason; it always
    // completes its single-pass execution. Pass None so the new failure-reason
    // gate in classify_verdict is a no-op here (preserves pre-extension behavior).
    let verdict = classify_verdict(
        issue_count,
        limitation_hits,
        total_duration,
        base_total_duration,
        None,
    );

    RunResult {
        run_index: run_idx,
        total_duration_min: total_duration,
        issue_count,
        limitation_hits,
        limitation_delay_min,
        bottleneck_task,
        verdict,
        task_details,
        total_queue_wait_min: total_queue_wait,
        tasks_with_queueing,
        labor_cost: run_labor_cost,
        task_cost: run_task_cost,
        total_cost: run_labor_cost + run_task_cost,
        gateway_visits: Vec::new(),
        failure_reason: None,
        // Phase E: legacy topo-sort path has no reneging support.
        failure_reasons: Vec::new(),
        // Phase B fields not applicable on the legacy topo-sort DES path.
        case_cycle_times_min_completed_only: BTreeMap::new(),
        arrivals_in_window: None,
        arrivals_completed_in_window: None,
        cases_still_in_flight_at_window_end: 0,
    }
}

pub fn run_monte_carlo(
    model: &ProcessModel,
    input: &SimulationInput,
    n_runs: usize,
) -> SimulationOutput {
    run_monte_carlo_with_progress(model, input, n_runs, None, None)
}

/// Same as [`run_monte_carlo`] but with an optional progress callback. The
/// callback fires after each completed run on a throttled cadence (see
/// [`is_progress_tick`]) and always once on the final run.
pub fn run_monte_carlo_with_progress(
    model: &ProcessModel,
    input: &SimulationInput,
    n_runs: usize,
    progress: Option<ProgressCallback>,
    cancel: Option<simulator_domain::ports::CancelToken>,
) -> SimulationOutput {
    let runs_n = n_runs.max(1);
    let task_map = build_task_map(input);
    let issues_map = build_issue_map(input);

    let mut runs = Vec::with_capacity(runs_n);
    let mut was_cancelled = false;
    for run_idx in 1..=runs_n {
        // Cooperative cancellation: check before starting each run so a run in
        // progress always finishes and the aggregate covers completed runs only.
        if simulator_domain::ports::is_cancelled(&cancel) {
            was_cancelled = true;
            break;
        }
        runs.push(run_single_simulation(
            model,
            input,
            &task_map,
            &issues_map,
            run_idx,
        ));
        if let Some(cb) = progress.as_ref() {
            if is_progress_tick(run_idx, runs_n) {
                cb(run_idx);
            }
        }
    }

    let summary = summarize_runs(&runs);
    SimulationOutput {
        runs,
        summary,
        agentic_decisions: None,
        requested_runs: runs_n,
        was_cancelled,
    }
}

/// Run a single stochastic simulation with the caller-supplied seed.
///
/// Used by alternative engines (currently the agentic engine) that drive their own outer
/// Monte Carlo loop and need to vary the inner DES seed per iteration. Without
/// this, an outer loop calling `run_monte_carlo(input, 1)` repeatedly would
/// always reuse run_idx=1 and produce byte-identical clones.
pub fn run_single_with_seed(
    model: &ProcessModel,
    input: &SimulationInput,
    seed: usize,
) -> RunResult {
    let task_map = build_task_map(input);
    let issues_map = build_issue_map(input);
    run_single_simulation(model, input, &task_map, &issues_map, seed)
}

// ─────────────────────────────────────────────────────────────────────────────
// DES engine wrapper — implements the SimulationEngine trait
// ─────────────────────────────────────────────────────────────────────────────

/// Thin wrapper around `run_monte_carlo` that implements the `SimulationEngine`
/// trait. The DES body is entirely unchanged; this is purely a type-level seam.
#[derive(Debug, Default)]
pub struct DesEngine;

impl simulator_domain::ports::SimulationEngine for DesEngine {
    fn run_with_progress(
        &self,
        model: &simulator_domain::model::ProcessModel,
        input: &SimulationInput,
        n_runs: usize,
        progress: Option<ProgressCallback>,
        cancel: Option<simulator_domain::ports::CancelToken>,
    ) -> SimulationOutput {
        if should_use_graph_executor(model, input) {
            return run_graph_engine(model, input, n_runs, progress, cancel);
        }
        run_des_engine(model, input, n_runs, progress, cancel)
    }

    fn kind(&self) -> simulator_domain::ports::SimulationEngineKind {
        simulator_domain::ports::SimulationEngineKind::Des
    }
}

/// Returns `true` when the graph executor should be used in place of the
/// legacy topo-sort path. As of Phase 5, the graph executor is the default;
/// it activates whenever:
/// 1. `PS_GATEWAY_ENGINE != "off"` (kill-switch — operators can disable in emergencies)
/// 2. `model.graph` is `Some(...)` (graph topology is available)
/// 3. `input.gateways` is non-empty (there is gateway logic to dispatch on)
///
/// When the env var is unset OR set to anything other than "off", the
/// executor activates if conditions 2 and 3 hold. md-only models (no graph)
/// continue to use the legacy topo-sort path unchanged — that's the §1.5
/// invariance guarantee.
pub(crate) fn should_use_graph_executor(
    model: &simulator_domain::model::ProcessModel,
    input: &SimulationInput,
) -> bool {
    if std::env::var("PS_GATEWAY_ENGINE").as_deref() == Ok("off") {
        return false;
    }
    if model.graph.is_none() {
        return false;
    }
    if input.gateways.is_empty() {
        return false;
    }
    true
}

/// Renamed body of the original `DesEngine::run`. Drives the legacy topo-sort
/// Monte Carlo loop. Kept as a free function so the trait `run` body stays a
/// thin dispatcher.
fn run_des_engine(
    model: &simulator_domain::model::ProcessModel,
    input: &SimulationInput,
    n_runs: usize,
    progress: Option<ProgressCallback>,
    cancel: Option<simulator_domain::ports::CancelToken>,
) -> SimulationOutput {
    run_monte_carlo_with_progress(model, input, n_runs, progress, cancel)
}

/// Drives the graph-executor Monte Carlo loop. Each iteration calls
/// `graph_executor::execute_run` and translates its `ExecutorRunOutput` into
/// a `RunResult` with the same field shape as the legacy path. Resource
/// utilization and bottleneck detection are not yet modelled in graph mode;
/// fields are populated with neutral defaults.
fn run_graph_engine(
    model: &simulator_domain::model::ProcessModel,
    input: &SimulationInput,
    n_runs: usize,
    progress: Option<ProgressCallback>,
    cancel: Option<simulator_domain::ports::CancelToken>,
) -> SimulationOutput {
    let runs_n = n_runs.max(1);
    let mut runs: Vec<RunResult> = Vec::with_capacity(runs_n);
    let mut was_cancelled = false;
    for run_idx in 1..=runs_n {
        // Cooperative cancellation: check before starting each run so a run in
        // progress always finishes and the aggregate covers completed runs only.
        if simulator_domain::ports::is_cancelled(&cancel) {
            was_cancelled = true;
            break;
        }
        let exec_out = crate::graph_executor::execute_run(model, input, input.base_seed, run_idx);
        runs.push(build_run_result_from_executor_output(run_idx, exec_out));
        if let Some(cb) = progress.as_ref() {
            if is_progress_tick(run_idx, runs_n) {
                cb(run_idx);
            }
        }
    }

    let summary = summarize_runs(&runs);
    SimulationOutput {
        runs,
        summary,
        agentic_decisions: None,
        requested_runs: runs_n,
        was_cancelled,
    }
}

/// Compose one `RunResult` from a graph-executor run output. Graph-mode does
/// not yet do resource-aware bottleneck analysis the way the legacy path does;
/// bottleneck = task with the longest individual duration.
pub(crate) fn build_run_result_from_executor_output(
    run_idx: usize,
    exec_out: crate::graph_executor::ExecutorRunOutput,
) -> RunResult {
    let total_duration = exec_out
        .task_details
        .iter()
        .map(|d| d.finish_min)
        .fold(0.0_f64, f64::max);
    let issue_count: usize = exec_out.task_details.iter().map(|d| d.issue_hits).sum();
    let limitation_delay_min: f64 = exec_out
        .task_details
        .iter()
        .map(|d| d.limitation_delay_min)
        .sum();
    let limitation_hits: usize = exec_out
        .task_details
        .iter()
        .filter(|d| d.limitation_delay_min > 0.0)
        .count();
    let total_queue_wait_min: f64 = exec_out
        .task_details
        .iter()
        .map(|d| d.queue_wait_min)
        .sum();
    let tasks_with_queueing = exec_out
        .task_details
        .iter()
        .filter(|d| d.queue_wait_min > 0.0)
        .count();
    let labor_cost: f64 = exec_out.task_details.iter().map(|d| d.labor_cost).sum();
    let task_cost: f64 = exec_out.task_details.iter().map(|d| d.task_cost).sum();

    let bottleneck_task = exec_out
        .task_details
        .iter()
        .max_by(|a, b| {
            a.duration_min
                .partial_cmp(&b.duration_min)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|d| d.task_name.clone())
        .unwrap_or_else(|| "(none)".to_string());

    let verdict = classify_verdict(
        issue_count,
        limitation_hits,
        total_duration,
        total_duration,
        exec_out.failure_reason.as_ref(),
    );

    // Phase B: per-case cycle time computation.
    let (case_cycle_times_min_completed_only, arrivals_in_window, arrivals_completed_in_window, cases_still_in_flight_at_window_end) =
        compute_phase_b_fields(&exec_out.task_details, &exec_out.case_arrival_times, exec_out.simulation_window_minutes);

    RunResult {
        run_index: run_idx,
        total_duration_min: total_duration,
        issue_count,
        limitation_hits,
        limitation_delay_min,
        bottleneck_task,
        verdict,
        task_details: exec_out.task_details,
        total_queue_wait_min,
        tasks_with_queueing,
        labor_cost,
        task_cost,
        total_cost: labor_cost + task_cost,
        gateway_visits: exec_out.gateway_visits,
        failure_reason: exec_out.failure_reason,
        failure_reasons: exec_out.failure_reasons,
        case_cycle_times_min_completed_only,
        arrivals_in_window,
        arrivals_completed_in_window,
        cases_still_in_flight_at_window_end,
    }
}

/// Compute Phase B per-case telemetry fields from task details and arrival times.
/// Returns (case_cycle_times_completed, arrivals_in_window, arrivals_completed, in_flight).
fn compute_phase_b_fields(
    task_details: &[simulator_domain::sim_io::TaskRunDetail],
    case_arrival_times: &BTreeMap<u32, f64>,
    simulation_window_minutes: Option<f64>,
) -> (BTreeMap<u32, f64>, Option<usize>, Option<usize>, usize) {
    if simulation_window_minutes.is_none() || case_arrival_times.is_empty() {
        // Single-case or no-window: return defaults.
        return (BTreeMap::new(), None, None, 0);
    }
    let window = simulation_window_minutes.unwrap();

    // Group task finish times by case_id.
    let mut max_finish_by_case: BTreeMap<u32, f64> = BTreeMap::new();
    for d in task_details {
        let cid = d.case_id.unwrap_or(0);
        let entry = max_finish_by_case.entry(cid).or_insert(f64::NEG_INFINITY);
        if d.finish_min > *entry {
            *entry = d.finish_min;
        }
    }

    let total_arrivals = case_arrival_times.len();
    let mut cycle_times: BTreeMap<u32, f64> = BTreeMap::new();
    let mut completed = 0usize;
    let mut in_flight = 0usize;

    for (cid, arrival_t) in case_arrival_times.iter() {
        match max_finish_by_case.get(cid) {
            Some(&finish_t) if finish_t <= window => {
                // Case completed within window.
                let cycle_time = finish_t - arrival_t;
                cycle_times.insert(*cid, cycle_time);
                completed += 1;
            }
            _ => {
                // Case either has no tasks (window too short) or finished past window end.
                in_flight += 1;
            }
        }
    }

    (cycle_times, Some(total_arrivals), Some(completed), in_flight)
}

fn accumulate_resource_utilization(runs: &[RunResult]) -> HashMap<String, f64> {
    let mut resource_busy: HashMap<String, f64> = HashMap::new();
    let mut resource_total: HashMap<String, f64> = HashMap::new();

    for run in runs {
        for detail in &run.task_details {
            let Some(ref res) = detail.resource_name else {
                continue;
            };
            let key = res.to_lowercase();
            if !detail.skipped && detail.duration_min > 0.0 {
                *resource_busy.entry(key.clone()).or_insert(0.0) += detail.duration_min;
            }
            *resource_total.entry(key).or_insert(0.0) += run.total_duration_min;
        }
    }

    resource_busy
        .iter()
        .map(|(key, &busy)| {
            let total = resource_total.get(key).copied().unwrap_or(1.0);
            let utilization = if total > 0.0 { busy / total } else { 0.0 };
            (key.clone(), (utilization * 100.0).min(100.0))
        })
        .collect()
}

/// Public alias so the agentic engine can reuse the same summary math without
/// duplicating it.  The function body is unchanged from the DES path.
pub fn summarize_runs_pub(runs: &[RunResult]) -> SummaryResult {
    summarize_runs(runs)
}

/// Bundled gateway summary aggregation results so `summarize_runs` can stay flat.
struct GatewaySummaryAggregate {
    gateway_branch_rates: HashMap<String, HashMap<String, f64>>,
    gateway_iteration_stats: HashMap<String, IterationStats>,
    gateway_failure_run_rate_pct: f64,
    gateway_failures_by_reason: HashMap<String, u32>,
    gateway_failures_by_gateway: HashMap<String, u32>,
}

/// Raw per-gateway counters collected on a single sweep over `runs`. Internal
/// to `aggregate_gateway_summary`; the post-processing pass turns these into
/// the rate/stats/percent shapes consumed by `SummaryResult`.
struct GatewayCounters {
    branch_counts: HashMap<String, HashMap<String, u32>>,
    /// gateway_id → per-run visit counts (one entry per run that visited this gateway).
    iter_samples: HashMap<String, Vec<u32>>,
    failures_by_reason: HashMap<String, u32>,
    failures_by_gateway: HashMap<String, u32>,
    runs_with_gateway_failure: u32,
}

/// Single sweep over `runs` collecting the raw counters used by
/// `aggregate_gateway_summary`. Splitting collection from post-processing
/// keeps each step's cognitive complexity low.
fn collect_gateway_counters(runs: &[RunResult]) -> GatewayCounters {
    let mut c = GatewayCounters {
        branch_counts: HashMap::new(),
        iter_samples: HashMap::new(),
        failures_by_reason: HashMap::new(),
        failures_by_gateway: HashMap::new(),
        runs_with_gateway_failure: 0,
    };

    for r in runs {
        // Count visits per gateway in this run, then push one sample per run.
        let mut per_run_counts: HashMap<String, u32> = HashMap::new();
        for v in &r.gateway_visits {
            *c.branch_counts
                .entry(v.gateway_id.clone())
                .or_default()
                .entry(v.branch_taken.clone())
                .or_insert(0) += 1;
            *per_run_counts.entry(v.gateway_id.clone()).or_insert(0) += 1;
        }
        for (gid, count) in per_run_counts {
            c.iter_samples.entry(gid).or_default().push(count);
        }
        if let Some(reason) = &r.failure_reason {
            // Phase E: Abandoned/Escalated are reneging events, not gateway
            // failures. Only count gateway-family reasons in the gateway stats.
            let gateway_failure = match reason {
                RunFailureReason::CapHit { gateway_id } => Some(("cap_hit", gateway_id.clone())),
                RunFailureReason::UnescapableLoop { gateway_id } => Some(("unescapable_loop", gateway_id.clone())),
                RunFailureReason::Deadlock { gateway_id } => Some(("deadlock", gateway_id.clone())),
                RunFailureReason::Abandoned { .. }
                | RunFailureReason::Escalated { .. }
                | RunFailureReason::TaskBudgetExceeded { .. } => None,
            };
            if let Some((key, gid)) = gateway_failure {
                c.runs_with_gateway_failure += 1;
                *c.failures_by_reason.entry(key.to_string()).or_insert(0) += 1;
                *c.failures_by_gateway.entry(gid).or_insert(0) += 1;
            }
        }
    }

    c
}

/// Convert per-gateway edge-counts into rates summing to 1.0 per gateway.
fn compute_gateway_branch_rates(
    branch_counts: &HashMap<String, HashMap<String, u32>>,
) -> HashMap<String, HashMap<String, f64>> {
    branch_counts
        .iter()
        .map(|(gid, edges)| {
            let total: u32 = edges.values().sum();
            let rates: HashMap<String, f64> = edges
                .iter()
                .map(|(eid, c)| {
                    let rate = if total == 0 {
                        0.0
                    } else {
                        *c as f64 / total as f64
                    };
                    (eid.clone(), rate)
                })
                .collect();
            (gid.clone(), rates)
        })
        .collect()
}

/// Convert per-gateway per-run visit-count samples into 5-number summary statistics.
fn compute_gateway_iteration_stats(
    iter_samples: &HashMap<String, Vec<u32>>,
) -> HashMap<String, IterationStats> {
    iter_samples
        .iter()
        .map(|(gid, samples)| {
            let mut sorted: Vec<f64> = samples.iter().map(|n| *n as f64).collect();
            sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let n = sorted.len();
            if n == 0 {
                return (gid.clone(), IterationStats::default());
            }
            let min = sorted[0];
            let max = sorted[n - 1];
            let mean = sorted.iter().sum::<f64>() / n as f64;
            let p50 = percentile(&sorted, 0.50);
            let p95 = percentile(&sorted, 0.95);
            (gid.clone(), IterationStats { min, max, p50, p95, mean })
        })
        .collect()
}

/// Linear-interpolation percentile. `q` ∈ [0, 1]. `sorted` must be ascending,
/// non-empty.
fn percentile(sorted: &[f64], q: f64) -> f64 {
    let n = sorted.len();
    if n == 0 {
        return 0.0;
    }
    if n == 1 {
        return sorted[0];
    }
    let pos = q * (n as f64 - 1.0);
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    if lo == hi {
        return sorted[lo];
    }
    let frac = pos - lo as f64;
    sorted[lo] + frac * (sorted[hi] - sorted[lo])
}

/// Aggregate gateway-related counters across all runs and derive the
/// summary-shape outputs (rates, means, failure stats). Pure: depends only on
/// `runs`. Extracted from `summarize_runs` to keep cognitive complexity low.
fn aggregate_gateway_summary(runs: &[RunResult]) -> GatewaySummaryAggregate {
    let counters = collect_gateway_counters(runs);
    let gateway_branch_rates = compute_gateway_branch_rates(&counters.branch_counts);
    let gateway_iteration_stats = compute_gateway_iteration_stats(&counters.iter_samples);
    let gateway_failure_run_rate_pct = if runs.is_empty() {
        0.0
    } else {
        (counters.runs_with_gateway_failure as f64 / runs.len() as f64) * 100.0
    };

    GatewaySummaryAggregate {
        gateway_branch_rates,
        gateway_iteration_stats,
        gateway_failure_run_rate_pct,
        gateway_failures_by_reason: counters.failures_by_reason,
        gateway_failures_by_gateway: counters.failures_by_gateway,
    }
}

fn summarize_runs(runs: &[RunResult]) -> SummaryResult {
    if runs.is_empty() {
        return SummaryResult {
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
            gateway_branch_rates: std::collections::HashMap::new(),
            gateway_iteration_stats: std::collections::HashMap::new(),
            gateway_failure_run_rate_pct: 0.0,
            gateway_failures_by_reason: std::collections::HashMap::new(),
            gateway_failures_by_gateway: std::collections::HashMap::new(),
            min_case_cycle_time_min: None,
            max_case_cycle_time_min: None,
            avg_case_cycle_time_min: None,
            p95_case_cycle_time_min: None,
            total_cases_completed_across_runs: 0,
            total_cases_still_in_flight_across_runs: 0,
        };
    }

    let mut min_v = f64::INFINITY;
    let mut max_v = f64::NEG_INFINITY;
    let mut sum = 0.0f64;
    let mut total_limitation_delay = 0.0f64;
    let mut total_queue_wait = 0.0f64;
    let mut runs_with_issues = 0usize;
    let mut runs_with_limitations = 0usize;
    let mut runs_with_queueing = 0usize;
    let mut verdict_counts: HashMap<Verdict, usize> = HashMap::new();
    let mut bottleneck_counts: HashMap<String, usize> = HashMap::new();

    let mut min_labor = f64::INFINITY;
    let mut max_labor = f64::NEG_INFINITY;
    let mut sum_labor = 0.0f64;
    let mut min_task_cost = f64::INFINITY;
    let mut max_task_cost = f64::NEG_INFINITY;
    let mut sum_task_cost = 0.0f64;
    let mut min_total = f64::INFINITY;
    let mut max_total = f64::NEG_INFINITY;
    let mut sum_total = 0.0f64;

    // Phase B: collect all completed case cycle times across all runs.
    let mut all_case_cycle_times: Vec<f64> = Vec::new();
    let mut total_cases_completed_across_runs: usize = 0;
    let mut total_cases_still_in_flight_across_runs: usize = 0;

    for run in runs {
        min_v = min_v.min(run.total_duration_min);
        max_v = max_v.max(run.total_duration_min);
        sum += run.total_duration_min;
        total_limitation_delay += run.limitation_delay_min;
        total_queue_wait += run.total_queue_wait_min;
        runs_with_issues += (run.issue_count > 0) as usize;
        runs_with_limitations += (run.limitation_hits > 0) as usize;
        runs_with_queueing += (run.tasks_with_queueing > 0) as usize;
        *verdict_counts.entry(run.verdict).or_insert(0) += 1;
        *bottleneck_counts
            .entry(run.bottleneck_task.clone())
            .or_insert(0) += 1;

        min_labor = min_labor.min(run.labor_cost);
        max_labor = max_labor.max(run.labor_cost);
        sum_labor += run.labor_cost;
        min_task_cost = min_task_cost.min(run.task_cost);
        max_task_cost = max_task_cost.max(run.task_cost);
        sum_task_cost += run.task_cost;
        min_total = min_total.min(run.total_cost);
        max_total = max_total.max(run.total_cost);
        sum_total += run.total_cost;

        // Phase B: accumulate per-case cycle times.
        for &ct in run.case_cycle_times_min_completed_only.values() {
            all_case_cycle_times.push(ct);
        }
        total_cases_completed_across_runs += run.arrivals_completed_in_window.unwrap_or(0);
        total_cases_still_in_flight_across_runs += run.cases_still_in_flight_at_window_end;
    }

    // Phase B: derive summary stats from all completed-case cycle times.
    let (min_case_cycle_time_min, max_case_cycle_time_min, avg_case_cycle_time_min, p95_case_cycle_time_min) =
        if all_case_cycle_times.is_empty() {
            (None, None, None, None)
        } else {
            let mut sorted = all_case_cycle_times.clone();
            sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let n_ct = sorted.len() as f64;
            let min_ct = *sorted.first().unwrap();
            let max_ct = *sorted.last().unwrap();
            let avg_ct = sorted.iter().sum::<f64>() / n_ct;
            let p95_ct = percentile(&sorted, 0.95);
            (Some(min_ct), Some(max_ct), Some(avg_ct), Some(p95_ct))
        };

    let GatewaySummaryAggregate {
        gateway_branch_rates,
        gateway_iteration_stats,
        gateway_failure_run_rate_pct,
        gateway_failures_by_reason,
        gateway_failures_by_gateway,
    } = aggregate_gateway_summary(runs);

    let n = runs.len() as f64;
    SummaryResult {
        min_duration_min: min_v,
        max_duration_min: max_v,
        avg_duration_min: sum / n,
        error_run_rate_pct: (runs_with_issues as f64 / n) * 100.0,
        avg_limitation_delay_min: total_limitation_delay / n,
        runs_with_limitations_pct: (runs_with_limitations as f64 / n) * 100.0,
        verdict_counts,
        bottleneck_counts,
        avg_queue_wait_min: total_queue_wait / n,
        runs_with_queueing_pct: (runs_with_queueing as f64 / n) * 100.0,
        resource_utilization: accumulate_resource_utilization(runs),
        min_labor_cost: min_labor,
        max_labor_cost: max_labor,
        avg_labor_cost: sum_labor / n,
        min_task_cost,
        max_task_cost,
        avg_task_cost: sum_task_cost / n,
        min_total_cost: min_total,
        max_total_cost: max_total,
        avg_total_cost: sum_total / n,
        gateway_branch_rates,
        gateway_iteration_stats,
        gateway_failure_run_rate_pct,
        gateway_failures_by_reason,
        gateway_failures_by_gateway,
        min_case_cycle_time_min,
        max_case_cycle_time_min,
        avg_case_cycle_time_min,
        p95_case_cycle_time_min,
        total_cases_completed_across_runs,
        total_cases_still_in_flight_across_runs,
    }
}

fn classify_verdict(
    issue_count: usize,
    limitation_hits: usize,
    total_duration: f64,
    base_duration: f64,
    failure_reason: Option<&RunFailureReason>,
) -> Verdict {
    // Post-rework defense-in-depth: any failure_reason is always MajorIssues.
    // Pre-extension, the classifier returned `Smooth` for any run with zero
    // issues and zero limitations, regardless of cap-hits, deadlocks, abandoned
    // tasks, or task-budget exhaustion. That meant a runaway BPMN cycle
    // producing an 8-million-minute total could still be reported as ✅ Smooth
    // because the loop had no `issues` attached — exactly the agentic-mode
    // scenario that surfaced this gap.
    if failure_reason.is_some() {
        return Verdict::MajorIssues;
    }

    if issue_count == 0 && limitation_hits == 0 {
        return Verdict::Smooth;
    }

    let ratio = if base_duration > 0.0 {
        ((total_duration - base_duration) / base_duration).max(0.0)
    } else {
        1.0
    };

    if issue_count <= 2 && limitation_hits <= 1 && ratio <= 0.25 {
        Verdict::MinorIssues
    } else {
        Verdict::MajorIssues
    }
}

fn normalize_name(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn sample_distribution(dist: &DistributionSpec, rng: &mut DeterministicRng) -> f64 {
    match *dist {
        DistributionSpec::Fixed { value } => value,
        DistributionSpec::Uniform { min, max } => {
            let lo = min.min(max);
            let hi = min.max(max);
            lo + (hi - lo) * rng.next_f64()
        }
        DistributionSpec::Normal { mean, stddev } => {
            let sd = stddev.abs();
            if sd == 0.0 {
                mean
            } else {
                mean + sd * rng.sample_standard_normal()
            }
        }
        DistributionSpec::Exponential { min, max, exponent } => {
            let lo = min.max(0.0);
            let hi = max.max(lo);
            let range = hi - lo;
            if range == 0.0 {
                lo
            } else {
                let u = rng.next_f64();
                let k = exponent.max(0.0);
                let t = if k < 1e-10 {
                    // k ≈ 0 → uniform over [0, 1]
                    u
                } else {
                    let ek = (k).exp();
                    ((1.0 + u * (ek - 1.0)).ln()) / k
                };
                lo + range * t.clamp(0.0, 1.0)
            }
        }
    }
}

pub(crate) struct DeterministicRng {
    state: u64,
}

impl DeterministicRng {
    pub(crate) fn new(seed: u64) -> Self {
        Self { state: seed.max(1) }
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub(crate) fn next_f64(&mut self) -> f64 {
        let v = self.next_u64() >> 11;
        (v as f64) / ((1u64 << 53) as f64)
    }

    fn sample_standard_normal(&mut self) -> f64 {
        let u1 = self.next_f64().max(1e-12);
        let u2 = self.next_f64();
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }
}

impl simulator_domain::ports::DecisionRng for DeterministicRng {
    fn next_f64(&mut self) -> f64 {
        self.next_f64()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use simulator_domain::sim_io::{ActorSpec, GatewayRunDetail, TimeCondition};
    use simulator_domain::sim_render::{ascii_bar, render_detailed_txt, render_markdown};

    /// Mutex that serializes all tests that mutate `PS_GATEWAY_ENGINE`.
    /// Rust's test harness runs tests in parallel threads by default; without
    /// a lock, concurrent set_var / remove_var calls race. Hold this guard for
    /// the entire duration of any test that reads or writes the env var.
    static ENV_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn fixed_task(name: &str, duration_min: f64) -> TaskSpec {
        TaskSpec {
            task_name: name.to_string(),
            distribution: DistributionSpec::Fixed {
                value: duration_min,
            },
            unit: TimeUnit::Minutes,
            resource: None,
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

    fn model_with_tasks(names: &[&str]) -> ProcessModel {
        ProcessModel {
            tasks: names
                .iter()
                .map(|name| simulator_domain::model::ProcessElement {
                    name: (*name).to_string(),
                    element_type: "Task".to_string(),
                })
                .collect(),
            ..ProcessModel::default()
        }
    }

    #[test]
    fn deterministic_runs_are_repeatable() {
        let model = model_with_tasks(&["Bake"]);
        let input = SimulationInput {
            tasks: vec![TaskSpec {
                task_name: "Bake".to_string(),
                distribution: DistributionSpec::Normal {
                    mean: 10.0,
                    stddev: 1.0,
                },
                unit: TimeUnit::Minutes,
                resource: None,
                ignore_duration: false,
                dependencies: Vec::new(),
                conditions: Vec::new(),
                limitation: None,
                cost_distribution: None,
                graph_node_id: None,
                branch_dependencies: Vec::new(),
                join_mode: JoinMode::default(),
                priority: None,
                reneging: None,
                agentic_issue_hint: None,
                max_rework_per_task: None,
                agentic_duration_volatility: None,
            }],
            ..SimulationInput::default()
        };

        let a = run_monte_carlo(&model, &input, 5);
        let b = run_monte_carlo(&model, &input, 5);
        assert_eq!(a.runs[0].total_duration_min, b.runs[0].total_duration_min);
        assert_eq!(a.summary.avg_duration_min, b.summary.avg_duration_min);
    }

    // ─────────────────────────────────────────────────────────────────────
    // Progress callback regression tests
    // ─────────────────────────────────────────────────────────────────────

    fn collecting_progress_callback() -> (
        simulator_domain::ports::ProgressCallback,
        std::sync::Arc<std::sync::Mutex<Vec<usize>>>,
    ) {
        let recorded = std::sync::Arc::new(std::sync::Mutex::new(Vec::<usize>::new()));
        let recorded_clone = std::sync::Arc::clone(&recorded);
        let cb: simulator_domain::ports::ProgressCallback =
            std::sync::Arc::new(move |done: usize| {
                recorded_clone.lock().unwrap().push(done);
            });
        (cb, recorded)
    }

    fn one_task_input() -> (ProcessModel, SimulationInput) {
        let model = model_with_tasks(&["Bake"]);
        let input = SimulationInput {
            tasks: vec![fixed_task("Bake", 10.0)],
            ..SimulationInput::default()
        };
        (model, input)
    }

    #[test]
    fn progress_callback_fires_every_run_when_n_is_small() {
        let (model, input) = one_task_input();
        let (cb, recorded) = collecting_progress_callback();
        run_monte_carlo_with_progress(&model, &input, 10, Some(cb), None);
        let values = recorded.lock().unwrap().clone();
        assert_eq!(values, (1..=10).collect::<Vec<_>>());
    }

    #[test]
    fn progress_callback_throttles_at_high_n() {
        let (model, input) = one_task_input();
        let (cb, recorded) = collecting_progress_callback();
        run_monte_carlo_with_progress(&model, &input, 10_000, Some(cb), None);
        let values = recorded.lock().unwrap().clone();
        // step = 10_000 / 100 = 100 → fires at 100, 200, …, 10_000.
        assert_eq!(values.len(), 100);
        assert_eq!(*values.first().unwrap(), 100);
        assert_eq!(*values.last().unwrap(), 10_000);
    }

    #[test]
    fn progress_callback_always_fires_on_final_run_when_unaligned() {
        let (model, input) = one_task_input();
        let (cb, recorded) = collecting_progress_callback();
        // step = 10_050 / 100 = 100 → ticks at 100..10_000 (100 calls) + final 10_050.
        run_monte_carlo_with_progress(&model, &input, 10_050, Some(cb), None);
        let values = recorded.lock().unwrap().clone();
        assert_eq!(values.len(), 101);
        assert_eq!(*values.last().unwrap(), 10_050);
    }

    #[test]
    fn none_progress_produces_identical_output_to_run() {
        let (model, input) = one_task_input();
        let with_none = run_monte_carlo_with_progress(&model, &input, 7, None, None);
        let without = run_monte_carlo(&model, &input, 7);
        assert_eq!(
            with_none.summary.avg_duration_min,
            without.summary.avg_duration_min
        );
        assert_eq!(with_none.runs.len(), without.runs.len());
    }

    #[test]
    fn des_cancel_before_any_run_returns_empty_cancelled() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (model, input) = one_task_input();
        let cancel: simulator_domain::ports::CancelToken = std::sync::Arc::new(AtomicBool::new(true));
        cancel.store(true, Ordering::Relaxed);
        let out = run_monte_carlo_with_progress(&model, &input, 10, None, Some(cancel));
        assert!(out.runs.is_empty());
        assert!(out.was_cancelled);
        assert_eq!(out.requested_runs, 10);
    }

    #[test]
    fn des_cancel_after_first_run_returns_partial() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (model, input) = one_task_input();
        let cancel: simulator_domain::ports::CancelToken = std::sync::Arc::new(AtomicBool::new(false));
        let cancel_for_cb = std::sync::Arc::clone(&cancel);
        let progress: ProgressCallback = std::sync::Arc::new(move |_done: usize| {
            cancel_for_cb.store(true, Ordering::Relaxed);
        });
        let out = run_monte_carlo_with_progress(&model, &input, 10, Some(progress), Some(cancel));
        assert!(out.was_cancelled);
        assert_eq!(out.requested_runs, 10);
        assert!(
            !out.runs.is_empty() && out.runs.len() < 10,
            "expected partial run set, got {}",
            out.runs.len()
        );
    }

    #[test]
    fn task_without_limitation_adds_no_limitation_delay() {
        let model = model_with_tasks(&["Bake"]);
        let input = SimulationInput {
            tasks: vec![fixed_task("Bake", 10.0)],
            throughput_per_hour: Some(50.0),
            ..SimulationInput::default()
        };
        let output = run_monte_carlo(&model, &input, 1);
        assert_eq!(output.runs[0].limitation_hits, 0);
        assert_eq!(output.runs[0].limitation_delay_min, 0.0);
    }

    #[test]
    fn hourly_capacity_below_throughput_adds_delay() {
        let model = model_with_tasks(&["Bake"]);
        let mut task = fixed_task("Bake", 10.0);
        task.limitation = Some(TaskLimitationSpec {
            kind: TaskLimitationKind::HourlyCapacity,
            label: "Dispatch capacity".to_string(),
            value: 3.0,
            unit: "orders per hour".to_string(),
            reason: "Only one dispatcher is available".to_string(),
        });
        let input = SimulationInput {
            tasks: vec![task],
            throughput_per_hour: Some(6.0),
            ..SimulationInput::default()
        };
        let output = run_monte_carlo(&model, &input, 1);
        assert!(output.runs[0].limitation_delay_min > 0.0);
        assert_eq!(output.runs[0].limitation_hits, 1);
    }

    #[test]
    fn batch_size_converts_duration_to_capacity() {
        let limitation = TaskLimitationSpec {
            kind: TaskLimitationKind::BatchSize,
            label: "Oven capacity".to_string(),
            value: 4.0,
            unit: "pizzas per batch".to_string(),
            reason: "Single oven".to_string(),
        };
        let capacity = effective_capacity_per_hour(&limitation, 15.0).unwrap();
        assert_eq!(capacity, 16.0);
    }

    #[test]
    fn overloaded_limitation_can_change_bottleneck() {
        let model = model_with_tasks(&["Prep", "Bake"]);
        let prep = fixed_task("Prep", 12.0);
        let mut bake = fixed_task("Bake", 10.0);
        bake.limitation = Some(TaskLimitationSpec {
            kind: TaskLimitationKind::HourlyCapacity,
            label: "Oven throughput".to_string(),
            value: 4.0,
            unit: "orders per hour".to_string(),
            reason: "Only one oven".to_string(),
        });
        let input = SimulationInput {
            tasks: vec![prep, bake],
            throughput_per_hour: Some(8.0),
            ..SimulationInput::default()
        };
        let output = run_monte_carlo(&model, &input, 1);
        assert_eq!(output.runs[0].bottleneck_task, "Bake");
    }

    #[test]
    fn limitation_only_run_is_not_smooth() {
        let verdict = classify_verdict(0, 1, 12.0, 10.0, None);
        assert_eq!(verdict, Verdict::MinorIssues);
    }

    #[test]
    fn classify_verdict_promotes_failure_reason_to_major_issues() {
        // Post-rework gate: any failure_reason → MajorIssues regardless of
        // zero issues/limitations. This is the fix for the agentic-mode
        // scenario where a runaway BPMN cycle returned ✅ Smooth because no
        // static issues were attached to the looping tasks.
        let reason = simulator_domain::sim_io::RunFailureReason::TaskBudgetExceeded {
            count: 50_000,
            budget: 50_000,
        };
        let verdict = classify_verdict(0, 0, 1_000_000.0, 100.0, Some(&reason));
        assert_eq!(verdict, Verdict::MajorIssues);

        let reason_cap = simulator_domain::sim_io::RunFailureReason::CapHit {
            gateway_id: "GW".to_string(),
        };
        let verdict_cap = classify_verdict(0, 0, 100.0, 100.0, Some(&reason_cap));
        assert_eq!(verdict_cap, Verdict::MajorIssues);
    }

    #[test]
    fn classify_verdict_zero_issues_no_failure_stays_smooth() {
        let verdict = classify_verdict(0, 0, 50.0, 50.0, None);
        assert_eq!(verdict, Verdict::Smooth);
    }

    #[test]
    fn no_throughput_means_no_limitation_delay() {
        let model = model_with_tasks(&["Bake"]);
        let mut task = fixed_task("Bake", 10.0);
        task.limitation = Some(TaskLimitationSpec {
            kind: TaskLimitationKind::HourlyCapacity,
            label: "Dispatch capacity".to_string(),
            value: 3.0,
            unit: "orders per hour".to_string(),
            reason: "Only one dispatcher is available".to_string(),
        });
        let input = SimulationInput {
            tasks: vec![task],
            throughput_per_hour: None,
            ..SimulationInput::default()
        };
        let output = run_monte_carlo(&model, &input, 1);
        assert_eq!(output.runs[0].limitation_delay_min, 0.0);
    }

    #[test]
    fn invalid_non_positive_values_behave_as_no_limitation() {
        let limitation = TaskLimitationSpec {
            kind: TaskLimitationKind::HourlyCapacity,
            label: "Broken".to_string(),
            value: 0.0,
            unit: "orders per hour".to_string(),
            reason: "Invalid".to_string(),
        };
        assert!(effective_capacity_per_hour(&limitation, 10.0).is_none());
    }

    #[test]
    fn dependencies_define_the_critical_path() {
        let model = model_with_tasks(&["Prep", "Bake", "Pack"]);
        let prep = fixed_task("Prep", 10.0);
        let bake = fixed_task("Bake", 15.0);
        let mut pack = fixed_task("Pack", 4.0);
        pack.dependencies = vec!["Prep".to_string(), "Bake".to_string()];

        let input = SimulationInput {
            tasks: vec![prep, bake, pack],
            ..SimulationInput::default()
        };

        let output = run_monte_carlo(&model, &input, 1);
        assert_eq!(output.runs[0].total_duration_min, 19.0);
    }

    #[test]
    fn time_condition_delays_task_beyond_dependency_finish() {
        // A takes 10 min. B depends on A and has condition: starts >= 15 min after A started.
        // A starts at 0, finishes at 10. Condition: 0 + 15 = 15. B starts at max(10, 15) = 15.
        // B takes 5 min, so finishes at 20. Total = 20.
        let model = model_with_tasks(&["A", "B"]);
        let task_a = fixed_task("A", 10.0);
        let mut task_b = fixed_task("B", 5.0);
        task_b.dependencies = vec!["A".to_string()];
        task_b.conditions = vec![TimeCondition {
            reference_task: "A".to_string(),
            event: TimeConditionEvent::Started,
            delay_minutes: 15.0,
            competing_task: None,
        }];

        let input = SimulationInput {
            tasks: vec![task_a, task_b],
            ..SimulationInput::default()
        };
        let output = run_monte_carlo(&model, &input, 1);
        assert_eq!(output.runs[0].total_duration_min, 20.0);
    }

    #[test]
    fn competing_task_skips_conditioned_task_when_it_finishes_first() {
        // A takes 10 min. B depends on A and has condition:
        // "15 min after A started, unless A completes first".
        // A finishes at 10. Condition fires at 15. 10 < 15 → B is SKIPPED.
        // Total = 10 (only A contributes to duration).
        let model = model_with_tasks(&["A", "B"]);
        let task_a = fixed_task("A", 10.0);
        let mut task_b = fixed_task("B", 5.0);
        task_b.dependencies = vec!["A".to_string()];
        task_b.conditions = vec![TimeCondition {
            reference_task: "A".to_string(),
            event: TimeConditionEvent::Started,
            delay_minutes: 15.0,
            competing_task: Some("A".to_string()),
        }];

        let input = SimulationInput {
            tasks: vec![task_a, task_b],
            ..SimulationInput::default()
        };
        let output = run_monte_carlo(&model, &input, 1);
        assert_eq!(output.runs[0].total_duration_min, 10.0);
    }

    #[test]
    fn parallel_slots_non_binding_when_exceeding_worker_count() {
        // Bug 3 regression: 7 vehicles (ParallelSlots) for 4 drivers should be
        // non-binding — workers are the bottleneck, not vehicles.
        // Task: "Deliver" takes 30 min, resource "Drivers" has 4 workers.
        // Worker-effective throughput = 4 * (60/30) = 8/hr.
        // Limitation capacity = 7 * (60/30) = 14/hr.
        // Since 8 <= 14, the vehicle limit never binds — delay should be 0.
        // Global throughput is 30/hr but the task can only be executed at the
        // rate the workers can handle (8/hr), not the global rate.
        let model = model_with_tasks(&["Deliver"]);
        let mut task = fixed_task("Deliver", 30.0);
        task.resource = Some("Drivers".to_string());
        task.limitation = Some(TaskLimitationSpec {
            kind: TaskLimitationKind::ParallelSlots,
            label: "Available vehicles".to_string(),
            value: 7.0,
            unit: "vehicles".to_string(),
            reason: "Fleet size".to_string(),
        });
        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Drivers".to_string(),
                count_distribution: Some(DistributionSpec::Fixed { value: 4.0 }),
                cost_distribution: None,
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            }],
            tasks: vec![task],
            throughput_per_hour: Some(30.0),
            ..SimulationInput::default()
        };
        let output = run_monte_carlo(&model, &input, 1);
        // The 7-vehicle limitation should NOT add any delay because the 4 drivers
        // can only push 8 deliveries/hr, well within the 14/hr vehicle capacity.
        assert_eq!(
            output.runs[0].limitation_delay_min, 0.0,
            "Non-binding ParallelSlots should not add delay"
        );
        assert_eq!(output.runs[0].limitation_hits, 0);
    }

    #[test]
    fn parallel_slots_binding_when_below_worker_count() {
        // ParallelSlots = 2 vehicles, 4 drivers, 30 min task.
        // Worker throughput = 4 * (60/30) = 8/hr.
        // Limitation capacity = 2 * (60/30) = 4/hr.
        // Since 8 > 4, the vehicle limit IS binding — delay should be > 0.
        let model = model_with_tasks(&["Deliver"]);
        let mut task = fixed_task("Deliver", 30.0);
        task.resource = Some("Drivers".to_string());
        task.limitation = Some(TaskLimitationSpec {
            kind: TaskLimitationKind::ParallelSlots,
            label: "Available vehicles".to_string(),
            value: 2.0,
            unit: "vehicles".to_string(),
            reason: "Fleet size".to_string(),
        });
        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Drivers".to_string(),
                count_distribution: Some(DistributionSpec::Fixed { value: 4.0 }),
                cost_distribution: None,
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            }],
            tasks: vec![task],
            throughput_per_hour: Some(30.0),
            ..SimulationInput::default()
        };
        let output = run_monte_carlo(&model, &input, 1);
        assert!(
            output.runs[0].limitation_delay_min > 0.0,
            "Binding ParallelSlots (2 vehicles < 4 drivers) should add delay"
        );
        assert_eq!(output.runs[0].limitation_hits, 1);
    }

    #[test]
    fn competing_task_does_not_skip_when_it_finishes_after_condition() {
        // A takes 20 min. B depends on A and has condition:
        // "15 min after A started, unless A completes first".
        // A finishes at 20. Condition fires at 15. 20 < 15 is false → B is NOT skipped.
        // B starts at max(dep_finish=20, condition=15) = 20. B takes 5 min. Total = 25.
        let model = model_with_tasks(&["A", "B"]);
        let task_a = fixed_task("A", 20.0);
        let mut task_b = fixed_task("B", 5.0);
        task_b.dependencies = vec!["A".to_string()];
        task_b.conditions = vec![TimeCondition {
            reference_task: "A".to_string(),
            event: TimeConditionEvent::Started,
            delay_minutes: 15.0,
            competing_task: Some("A".to_string()),
        }];

        let input = SimulationInput {
            tasks: vec![task_a, task_b],
            ..SimulationInput::default()
        };
        let output = run_monte_carlo(&model, &input, 1);
        assert_eq!(output.runs[0].total_duration_min, 25.0);
    }

    // ── Resource-capacity scheduling tests ─────────────────────────────────

    #[test]
    fn one_worker_serializes_independent_tasks() {
        // Two independent tasks (A, B) both use resource "Chef" with 1 worker.
        // A takes 10 min, B takes 10 min. With 1 worker, B must wait for A.
        // Total = 20 min, B has queue_wait = 10.
        let model = model_with_tasks(&["A", "B"]);
        let mut task_a = fixed_task("A", 10.0);
        task_a.resource = Some("Chef".to_string());
        let mut task_b = fixed_task("B", 10.0);
        task_b.resource = Some("Chef".to_string());

        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Chef".to_string(),
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                cost_distribution: None,
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            }],
            tasks: vec![task_a, task_b],
            scheduling_mode: SchedulingMode::ResourceAware,
            ..SimulationInput::default()
        };
        let output = run_monte_carlo(&model, &input, 1);
        let run = &output.runs[0];
        assert_eq!(
            run.total_duration_min, 20.0,
            "1 worker should serialize tasks"
        );
        assert!(
            run.total_queue_wait_min > 0.0,
            "Second task should have queue wait"
        );
        assert_eq!(run.tasks_with_queueing, 1, "Only B should queue");

        // Verify task details.
        let detail_b = run
            .task_details
            .iter()
            .find(|d| d.task_name == "B")
            .unwrap();
        assert_eq!(detail_b.queue_wait_min, 10.0);
        assert_eq!(detail_b.start_min, 10.0);
        assert_eq!(detail_b.resource_name.as_deref(), Some("Chef"));
    }

    #[test]
    fn two_workers_allow_parallel_execution() {
        // Same setup as above but with 2 workers. Both tasks run in parallel.
        // Total = 10 min, no queue wait.
        let model = model_with_tasks(&["A", "B"]);
        let mut task_a = fixed_task("A", 10.0);
        task_a.resource = Some("Chef".to_string());
        let mut task_b = fixed_task("B", 10.0);
        task_b.resource = Some("Chef".to_string());

        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Chef".to_string(),
                count_distribution: Some(DistributionSpec::Fixed { value: 2.0 }),
                cost_distribution: None,
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            }],
            tasks: vec![task_a, task_b],
            scheduling_mode: SchedulingMode::ResourceAware,
            ..SimulationInput::default()
        };
        let output = run_monte_carlo(&model, &input, 1);
        let run = &output.runs[0];
        assert_eq!(
            run.total_duration_min, 10.0,
            "2 workers should allow parallel"
        );
        assert_eq!(run.total_queue_wait_min, 0.0, "No queueing with 2 workers");
        assert_eq!(run.tasks_with_queueing, 0);
    }

    #[test]
    fn no_resource_tasks_bypass_resource_scheduling() {
        // Task without a resource should not be affected by resource scheduling.
        let model = model_with_tasks(&["A", "B"]);
        let task_a = fixed_task("A", 10.0); // no resource
        let task_b = fixed_task("B", 10.0); // no resource

        let input = SimulationInput {
            tasks: vec![task_a, task_b],
            scheduling_mode: SchedulingMode::ResourceAware,
            ..SimulationInput::default()
        };
        let output = run_monte_carlo(&model, &input, 1);
        let run = &output.runs[0];
        // Both tasks are independent with no resource → run in parallel at time 0.
        assert_eq!(run.total_duration_min, 10.0);
        assert_eq!(run.total_queue_wait_min, 0.0);
    }

    #[test]
    fn unknown_resource_follows_fallback_path() {
        // Task references resource "Ghost" that has no actor defined.
        // Should not crash; task runs without resource scheduling.
        let model = model_with_tasks(&["A"]);
        let mut task_a = fixed_task("A", 10.0);
        task_a.resource = Some("Ghost".to_string());

        let input = SimulationInput {
            tasks: vec![task_a],
            scheduling_mode: SchedulingMode::ResourceAware,
            ..SimulationInput::default()
        };
        let output = run_monte_carlo(&model, &input, 1);
        assert_eq!(output.runs[0].total_duration_min, 10.0);
        assert_eq!(output.runs[0].total_queue_wait_min, 0.0);
    }

    #[test]
    fn duration_modulator_reservation_uses_modulated_duration() {
        // Codex finding #2 regression: the duration multiplier must be applied
        // BEFORE the worker-slot reservation, so the resource timeline, the
        // finish_time, and (in step_task) WorkerFree all agree on the MODULATED
        // duration. We assert this directly at the compute layer.
        let mut task = fixed_task("A", 10.0);
        task.resource = Some("Chef".to_string());
        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Chef".to_string(),
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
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
        let mut resource_state = RunResourceState::new_for_run(&input, 1, 0);
        let mut rng = DeterministicRng::new(42);

        // First task at t=0 with a 1.5× multiplier → modulated duration 15 min,
        // and the single worker is reserved for the full 15 min.
        let c1 = compute_task_execution_for_graph(
            &task, 0.0, 0.0, &input, &mut rng, &mut resource_state, 1.5,
        );
        assert!((c1.scheduled_duration - 15.0).abs() < 1e-9,
            "modulated duration should be 1.5*10=15, got {}", c1.scheduled_duration);
        assert!((c1.finish_time - 15.0).abs() < 1e-9,
            "finish should be start(0)+15=15, got {}", c1.finish_time);

        // Second task wants to start at t=0 too, but the worker reserved the
        // MODULATED 15 min — so it cannot start before 15. If the reservation had
        // (buggily) used the unmodulated 10 min, this would start at 10.
        let c2 = compute_task_execution_for_graph(
            &task, 0.0, 0.0, &input, &mut rng, &mut resource_state, 1.0,
        );
        assert!((c2.task_start - 15.0).abs() < 1e-9,
            "second task must start at the first's modulated finish (15), got {} \
             (10.0 would mean the reservation used the unmodulated duration — the bug)",
            c2.task_start);

        // Composition check: a SlowDown slow_factor (1.5) composed with a
        // DurationModulator multiplier (1.2) is a single effective 1.8× — the
        // engine composes via multiplication in step_task and passes the product
        // here. Reserving with 1.8 must yield an 18-min duration.
        let mut rs2 = RunResourceState::new_for_run(&input, 1, 0);
        let composed = 1.5_f64 * 1.2_f64;
        let c3 = compute_task_execution_for_graph(
            &task, 0.0, 0.0, &input, &mut rng, &mut rs2, composed,
        );
        assert!((c3.scheduled_duration - 18.0).abs() < 1e-9,
            "composed 1.5×1.2=1.8 × 10min = 18min, got {}", c3.scheduled_duration);
    }

    #[test]
    fn duration_multiplier_identity_preserves_unmodulated_duration() {
        // The bit-identical guarantee: multiplier 1.0 must leave the duration
        // exactly as sampled (the DES / modulator-off path).
        let mut task = fixed_task("A", 10.0);
        task.resource = Some("Chef".to_string());
        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Chef".to_string(),
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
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
        let mut resource_state = RunResourceState::new_for_run(&input, 1, 0);
        let mut rng = DeterministicRng::new(42);
        let c = compute_task_execution_for_graph(
            &task, 0.0, 0.0, &input, &mut rng, &mut resource_state, 1.0,
        );
        assert!((c.scheduled_duration - 10.0).abs() < 1e-9);
        assert!((c.finish_time - 10.0).abs() < 1e-9);
    }

    #[test]
    fn legacy_mode_preserves_old_timing_behavior() {
        // In legacy mode, 1 worker should NOT cause queueing (old behavior).
        let model = model_with_tasks(&["A", "B"]);
        let mut task_a = fixed_task("A", 10.0);
        task_a.resource = Some("Chef".to_string());
        let mut task_b = fixed_task("B", 10.0);
        task_b.resource = Some("Chef".to_string());

        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Chef".to_string(),
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                cost_distribution: None,
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            }],
            tasks: vec![task_a, task_b],
            scheduling_mode: SchedulingMode::Legacy,
            ..SimulationInput::default()
        };
        let output = run_monte_carlo(&model, &input, 1);
        let run = &output.runs[0];
        // Legacy mode: both independent tasks start at 0, no resource scheduling.
        assert_eq!(run.total_duration_min, 10.0, "Legacy mode should not queue");
        assert_eq!(run.total_queue_wait_min, 0.0);
    }

    #[test]
    fn non_fixed_actor_distribution_is_sampled() {
        // Uniform(2, 4) should always yield at least 2 workers (rounded).
        // With 2+ workers and 2 tasks, no queueing should occur.
        let model = model_with_tasks(&["A", "B"]);
        let mut task_a = fixed_task("A", 10.0);
        task_a.resource = Some("Chef".to_string());
        let mut task_b = fixed_task("B", 10.0);
        task_b.resource = Some("Chef".to_string());

        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Chef".to_string(),
                count_distribution: Some(DistributionSpec::Uniform { min: 2.0, max: 4.0 }),
                cost_distribution: None,
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            }],
            tasks: vec![task_a, task_b],
            scheduling_mode: SchedulingMode::ResourceAware,
            ..SimulationInput::default()
        };
        // Run multiple times; with Uniform(2,4), always >= 2 workers.
        let output = run_monte_carlo(&model, &input, 10);
        for run in &output.runs {
            assert_eq!(
                run.total_duration_min, 10.0,
                "Uniform(2,4) workers should allow parallel execution"
            );
            assert_eq!(run.total_queue_wait_min, 0.0);
        }
    }

    #[test]
    fn resource_capacity_with_seeded_rng_is_deterministic() {
        let model = model_with_tasks(&["A", "B"]);
        let mut task_a = fixed_task("A", 10.0);
        task_a.resource = Some("Chef".to_string());
        let mut task_b = fixed_task("B", 10.0);
        task_b.resource = Some("Chef".to_string());

        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Chef".to_string(),
                count_distribution: Some(DistributionSpec::Normal {
                    mean: 2.0,
                    stddev: 0.5,
                }),
                cost_distribution: None,
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            }],
            tasks: vec![task_a, task_b],
            scheduling_mode: SchedulingMode::ResourceAware,
            ..SimulationInput::default()
        };
        let a = run_monte_carlo(&model, &input, 5);
        let b = run_monte_carlo(&model, &input, 5);
        for i in 0..5 {
            assert_eq!(
                a.runs[i].total_duration_min, b.runs[i].total_duration_min,
                "Run {} should be deterministic",
                i
            );
        }
    }

    #[test]
    fn queue_wait_shown_in_summary_stats() {
        let model = model_with_tasks(&["A", "B"]);
        let mut task_a = fixed_task("A", 10.0);
        task_a.resource = Some("Chef".to_string());
        let mut task_b = fixed_task("B", 10.0);
        task_b.resource = Some("Chef".to_string());

        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Chef".to_string(),
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                cost_distribution: None,
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            }],
            tasks: vec![task_a, task_b],
            scheduling_mode: SchedulingMode::ResourceAware,
            ..SimulationInput::default()
        };
        let output = run_monte_carlo(&model, &input, 1);
        assert!(output.summary.avg_queue_wait_min > 0.0);
        assert_eq!(output.summary.runs_with_queueing_pct, 100.0);
    }

    #[test]
    fn detailed_export_includes_resource_and_queue_columns() {
        let model = model_with_tasks(&["A"]);
        let mut task_a = fixed_task("A", 10.0);
        task_a.resource = Some("Chef".to_string());

        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Chef".to_string(),
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                cost_distribution: None,
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            }],
            tasks: vec![task_a],
            scheduling_mode: SchedulingMode::ResourceAware,
            ..SimulationInput::default()
        };
        let output = run_monte_carlo(&model, &input, 1);
        let txt = render_detailed_txt(&output);
        assert!(
            txt.contains("Resource"),
            "Detailed export should have Resource column"
        );
        assert!(
            txt.contains("Queue Wait"),
            "Detailed export should have Queue Wait column"
        );
        assert!(
            txt.contains("Chef"),
            "Detailed export should show resource name"
        );
    }

    #[test]
    fn markdown_includes_actor_impact_section_when_queueing() {
        let model = model_with_tasks(&["A", "B"]);
        let mut task_a = fixed_task("A", 10.0);
        task_a.resource = Some("Chef".to_string());
        let mut task_b = fixed_task("B", 10.0);
        task_b.resource = Some("Chef".to_string());

        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Chef".to_string(),
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                cost_distribution: None,
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            }],
            tasks: vec![task_a, task_b],
            scheduling_mode: SchedulingMode::ResourceAware,
            ..SimulationInput::default()
        };
        let output = run_monte_carlo(&model, &input, 1);
        let md = render_markdown(&output, None);
        assert!(
            md.contains("### Actor Impact"),
            "Markdown should have Actor Impact section"
        );
        assert!(md.contains("Avg queue wait"), "Should show avg queue wait");
        assert!(
            md.contains("Runs with queueing"),
            "Should show queueing rate"
        );
    }

    #[test]
    fn limitation_math_uses_sampled_worker_counts() {
        // With resource-aware mode, limitation math should still use the
        // sampled worker count (same as legacy for Fixed distributions).
        let model = model_with_tasks(&["Deliver"]);
        let mut task = fixed_task("Deliver", 30.0);
        task.resource = Some("Drivers".to_string());
        task.limitation = Some(TaskLimitationSpec {
            kind: TaskLimitationKind::ParallelSlots,
            label: "Available vehicles".to_string(),
            value: 7.0,
            unit: "vehicles".to_string(),
            reason: "Fleet size".to_string(),
        });
        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Drivers".to_string(),
                count_distribution: Some(DistributionSpec::Fixed { value: 4.0 }),
                cost_distribution: None,
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            }],
            tasks: vec![task],
            throughput_per_hour: Some(30.0),
            scheduling_mode: SchedulingMode::ResourceAware,
            ..SimulationInput::default()
        };
        let output = run_monte_carlo(&model, &input, 1);
        // Same assertion as existing test: non-binding limitation.
        assert_eq!(
            output.runs[0].limitation_delay_min, 0.0,
            "Non-binding ParallelSlots should not add delay in resource-aware mode"
        );
    }

    #[test]
    fn restart_from_task_adds_predecessor_and_retry_duration() {
        // Task A takes 10 min (fixed). Task B takes 5 min (fixed) and depends on A.
        // B has a 100% chance issue with RestartFromTask targeting A.
        // Expected: base = A(10) + B(5) = 15. Issue adds A(10) + B(5) = 15 extra.
        // Total should be 30.
        let model = model_with_tasks(&["A", "B"]);
        let task_a = fixed_task("A", 10.0);
        let mut task_b = fixed_task("B", 5.0);
        task_b.dependencies = vec!["A".to_string()];

        let input = SimulationInput {
            tasks: vec![task_a, task_b],
            issues: vec![IssueSpec {
                task_name: "B".to_string(),
                chance_pct: 100.0,
                description: "Must redo from A".to_string(),
                solution: None,
                impact: IssueImpact::RestartFromTask {
                    task_name: "A".to_string(),
                },
            }],
            ..SimulationInput::default()
        };

        let output = run_monte_carlo(&model, &input, 1);
        let total = output.runs[0].total_duration_min;
        // Base A + B = 15. Issue adds A(10) + B(5) = 15. Total = 30.
        assert_eq!(
            total, 30.0,
            "RestartFromTask should add predecessor + retry duration; got {total}"
        );
    }

    // ── Cost accounting tests ──────────────────────────────────────

    #[test]
    fn fixed_salary_and_duration_produces_exact_labor_cost() {
        let model = model_with_tasks(&["Bake"]);
        let mut task = fixed_task("Bake", 60.0); // 60 min = 1 hour
        task.resource = Some("Baker".to_string());
        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Baker".to_string(),
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                cost_distribution: Some(DistributionSpec::Fixed { value: 30.0 }), // €30/hr
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            }],
            tasks: vec![task],
            ..SimulationInput::default()
        };
        let output = run_monte_carlo(&model, &input, 1);
        let run = &output.runs[0];
        assert_eq!(run.labor_cost, 30.0, "1 hour at €30/hr = €30");
        assert_eq!(run.task_cost, 0.0, "no task cost distribution");
        assert_eq!(run.total_cost, 30.0);
    }

    #[test]
    fn fixed_task_cost_produces_exact_task_cost() {
        let model = model_with_tasks(&["Bake"]);
        let mut task = fixed_task("Bake", 10.0);
        task.cost_distribution = Some(DistributionSpec::Fixed { value: 25.0 });
        let input = SimulationInput {
            tasks: vec![task],
            ..SimulationInput::default()
        };
        let output = run_monte_carlo(&model, &input, 1);
        let run = &output.runs[0];
        assert_eq!(run.task_cost, 25.0);
        assert_eq!(run.labor_cost, 0.0, "no actor salary");
        assert_eq!(run.total_cost, 25.0);
    }

    #[test]
    fn total_cost_equals_labor_plus_task_cost() {
        let model = model_with_tasks(&["Bake"]);
        let mut task = fixed_task("Bake", 120.0); // 2 hours
        task.resource = Some("Baker".to_string());
        task.cost_distribution = Some(DistributionSpec::Fixed { value: 15.0 });
        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Baker".to_string(),
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                cost_distribution: Some(DistributionSpec::Fixed { value: 40.0 }),
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            }],
            tasks: vec![task],
            ..SimulationInput::default()
        };
        let output = run_monte_carlo(&model, &input, 1);
        let run = &output.runs[0];
        // labor: 2h * €40/hr = €80, task: €15, total: €95
        assert_eq!(run.labor_cost, 80.0);
        assert_eq!(run.task_cost, 15.0);
        assert_eq!(run.total_cost, 95.0);
    }

    #[test]
    fn skipped_tasks_add_zero_cost() {
        let model = model_with_tasks(&["A", "B"]);
        let mut task_a = fixed_task("A", 10.0);
        task_a.resource = Some("Worker".to_string());
        task_a.cost_distribution = Some(DistributionSpec::Fixed { value: 5.0 });
        let mut task_b = fixed_task("B", 10.0);
        task_b.dependencies = vec!["A".to_string()];
        task_b.resource = Some("Worker".to_string());
        task_b.cost_distribution = Some(DistributionSpec::Fixed { value: 5.0 });
        // Make B's only dependency A get skipped via competing task logic:
        // Instead, let's use all-deps-skipped: skip A by making A depend on a non-existent
        // skipped dep. Actually the simplest: just check the skipped task detail row.
        // Let's use a condition with competing_task to skip B.
        task_b.conditions = vec![TimeCondition {
            reference_task: "A".to_string(),
            event: TimeConditionEvent::Completed,
            delay_minutes: 999.0,                  // condition fires at t=1009
            competing_task: Some("A".to_string()), // A finishes at t=10, before 1009 → skip B
        }];

        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Worker".to_string(),
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                cost_distribution: Some(DistributionSpec::Fixed { value: 60.0 }),
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            }],
            tasks: vec![task_a, task_b],
            ..SimulationInput::default()
        };
        let output = run_monte_carlo(&model, &input, 1);
        let run = &output.runs[0];
        let b_detail = run
            .task_details
            .iter()
            .find(|d| d.task_name == "B")
            .unwrap();
        assert!(b_detail.skipped);
        assert_eq!(b_detail.labor_cost, 0.0);
        assert_eq!(b_detail.task_cost, 0.0);
        // Total cost should only be from A: labor = 10min/60 * €60 = €10, task = €5
        assert_eq!(run.labor_cost, 10.0);
        assert_eq!(run.task_cost, 5.0);
        assert_eq!(run.total_cost, 15.0);
    }

    #[test]
    fn ignore_duration_task_has_task_cost_but_no_labor_cost() {
        let model = model_with_tasks(&["Notify"]);
        let mut task = fixed_task("Notify", 5.0);
        task.ignore_duration = true;
        task.resource = Some("Worker".to_string());
        task.cost_distribution = Some(DistributionSpec::Fixed { value: 3.0 });
        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Worker".to_string(),
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                cost_distribution: Some(DistributionSpec::Fixed { value: 50.0 }),
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            }],
            tasks: vec![task],
            ..SimulationInput::default()
        };
        let output = run_monte_carlo(&model, &input, 1);
        let run = &output.runs[0];
        assert_eq!(
            run.labor_cost, 0.0,
            "ignore_duration → zero staffed time → zero labor cost"
        );
        assert_eq!(run.task_cost, 3.0, "task cost still applies");
        assert_eq!(run.total_cost, 3.0);
    }

    #[test]
    fn queue_wait_does_not_add_extra_labor_cost() {
        // Two tasks on the same single worker: task B queues behind A.
        // Labor cost should be based on scheduled work time, not queue wait.
        let model = model_with_tasks(&["A", "B"]);
        let mut task_a = fixed_task("A", 60.0);
        task_a.resource = Some("Worker".to_string());
        let mut task_b = fixed_task("B", 60.0);
        task_b.resource = Some("Worker".to_string());
        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Worker".to_string(),
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                cost_distribution: Some(DistributionSpec::Fixed { value: 10.0 }),
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            }],
            tasks: vec![task_a, task_b],
            ..SimulationInput::default()
        };
        let output = run_monte_carlo(&model, &input, 1);
        let run = &output.runs[0];
        // Each task: 60 min work at €10/hr = €10 labor. Total labor = €20.
        assert_eq!(run.labor_cost, 20.0);
    }

    #[test]
    fn summary_aggregates_cost_fields_correctly() {
        let model = model_with_tasks(&["Bake"]);
        let mut task = fixed_task("Bake", 60.0);
        task.resource = Some("Baker".to_string());
        task.cost_distribution = Some(DistributionSpec::Fixed { value: 5.0 });
        let input = SimulationInput {
            actors: vec![ActorSpec {
                name: "Baker".to_string(),
                count_distribution: Some(DistributionSpec::Fixed { value: 1.0 }),
                cost_distribution: Some(DistributionSpec::Fixed { value: 20.0 }),
                shift_start_minutes: None,
                shift_duration_minutes: None,
                availability_weekly: None,
                queue_discipline: None,
            }],
            tasks: vec![task],
            ..SimulationInput::default()
        };
        // Fixed distributions → every run identical.
        let output = run_monte_carlo(&model, &input, 5);
        let s = &output.summary;
        assert_eq!(s.min_labor_cost, 20.0);
        assert_eq!(s.max_labor_cost, 20.0);
        assert_eq!(s.avg_labor_cost, 20.0);
        assert_eq!(s.min_task_cost, 5.0);
        assert_eq!(s.max_task_cost, 5.0);
        assert_eq!(s.avg_task_cost, 5.0);
        assert_eq!(s.min_total_cost, 25.0);
        assert_eq!(s.max_total_cost, 25.0);
        assert_eq!(s.avg_total_cost, 25.0);
    }

    #[test]
    fn run_failure_reason_serialises_round_trip() {
        let r = RunFailureReason::CapHit { gateway_id: "GW".to_string() };
        let json = serde_json::to_string(&r).unwrap();
        let back: RunFailureReason = serde_json::from_str(&json).unwrap();
        assert_eq!(back, r);
    }

    #[test]
    fn task_run_detail_default_loop_iteration_is_one() {
        // Default constructed via existing test helpers should have loop_iteration = 1.
        let d = TaskRunDetail {
            task_name: "T".to_string(),
            start_min: 0.0,
            duration_min: 5.0,
            finish_min: 5.0,
            issue_hits: 0,
            limitation_delay_min: 0.0,
            skipped: false,
            resource_name: None,
            queue_wait_min: 0.0,
            labor_cost: 0.0,
            task_cost: 0.0,
            loop_iteration: 1,
            case_id: None,
            total_shift_wait_min: 0.0,
            queue_jump_count: 0,
            graph_node_id: None,
        };
        assert_eq!(d.loop_iteration, 1);
    }

    #[test]
    fn gateway_run_detail_basic_construction() {
        let g = GatewayRunDetail {
            gateway_id: "GW".to_string(),
            gateway_name: "Decide".to_string(),
            iteration: 1,
            branch_taken: "F_yes".to_string(),
            branch_label: Some("yes".to_string()),
            arrival_time_min: 30.0,
            cap_hit: false,
        };
        assert_eq!(g.gateway_id, "GW");
        assert_eq!(g.iteration, 1);
        assert!(!g.cap_hit);
    }

    #[test]
    fn engine_dispatch_uses_topo_sort_when_env_flag_off_kill_switch() {
        use simulator_domain::ports::SimulationEngine;
        let _guard = ENV_MUTEX.lock().unwrap();
        // SAFETY: single-thread env access enforced by ENV_MUTEX above.
        unsafe { std::env::set_var("PS_GATEWAY_ENGINE", "off"); }
        let model = simulator_domain::model::ProcessModel::default();
        let input = SimulationInput::default();
        let engine = DesEngine::default();
        let _output = engine.run(&model, &input, 1);
        // Did not panic; kill-switch produces topo-sort path output.
        unsafe { std::env::remove_var("PS_GATEWAY_ENGINE"); }
    }

    #[test]
    fn engine_dispatch_uses_graph_when_env_flag_unset_and_graph_equipped() {
        use simulator_domain::parameter_set::{GatewayKind, GatewayParam};
        use simulator_domain::topology::{GraphNode, NodeKind, ProcessGraph};
        let _guard = ENV_MUTEX.lock().unwrap();
        // SAFETY: single-thread env access enforced by ENV_MUTEX above.
        unsafe { std::env::remove_var("PS_GATEWAY_ENGINE"); }
        let graph = ProcessGraph {
            nodes: vec![GraphNode {
                id: "GW".to_string(),
                name: "".to_string(),
                kind: NodeKind::ExclusiveGateway,
            }],
            edges: vec![],
            start_node_ids: vec![],
            end_node_ids: vec![],
        };
        let model = simulator_domain::model::ProcessModel {
            graph: Some(graph),
            ..Default::default()
        };
        let input = SimulationInput {
            gateways: vec![GatewayParam {
                gateway_id: "GW".to_string(),
                gateway_name: "".to_string(),
                kind: GatewayKind::Exclusive,
                branches: vec![],
                max_iterations: Some(10),
                branch_dependencies: vec![],
                task_dependencies: vec![],
            }],
            ..Default::default()
        };
        assert!(
            should_use_graph_executor(&model, &input),
            "Phase 5: default-on means a graph-equipped model with gateways activates the graph executor"
        );
    }

    #[test]
    fn engine_dispatch_uses_topo_sort_when_no_graph_present() {
        let _guard = ENV_MUTEX.lock().unwrap();
        // SAFETY: single-thread env access enforced by ENV_MUTEX above.
        unsafe { std::env::remove_var("PS_GATEWAY_ENGINE"); }
        let model = simulator_domain::model::ProcessModel::default(); // graph = None
        let input = SimulationInput::default();
        assert!(
            !should_use_graph_executor(&model, &input),
            "md-only models (no graph) must continue to use the legacy topo-sort path"
        );
    }

    #[test]
    fn should_use_graph_executor_accepts_parallel_after_phase_3() {
        use simulator_domain::parameter_set::{GatewayKind, GatewayParam};
        use simulator_domain::topology::{GraphNode, NodeKind, ProcessGraph};
        let _guard = ENV_MUTEX.lock().unwrap();
        // SAFETY: single-thread env access enforced by ENV_MUTEX above.
        unsafe { std::env::set_var("PS_GATEWAY_ENGINE", "on"); }
        let graph = ProcessGraph {
            nodes: vec![GraphNode {
                id: "PG".to_string(),
                name: "".to_string(),
                kind: NodeKind::ParallelGateway,
            }],
            edges: vec![],
            start_node_ids: vec![],
            end_node_ids: vec![],
        };
        let model = simulator_domain::model::ProcessModel {
            graph: Some(graph),
            ..Default::default()
        };
        // A non-empty gateways vec satisfies condition 3; parallel is no longer refused.
        let input = SimulationInput {
            gateways: vec![GatewayParam {
                gateway_id: "PG".to_string(),
                gateway_name: "".to_string(),
                kind: GatewayKind::Parallel,
                branches: vec![],
                max_iterations: None,
                branch_dependencies: vec![],
                task_dependencies: vec![],
            }],
            ..Default::default()
        };
        let result = should_use_graph_executor(&model, &input);
        unsafe { std::env::remove_var("PS_GATEWAY_ENGINE"); }
        assert!(result, "Phase 3: parallel gateways must be accepted by graph executor");
    }

    #[test]
    fn render_markdown_emits_gateway_outcomes_when_visits_present() {
        let mut summary = SummaryResult::default();
        let mut branch_rates = std::collections::HashMap::new();
        let mut yes_no = std::collections::HashMap::new();
        yes_no.insert("F_yes".to_string(), 0.7);
        yes_no.insert("F_no".to_string(), 0.3);
        branch_rates.insert("GW".to_string(), yes_no);
        summary.gateway_branch_rates = branch_rates;

        let runs = vec![RunResult {
            gateway_visits: vec![GatewayRunDetail {
                gateway_id: "GW".to_string(),
                gateway_name: "Decide".to_string(),
                iteration: 1,
                branch_taken: "F_yes".to_string(),
                branch_label: Some("yes".to_string()),
                arrival_time_min: 5.0,
                cap_hit: false,
            }],
            ..Default::default()
        }];
        let output = SimulationOutput {
            runs,
            summary,
            agentic_decisions: None,
            ..Default::default()
        };
        let md = render_markdown(&output, None);
        assert!(
            md.contains("Gateway outcomes"),
            "markdown should include Gateway outcomes section, got: {}",
            md
        );
    }

    #[test]
    fn render_markdown_emits_failure_section_only_when_gateway_failures_present() {
        let summary = SummaryResult::default();
        let runs: Vec<RunResult> = vec![];
        let output = SimulationOutput {
            runs,
            summary,
            agentic_decisions: None,
            ..Default::default()
        };
        let md = render_markdown(&output, None);
        assert!(
            !md.contains("Gateway failures"),
            "section omitted when rate is 0"
        );
    }

    #[test]
    fn summarize_runs_aggregates_deadlock_into_failures_by_reason() {
        let runs = vec![
            RunResult {
                run_index: 0,
                failure_reason: Some(RunFailureReason::Deadlock {
                    gateway_id: "GW_join".to_string(),
                }),
                ..Default::default()
            },
            RunResult {
                run_index: 1,
                ..Default::default()
            },
            RunResult {
                run_index: 2,
                ..Default::default()
            },
        ];
        let s = summarize_runs_pub(&runs);
        assert_eq!(s.gateway_failures_by_reason.get("deadlock"), Some(&1));
        assert_eq!(s.gateway_failures_by_gateway.get("GW_join"), Some(&1));
        assert!(
            (s.gateway_failure_run_rate_pct - 33.333).abs() < 0.1,
            "expected ~33.333%, got {}",
            s.gateway_failure_run_rate_pct
        );
    }

    #[test]
    fn run_failure_reason_deadlock_serde_roundtrip() {
        let f = RunFailureReason::Deadlock { gateway_id: "GW_join".to_string() };
        let s = serde_json::to_string(&f).unwrap();
        assert_eq!(s, r#"{"kind":"deadlock","value":{"gateway_id":"GW_join"}}"#);
        let back: RunFailureReason = serde_json::from_str(&s).unwrap();
        assert_eq!(back, f);
    }

    #[test]
    fn render_gateway_failures_section_includes_deadlock_label() {
        let mut summary = SummaryResult::default();
        summary.gateway_failure_run_rate_pct = 25.0;
        summary.gateway_failures_by_reason.insert("deadlock".to_string(), 1);
        summary.gateway_failures_by_reason.insert("cap_hit".to_string(), 2);
        let output = SimulationOutput {
            runs: vec![],
            summary,
            agentic_decisions: None,
            ..Default::default()
        };
        let md = render_markdown(&output, None);
        assert!(md.contains("Gateway failures"), "expected 'Gateway failures' in markdown");
        assert!(md.contains("Deadlock"), "expected 'Deadlock' label in markdown");
        assert!(md.contains("Cap-hit"), "expected 'Cap-hit' label in markdown");
    }

    // ── IterationStats / compute_gateway_iteration_stats / percentile ──────────

    #[test]
    fn iteration_stats_single_sample_yields_constant() {
        let mut samples = HashMap::new();
        samples.insert("GW".to_string(), vec![5u32]);
        let stats = compute_gateway_iteration_stats(&samples);
        let s = stats.get("GW").expect("GW present");
        assert_eq!(s.min, 5.0);
        assert_eq!(s.max, 5.0);
        assert_eq!(s.mean, 5.0);
        assert_eq!(s.p50, 5.0);
        assert_eq!(s.p95, 5.0);
    }

    #[test]
    fn iteration_stats_known_distribution() {
        // Samples 1, 2, 3, 4, 5 — mean = 3.0, median = 3.0, p95 = 4.8 (linear interp).
        let mut samples = HashMap::new();
        samples.insert("GW".to_string(), vec![1u32, 2, 3, 4, 5]);
        let stats = compute_gateway_iteration_stats(&samples);
        let s = stats.get("GW").expect("GW present");
        assert_eq!(s.min, 1.0);
        assert_eq!(s.max, 5.0);
        assert!((s.mean - 3.0).abs() < 0.001);
        assert!((s.p50 - 3.0).abs() < 0.001);
        assert!((s.p95 - 4.8).abs() < 0.01); // linear interp at q=0.95 over 5 elements
    }

    #[test]
    fn iteration_stats_empty_samples_yield_default() {
        let samples: HashMap<String, Vec<u32>> = HashMap::new();
        let stats = compute_gateway_iteration_stats(&samples);
        assert!(stats.is_empty());
    }

    #[test]
    fn percentile_linear_interp_at_boundaries() {
        let sorted = vec![10.0, 20.0, 30.0, 40.0];
        assert_eq!(percentile(&sorted, 0.0), 10.0);
        assert_eq!(percentile(&sorted, 1.0), 40.0);
        // q=0.5 over 4 elements: pos = 1.5, halfway between 20 and 30 → 25.0
        assert_eq!(percentile(&sorted, 0.5), 25.0);
    }

    // ── render_loop_iteration_section ──────────────────────────────────────────

    #[test]
    fn render_loop_iteration_section_emits_full_stats_table() {
        let mut summary = SummaryResult::default();
        summary.gateway_iteration_stats.insert(
            "GW_loop".to_string(),
            IterationStats { min: 1.0, max: 4.0, p50: 2.0, p95: 3.8, mean: 2.3 },
        );
        let output = SimulationOutput { summary, ..Default::default() };
        let md = render_markdown(&output, None);
        assert!(md.contains("Loop iteration summary"));
        assert!(md.contains("GW_loop"));
        assert!(md.contains("| 1 |")); // min as integer-ish
        assert!(md.contains("Min"));
        assert!(md.contains("p95"));
    }

    // ── ascii_bar and render_gateway_outcomes_section tests ──────────────────

    #[test]
    fn ascii_bar_renders_proportional_solid_blocks() {
        // 0.0 → all empty
        assert_eq!(ascii_bar(0.0, 10), "▯▯▯▯▯▯▯▯▯▯");
        // 0.5 → 5 filled, 5 empty
        assert_eq!(ascii_bar(0.5, 10), "▮▮▮▮▮▯▯▯▯▯");
        // 1.0 → all filled
        assert_eq!(ascii_bar(1.0, 10), "▮▮▮▮▮▮▮▮▮▮");
        // Out-of-range: -0.2 clamps to 0 → all empty
        assert_eq!(ascii_bar(-0.2, 10), "▯▯▯▯▯▯▯▯▯▯");
        // Out-of-range: 1.2 clamps to 1 → all filled
        assert_eq!(ascii_bar(1.2, 10), "▮▮▮▮▮▮▮▮▮▮");
    }

    #[test]
    fn render_gateway_outcomes_section_emits_bar_chart() {
        let mut summary = SummaryResult::default();
        let mut rates = std::collections::HashMap::new();
        rates.insert("branch_yes".to_string(), 0.7_f64);
        rates.insert("branch_no".to_string(), 0.3_f64);
        summary.gateway_branch_rates.insert("GW_decision".to_string(), rates);
        let output = SimulationOutput { summary, ..Default::default() };
        let md = render_markdown(&output, None);
        assert!(md.contains("Gateway outcomes"), "section header present");
        assert!(md.contains("GW_decision"), "gateway id present");
        assert!(md.contains("70.0%"), "take rate formatted");
        assert!(md.contains('▮'), "filled bar glyph present");
        assert!(md.contains("Distribution"), "distribution column header present");
    }

    /// Build a minimal model with a single 50/50 XOR gateway for seed tests.
    fn build_xor_50_50_model() -> simulator_domain::model::ProcessModel {
        use simulator_domain::topology::{GraphNode, NodeKind, ProcessGraph};
        let graph = ProcessGraph {
            nodes: vec![
                GraphNode { id: "S".to_string(),  name: "".to_string(),    kind: NodeKind::StartEvent },
                GraphNode { id: "X".to_string(),  name: "Decide".to_string(), kind: NodeKind::ExclusiveGateway },
                GraphNode { id: "A".to_string(),  name: "BranchA".to_string(), kind: NodeKind::Task },
                GraphNode { id: "B".to_string(),  name: "BranchB".to_string(), kind: NodeKind::Task },
                GraphNode { id: "E".to_string(),  name: "".to_string(),    kind: NodeKind::EndEvent },
            ],
            edges: vec![
                simulator_domain::topology::GraphEdge { id: "e1".to_string(), source_id: "S".to_string(), target_id: "X".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                simulator_domain::topology::GraphEdge { id: "e2".to_string(), source_id: "X".to_string(), target_id: "A".to_string(), name: Some("Yes".to_string()), condition_expression: None, is_default: false, is_message_flow: false },
                simulator_domain::topology::GraphEdge { id: "e3".to_string(), source_id: "X".to_string(), target_id: "B".to_string(), name: Some("No".to_string()),  condition_expression: None, is_default: false, is_message_flow: false },
                simulator_domain::topology::GraphEdge { id: "e4".to_string(), source_id: "A".to_string(), target_id: "E".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                simulator_domain::topology::GraphEdge { id: "e5".to_string(), source_id: "B".to_string(), target_id: "E".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec!["S".to_string()],
            end_node_ids: vec!["E".to_string()],
        };
        simulator_domain::model::ProcessModel { graph: Some(graph), ..Default::default() }
    }

    /// Build SimulationInput for the 50/50 XOR model above.
    fn build_xor_50_50_input(base_seed: u64) -> SimulationInput {
        use simulator_domain::parameter_set::{BranchParam, GatewayKind, GatewayParam};
        SimulationInput {
            tasks: vec![
                TaskSpec { task_name: "BranchA".to_string(), graph_node_id: Some("A".to_string()), distribution: DistributionSpec::Fixed { value: 5.0 }, unit: TimeUnit::Minutes, resource: None, ignore_duration: false, dependencies: vec![], limitation: None, conditions: vec![], cost_distribution: None, branch_dependencies: vec![] , join_mode: JoinMode::default(), priority: None, reneging: None, agentic_issue_hint: None, max_rework_per_task: None, agentic_duration_volatility: None },
                TaskSpec { task_name: "BranchB".to_string(), graph_node_id: Some("B".to_string()), distribution: DistributionSpec::Fixed { value: 5.0 }, unit: TimeUnit::Minutes, resource: None, ignore_duration: false, dependencies: vec![], limitation: None, conditions: vec![], cost_distribution: None, branch_dependencies: vec![] , join_mode: JoinMode::default(), priority: None, reneging: None, agentic_issue_hint: None, max_rework_per_task: None, agentic_duration_volatility: None },
            ],
            gateways: vec![GatewayParam {
                gateway_id: "X".to_string(),
                gateway_name: "Decide".to_string(),
                kind: GatewayKind::Exclusive,
                branches: vec![
                    BranchParam { branch_id: "e2".to_string(), branch_label: Some("Yes".to_string()), probability: 0.5, target_node_id: "A".to_string(), is_loop_back: false },
                    BranchParam { branch_id: "e3".to_string(), branch_label: Some("No".to_string()),  probability: 0.5, target_node_id: "B".to_string(), is_loop_back: false },
                ],
                max_iterations: None,
                branch_dependencies: vec![],
                task_dependencies: vec![],
            }],
            base_seed,
            ..Default::default()
        }
    }

    #[test]
    fn run_graph_engine_uses_input_base_seed_not_hardcoded_one() {
        use simulator_domain::ports::SimulationEngine;
        let model = build_xor_50_50_model();
        let input_seed_1   = build_xor_50_50_input(1);
        let input_seed_999 = build_xor_50_50_input(999);

        let _guard = ENV_MUTEX.lock().unwrap();
        // SAFETY: single-thread env access enforced by ENV_MUTEX above.
        unsafe { std::env::set_var("PS_GATEWAY_ENGINE", "on"); }
        let out_1   = DesEngine::default().run(&model, &input_seed_1,   100);
        let out_999 = DesEngine::default().run(&model, &input_seed_999, 100);
        unsafe { std::env::remove_var("PS_GATEWAY_ENGINE"); }

        // With 100 runs and 50/50 XOR, the "Yes" branch take rate should differ
        // between seed=1 and seed=999 — identical rates would mean base_seed
        // wasn't actually plumbed through to the RNG.
        let rate_yes_1 = out_1.summary.gateway_branch_rates
            .get("X")
            .and_then(|m| m.get("e2"))
            .copied()
            .unwrap_or(0.0);
        let rate_yes_999 = out_999.summary.gateway_branch_rates
            .get("X")
            .and_then(|m| m.get("e2"))
            .copied()
            .unwrap_or(0.0);
        assert_ne!(
            rate_yes_1, rate_yes_999,
            "different base_seeds must produce different branch rate samples; \
             identical rates mean base_seed is not plumbed (seed1={}, seed999={})",
            rate_yes_1, rate_yes_999
        );
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Phase G: select_worker_idx unit tests
    // ─────────────────────────────────────────────────────────────────────────

    #[test]
    fn phase_g_select_worker_idx_least_loaded_matches_min_by() {
        // Bit-parity: select_worker_idx(LeastLoaded) must return the same index
        // as `min_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(Ordering::Equal))`.
        use std::cmp::Ordering;
        let slots = vec![10.0_f64, 2.0, 7.0, 2.0]; // tie between index 1 and 3
        let expected_min_by = slots
            .iter()
            .enumerate()
            .min_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(Ordering::Equal))
            .map(|(i, _)| i)
            .unwrap();
        let mut rng = seed_rng_for_run(1, 0);
        let mut rr = 0;
        let got = select_worker_idx(&slots, SelectionPolicy::LeastLoaded, &mut rng, &mut rr);
        assert_eq!(
            got, expected_min_by,
            "LeastLoaded must match min_by result (tie-break: first index wins)"
        );
    }

    #[test]
    fn phase_g_select_worker_idx_random_differs_from_least_loaded_on_some_seed() {
        // With 3 equal workers, LeastLoaded always picks index 0 (first-wins
        // tie-break via min_by). Random should pick a different index on at
        // least one seed across 50 different seeds.
        let slots = vec![0.0_f64, 0.0, 0.0]; // all equal — LeastLoaded picks 0
        let mut rng = seed_rng_for_run(0, 0);
        let mut rr = 0;
        let ll_idx = select_worker_idx(&slots, SelectionPolicy::LeastLoaded, &mut rng, &mut rr);
        // Try 50 different seeds; at least one should pick a non-zero index.
        let mut saw_non_zero = false;
        for seed in 0u64..50 {
            let mut rng2 = seed_rng_for_run(seed, 0);
            let r_idx = select_worker_idx(&slots, SelectionPolicy::Random, &mut rng2, &mut rr);
            if r_idx != ll_idx {
                saw_non_zero = true;
                break;
            }
        }
        assert!(
            saw_non_zero,
            "Random policy should produce at least one non-zero index over 50 different seeds for 3 equal slots"
        );
    }

    #[test]
    fn phase_g_select_worker_idx_round_robin_cycles() {
        // RoundRobin with 3 workers should cycle 0 → 1 → 2 → 0 → 1 → 2.
        let slots = vec![5.0_f64, 5.0, 5.0];
        let mut rng = seed_rng_for_run(1, 0);
        let mut rr: usize = 0;
        let expected = vec![0, 1, 2, 0, 1, 2];
        for (i, &exp) in expected.iter().enumerate() {
            let got = select_worker_idx(&slots, SelectionPolicy::RoundRobin, &mut rng, &mut rr);
            assert_eq!(got, exp, "call {i}: expected {exp}, got {got}");
        }
    }
}
