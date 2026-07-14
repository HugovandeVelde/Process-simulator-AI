//! `CachingDecisionPolicy` — a transparent `DecisionPolicy` wrapper that sits
//! between `FallbackDecisionPolicy` and `OllamaDecisionPolicy` in the
//! composition chain (`Fallback(Caching(Ollama))`).
//!
//! On every decision, the wrapper:
//!   1. Computes a versioned structured fingerprint (MD5 of canonical JSON).
//!   2. Looks up the fingerprint in the async `DecisionCache` port via a
//!      `block_in_place + block_on` bridge (same pattern as Phase 2A).
//!   3. On cache **hit**: returns the stored decision immediately; latency_ms
//!      is 0; `cache_hit = Some(true)`.
//!   4. On cache **miss**: delegates to `inner`, stores the result (unless
//!      fallback), sets `cache_hit = Some(false)`.
//!
//! The `DecisionCache` port itself lives in `crates/domain/src/ports/decision_cache.rs`.
//! Concrete backends (e.g. `FileDecisionCache`) live in `crates/adapters-learning/`.

use std::sync::Arc;
use tokio::runtime::Handle;

use simulator_domain::ports::{
    CachedDecision, Decision, DecisionCache, DecisionContext, DecisionError, DecisionKind,
    DecisionMode, DecisionPolicy, DecisionTrace, PaceAction,
};

/// Cache key schema version. Baked into every fingerprint hash; bumping this
/// const cold-starts the whole cache (all old fingerprints stop matching the
/// new hashes). Use this as the ONLY invalidation lever — never rely on the
/// stored `CachedDecision.schema_version` for lookup gating.
///
/// History:
///   v1 — Phase 1 stubs (QualityOutcome / DurationModulator had minimal keys,
///        missing context buckets and candidate-set fingerprint).
///   v2 — Phase 4: added discretized fatigue/queue/time-of-day buckets,
///        issue_hint / volatility_hint, bucketed sampled_duration_min, and
///        the sorted-ancestor-name fingerprint for QualityOutcome. JSON payload
///        encoding of QualityOutcomeDecision / DurationModulatorDecision into
///        `CachedDecision.chosen` formalised (see encode/decode blocks below).
const SCHEMA_VERSION: u32 = 2;

pub struct CachingDecisionPolicy {
    inner: Arc<dyn DecisionPolicy>,
    cache: Arc<dyn DecisionCache>,
}

impl CachingDecisionPolicy {
    pub fn new(inner: Arc<dyn DecisionPolicy>, cache: Arc<dyn DecisionCache>) -> Self {
        Self { inner, cache }
    }

