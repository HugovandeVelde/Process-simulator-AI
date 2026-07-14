//! `FallbackDecisionPolicy` — graceful-degrade wrapper around an inner
//! `DecisionPolicy`. When the inner returns any `DecisionError`, this
//! wrapper produces a deterministic decision using
//! `DecisionContext::fallback_branch_probs` (for `GatewayRoute`) or a
//! policy-driven pick from `eligible_actors` (for `TaskAssignment`).
//!
//! Phase G: the `TaskAssignment` fallback now respects `SelectionPolicy`
//! (LeastLoaded → first-in-list, Random → seeded via ctx.rng, RoundRobin
//! → demoted to Random at the composition layer).
//!
//! No `parameter_set` field — fallback data is carried per-call on
//! `DecisionContext::fallback_branch_probs` so the wrapper is stateless
//! w.r.t. `ParameterSet` and can be constructed at app-startup time.
//!
//! See `docs/superpowers/specs/2026-05-13-agentic-simulation-engine-design.md`
//! §4.2 for the rationale.

use std::sync::Arc;

use simulator_domain::parameter_set::SelectionPolicy;
use simulator_domain::ports::{
    Decision, DecisionContext, DecisionError, DecisionKind, DecisionPolicy,
    DecisionTrace, PaceAction,
};

/// Telemetry label for a `SelectionPolicy` (Phase G fallback reasons).
fn policy_label(policy: SelectionPolicy) -> &'static str {
    match policy {
        SelectionPolicy::LeastLoaded => "least_loaded",
        SelectionPolicy::Random => "random",
        SelectionPolicy::RoundRobin => "round_robin",
    }
}

/// Phase G: graceful-degrade wrapper with configurable actor-selection policy.
pub struct FallbackDecisionPolicy {
    inner: Arc<dyn DecisionPolicy>,
    /// Phase G: deterministic actor-pick strategy for TaskAssignment fallback.
    policy: SelectionPolicy,
    /// Phase G: when the policy was demoted at composition (RoundRobin →
    /// Random for agentic), the original choice is preserved for telemetry.
    demoted_from: Option<SelectionPolicy>,
}

impl FallbackDecisionPolicy {
    /// Backward-compat constructor: defaults to LeastLoaded, no demotion.
    pub fn new(inner: Arc<dyn DecisionPolicy>) -> Self {
        Self { inner, policy: SelectionPolicy::default(), demoted_from: None }
    }

    /// Construct with an explicit policy (no demotion recorded).
    pub fn new_with_policy(inner: Arc<dyn DecisionPolicy>, policy: SelectionPolicy) -> Self {
        Self { inner, policy, demoted_from: None }
    }

    /// Construct with a policy and optional demotion metadata. Use when the
    /// composition layer demotes RoundRobin → Random so telemetry can record
    /// the original intent.
    pub fn new_with_demotion(
        inner: Arc<dyn DecisionPolicy>,
        policy: SelectionPolicy,
        demoted_from: Option<SelectionPolicy>,
    ) -> Self {
        Self { inner, policy, demoted_from }
    }

    /// Phase G: expose policy for testing (composition tests need to inspect it).
    #[cfg(test)]
    pub fn policy(&self) -> SelectionPolicy {
        self.policy
    }

    /// Phase G: expose demoted_from for testing.
    #[cfg(test)]
    pub fn demoted_from(&self) -> Option<SelectionPolicy> {
        self.demoted_from
    }

