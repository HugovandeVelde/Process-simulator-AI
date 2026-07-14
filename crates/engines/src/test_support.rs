//! Test doubles for `DecisionPolicy`. Gated behind `#[cfg(any(test,
//! feature = "test-support"))]` so they're available to engine unit tests
//! AND to integration tests in `crates/app/tests/` (which add the
//! `test-support` feature on the engines dep).

use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicUsize, Ordering};

use simulator_domain::ports::{
    Decision, DecisionContext, DecisionError, DecisionKind, DecisionMode, DecisionPolicy,
    DecisionTrace, PaceAction,
};

// ─── ConcurrencyTracker ──────────────────────────────────────────────────────

/// F2A.5: instrumented concurrency tracker for `FakeDecisionPolicy`.
///
/// Each `decide()` call increments `in_flight` on entry, updates
/// `max_observed` via compare-exchange, sleeps for `call_delay_ms` to widen
/// the race window, then decrements `in_flight` on exit. Tests assert that
/// `max_observed()` reached the expected concurrency level — deterministic vs
/// wall-clock timing.
pub struct ConcurrencyTracker {
    pub in_flight: AtomicUsize,
    pub max_observed: AtomicUsize,
    /// Per-call delay (ms) to widen the race window so concurrent workers have
    /// time to overlap. ~20 ms is plenty for most schedulers.
    pub call_delay_ms: u64,
}

impl ConcurrencyTracker {
    pub fn new(call_delay_ms: u64) -> Arc<Self> {
        Arc::new(Self {
            in_flight: AtomicUsize::new(0),
            max_observed: AtomicUsize::new(0),
            call_delay_ms,
        })
    }

    pub fn max_observed(&self) -> usize {
        self.max_observed.load(Ordering::SeqCst)
    }
}

// ─── FakeDecisionPolicy ──────────────────────────────────────────────────────

/// Returns canned decisions in order. Records what was asked.
///
/// Responds in FIFO order from `responses`. When the canned response is not
/// in the `available_edges` / `eligible_actors` set, returns
/// `DecisionError::InvalidLlmOutput` — matching `OllamaDecisionPolicy`'s
/// validation so the `FallbackDecisionPolicy` wrapper can handle it.
///
/// Optionally attach a `ConcurrencyTracker` via `with_concurrency_tracker` to
/// instrument how many `decide()` calls overlap in time (F2A.5).
pub struct FakeDecisionPolicy {
    pub responses: Mutex<Vec<String>>,
    pub call_log: Mutex<Vec<(String, String)>>, // (kind_target, decision)
    pub call_count: Mutex<usize>,
    pub concurrency_tracker: Option<Arc<ConcurrencyTracker>>,
}

impl FakeDecisionPolicy {
    pub fn new(responses: Vec<String>) -> Self {
        Self {
            responses: Mutex::new(responses),
            call_log: Mutex::new(Vec::new()),
            call_count: Mutex::new(0),
            concurrency_tracker: None,
        }
    }

    pub fn call_count(&self) -> usize {
        *self.call_count.lock().unwrap()
    }

    pub fn call_log(&self) -> Vec<(String, String)> {
        self.call_log.lock().unwrap().clone()
    }

    /// Attach a `ConcurrencyTracker` to observe `max_in_flight` across
    /// concurrent `decide()` calls (F2A.5).
    pub fn with_concurrency_tracker(mut self, tracker: Arc<ConcurrencyTracker>) -> Self {
        self.concurrency_tracker = Some(tracker);
        self
    }
}