    /// Builds the canonical fingerprint for this decision.
    ///
    /// `model_used` is passed explicitly (read from env by `decide`) so tests
    /// can call this function without mutating process-wide env vars, avoiding
    /// cross-test interference when tests run in parallel.
    ///
    /// Bumping `SCHEMA_VERSION` cold-starts the cache for ALL existing entries
    /// (old fingerprints won't match new hashes). Intentional: prevents silent
    /// false hits from key-shape changes.
    pub(crate) fn fingerprint(
        kind: &DecisionKind,
        ctx: &DecisionContext<'_>,
        model_used: &str,
    ) -> String {
        let mode = match ctx.mode {
            DecisionMode::ThinkOn => "think_on",
            DecisionMode::ThinkOff => "think_off",
        };
        let key = match kind {
            DecisionKind::GatewayRoute { gateway_id, available_edges } => {
                let mut edges = available_edges.clone();
                edges.sort();
                serde_json::json!({
                    "schema_version": SCHEMA_VERSION,
                    "kind": "gateway_route",
                    "gateway_id": gateway_id,
                    "iteration": ctx.iteration,
                    "mode": mode,
                    "available_edges": edges,
                    "recent_decisions_in_iteration":
                        ctx.state_snapshot.get("recent_decisions_in_iteration"),
                    "model_used": model_used,
                })
            }
            DecisionKind::TaskAssignment { task_id, eligible_actors } => {
                let mut actors = eligible_actors.clone();
                actors.sort();
                let workload = ctx
                    .state_snapshot
                    .get("eligible_actors")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
                serde_json::json!({
                    "schema_version": SCHEMA_VERSION,
                    "kind": "task_assignment",
                    "task_id": task_id,
                    "iteration": ctx.iteration,
                    "mode": mode,
                    "eligible_actors": actors,
                    "workload": workload,
                    "model_used": model_used,
                })
            }
            // Phase 3 kinds — fingerprinted but not actively cached until
            // P3.1/P3.2/P3.3 land the real prompts. The cache layer is still
            // transparent: it will compute a fingerprint, miss (no stored entry),
            // delegate to inner (which returns InvalidLlmOutput for now), and
            // not store (fallback decisions are never cached).
            DecisionKind::TaskRefusal { task_id, actor_id, trigger_reason } => {
                serde_json::json!({
                    "schema_version": SCHEMA_VERSION,
                    "kind": "task_refusal",
                    "task_id": task_id,
                    "actor_id": actor_id,
                    "trigger_reason": trigger_reason,
                    "iteration": ctx.iteration,
                    "mode": mode,
                    "model_used": model_used,
                })
            }
            DecisionKind::PaceDecision { actor_id, fatigue_level, shift_position, peer_actors } => {
                let mut peers = peer_actors.clone();
                peers.sort();
                serde_json::json!({
                    "schema_version": SCHEMA_VERSION,
                    "kind": "pace_decision",
                    "actor_id": actor_id,
                    "fatigue_level": fatigue_level,
                    "shift_position": shift_position,
                    "peer_actors": peers,
                    "iteration": ctx.iteration,
                    "mode": mode,
                    "model_used": model_used,
                })
            }
            DecisionKind::TraceNarration { .. } => {
                // Narration is per-simulation; use the state_snapshot as the
                // cache key so repeated simulations with identical summaries hit.
                serde_json::json!({
                    "schema_version": SCHEMA_VERSION,
                    "kind": "trace_narration",
                    "state_snapshot": ctx.state_snapshot,
                    "mode": mode,
                    "model_used": model_used,
                })
            }
            // Phase 4 — fully-bucketed fingerprints for the two emergent-variable
            // kinds. Every `{{placeholder}}` in the respective prompt template
            // (spec §4.5 / §5.4) is either keyed below or annotated as
            // decision-irrelevant (spec §6.2 rule: "every placeholder is either
            // keyed or justified as decision-irrelevant in a comment").
            //
            // Bucketing rationale:
            //   tasks_today → nearest 5:   fine enough to capture fatigue steps,
            //     coarse enough that tasks 6 and 7 share a bucket.
            //   queue_depth → nearest 3:   captures low/medium/high pressure tiers
            //     without making every depth value unique.
            //   sim_time_min → hour bucket: time-of-day matters at shift-hour
            //     granularity; sub-hour variation is noise.
            //   sampled_duration_min → nearest power-of-2 minutes: a multiplier
            //     for a 5-min task must not be reused for a 100-min task; power-of-2
            //     bucketing (1, 2, 4, 8, 16, 32, 64, 128, …) gives coarse but
            //     meaningful tiers without making every draw unique.
            //   ancestor_names → sorted + hashed: two calls with different candidate
            //     rework_to sets (different task history) are different decisions.
            DecisionKind::QualityOutcome {
                task_id,
                actor_id,
                issue_hint,
                rework_count,
                ..
            } => {
                // Discretize fatigue and queue pressure from state_snapshot.
                let tasks_today_raw = ctx
                    .state_snapshot
                    .get("tasks_today")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let tasks_today_bucket = (tasks_today_raw / 5) * 5;

                let queue_depth_raw = ctx
                    .state_snapshot
                    .get("queue_depth")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let queue_depth_bucket = (queue_depth_raw / 3) * 3;

                // Time-of-day at hour granularity. sim_time_min is minutes since
                // simulation epoch; reduce to hour-of-day (mod 1440 min/day ÷ 60).
                let sim_time_min = ctx
                    .state_snapshot
                    .get("sim_time_min")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0);
                let hour_bucket = (sim_time_min as u64 % 1440) / 60;

                // Hint value is decision-changing: "Low" and "High" push the LLM
                // toward different issue_probability outputs — it must be keyed.
                let hint_str = serde_json::to_string(issue_hint)
                    .unwrap_or_else(|_| "\"medium\"".into());

                // Candidate rework_to set (ancestor names). Two calls with the
                // same context but different candidate sets are different decisions.
                let mut ancestor_names: Vec<&str> = ctx
                    .state_snapshot
                    .get("ancestor_names")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|s| s.as_str())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                ancestor_names.sort_unstable();
                let ancestor_fingerprint = format!("{:x}", md5::compute(ancestor_names.join(",")));

                serde_json::json!({
                    "schema_version": SCHEMA_VERSION,
                    "kind": "quality_outcome",
                    "task_id": task_id,
                    "actor_id": actor_id,
                    "issue_hint": hint_str,
                    "rework_count": rework_count,
                    "tasks_today_bucket": tasks_today_bucket,
                    "queue_depth_bucket": queue_depth_bucket,
                    "hour_bucket": hour_bucket,
                    "ancestor_fingerprint": ancestor_fingerprint,
                    "iteration": ctx.iteration,
                    "mode": mode,
                    "model_used": model_used,
                })
            }
            DecisionKind::DurationModulator {
                task_id,
                actor_id,
                sampled_duration_min,
                volatility_hint,
            } => {
                // Discretize fatigue and queue pressure from state_snapshot.
                let tasks_today_raw = ctx
                    .state_snapshot
                    .get("tasks_today")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let tasks_today_bucket = (tasks_today_raw / 5) * 5;

                let queue_depth_raw = ctx
                    .state_snapshot
                    .get("queue_depth")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let queue_depth_bucket = (queue_depth_raw / 3) * 3;

                // Time-of-day: sim_time_min is also in state_snapshot for duration calls.
                // shift_position is a string ("unknown" when not wired) so we prefer
                // sim_time_min; fall back to 0 if absent or non-numeric.
                let sim_time_min_val = ctx
                    .state_snapshot
                    .get("sim_time_min")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0);
                let hour_bucket = (sim_time_min_val as u64 % 1440) / 60;