    fn fallback(
        &self,
        ctx: &mut DecisionContext<'_>,
        kind: DecisionKind,
        err: DecisionError,
    ) -> Result<(Decision, DecisionTrace), DecisionError> {
        let fallback_reason = match &err {
            DecisionError::LlmUnavailable(_) => "llm_unavailable",
            DecisionError::MalformedResponse(_) => "malformed",
            DecisionError::InvalidLlmOutput { .. } => "out_of_set",
            DecisionError::ContextExhausted => "context_exhausted",
            DecisionError::OutputBudgetExhausted => "output_exhausted",
            DecisionError::BudgetExhausted => "budget_exhausted",
        };
        let (kind_label, kind_target, decision, decision_str) = match &kind {
            DecisionKind::GatewayRoute { gateway_id, available_edges } => {
                let chosen = sample_branch(ctx, available_edges);
                let d = Decision::EdgeChoice(chosen.clone());
                ("gateway_route", gateway_id.clone(), d, chosen)
            }
            DecisionKind::TaskAssignment { task_id, eligible_actors } => {
                // Phase G: dispatch according to the configured SelectionPolicy.
                let chosen = if eligible_actors.is_empty() {
                    String::new()
                } else {
                    match self.policy {
                        SelectionPolicy::LeastLoaded => {
                            // No load signal in eligible_actors (just names) — degrade
                            // to first-in-list. Documented in SelectionPolicy doc comment.
                            eligible_actors[0].clone()
                        }
                        SelectionPolicy::Random | SelectionPolicy::RoundRobin => {
                            // RoundRobin should have been demoted to Random at
                            // composition; fall through to Random as defense in depth.
                            // ctx.rng is the per-run RNG — safe across parallel runs.
                            let idx = (ctx.rng.next_f64() * eligible_actors.len() as f64) as usize;
                            eligible_actors[idx.min(eligible_actors.len() - 1)].clone()
                        }
                    }
                };
                let d = Decision::ActorAssignment(chosen.clone());
                ("task_assignment", task_id.clone(), d, chosen)
            }
            // Phase 3 fallbacks — all return sensible safe defaults so the
            // simulation continues without LLM involvement.
            DecisionKind::TaskRefusal { task_id, actor_id, .. } => {
                // Don't refuse — let the assignment proceed.
                let d = Decision::Refusal { refused: false, reason: "fallback".into() };
                ("task_refusal", format!("{task_id}:{actor_id}"), d, "false".into())
            }
            DecisionKind::PaceDecision { actor_id, .. } => {
                // Continue normally — safest default.
                let d = Decision::Pace {
                    action: PaceAction::Continue,
                    reason: "fallback".into(),
                };
                ("pace_decision", actor_id.clone(), d, "continue".into())
            }
            DecisionKind::TraceNarration { .. } => {
                // Empty narration — engine treats empty string as absent.
                let d = Decision::Narration { text: String::new() };
                ("trace_narration", "simulation".into(), d, String::new())
            }
            // Phase 1 agentic emergent-variable kinds — engine never constructs
            // these in Phase 1, so this arm is a safety net only. Return the
            // identity fallback for each kind per the no-panic rule (spec §15):
            //   - QualityOutcome: issue_probability 0.0 → no issue fires.
            //   - DurationModulator: multiplier 1.0 → effective duration unchanged.
            DecisionKind::QualityOutcome { task_id, .. } => {
                use simulator_domain::sim_io::{IssueCategory, QualityOutcomeDecision, Severity};
                let d = simulator_domain::ports::Decision::Quality(QualityOutcomeDecision {
                    issue_probability: 0.0,
                    issue_kind: None,
                    category: IssueCategory::None,
                    severity: Severity::Low,
                    added_delay_min: 0.0,
                    rework_to: None,
                    reasoning_summary: "fallback".into(),
                });
                ("quality_outcome", task_id.clone(), d, "0.0".into())
            }
            DecisionKind::DurationModulator { task_id, .. } => {
                use simulator_domain::sim_io::DurationModulatorDecision;
                let d = simulator_domain::ports::Decision::Duration(DurationModulatorDecision {
                    multiplier: 1.0,
                    reasoning_summary: "fallback".into(),
                });
                ("duration_modulator", task_id.clone(), d, "1.0".into())
            }
        };
        // Phase G: for task_assignment fallback, embed strategy + demotion in reason.
        let reason = if kind_label == "task_assignment" {
            let strategy_label = policy_label(self.policy);
            if let Some(original) = self.demoted_from {
                format!(
                    "fallback_strategy:{strategy_label} demoted_from:{}",
                    policy_label(original)
                )
            } else {
                format!("fallback_strategy:{strategy_label}")
            }
        } else {
            String::new()
        };
        let trace = DecisionTrace {
            kind_label: kind_label.into(),
            kind_target,
            model_used: String::new(),
            mode: ctx.mode,
            latency_ms: 0,
            decision: decision_str,
            reason,
            state_snapshot: ctx.state_snapshot.clone(),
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
        };
        Ok((decision, trace))
    }
}

