//! `ReplayDecisionPolicy` — replays a previously recorded
//! `Vec<DecisionTrace>` deterministically. Used by the regression test
//! suite (§8.1 #5) to verify engine-internal logic without requiring
//! Ollama in CI.
//!
//! Panics if (a) the trace stream is exhausted before the engine stops
//! making decisions, or (b) the requested `DecisionKind`'s target
//! doesn't match the next recorded trace's `kind_target` — these are
//! drift signals between the engine and the recorded fixture.
//!
//! See `docs/superpowers/specs/2026-05-13-agentic-simulation-engine-design.md`
//! §4.6 for the rationale.

use std::collections::VecDeque;
use std::sync::Mutex;

use simulator_domain::ports::{
    Decision, DecisionContext, DecisionError, DecisionKind, DecisionPolicy, DecisionTrace, PaceAction,
};

pub struct ReplayDecisionPolicy {
    traces: Mutex<VecDeque<DecisionTrace>>,
}

impl ReplayDecisionPolicy {
    pub fn new(traces: Vec<DecisionTrace>) -> Self {
        Self {
            traces: Mutex::new(traces.into_iter().collect()),
        }
    }
}

impl DecisionPolicy for ReplayDecisionPolicy {
    fn decide(
        &self,
        ctx: &mut DecisionContext<'_>,
        kind: DecisionKind,
    ) -> Result<(Decision, DecisionTrace), DecisionError> {
        // Phase 2: QualityOutcome and DurationModulator return identity WITHOUT
        // consuming a recorded trace. Pre-Phase-2 recordings do not contain
        // quality/duration traces, so consuming would misalign the replay.
        // The identity fallback preserves behavioral equivalence: no issues fire,
        // multiplier is 1.0 — identical to the pre-Phase-2 engine.
        if let DecisionKind::QualityOutcome { task_id, .. } = &kind {
            use simulator_domain::sim_io::{IssueCategory, QualityOutcomeDecision, Severity};
            let q = QualityOutcomeDecision {
                issue_probability: 0.0,
                issue_kind: None,
                category: IssueCategory::None,
                severity: Severity::Low,
                added_delay_min: 0.0,
                rework_to: None,
                reasoning_summary: "replay_identity".into(),
            };
            let trace = DecisionTrace {
                kind_label: "quality_outcome".into(),
                kind_target: task_id.clone(),
                model_used: "replay".into(),
                mode: ctx.mode,
                latency_ms: 0,
                decision: "0.0".into(),
                reason: "replay_identity".into(),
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
            return Ok((Decision::Quality(q), trace));
        }
        if let DecisionKind::DurationModulator { task_id, .. } = &kind {
            use simulator_domain::sim_io::DurationModulatorDecision;
            let d = DurationModulatorDecision {
                multiplier: 1.0,
                reasoning_summary: "replay_identity".into(),
            };
            let trace = DecisionTrace {
                kind_label: "duration_modulator".into(),
                kind_target: task_id.clone(),
                model_used: "replay".into(),
                mode: ctx.mode,
                latency_ms: 0,
                decision: "1.0".into(),
                reason: "replay_identity".into(),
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
            return Ok((Decision::Duration(d), trace));
        }

        let next = self
            .traces
            .lock()
            .unwrap()
            .pop_front()
            .expect("replay trace exhausted — code path diverged from recorded run");

        let (expected_kind_label, expected_target) = match &kind {
            DecisionKind::GatewayRoute { gateway_id, .. } => ("gateway_route", gateway_id.clone()),
            DecisionKind::TaskAssignment { task_id, .. } => ("task_assignment", task_id.clone()),
            DecisionKind::TaskRefusal { task_id, actor_id, .. } => {
                ("task_refusal", format!("{task_id}:{actor_id}"))
            }
            DecisionKind::PaceDecision { actor_id, .. } => ("pace_decision", actor_id.clone()),
            DecisionKind::TraceNarration { .. } => ("trace_narration", "simulation".into()),
            // QualityOutcome and DurationModulator handled by early-return above.
            DecisionKind::QualityOutcome { .. } | DecisionKind::DurationModulator { .. } => {
                unreachable!("handled by early-return guard above")
            }
        };

        assert_eq!(
            next.kind_label, expected_kind_label,
            "replay drift: recorded kind_label {} does not match requested {}",
            next.kind_label, expected_kind_label
        );
        assert_eq!(
            next.kind_target, expected_target,
            "replay drift: recorded kind_target {} does not match requested {}",
            next.kind_target, expected_target
        );

        // Reconstruct a `Decision` from the trace's plain-text `decision` field.
        // For Phase 3 kinds this is a best-effort reconstruction sufficient for
        // replay use (P3.1/P3.2/P3.3 will replace with typed replay if needed).
        let decision = match &kind {
            DecisionKind::GatewayRoute { .. } => Decision::EdgeChoice(next.decision.clone()),
            DecisionKind::TaskAssignment { .. } => Decision::ActorAssignment(next.decision.clone()),
            DecisionKind::TaskRefusal { .. } => {
                let refused = next.decision.trim().eq_ignore_ascii_case("true");
                Decision::Refusal { refused, reason: next.reason.clone() }
            }
            DecisionKind::PaceDecision { .. } => {
                // Replay a pace decision from the serialised action string. For
                // `hand_off` we cannot recover the target_actor from the plain
                // `decision` field, so we fall back to `Continue`. Full typed
                // replay lands in P3.2.
                let action = match next.decision.trim() {
                    "slow_down" => PaceAction::SlowDown,
                    "break" => PaceAction::Break,
                    _ => PaceAction::Continue,
                };
                Decision::Pace { action, reason: next.reason.clone() }
            }
            DecisionKind::TraceNarration { .. } => {
                Decision::Narration { text: next.decision.clone() }
            }
            DecisionKind::QualityOutcome { .. } | DecisionKind::DurationModulator { .. } => {
                unreachable!("handled by early-return guard above")
            }
        };
        Ok((decision, next))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use simulator_domain::ports::DecisionMode;

    fn make_trace(target: &str, decision: &str) -> DecisionTrace {
        DecisionTrace {
            kind_label: "gateway_route".into(),
            kind_target: target.into(),
            model_used: "test".into(),
            mode: DecisionMode::ThinkOn,
            latency_ms: 100,
            decision: decision.into(),
            reason: "test".into(),
            state_snapshot: Value::Null,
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
        }
    }

    struct NoopRng;
    impl simulator_domain::ports::DecisionRng for NoopRng {
        fn next_f64(&mut self) -> f64 {
            0.0
        }
    }

    fn make_ctx<'a>(
        model: &'a simulator_domain::model::ProcessModel,
        rng: &'a mut dyn simulator_domain::ports::DecisionRng,
    ) -> DecisionContext<'a> {
        DecisionContext {
            iteration: 1,
            clock: 0.0,
            mode: simulator_domain::ports::DecisionMode::ThinkOn,
            model,
            state_snapshot: Value::Null,
            rng,
            fallback_branch_probs: &[],
            num_ctx_override: None,
            num_predict_override: None,
        }
    }

    #[test]
    fn replays_traces_in_order() {
        let traces = vec![make_trace("G1", "Yes"), make_trace("G2", "No")];
        let policy = ReplayDecisionPolicy::new(traces);
        let model = simulator_domain::model::ProcessModel::default();
        let mut rng = NoopRng;

        let mut ctx = make_ctx(&model, &mut rng);
        let (d1, _) = policy
            .decide(
                &mut ctx,
                DecisionKind::GatewayRoute {
                    gateway_id: "G1".into(),
                    available_edges: vec!["Yes".into(), "No".into()],
                },
            )
            .unwrap();
        match d1 {
            Decision::EdgeChoice(e) => assert_eq!(e, "Yes"),
            _ => panic!("expected EdgeChoice"),
        }

        let (d2, _) = policy
            .decide(
                &mut ctx,
                DecisionKind::GatewayRoute {
                    gateway_id: "G2".into(),
                    available_edges: vec!["Yes".into(), "No".into()],
                },
            )
            .unwrap();
        match d2 {
            Decision::EdgeChoice(e) => assert_eq!(e, "No"),
            _ => panic!("expected EdgeChoice"),
        }
    }

    #[test]
    #[should_panic(expected = "replay drift")]
    fn panics_on_target_mismatch() {
        let traces = vec![make_trace("G1", "Yes")];
        let policy = ReplayDecisionPolicy::new(traces);
        let model = simulator_domain::model::ProcessModel::default();
        let mut rng = NoopRng;

        let mut ctx = make_ctx(&model, &mut rng);
        let _ = policy.decide(
            &mut ctx,
            DecisionKind::GatewayRoute {
                gateway_id: "G_OTHER".into(),
                available_edges: vec!["Yes".into(), "No".into()],
            },
        );
    }

    fn make_trace_kind(label: &str, target: &str, decision: &str, reason: &str) -> DecisionTrace {
        DecisionTrace {
            kind_label: label.into(),
            kind_target: target.into(),
            decision: decision.into(),
            reason: reason.into(),
            ..make_trace(target, decision)
        }
    }

    #[test]
    fn quality_outcome_returns_identity_without_consuming_trace() {
        use simulator_domain::parameter_set::IssueLikelihoodHint;
        // Empty trace queue: identity early-return must NOT pop a trace.
        let policy = ReplayDecisionPolicy::new(vec![]);
        let model = simulator_domain::model::ProcessModel::default();
        let mut rng = NoopRng;
        let mut ctx = make_ctx(&model, &mut rng);
        let (decision, trace) = policy
            .decide(
                &mut ctx,
                DecisionKind::QualityOutcome {
                    task_id: "T1".into(),
                    actor_id: "A1".into(),
                    issue_hint: IssueLikelihoodHint::Low,
                    rework_count: 0,
                    max_rework: 2,
                },
            )
            .unwrap();
        match decision {
            Decision::Quality(q) => assert_eq!(q.issue_probability, 0.0),
            _ => panic!("expected Quality identity"),
        }
        assert_eq!(trace.kind_label, "quality_outcome");
    }

    #[test]
    fn duration_modulator_returns_identity_without_consuming_trace() {
        use simulator_domain::parameter_set::DurationVolatilityHint;
        let policy = ReplayDecisionPolicy::new(vec![]);
        let model = simulator_domain::model::ProcessModel::default();
        let mut rng = NoopRng;
        let mut ctx = make_ctx(&model, &mut rng);
        let (decision, _) = policy
            .decide(
                &mut ctx,
                DecisionKind::DurationModulator {
                    task_id: "T1".into(),
                    actor_id: "A1".into(),
                    sampled_duration_min: 10.0,
                    volatility_hint: DurationVolatilityHint::Medium,
                },
            )
            .unwrap();
        match decision {
            Decision::Duration(d) => assert_eq!(d.multiplier, 1.0),
            _ => panic!("expected Duration identity"),
        }
    }

    #[test]
    fn replays_task_assignment_as_actor() {
        let policy = ReplayDecisionPolicy::new(vec![make_trace_kind(
            "task_assignment",
            "T1",
            "Alice",
            "r",
        )]);
        let model = simulator_domain::model::ProcessModel::default();
        let mut rng = NoopRng;
        let mut ctx = make_ctx(&model, &mut rng);
        let (decision, _) = policy
            .decide(
                &mut ctx,
                DecisionKind::TaskAssignment {
                    task_id: "T1".into(),
                    eligible_actors: vec!["Alice".into(), "Bob".into()],
                },
            )
            .unwrap();
        match decision {
            Decision::ActorAssignment(a) => assert_eq!(a, "Alice"),
            _ => panic!("expected ActorAssignment"),
        }
    }

    #[test]
    fn replays_task_refusal_true_and_false() {
        let model = simulator_domain::model::ProcessModel::default();
        for (decision_str, expect) in [("true", true), ("false", false)] {
            let policy = ReplayDecisionPolicy::new(vec![make_trace_kind(
                "task_refusal",
                "T1:A1",
                decision_str,
                "tired",
            )]);
            let mut rng = NoopRng;
            let mut ctx = make_ctx(&model, &mut rng);
            let (decision, _) = policy
                .decide(
                    &mut ctx,
                    DecisionKind::TaskRefusal {
                        task_id: "T1".into(),
                        actor_id: "A1".into(),
                        trigger_reason: "queue".into(),
                    },
                )
                .unwrap();
            match decision {
                Decision::Refusal { refused, .. } => assert_eq!(refused, expect),
                _ => panic!("expected Refusal"),
            }
        }
    }

    #[test]
    fn replays_pace_actions_including_continue_fallback() {
        let model = simulator_domain::model::ProcessModel::default();
        for (decision_str, expect) in [
            ("slow_down", PaceAction::SlowDown),
            ("break", PaceAction::Break),
            ("hand_off", PaceAction::Continue), // hand_off can't recover target → Continue
            ("anything", PaceAction::Continue),
        ] {
            let policy = ReplayDecisionPolicy::new(vec![make_trace_kind(
                "pace_decision",
                "A1",
                decision_str,
                "r",
            )]);
            let mut rng = NoopRng;
            let mut ctx = make_ctx(&model, &mut rng);
            let (decision, _) = policy
                .decide(
                    &mut ctx,
                    DecisionKind::PaceDecision {
                        actor_id: "A1".into(),
                        fatigue_level: 0.5,
                        shift_position: 0.5,
                        peer_actors: vec![],
                    },
                )
                .unwrap();
            match decision {
                Decision::Pace { action, .. } => assert_eq!(action, expect),
                _ => panic!("expected Pace"),
            }
        }
    }

    #[test]
    fn replays_trace_narration_text() {
        let policy = ReplayDecisionPolicy::new(vec![make_trace_kind(
            "trace_narration",
            "simulation",
            "All runs completed smoothly.",
            "r",
        )]);
        let model = simulator_domain::model::ProcessModel::default();
        let mut rng = NoopRng;
        let mut ctx = make_ctx(&model, &mut rng);
        let (decision, _) = policy
            .decide(
                &mut ctx,
                DecisionKind::TraceNarration {
                    simulation_summary: Value::Null,
                },
            )
            .unwrap();
        match decision {
            Decision::Narration { text } => assert_eq!(text, "All runs completed smoothly."),
            _ => panic!("expected Narration"),
        }
    }

    #[test]
    #[should_panic(expected = "replay trace exhausted")]
    fn panics_on_exhaustion() {
        let traces: Vec<DecisionTrace> = vec![];
        let policy = ReplayDecisionPolicy::new(traces);
        let model = simulator_domain::model::ProcessModel::default();
        let mut rng = NoopRng;

        let mut ctx = make_ctx(&model, &mut rng);
        let _ = policy.decide(
            &mut ctx,
            DecisionKind::GatewayRoute {
                gateway_id: "G1".into(),
                available_edges: vec!["Yes".into()],
            },
        );
    }
}