                // Bucket sampled_duration_min to the nearest power-of-2 minutes
                // so a multiplier for a 5-min baseline isn't reused for a 100-min
                // baseline. Power-of-2 tiers: 1, 2, 4, 8, 16, 32, 64, 128, …
                // Values ≤ 0 land in bucket 0.
                let duration_bucket = if *sampled_duration_min > 0.0 {
                    let exp = sampled_duration_min.log2().floor() as i32;
                    2u64.pow(exp.max(0) as u32)
                } else {
                    0
                };

                // Hint is decision-changing: "High" volatility pushes the LLM
                // toward larger |multiplier - 1.0| deviations — must be keyed.
                let hint_str = serde_json::to_string(volatility_hint)
                    .unwrap_or_else(|_| "\"low\"".into());

                // shift_position: not keyed separately — it affects the prompt
                // indirectly but its value ("unknown" in Phase 3) is not a
                // decision-relevant quantity until Phase 5 wires the shift calendar.
                // When wired, replace hour_bucket with a finer shift_fraction_bucket.

                serde_json::json!({
                    "schema_version": SCHEMA_VERSION,
                    "kind": "duration_modulator",
                    "task_id": task_id,
                    "actor_id": actor_id,
                    "volatility_hint": hint_str,
                    "sampled_duration_bucket": duration_bucket,
                    "tasks_today_bucket": tasks_today_bucket,
                    "queue_depth_bucket": queue_depth_bucket,
                    "hour_bucket": hour_bucket,
                    "iteration": ctx.iteration,
                    "mode": mode,
                    "model_used": model_used,
                })
            }
        };
        let canon = serde_json::to_string(&key).expect("canonicalize fingerprint key");
        format!("v{}-{:x}", SCHEMA_VERSION, md5::compute(canon))
    }

    fn now_unix() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }
}