/// Sample a branch by raw probabilities — matches
/// `graph_executor::sample_xor_branch_and_enqueue` bit-for-bit so a
/// fallback-only run produces the same path DES would have produced
/// with the same seed.
///
/// If `fallback_branch_probs` is empty or sums to zero, falls back to a
/// uniform pick over `available_edges` to guarantee a defined answer.
fn sample_branch(ctx: &mut DecisionContext<'_>, available_edges: &[String]) -> String {
    if available_edges.is_empty() {
        return String::new();
    }
    let total: f64 = ctx.fallback_branch_probs.iter().map(|(_, p)| *p).sum();
    if total <= 0.0 {
        let idx = (ctx.rng.next_f64() * available_edges.len() as f64) as usize;
        return available_edges[idx.min(available_edges.len() - 1)].clone();
    }
    let r = ctx.rng.next_f64() * total;
    let mut accum = 0.0;
    for (edge, p) in ctx.fallback_branch_probs.iter() {
        accum += *p;
        if r < accum {
            return edge.clone();
        }
    }
    // Floating-point edge case — return the last branch
    ctx.fallback_branch_probs
        .last()
        .map(|(e, _)| e.clone())
        .unwrap_or_else(|| available_edges[0].clone())
}

impl DecisionPolicy for FallbackDecisionPolicy {
    fn decide(
        &self,
        ctx: &mut DecisionContext<'_>,
        kind: DecisionKind,
    ) -> Result<(Decision, DecisionTrace), DecisionError> {
        match self.inner.decide(ctx, kind.clone()) {
            Ok(result) => Ok(result),
            Err(err) => self.fallback(ctx, kind, err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use simulator_domain::ports::DecisionMode;
    use serde_json::Value;

    struct AlwaysFail(DecisionError);
    impl DecisionPolicy for AlwaysFail {
        fn decide(
            &self,
            _ctx: &mut DecisionContext<'_>,
            _kind: DecisionKind,
        ) -> Result<(Decision, DecisionTrace), DecisionError> {
            Err(match &self.0 {
                DecisionError::LlmUnavailable(s) => DecisionError::LlmUnavailable(s.clone()),
                DecisionError::MalformedResponse(s) => DecisionError::MalformedResponse(s.clone()),
                DecisionError::InvalidLlmOutput { got, expected } => DecisionError::InvalidLlmOutput {
                    got: got.clone(),
                    expected: expected.clone(),
                },
                DecisionError::ContextExhausted => DecisionError::ContextExhausted,
                DecisionError::OutputBudgetExhausted => DecisionError::OutputBudgetExhausted,
                DecisionError::BudgetExhausted => DecisionError::BudgetExhausted,
            })
        }
    }

    struct FixedRng(Vec<f64>);
    impl simulator_domain::ports::DecisionRng for FixedRng {
        fn next_f64(&mut self) -> f64 {
            self.0.remove(0)
        }
    }

    fn make_ctx<'a>(
        model: &'a simulator_domain::model::ProcessModel,
        rng: &'a mut dyn simulator_domain::ports::DecisionRng,
        fallback_branch_probs: &'a [(String, f64)],
    ) -> DecisionContext<'a> {
        DecisionContext {
            iteration: 1,
            clock: 0.0,
            mode: DecisionMode::ThinkOn,
            model,
            state_snapshot: Value::Null,
            rng,
            fallback_branch_probs,
            num_ctx_override: None,
            num_predict_override: None,
        }
    }

    fn empty_model() -> simulator_domain::model::ProcessModel {
        simulator_domain::model::ProcessModel::default()
    }

    #[test]
    fn fallback_on_llm_unavailable_labels_correctly() {
        let inner = Arc::new(AlwaysFail(DecisionError::LlmUnavailable("test".into())));
        let policy = FallbackDecisionPolicy::new(inner);
        let model = empty_model();
        let mut rng = FixedRng(vec![0.5]);
        let probs = vec![("Yes".into(), 0.7), ("No".into(), 0.3)];
        let mut ctx = make_ctx(&model, &mut rng, &probs);

        let (decision, trace) = policy
            .decide(
                &mut ctx,
                DecisionKind::GatewayRoute {
                    gateway_id: "G1".into(),
                    available_edges: vec!["Yes".into(), "No".into()],
                },
            )
            .unwrap();

        assert!(trace.fallback_used);
        assert_eq!(trace.fallback_reason.as_deref(), Some("llm_unavailable"));
        match decision {
            Decision::EdgeChoice(e) => assert_eq!(e, "Yes"), // 0.5 < 0.7 → first branch
            _ => panic!("expected EdgeChoice"),
        }
    }

    #[test]
    fn fallback_reason_labels_match_error_variants() {
        let cases = [
            (DecisionError::LlmUnavailable("x".into()), "llm_unavailable"),
            (DecisionError::MalformedResponse("x".into()), "malformed"),
            (
                DecisionError::InvalidLlmOutput {
                    got: "x".into(),
                    expected: vec!["y".into()],
                },
                "out_of_set",
            ),
            (DecisionError::ContextExhausted, "context_exhausted"),
            (DecisionError::OutputBudgetExhausted, "output_exhausted"),
            (DecisionError::BudgetExhausted, "budget_exhausted"),
        ];
        for (err, expected_label) in cases {
            let inner = Arc::new(AlwaysFail(err));
            let policy = FallbackDecisionPolicy::new(inner);
            let model = empty_model();
            let mut rng = FixedRng(vec![0.5]);
            let probs = vec![("Yes".into(), 1.0)];
            let mut ctx = make_ctx(&model, &mut rng, &probs);

            let (_, trace) = policy
                .decide(
                    &mut ctx,
                    DecisionKind::GatewayRoute {
                        gateway_id: "G1".into(),
                        available_edges: vec!["Yes".into()],
                    },
                )
                .unwrap();

            assert_eq!(trace.fallback_reason.as_deref(), Some(expected_label));
        }
    }

    // -------------------------------------------------------------------------
    // Phase G: TaskAssignment policy dispatch tests
    // -------------------------------------------------------------------------

    /// LeastLoaded (the default) returns the first actor in the list.
    /// There is no load signal in `eligible_actors` (they are just names), so
    /// "first-in-list" is the documented degrade behavior.
    #[test]
    fn phase_g_fallback_least_loaded_returns_first_in_list() {
        let inner = Arc::new(AlwaysFail(DecisionError::InvalidLlmOutput {
            got: "".into(),
            expected: vec![],
        }));
        let policy =
            FallbackDecisionPolicy::new_with_policy(inner, SelectionPolicy::LeastLoaded);
        let model = empty_model();
        // RNG not consumed by LeastLoaded, but ctx still needs one.
        let mut rng = FixedRng(vec![]);
        let probs = vec![];
        let mut ctx = make_ctx(&model, &mut rng, &probs);

        let (decision, trace) = policy
            .decide(
                &mut ctx,
                DecisionKind::TaskAssignment {
                    task_id: "T1".into(),
                    eligible_actors: vec!["alice".into(), "bob".into(), "carol".into()],
                },
            )
            .unwrap();

        assert!(trace.fallback_used);
        let chosen_name = match decision {
            Decision::ActorAssignment(ref n) => n.clone(),
            _ => panic!("expected ActorAssignment"),
        };
        assert_eq!(
            chosen_name, "alice",
            "LeastLoaded must return the first actor in the list"
        );
        assert!(
            trace.reason.contains("fallback_strategy:least_loaded"),
            "trace reason must embed the strategy label; got: {:?}",
            trace.reason
        );
    }

    /// Random picks deterministically under a fixed RNG seed.
    /// Calling twice with the same starting RNG state yields the same actor.
    #[test]
    fn phase_g_fallback_random_uses_ctx_rng() {
        let actors = vec!["alice".into(), "bob".into(), "carol".into()];

        // First call with seed [0.6] → idx = floor(0.6 * 3) = 1 → "bob".
        let first_actor = {
            let inner = Arc::new(AlwaysFail(DecisionError::LlmUnavailable("x".into())));
            let policy =
                FallbackDecisionPolicy::new_with_policy(inner, SelectionPolicy::Random);
            let model = empty_model();
            let mut rng = FixedRng(vec![0.6]);
            let probs = vec![];
            let mut ctx = make_ctx(&model, &mut rng, &probs);
            let (d, _) = policy
                .decide(
                    &mut ctx,
                    DecisionKind::TaskAssignment {
                        task_id: "T1".into(),
                        eligible_actors: actors.clone(),
                    },
                )
                .unwrap();
            d
        };

        // Second call with identical seed → identical actor.
        let second_actor = {
            let inner = Arc::new(AlwaysFail(DecisionError::LlmUnavailable("x".into())));
            let policy =
                FallbackDecisionPolicy::new_with_policy(inner, SelectionPolicy::Random);
            let model = empty_model();
            let mut rng = FixedRng(vec![0.6]);
            let probs = vec![];
            let mut ctx = make_ctx(&model, &mut rng, &probs);
            let (d, _) = policy
                .decide(
                    &mut ctx,
                    DecisionKind::TaskAssignment {
                        task_id: "T1".into(),
                        eligible_actors: actors.clone(),
                    },
                )
                .unwrap();
            d
        };

        // Both calls used the same RNG seed, so the chosen actor must be equal.
        let first_name = match first_actor {
            Decision::ActorAssignment(ref n) => n.clone(),
            _ => panic!("expected ActorAssignment for first call"),
        };
        let second_name = match second_actor {
            Decision::ActorAssignment(ref n) => n.clone(),
            _ => panic!("expected ActorAssignment for second call"),
        };
        assert_eq!(
            first_name, second_name,
            "Random must be deterministic under identical RNG state"
        );
        assert_eq!(
            first_name, "bob",
            "seed 0.6 over 3 actors → idx=1 → 'bob'"
        );
    }

    /// RoundRobin should have been demoted to Random at the composition layer
    /// for the agentic engine. This test verifies that even if RoundRobin
    /// somehow reaches `FallbackDecisionPolicy::decide` directly, it falls
    /// through to the Random branch rather than panicking. The result must be
    /// a valid actor from the eligible list.
    #[test]
    fn phase_g_fallback_round_robin_at_runtime_falls_through_to_random() {
        let actors: Vec<String> = vec!["alice".into(), "bob".into(), "carol".into()];
        let inner = Arc::new(AlwaysFail(DecisionError::LlmUnavailable("x".into())));
        // Construct directly with RoundRobin — simulates a misconfiguration
        // that should have been caught by build_fallback_for_request.
        let policy =
            FallbackDecisionPolicy::new_with_policy(inner, SelectionPolicy::RoundRobin);
        let model = empty_model();
        let mut rng = FixedRng(vec![0.3, 0.7, 0.1]); // enough for multiple calls
        let probs = vec![];
        let mut ctx = make_ctx(&model, &mut rng, &probs);

        let (decision, trace) = policy
            .decide(
                &mut ctx,
                DecisionKind::TaskAssignment {
                    task_id: "T1".into(),
                    eligible_actors: actors.clone(),
                },
            )
            .unwrap();

        // Must not panic and must return an actor that is in the eligible list.
        match decision {
            Decision::ActorAssignment(ref name) => {
                assert!(
                    actors.contains(name),
                    "RoundRobin fallback must pick from eligible list; got: {name}"
                );
            }
            _ => panic!("expected ActorAssignment, got {decision:?}"),
        }
        assert!(trace.fallback_used);
    }

    // -------------------------------------------------------------------------
    // Phase 3 fallback arms + edge cases
    // -------------------------------------------------------------------------

    /// Convenience: run `kind` through a fallback policy whose inner always fails.
    fn fallback_decide(
        kind: DecisionKind,
        rng_vals: Vec<f64>,
    ) -> (Decision, DecisionTrace) {
        let inner = Arc::new(AlwaysFail(DecisionError::LlmUnavailable("x".into())));
        let policy = FallbackDecisionPolicy::new(inner);
        let model = empty_model();
        let mut rng = FixedRng(rng_vals);
        let probs: Vec<(String, f64)> = vec![];
        // SAFETY of lifetimes: build ctx inline, decide, return owned results.
        let mut ctx = make_ctx(&model, &mut rng, &probs);
        policy.decide(&mut ctx, kind).unwrap()
    }

    #[test]
    fn task_refusal_fallback_does_not_refuse() {
        let (decision, trace) = fallback_decide(
            DecisionKind::TaskRefusal {
                task_id: "T1".into(),
                actor_id: "A1".into(),
                trigger_reason: "queue".into(),
            },
            vec![],
        );
        match decision {
            Decision::Refusal { refused, .. } => assert!(!refused),
            _ => panic!("expected Refusal"),
        }
        assert_eq!(trace.kind_target, "T1:A1");
        assert!(trace.fallback_used);
    }

    #[test]
    fn pace_fallback_continues() {
        let (decision, _) = fallback_decide(
            DecisionKind::PaceDecision {
                actor_id: "A1".into(),
                fatigue_level: 0.9,
                shift_position: 0.5,
                peer_actors: vec!["B".into()],
            },
            vec![],
        );
        assert!(matches!(decision, Decision::Pace { action: PaceAction::Continue, .. }));
    }

    #[test]
    fn trace_narration_fallback_is_empty() {
        let (decision, _) = fallback_decide(
            DecisionKind::TraceNarration { simulation_summary: Value::Null },
            vec![],
        );
        match decision {
            Decision::Narration { text } => assert!(text.is_empty()),
            _ => panic!("expected Narration"),
        }
    }

    #[test]
    fn quality_and_duration_fallbacks_are_identity() {
        use simulator_domain::parameter_set::{DurationVolatilityHint, IssueLikelihoodHint};
        let (q, _) = fallback_decide(
            DecisionKind::QualityOutcome {
                task_id: "T1".into(),
                actor_id: "A1".into(),
                issue_hint: IssueLikelihoodHint::High,
                rework_count: 0,
                max_rework: 2,
            },
            vec![],
        );
        match q {
            Decision::Quality(d) => assert_eq!(d.issue_probability, 0.0),
            _ => panic!("expected Quality identity"),
        }
        let (dur, _) = fallback_decide(
            DecisionKind::DurationModulator {
                task_id: "T1".into(),
                actor_id: "A1".into(),
                sampled_duration_min: 5.0,
                volatility_hint: DurationVolatilityHint::High,
            },
            vec![],
        );
        match dur {
            Decision::Duration(d) => assert_eq!(d.multiplier, 1.0),
            _ => panic!("expected Duration identity"),
        }
    }

    #[test]
    fn task_assignment_fallback_with_no_eligible_actors_returns_empty() {
        let (decision, _) = fallback_decide(
            DecisionKind::TaskAssignment {
                task_id: "T1".into(),
                eligible_actors: vec![],
            },
            vec![],
        );
        match decision {
            Decision::ActorAssignment(name) => assert!(name.is_empty()),
            _ => panic!("expected ActorAssignment"),
        }
    }

    #[test]
    fn demotion_metadata_is_recorded_in_trace_reason() {
        let inner = Arc::new(AlwaysFail(DecisionError::LlmUnavailable("x".into())));
        let policy = FallbackDecisionPolicy::new_with_demotion(
            inner,
            SelectionPolicy::Random,
            Some(SelectionPolicy::RoundRobin),
        );
        let model = empty_model();
        let mut rng = FixedRng(vec![0.0]);
        let probs: Vec<(String, f64)> = vec![];
        let mut ctx = make_ctx(&model, &mut rng, &probs);
        let (_, trace) = policy
            .decide(
                &mut ctx,
                DecisionKind::TaskAssignment {
                    task_id: "T1".into(),
                    eligible_actors: vec!["alice".into()],
                },
            )
            .unwrap();
        assert!(trace.reason.contains("fallback_strategy:random"));
        assert!(trace.reason.contains("demoted_from:round_robin"));
        // Accessor coverage.
        assert_eq!(policy.policy(), SelectionPolicy::Random);
        assert_eq!(policy.demoted_from(), Some(SelectionPolicy::RoundRobin));
    }

    #[test]
    fn sample_branch_empty_edges_returns_empty_string() {
        let (decision, _) = fallback_decide(
            DecisionKind::GatewayRoute {
                gateway_id: "G1".into(),
                available_edges: vec![],
            },
            vec![],
        );
        match decision {
            Decision::EdgeChoice(e) => assert!(e.is_empty()),
            _ => panic!("expected EdgeChoice"),
        }
    }

    #[test]
    fn sample_branch_uniform_when_probs_sum_to_zero() {
        // No fallback_branch_probs (sum == 0) → uniform pick over available_edges.
        // rng 0.5 over 2 edges → idx 1 → "No".
        let (decision, _) = fallback_decide(
            DecisionKind::GatewayRoute {
                gateway_id: "G1".into(),
                available_edges: vec!["Yes".into(), "No".into()],
            },
            vec![0.5],
        );
        match decision {
            Decision::EdgeChoice(e) => assert_eq!(e, "No"),
            _ => panic!("expected EdgeChoice"),
        }
    }
}