impl DecisionPolicy for FakeDecisionPolicy {
    fn decide(
        &self,
        ctx: &mut DecisionContext<'_>,
        kind: DecisionKind,
    ) -> Result<(Decision, DecisionTrace), DecisionError> {
        // ── Concurrency tracker: entry ───────────────────────────────────────
        if let Some(t) = &self.concurrency_tracker {
            let now = t.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            // Atomically raise max_observed if this call increased in_flight.
            let mut cur_max = t.max_observed.load(Ordering::SeqCst);
            while now > cur_max {
                match t.max_observed.compare_exchange_weak(
                    cur_max, now, Ordering::SeqCst, Ordering::SeqCst,
                ) {
                    Ok(_) => break,
                    Err(actual) => cur_max = actual,
                }
            }
            // Sleep to widen the race window so sibling workers can join.
            std::thread::sleep(std::time::Duration::from_millis(t.call_delay_ms));
        }

        *self.call_count.lock().unwrap() += 1;

        // Phase 2: QualityOutcome and DurationModulator always return the
        // identity (issue_probability 0.0, multiplier 1.0) without consuming
        // a canned response. These kinds have a fixed safe default that doesn't
        // need caller-supplied responses. Consuming a response would corrupt the
        // ordering for subsequent gateway/assignment calls.
        if matches!(
            &kind,
            DecisionKind::QualityOutcome { .. } | DecisionKind::DurationModulator { .. }
        ) {
            // Fall through to the identity-return arms below without popping.
            let result = match &kind {
                DecisionKind::QualityOutcome { task_id, .. } => {
                    use simulator_domain::sim_io::{IssueCategory, QualityOutcomeDecision, Severity};
                    let d = QualityOutcomeDecision {
                        issue_probability: 0.0,
                        issue_kind: None,
                        category: IssueCategory::None,
                        severity: Severity::Low,
                        added_delay_min: 0.0,
                        rework_to: None,
                        reasoning_summary: "fake-identity".into(),
                    };
                    let trace = DecisionTrace {
                        kind_label: "quality_outcome".into(),
                        kind_target: task_id.clone(),
                        model_used: "fake".into(),
                        mode: ctx.mode,
                        latency_ms: 0,
                        decision: "0.0".into(),
                        reason: "fake-identity".into(),
                        state_snapshot: ctx.state_snapshot.clone(),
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
                    self.call_log.lock().unwrap().push((task_id.clone(), "quality_identity".into()));
                    Ok((simulator_domain::ports::Decision::Quality(d), trace))
                }
                DecisionKind::DurationModulator { task_id, .. } => {
                    use simulator_domain::sim_io::DurationModulatorDecision;
                    let d = DurationModulatorDecision {
                        multiplier: 1.0,
                        reasoning_summary: "fake-identity".into(),
                    };
                    let trace = DecisionTrace {
                        kind_label: "duration_modulator".into(),
                        kind_target: task_id.clone(),
                        model_used: "fake".into(),
                        mode: ctx.mode,
                        latency_ms: 0,
                        decision: "1.0".into(),
                        reason: "fake-identity".into(),
                        state_snapshot: ctx.state_snapshot.clone(),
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
                    self.call_log.lock().unwrap().push((task_id.clone(), "duration_identity".into()));
                    Ok((simulator_domain::ports::Decision::Duration(d), trace))
                }
                _ => unreachable!("matched above"),
            };
            if let Some(t) = &self.concurrency_tracker {
                t.in_flight.fetch_sub(1, Ordering::SeqCst);
            }
            return result;
        }

        let mut responses = self.responses.lock().unwrap();
        if responses.is_empty() {
            // Release the lock before the tracker exit so we don't deadlock
            // on Mutex while another thread waits.
            drop(responses);
            if let Some(t) = &self.concurrency_tracker {
                t.in_flight.fetch_sub(1, Ordering::SeqCst);
            }
            return Err(DecisionError::LlmUnavailable("fake exhausted".into()));
        }
        let response = responses.remove(0);
        drop(responses);

        let result = match &kind {
            DecisionKind::GatewayRoute { gateway_id, available_edges } => {
                if !available_edges.contains(&response) {
                    Err(DecisionError::InvalidLlmOutput {
                        got: response,
                        expected: available_edges.clone(),
                    })
                } else {
                    let trace = DecisionTrace {
                        kind_label: "gateway_route".into(),
                        kind_target: gateway_id.clone(),
                        model_used: "fake".into(),
                        mode: DecisionMode::ThinkOn,
                        latency_ms: 0,
                        decision: response.clone(),
                        reason: "fake-decision".into(),
                        state_snapshot: ctx.state_snapshot.clone(),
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
                    self.call_log.lock().unwrap().push((gateway_id.clone(), response.clone()));
                    Ok((Decision::EdgeChoice(response), trace))
                }
            }
            DecisionKind::TaskAssignment { task_id, eligible_actors } => {
                if !eligible_actors.contains(&response) {
                    Err(DecisionError::InvalidLlmOutput {
                        got: response,
                        expected: eligible_actors.clone(),
                    })
                } else {
                    let trace = DecisionTrace {
                        kind_label: "task_assignment".into(),
                        kind_target: task_id.clone(),
                        model_used: "fake".into(),
                        mode: DecisionMode::ThinkOn,
                        latency_ms: 0,
                        decision: response.clone(),
                        reason: "fake-decision".into(),
                        state_snapshot: ctx.state_snapshot.clone(),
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
                    self.call_log.lock().unwrap().push((task_id.clone(), response.clone()));
                    Ok((Decision::ActorAssignment(response), trace))
                }
            }
            // Phase 3 kinds — FakeDecisionPolicy accepts the canned `response`
            // string as the serialised decision value (e.g. "true"/"false" for
            // Refusal, "continue"/"slow_down"/"break" for Pace, arbitrary text
            // for Narration). This is sufficient for unit tests that verify the
            // policy is called; surface tests in P3.1/P3.2/P3.3 exercise real
            // prompt/parse logic.
            DecisionKind::TaskRefusal { task_id, actor_id, .. } => {
                let refused = response.trim().eq_ignore_ascii_case("true");
                let kind_target = format!("{task_id}:{actor_id}");
                // Normalize to "refused"/"accepted" to match OllamaDecisionPolicy's output.
                let decision_str = if refused { "refused" } else { "accepted" }.to_string();
                let trace = DecisionTrace {
                    kind_label: "task_refusal".into(),
                    kind_target: kind_target.clone(),
                    model_used: "fake".into(),
                    mode: DecisionMode::ThinkOn,
                    latency_ms: 0,
                    decision: decision_str.clone(),
                    reason: "fake-decision".into(),
                    state_snapshot: ctx.state_snapshot.clone(),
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
                self.call_log.lock().unwrap().push((kind_target, decision_str));
                Ok((Decision::Refusal { refused, reason: "fake-decision".into() }, trace))
            }
            DecisionKind::PaceDecision { actor_id, .. } => {
                let action = match response.trim() {
                    "slow_down" => PaceAction::SlowDown,
                    "break" => PaceAction::Break,
                    _ => PaceAction::Continue,
                };
                let trace = DecisionTrace {
                    kind_label: "pace_decision".into(),
                    kind_target: actor_id.clone(),
                    model_used: "fake".into(),
                    mode: DecisionMode::ThinkOn,
                    latency_ms: 0,
                    decision: response.clone(),
                    reason: "fake-decision".into(),
                    state_snapshot: ctx.state_snapshot.clone(),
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
                self.call_log.lock().unwrap().push((actor_id.clone(), response.clone()));
                Ok((Decision::Pace { action, reason: "fake-decision".into() }, trace))
            }
            DecisionKind::TraceNarration { .. } => {
                let trace = DecisionTrace {
                    kind_label: "trace_narration".into(),
                    kind_target: "simulation".into(),
                    model_used: "fake".into(),
                    mode: DecisionMode::ThinkOn,
                    latency_ms: 0,
                    decision: response.clone(),
                    reason: String::new(),
                    state_snapshot: ctx.state_snapshot.clone(),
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
                self.call_log.lock().unwrap().push(("simulation".into(), response.clone()));
                Ok((Decision::Narration { text: response }, trace))
            }
            // QualityOutcome and DurationModulator are handled by the early-return
            // guard above (they never consume a canned response). These arms are
            // unreachable but kept for exhaustiveness. The guard's early-return
            // guarantees they never execute.
            DecisionKind::QualityOutcome { .. } | DecisionKind::DurationModulator { .. } => {
                unreachable!(
                    "QualityOutcome / DurationModulator handled by early-return guard above"
                )
            }
        };

        // ── Concurrency tracker: exit ────────────────────────────────────────
        if let Some(t) = &self.concurrency_tracker {
            t.in_flight.fetch_sub(1, Ordering::SeqCst);
        }

        result
    }
}

// ─── BrokenDecisionPolicy ────────────────────────────────────────────────────

/// Always returns the configured `DecisionError`. Call count is tracked.
///
/// Each `decide` call clones the stored error so callers can verify cycle
/// behaviour across multiple calls.
pub struct BrokenDecisionPolicy {
    pub error: DecisionError,
    pub call_count: Mutex<usize>,
}

impl BrokenDecisionPolicy {
    pub fn new(error: DecisionError) -> Self {
        Self { error, call_count: Mutex::new(0) }
    }

    pub fn call_count(&self) -> usize {
        *self.call_count.lock().unwrap()
    }
}

impl DecisionPolicy for BrokenDecisionPolicy {
    fn decide(
        &self,
        _ctx: &mut DecisionContext<'_>,
        _kind: DecisionKind,
    ) -> Result<(Decision, DecisionTrace), DecisionError> {
        *self.call_count.lock().unwrap() += 1;
        Err(clone_decision_error(&self.error))
    }
}

fn clone_decision_error(err: &DecisionError) -> DecisionError {
    match err {
        DecisionError::LlmUnavailable(s) => DecisionError::LlmUnavailable(s.clone()),
        DecisionError::MalformedResponse(s) => DecisionError::MalformedResponse(s.clone()),
        DecisionError::InvalidLlmOutput { got, expected } => DecisionError::InvalidLlmOutput {
            got: got.clone(),
            expected: expected.clone(),
        },
        DecisionError::ContextExhausted => DecisionError::ContextExhausted,
        DecisionError::OutputBudgetExhausted => DecisionError::OutputBudgetExhausted,
        DecisionError::BudgetExhausted => DecisionError::BudgetExhausted,
    }
}

// ─── Convenience constructors ────────────────────────────────────────────────

/// Build a `FakeDecisionPolicy` wrapped in `FallbackDecisionPolicy`.
///
/// Out-of-set responses degrade rather than propagating as errors, matching
/// the engine's expected wrapping in `web.rs`.
pub fn fake_with_fallback(responses: Vec<String>) -> std::sync::Arc<dyn DecisionPolicy> {
    use std::sync::Arc;
    Arc::new(crate::FallbackDecisionPolicy::new(Arc::new(FakeDecisionPolicy::new(responses))))
}

/// Build a `BrokenDecisionPolicy` wrapped in `FallbackDecisionPolicy`.
pub fn broken_with_fallback(error: DecisionError) -> std::sync::Arc<dyn DecisionPolicy> {
    use std::sync::Arc;
    Arc::new(crate::FallbackDecisionPolicy::new(Arc::new(BrokenDecisionPolicy::new(error))))
}