impl DecisionPolicy for CachingDecisionPolicy {
    fn decide(
        &self,
        ctx: &mut DecisionContext<'_>,
        kind: DecisionKind,
    ) -> Result<(Decision, DecisionTrace), DecisionError> {
        let model_used = std::env::var("PS_AGENTIC_MODEL")
            .unwrap_or_else(|_| "gemma4:e4b".into());
        let fingerprint = Self::fingerprint(&kind, ctx, &model_used);

        // === LOOKUP (sync → async bridge) ===
        let cache_hit: Option<CachedDecision> = tokio::task::block_in_place(|| {
            Handle::current().block_on(self.cache.lookup(&fingerprint))
        });

        if let Some(cached) = cache_hit {
            let kind_label = match &kind {
                DecisionKind::GatewayRoute { .. } => "gateway_route",
                DecisionKind::TaskAssignment { .. } => "task_assignment",
                DecisionKind::TaskRefusal { .. } => "task_refusal",
                DecisionKind::PaceDecision { .. } => "pace_decision",
                DecisionKind::TraceNarration { .. } => "trace_narration",
                DecisionKind::QualityOutcome { .. } => "quality_outcome",
                DecisionKind::DurationModulator { .. } => "duration_modulator",
            };
            let kind_target = match &kind {
                DecisionKind::GatewayRoute { gateway_id, .. } => gateway_id.clone(),
                DecisionKind::TaskAssignment { task_id, .. } => task_id.clone(),
                DecisionKind::TaskRefusal { task_id, actor_id, .. } => {
                    format!("{task_id}:{actor_id}")
                }
                DecisionKind::PaceDecision { actor_id, .. } => actor_id.clone(),
                DecisionKind::TraceNarration { .. } => "simulation".into(),
                DecisionKind::QualityOutcome { task_id, .. } => task_id.clone(),
                DecisionKind::DurationModulator { task_id, .. } => task_id.clone(),
            };
            let decision = match &kind {
                DecisionKind::GatewayRoute { .. } => {
                    Decision::EdgeChoice(cached.chosen.clone())
                }
                DecisionKind::TaskAssignment { .. } => {
                    Decision::ActorAssignment(cached.chosen.clone())
                }
                DecisionKind::TaskRefusal { .. } => {
                    let refused = cached.chosen.trim().eq_ignore_ascii_case("true");
                    Decision::Refusal { refused, reason: cached.reason.clone() }
                }
                DecisionKind::PaceDecision { .. } => {
                    let action = match cached.chosen.trim() {
                        "slow_down" => PaceAction::SlowDown,
                        "break" => PaceAction::Break,
                        _ => PaceAction::Continue,
                    };
                    Decision::Pace { action, reason: cached.reason.clone() }
                }
                DecisionKind::TraceNarration { .. } => {
                    Decision::Narration { text: cached.chosen.clone() }
                }
                // Phase 1 / Phase 4: decode JSON-encoded payload structs from
                // `chosen`. On decode failure (e.g., schema mismatch), fall back
                // to the identity decision — no panic, per spec §15.
                DecisionKind::QualityOutcome { .. } => {
                    use simulator_domain::sim_io::{IssueCategory, QualityOutcomeDecision, Severity};
                    let q = serde_json::from_str::<QualityOutcomeDecision>(&cached.chosen)
                        .unwrap_or_else(|_| QualityOutcomeDecision {
                            issue_probability: 0.0,
                            issue_kind: None,
                            category: IssueCategory::None,
                            severity: Severity::Low,
                            added_delay_min: 0.0,
                            rework_to: None,
                            reasoning_summary: "cache_decode_fallback".into(),
                        });
                    Decision::Quality(q)
                }
                DecisionKind::DurationModulator { .. } => {
                    use simulator_domain::sim_io::DurationModulatorDecision;
                    let d = serde_json::from_str::<DurationModulatorDecision>(&cached.chosen)
                        .unwrap_or_else(|_| DurationModulatorDecision {
                            multiplier: 1.0,
                            reasoning_summary: "cache_decode_fallback".into(),
                        });
                    Decision::Duration(d)
                }
            };
            let trace = DecisionTrace {
                kind_label: kind_label.into(),
                kind_target,
                model_used,
                mode: ctx.mode,
                latency_ms: 0, // cache hits cost ~0 ms
                decision: cached.chosen.clone(),
                reason: cached.reason.clone(),
                state_snapshot: ctx.state_snapshot.clone(),
                fallback_used: false,
                fallback_reason: None,
                run_idx: None,     // engine decorates later
                seq_in_run: None,  // engine decorates later
                cache_hit: Some(true),
                cache_original_latency_ms: Some(cached.original_latency_ms),
                instance_url: None, // original URL not preserved across cache boundary (Phase 5 if desired)
                // Phase 5: available_edges not propagated across the cache boundary — cached
                // decisions were stored from a prior decide() call and the full edge list is
                // not carried in CachedDecision. Pre-warming consumers reconstruct the
                // fingerprint from the trace row's available_edges field instead.
                available_edges: None,
                // Token-counting: replay the original call's cost so the
                // "projected, ignore cache" total counts this hit at its
                // representative cost. `None` for pre-token-counting entries.
                input_tokens: cached.input_tokens,
                output_tokens: cached.output_tokens,
            };
            return Ok((decision, trace));
        }

        // === MISS — fall through to inner, then store ===
        let (decision, mut trace) = self.inner.decide(ctx, kind.clone())?;

        // DEFENSIVE GUARD: don't cache fallback decisions even though the
        // wrapper order Fallback(Caching(Ollama)) makes it structurally
        // impossible to reach here with fallback_used=true. If someone
        // re-wires later, this guard prevents silent cache poisoning.
        if !trace.fallback_used {
            let chosen = match &decision {
                Decision::EdgeChoice(s) | Decision::ActorAssignment(s) => s.clone(),
                Decision::Refusal { refused, .. } => refused.to_string(),
                Decision::Pace { action, .. } => match action {
                    PaceAction::Continue => "continue".into(),
                    PaceAction::SlowDown => "slow_down".into(),
                    PaceAction::Break => "break".into(),
                    PaceAction::HandOff { target_actor } => {
                        format!("hand_off:{target_actor}")
                    }
                },
                Decision::Narration { text } => text.clone(),
                // Phase 1: new emergent-variable kinds. Per spec §0 fact 5 and
                // Phase 4, the cache encodes the inner payload struct as JSON into
                // `chosen` so the decode branch can reconstruct the typed decision
                // without making `Decision` itself Serialize. For Phase 1, the
                // engine never constructs these, but the arm must exist to keep
                // the compiler happy. The JSON encode path is identical to what
                // Phase 4 will formalise.
                Decision::Quality(q) => {
                    serde_json::to_string(q).unwrap_or_else(|_| "{}".into())
                }
                Decision::Duration(d) => {
                    serde_json::to_string(d).unwrap_or_else(|_| "{}".into())
                }
            };
            let entry = CachedDecision {
                chosen,
                reason: trace.reason.clone(),
                original_latency_ms: trace.latency_ms,
                cached_at: Self::now_unix(),
                schema_version: SCHEMA_VERSION,
                // Token-counting: persist the real call's cost so future cache
                // hits (this session or a later one) can replay it for the
                // projected total.
                input_tokens: trace.input_tokens,
                output_tokens: trace.output_tokens,
            };
            tokio::task::block_in_place(|| {
                Handle::current().block_on(self.cache.store(fingerprint, entry));
            });
        }
        trace.cache_hit = Some(false);
        trace.cache_original_latency_ms = None;
        Ok((decision, trace))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;
    use simulator_domain::model::ProcessModel;
    use simulator_domain::ports::{DecisionRng, DecisionMode};
    use serde_json::Value;

    // ─── MockCache ───────────────────────────────────────────────────────────

    struct MockCache {
        entries: Mutex<HashMap<String, CachedDecision>>,
        store_calls: Mutex<u32>,
    }

    impl MockCache {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                entries: Mutex::new(HashMap::new()),
                store_calls: Mutex::new(0),
            })
        }

        fn with_entry(fingerprint: &str, decision: CachedDecision) -> Arc<Self> {
            let cache = Self::new();
            cache.entries.lock().unwrap().insert(fingerprint.to_string(), decision);
            cache
        }

        fn store_call_count(&self) -> u32 {
            *self.store_calls.lock().unwrap()
        }

        fn get(&self, fingerprint: &str) -> Option<CachedDecision> {
            self.entries.lock().unwrap().get(fingerprint).cloned()
        }

        fn is_empty(&self) -> bool {
            self.entries.lock().unwrap().is_empty()
        }
    }

    #[async_trait::async_trait]
    impl DecisionCache for MockCache {
        async fn lookup(&self, fingerprint: &str) -> Option<CachedDecision> {
            self.entries.lock().unwrap().get(fingerprint).cloned()
        }

        async fn store(&self, fingerprint: String, decision: CachedDecision) {
            *self.store_calls.lock().unwrap() += 1;
            self.entries.lock().unwrap().insert(fingerprint, decision);
        }
    }

    // ─── MockInner ───────────────────────────────────────────────────────────

    /// Returns a canned `(Decision, DecisionTrace)` and records call count.
    struct MockInner {
        decision: Decision,
        trace: DecisionTrace,
        call_count: Mutex<u32>,
    }

    impl MockInner {
        fn new(decision: Decision, trace: DecisionTrace) -> Arc<Self> {
            Arc::new(Self {
                decision,
                trace,
                call_count: Mutex::new(0),
            })
        }

        fn call_count(&self) -> u32 {
            *self.call_count.lock().unwrap()
        }
    }

    impl DecisionPolicy for MockInner {
        fn decide(
            &self,
            _ctx: &mut DecisionContext<'_>,
            _kind: DecisionKind,
        ) -> Result<(Decision, DecisionTrace), DecisionError> {
            *self.call_count.lock().unwrap() += 1;
            Ok((self.decision.clone(), self.trace.clone()))
        }
    }

    // ─── PanicInner ──────────────────────────────────────────────────────────

    /// Panics if `decide` is ever called — used to assert the inner is NOT invoked on cache hit.
    struct PanicInner;

    impl DecisionPolicy for PanicInner {
        fn decide(
            &self,
            _ctx: &mut DecisionContext<'_>,
            _kind: DecisionKind,
        ) -> Result<(Decision, DecisionTrace), DecisionError> {
            panic!("inner must not be called on cache hit");
        }
    }

    // ─── Test helpers ────────────────────────────────────────────────────────

    struct FixedRng;
    impl DecisionRng for FixedRng {
        fn next_f64(&mut self) -> f64 { 0.5 }
    }

    fn empty_model() -> ProcessModel {
        ProcessModel::default()
    }

    fn make_ctx<'a>(
        model: &'a ProcessModel,
        rng: &'a mut dyn DecisionRng,
    ) -> DecisionContext<'a> {
        DecisionContext {
            iteration: 3,
            clock: 0.0,
            mode: DecisionMode::ThinkOn,
            model,
            state_snapshot: Value::Null,
            rng,
            fallback_branch_probs: &[],
            num_ctx_override: None,
            num_predict_override: None,
        }
    }

    fn make_trace(decision: &str, fallback_used: bool) -> DecisionTrace {
        DecisionTrace {
            kind_label: "gateway_route".into(),
            kind_target: "G1".into(),
            model_used: "fake".into(),
            mode: DecisionMode::ThinkOn,
            latency_ms: 3200,
            decision: decision.into(),
            reason: "because".into(),
            state_snapshot: Value::Null,
            fallback_used,
            fallback_reason: if fallback_used { Some("llm_unavailable".into()) } else { None },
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

    fn gateway_kind() -> DecisionKind {
        DecisionKind::GatewayRoute {
            gateway_id: "G1".into(),
            available_edges: vec!["Yes".into(), "No".into()],
        }
    }

    // ─── Tests ───────────────────────────────────────────────────────────────

    /// 1. Same logical content with different available_edges ordering → same fingerprint.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fingerprint_is_stable_across_call_orderings() {
        let model = empty_model();
        let mut rng1 = FixedRng;
        let mut rng2 = FixedRng;
        let ctx1 = make_ctx(&model, &mut rng1);
        let ctx2 = make_ctx(&model, &mut rng2);

        let kind_a = DecisionKind::GatewayRoute {
            gateway_id: "G1".into(),
            available_edges: vec!["Yes".into(), "No".into()],
        };
        let kind_b = DecisionKind::GatewayRoute {
            gateway_id: "G1".into(),
            available_edges: vec!["No".into(), "Yes".into()], // reversed order
        };

        let fp_a = CachingDecisionPolicy::fingerprint(&kind_a, &ctx1, "gemma4:e4b");
        let fp_b = CachingDecisionPolicy::fingerprint(&kind_b, &ctx2, "gemma4:e4b");
        assert_eq!(fp_a, fp_b, "sort discipline: different edge orderings must hash identically");
    }

    /// 2. Different model_used strings → different fingerprints.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fingerprint_includes_model_used() {
        let model = empty_model();
        let mut rng1 = FixedRng;
        let mut rng2 = FixedRng;
        let ctx1 = make_ctx(&model, &mut rng1);
        let ctx2 = make_ctx(&model, &mut rng2);
        let kind = gateway_kind();

        // Pass model_used directly to avoid mutating process env vars,
        // which would interfere with concurrently running tests.
        let fp1 = CachingDecisionPolicy::fingerprint(&kind, &ctx1, "model-a");
        let fp2 = CachingDecisionPolicy::fingerprint(&kind, &ctx2, "model-b");
        assert_ne!(fp1, fp2, "different model strings must produce different fingerprints");
    }

    /// 3. Cache hit: pre-populated cache is used; inner is NOT called.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn caching_policy_returns_cached_decision_on_hit() {
        let model = empty_model();
        let mut rng = FixedRng;
        let ctx = make_ctx(&model, &mut rng);
        let kind = gateway_kind();

        // Pre-compute the fingerprint the policy will produce.
        let model_used = "gemma4:e4b";
        let fp = CachingDecisionPolicy::fingerprint(&kind, &ctx, model_used);

        let cached_entry = CachedDecision {
            chosen: "Yes".into(),
            reason: "cached-reason".into(),
            original_latency_ms: 4000,
            cached_at: 0,
            schema_version: SCHEMA_VERSION,
            input_tokens: None,
            output_tokens: None,
        };
        let cache = MockCache::with_entry(&fp, cached_entry);
        let inner = Arc::new(PanicInner);
        let policy = CachingDecisionPolicy::new(inner, cache);

        let mut rng2 = FixedRng;
        let mut ctx2 = make_ctx(&model, &mut rng2);
        // Ensure env var matches what fingerprint used (or unset → default).
        // We rely on the default "gemma4:e4b" here; no env mutation needed.
        std::env::remove_var("PS_AGENTIC_MODEL");

        let (decision, trace) = policy.decide(&mut ctx2, kind).unwrap();

        match decision {
            Decision::EdgeChoice(e) => assert_eq!(e, "Yes"),
            _ => panic!("expected EdgeChoice"),
        }
        assert_eq!(trace.cache_hit, Some(true));
        assert_eq!(trace.cache_original_latency_ms, Some(4000));
        assert_eq!(trace.latency_ms, 0);
        assert_eq!(trace.reason, "cached-reason");
    }

    /// Token-counting: a cache hit replays the entry's stored token counts into
    /// the trace so the "projected, ignore cache" total counts the hit at its
    /// representative cost (rather than 0).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn caching_policy_replays_token_counts_on_hit() {
        let model = empty_model();
        let mut rng = FixedRng;
        let ctx = make_ctx(&model, &mut rng);
        let kind = gateway_kind();

        let model_used = "gemma4:e4b";
        let fp = CachingDecisionPolicy::fingerprint(&kind, &ctx, model_used);
        let cached_entry = CachedDecision {
            chosen: "Yes".into(),
            reason: "cached-reason".into(),
            original_latency_ms: 4000,
            cached_at: 0,
            schema_version: SCHEMA_VERSION,
            input_tokens: Some(321),
            output_tokens: Some(45),
        };
        let cache = MockCache::with_entry(&fp, cached_entry);
        let policy = CachingDecisionPolicy::new(Arc::new(PanicInner), cache);

        let mut rng2 = FixedRng;
        let mut ctx2 = make_ctx(&model, &mut rng2);
        std::env::remove_var("PS_AGENTIC_MODEL");

        let (_decision, trace) = policy.decide(&mut ctx2, kind).unwrap();
        assert_eq!(trace.cache_hit, Some(true));
        assert_eq!(trace.input_tokens, Some(321), "hit replays stored input tokens");
        assert_eq!(trace.output_tokens, Some(45), "hit replays stored output tokens");
    }

    /// 4. Cache miss: inner IS called; result is stored; caller sees cache_hit=Some(false).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn caching_policy_calls_inner_on_miss_and_stores() {
        let model = empty_model();
        let kind = gateway_kind();
        let inner_trace = make_trace("No", false);
        let inner = MockInner::new(Decision::EdgeChoice("No".into()), inner_trace);
        let cache = MockCache::new();

        let policy = CachingDecisionPolicy::new(Arc::clone(&inner) as Arc<dyn DecisionPolicy>, Arc::clone(&cache) as Arc<dyn DecisionCache>);

        let mut rng = FixedRng;
        let mut ctx = make_ctx(&model, &mut rng);
        std::env::remove_var("PS_AGENTIC_MODEL");

        let (decision, trace) = policy.decide(&mut ctx, kind.clone()).unwrap();

        // Inner was called
        assert_eq!(inner.call_count(), 1, "inner must be called on cache miss");

        // Decision from inner is forwarded
        match decision {
            Decision::EdgeChoice(e) => assert_eq!(e, "No"),
            _ => panic!("expected EdgeChoice"),
        }

        // Caller trace shows cache miss
        assert_eq!(trace.cache_hit, Some(false));
        assert_eq!(trace.cache_original_latency_ms, None);

        // Cache now has the entry stored
        assert_eq!(cache.store_call_count(), 1, "store must be called after a miss");

        // The stored entry must match the inner's decision
        let mut rng2 = FixedRng;
        let ctx2 = make_ctx(&model, &mut rng2);
        let fp = CachingDecisionPolicy::fingerprint(&kind, &ctx2, "gemma4:e4b");
        let stored = cache.get(&fp).expect("entry must exist after miss-then-store");
        assert_eq!(stored.chosen, "No");
        assert_eq!(stored.reason, "because");
    }

    /// 5. Fallback decisions are NOT stored in the cache.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn caching_policy_does_not_cache_fallback_decisions() {
        let model = empty_model();
        let kind = gateway_kind();
        let fallback_trace = make_trace("Yes", true); // fallback_used = true
        let inner = MockInner::new(Decision::EdgeChoice("Yes".into()), fallback_trace);
        let cache = MockCache::new();

        let policy = CachingDecisionPolicy::new(Arc::clone(&inner) as Arc<dyn DecisionPolicy>, Arc::clone(&cache) as Arc<dyn DecisionCache>);

        let mut rng = FixedRng;
        let mut ctx = make_ctx(&model, &mut rng);
        std::env::remove_var("PS_AGENTIC_MODEL");

        let (_, trace) = policy.decide(&mut ctx, kind).unwrap();

        // cache_hit is still set to Some(false) on miss path
        assert_eq!(trace.cache_hit, Some(false));

        // But the cache must remain empty — fallback decisions must not be stored.
        assert_eq!(cache.store_call_count(), 0, "store must NOT be called for fallback decisions");
        assert!(cache.is_empty(), "cache must remain empty after a fallback decision");
    }

    // ─── Phase 4 tests ───────────────────────────────────────────────────────

    /// 6. QualityOutcomeDecision round-trips through JSON encode → CachedDecision.chosen
    ///    → decode without loss on any field.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cached_decision_roundtrips_structured_quality() {
        use simulator_domain::sim_io::{IssueCategory, QualityOutcomeDecision, Severity};

        let original = QualityOutcomeDecision {
            issue_probability: 0.23,
            issue_kind: Some("Documentation incomplete".into()),
            category: IssueCategory::Data,
            severity: Severity::Medium,
            added_delay_min: 18.5,
            rework_to: Some("node_verify".into()),
            reasoning_summary: "Late shift + high queue → elevated risk.".into(),
        };

        // Simulate what the caching policy stores on a cache miss.
        let chosen = serde_json::to_string(&original).expect("encode must succeed");

        // Simulate what the caching policy returns on a cache hit.
        let decoded: QualityOutcomeDecision =
            serde_json::from_str::<QualityOutcomeDecision>(&chosen)
                .expect("decode must succeed");

        assert_eq!(decoded.issue_probability, original.issue_probability);
        assert_eq!(decoded.issue_kind, original.issue_kind);
        assert_eq!(decoded.category, original.category);
        assert_eq!(decoded.severity, original.severity);
        assert_eq!(decoded.added_delay_min, original.added_delay_min);
        assert_eq!(decoded.rework_to, original.rework_to);
        assert_eq!(decoded.reasoning_summary, original.reasoning_summary);
    }

    /// 7. DurationModulatorDecision round-trips through JSON encode → CachedDecision.chosen
    ///    → decode without loss on any field.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cached_decision_roundtrips_structured_duration() {
        use simulator_domain::sim_io::DurationModulatorDecision;

        let original = DurationModulatorDecision {
            multiplier: 1.35,
            reasoning_summary: "End of shift, moderate fatigue.".into(),
        };

        let chosen = serde_json::to_string(&original).expect("encode must succeed");
        let decoded: DurationModulatorDecision =
            serde_json::from_str::<DurationModulatorDecision>(&chosen)
                .expect("decode must succeed");

        assert_eq!(decoded.multiplier, original.multiplier);
        assert_eq!(decoded.reasoning_summary, original.reasoning_summary);
    }

    /// 8. DurationModulator: two contexts with sampled_duration_min in different
    ///    power-of-2 buckets → different fingerprints. Same bucket → same fingerprint.
    #[test]
    fn fingerprint_differs_for_different_sampled_duration_bucket() {
        use simulator_domain::parameter_set::DurationVolatilityHint;

        let model = empty_model();
        let mut rng = FixedRng;
        let snapshot = serde_json::json!({
            "tasks_today": 0,
            "queue_depth": 0,
            "sim_time_min": 480.0,
        });
        let ctx = DecisionContext {
            iteration: 1,
            clock: 0.0,
            mode: DecisionMode::ThinkOff,
            model: &model,
            state_snapshot: snapshot.clone(),
            rng: &mut rng,
            fallback_branch_probs: &[],
            num_ctx_override: None,
            num_predict_override: None,
        };

        // 5 min → bucket 4 (nearest lower power-of-2)
        let kind_5 = DecisionKind::DurationModulator {
            task_id: "T1".into(),
            actor_id: "Alice".into(),
            sampled_duration_min: 5.0,
            volatility_hint: DurationVolatilityHint::Medium,
        };
        // 100 min → bucket 64 (2^6 = 64 ≤ 100 < 128 = 2^7)
        let kind_100 = DecisionKind::DurationModulator {
            task_id: "T1".into(),
            actor_id: "Alice".into(),
            sampled_duration_min: 100.0,
            volatility_hint: DurationVolatilityHint::Medium,
        };
        // 6 min → also bucket 4 (2^2 = 4 ≤ 6 < 8 = 2^3 → floor(log2(6)) = 2 → bucket = 4)
        let kind_6 = DecisionKind::DurationModulator {
            task_id: "T1".into(),
            actor_id: "Alice".into(),
            sampled_duration_min: 6.0,
            volatility_hint: DurationVolatilityHint::Medium,
        };

        let fp_5 = CachingDecisionPolicy::fingerprint(&kind_5, &ctx, "model");
        let fp_100 = CachingDecisionPolicy::fingerprint(&kind_100, &ctx, "model");
        let fp_6 = CachingDecisionPolicy::fingerprint(&kind_6, &ctx, "model");

        assert_ne!(
            fp_5, fp_100,
            "5 min and 100 min land in different power-of-2 buckets → different fingerprints"
        );
        assert_eq!(
            fp_5, fp_6,
            "5 min and 6 min both land in bucket 4 (floor(log2) = 2) → same fingerprint"
        );
    }

    /// 9. QualityOutcome: two contexts identical except `ancestor_names` differ
    ///    → different fingerprints.
    #[test]
    fn fingerprint_differs_for_different_candidate_rework_set() {
        use simulator_domain::parameter_set::IssueLikelihoodHint;

        let model = empty_model();

        let kind = DecisionKind::QualityOutcome {
            task_id: "T3".into(),
            actor_id: "Alice".into(),
            issue_hint: IssueLikelihoodHint::Medium,
            rework_count: 0,
            max_rework: 2,
        };

        // Context A: ancestors = [T1, T2]
        let mut rng_a = FixedRng;
        let ctx_a = DecisionContext {
            iteration: 1,
            clock: 0.0,
            mode: DecisionMode::ThinkOff,
            model: &model,
            state_snapshot: serde_json::json!({
                "tasks_today": 5,
                "queue_depth": 3,
                "sim_time_min": 300.0,
                "ancestor_names": ["T1", "T2"],
            }),
            rng: &mut rng_a,
            fallback_branch_probs: &[],
            num_ctx_override: None,
            num_predict_override: None,
        };

        // Context B: ancestors = [T1, T2, T3extra] (different candidate set)
        let mut rng_b = FixedRng;
        let ctx_b = DecisionContext {
            iteration: 1,
            clock: 0.0,
            mode: DecisionMode::ThinkOff,
            model: &model,
            state_snapshot: serde_json::json!({
                "tasks_today": 5,
                "queue_depth": 3,
                "sim_time_min": 300.0,
                "ancestor_names": ["T1", "T2", "T3extra"],
            }),
            rng: &mut rng_b,
            fallback_branch_probs: &[],
            num_ctx_override: None,
            num_predict_override: None,
        };

        let fp_a = CachingDecisionPolicy::fingerprint(&kind, &ctx_a, "model");
        let fp_b = CachingDecisionPolicy::fingerprint(&kind, &ctx_b, "model");

        assert_ne!(
            fp_a, fp_b,
            "different ancestor_names sets must produce different fingerprints"
        );

        // Confirm ordering doesn't matter: reversed ancestor list must hash the same as original.
        let mut rng_c = FixedRng;
        let ctx_c = DecisionContext {
            iteration: 1,
            clock: 0.0,
            mode: DecisionMode::ThinkOff,
            model: &model,
            state_snapshot: serde_json::json!({
                "tasks_today": 5,
                "queue_depth": 3,
                "sim_time_min": 300.0,
                "ancestor_names": ["T2", "T1"],  // reversed order
            }),
            rng: &mut rng_c,
            fallback_branch_probs: &[],
            num_ctx_override: None,
            num_predict_override: None,
        };

        let fp_c = CachingDecisionPolicy::fingerprint(&kind, &ctx_c, "model");
        assert_eq!(
            fp_a, fp_c,
            "ancestor_names sorted before hashing: ordering must not affect fingerprint"
        );
    }
}
