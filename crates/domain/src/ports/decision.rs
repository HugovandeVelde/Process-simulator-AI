//! `DecisionPolicy` port — the single abstraction the agentic engine uses
//! for LLM-driven decisions. Synchronous by design; adapters that need
//! async HTTP (e.g., `OllamaDecisionPolicy` in adapters-llm) bridge
//! internally via
//! `tokio::task::block_in_place(|| Handle::current().block_on(...))`,
//! which requires the multi-thread tokio runtime that axum uses by default.
//!
//! See `docs/superpowers/specs/2026-05-13-agentic-simulation-engine-design.md`
//! §4.1 for the design rationale.

use crate::model::ProcessModel;
use crate::sim_io::{DurationModulatorDecision, QualityOutcomeDecision};
use crate::parameter_set::{DurationVolatilityHint, IssueLikelihoodHint};

/// Minimal RNG abstraction so the domain port does not depend on `rand`.
/// `crates/engines/src/sim_engine.rs::DeterministicRng` implements this
/// in the engines crate; test doubles implement it trivially. Using a trait
/// here avoids adding `rand` to the domain crate (which has none today by
/// deliberate choice — see `crates/domain/Cargo.toml`) AND guarantees that
/// fallback decisions consume the same number stream as DES gateway sampling,
/// preserving bit-identical reproducibility under `BrokenDecisionPolicy` with
/// the same `base_seed`.
pub trait DecisionRng: Send {
    /// Returns a uniform random f64 in [0.0, 1.0). Matches the signature of
    /// `DeterministicRng::next_f64`.
    fn next_f64(&mut self) -> f64;
}

/// What kind of decision the engine is asking the policy for.
#[derive(Debug, Clone)]
pub enum DecisionKind {
    /// Choose which outgoing edge of an exclusive gateway to follow.
    ///
    /// `available_edges` carries **human-readable labels** for prompting (the LLM
    /// needs "Yes" / "No" / "Reject", not `Flow_2_3`). The engine populates each
    /// entry from `BranchParam.branch_label.clone().unwrap_or_else(|| branch_id.clone())`
    /// — label when present, stable `branch_id` as the fallback. Collisions are
    /// disambiguated by appending the `branch_id` in parentheses.
    ///
    /// Policies MUST validate that the returned string matches one of
    /// `available_edges` (case-sensitive, exact match) and treat out-of-set values
    /// as `DecisionError::InvalidLlmOutput` (which triggers fallback). The
    /// **engine** (not the policy) handles the reverse `available_edges[i]` →
    /// `branch_id` mapping after the policy returns `Decision::EdgeChoice(label)`.
    GatewayRoute {
        gateway_id: String,
        available_edges: Vec<String>,
    },
    /// Choose which eligible actor takes a pending task. The engine must only
    /// ask this when `eligible_actors.len() >= 2`. The policy implementation
    /// MUST validate that the returned actor name is in `eligible_actors` and
    /// treat out-of-set values as `DecisionError::InvalidLlmOutput`.
    /// (Reserved for Phase 2 — not constructed by the agentic engine in Phase 1.)
    TaskAssignment {
        task_id: String,
        eligible_actors: Vec<String>,
    },

    // ── Phase 3 variants ─────────────────────────────────────────────────────

    /// Ask whether an actor should refuse a task assignment.
    ///
    /// `trigger_reason` is a human-readable string describing why the trigger
    /// fired (e.g. `"queue_length=12 > threshold=10, fatigue=0.78"`).
    /// The policy returns `Decision::Refusal { refused, reason }`.
    TaskRefusal {
        task_id: String,
        actor_id: String,
        /// Describes why the probabilistic trigger fired. Included verbatim in
        /// the prompt so the LLM can contextualise the severity.
        trigger_reason: String,
    },
    /// Ask how an actor should pace their next task in light of fatigue or
    /// approaching end-of-shift.
    ///
    /// `peer_actors` lists actors currently eligible for the same task pool.
    /// When empty, the prompt omits `HandOff` as a valid action choice.
    /// The policy returns `Decision::Pace { action, reason }`.
    PaceDecision {
        actor_id: String,
        /// Current fatigue level in [0.0, 1.0].
        fatigue_level: f64,
        /// Position in the shift cycle: 0.0 = shift start, 1.0 = shift end.
        /// Always 0.0 for actors without a shift calendar.
        shift_position: f64,
        /// Actors who could receive a queue handoff. Empty when no peers exist.
        peer_actors: Vec<String>,
    },
    /// Ask the LLM to write a human-readable narration summarising the
    /// simulation run. Called once at the end of a simulation, not per-event.
    ///
    /// The policy returns `Decision::Narration { text }`. The narration text
    /// response is raw prose (not JSON) — `OllamaDecisionPolicy` has a
    /// special raw-text parsing branch for this kind.
    TraceNarration {
        /// Condensed run summary passed to the LLM as context JSON.
        simulation_summary: serde_json::Value,
    },

    // ── Agentic emergent-variable kinds (spec §4.2 / Phase 1 types) ──────────
    // These variants carry their call inputs (matching the existing pattern for
    // GatewayRoute and TaskAssignment) so policies can build their prompts from
    // the kind alone. The engine never constructs these in Phase 1; wiring lands
    // in Phase 2 (QualityOutcome) and Phase 3 (DurationModulator).

    /// Ask whether this task instance produced a quality issue, and with what
    /// attributes. The engine performs the per-case `Bernoulli(issue_probability
    /// × realism_strength)` roll itself (spec §4.1, §6.1) — the policy only
    /// returns the *probability* plus the attributes that apply *if* the issue
    /// fires. This is intentional: caching the probability is safe (two cases
    /// sharing a cache bucket still get independent occurrences via different
    /// RNG draws), whereas caching a boolean would collapse Monte Carlo variance
    /// (Codex finding #1).
    ///
    /// The policy returns `Decision::Quality(QualityOutcomeDecision)`.
    QualityOutcome {
        /// `graph_node_id` of the completing task.
        task_id: String,
        actor_id: String,
        issue_hint: IssueLikelihoodHint,
        /// Number of reworks already applied to this case for this node.
        rework_count: u32,
        /// Engine-enforced hard cap on reworks per `(case, node)`.
        max_rework: u32,
    },
    /// Ask how runtime context (fatigue, queue pressure, shift position) should
    /// scale this task's sampled duration. The engine clamps the returned
    /// multiplier to `[0.5, 2.0]` after applying the realism strength dial.
    ///
    /// The policy returns `Decision::Duration(DurationModulatorDecision)`.
    DurationModulator {
        /// `graph_node_id` of the starting task.
        task_id: String,
        actor_id: String,
        /// Baseline duration draw, included in the prompt only (not used by
        /// the engine beyond building the call context).
        sampled_duration_min: f64,
        volatility_hint: DurationVolatilityHint,
    },
}

/// Mode dispatch — derived from `DecisionKind` by the policy impl, but exposed
/// on the trace for observability. Must derive `Serialize + Deserialize`:
/// `Serialize` for the SSE payload, `Deserialize` because `AgenticDecisions`
/// (which transitively contains this via `DecisionTrace`) is loaded from
/// saved-session JSON and from test fixtures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionMode {
    /// Mode A: direct response, snap decision (reserved for Phase 2).
    ThinkOff,
    /// Mode B: chain-of-thought (Phase 1's only mode).
    ThinkOn,
}

/// Read-only snapshot the policy uses to reason about the decision.
/// Includes everything the LLM prompt needs (model, clock, runtime state)
/// plus the per-run RNG and the per-call fallback parameters so the policy
/// is stateless w.r.t. `ParameterSet`.
///
/// The RNG is borrowed mutably from the caller's per-run scope. **Phase 1
/// has no shared, policy-instance-level RNG** — that would break seeded
/// reproducibility across concurrent simulations.
///
/// `fallback_branch_probs` is populated by the engine **only** when
/// `DecisionKind::GatewayRoute` is being decided: it is a slice of
/// `(edge_name, raw_probability)` pairs derived from `ParameterSet` for the
/// gateway currently being decided, aligned with `available_edges`. The
/// probabilities are **raw** (matching `BranchParam.probability`), not
/// cumulative. `FallbackDecisionPolicy` uses the same sampling logic as
/// `graph_executor::sample_xor_branch_and_enqueue` so fallback runs are
/// bit-identical to DES runs with the same seed.
///
/// **Policies must not surface `fallback_branch_probs` to the LLM prompt** —
/// it is fallback-only data, and feeding it back would leak the prior the
/// LLM is supposed to override with state-conditional reasoning.
pub struct DecisionContext<'a> {
    pub iteration: u32,
    pub clock: f64,
    pub mode: DecisionMode,           // NEW in Phase 1.5
    pub model: &'a ProcessModel,
    pub state_snapshot: serde_json::Value,
    pub rng: &'a mut dyn DecisionRng,
    pub fallback_branch_probs: &'a [(String, f64)],
    /// Phase 6: per-request override for the policy's `num_ctx`. `None` means
    /// the policy uses its env-var-resolved default. Applies uniformly to
    /// Mode A and Mode B — the context window is mode-agnostic.
    pub num_ctx_override: Option<u32>,
    /// Phase 6: per-request override for the policy's `num_predict`. `None`
    /// falls back to the policy default. **Mode B only** — the policy
    /// substitutes this for `self.num_predict` inside the `ThinkOn` arm of
    /// its mode match. Mode A's hardcoded `MODE_A_NUM_PREDICT = 256` is
    /// intentionally unaffected.
    pub num_predict_override: Option<u32>,
}

/// Pace action chosen by the LLM in response to `DecisionKind::PaceDecision`.
///
/// `Continue` and `SlowDown` let the actor proceed with or without a duration
/// multiplier. `Break` skips the next task (actor rests). `HandOff` transfers
/// the actor's queue to a named peer — the engine validates that `target_actor`
/// is present in the `peer_actors` list that was passed with the `PaceDecision`
/// kind; invalid targets fall back to `Continue`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaceAction {
    /// Proceed normally.
    Continue,
    /// Multiply the next task's duration by `PS_AGENTIC_PACE_SLOW_FACTOR`
    /// (default 1.5).
    SlowDown,
    /// Skip the actor's next task; zeroes accumulated fatigue (taking a break
    /// works — see spec §4.4).
    Break,
    /// Transfer the actor's queue to `target_actor`. The engine validates that
    /// the named actor is in the `peer_actors` list; otherwise falls back to
    /// `Continue` and logs `InvalidLlmOutput`.
    ///
    /// Spec §4.1 F3.2: HandOff carries the target actor inline in the same
    /// LLM call that picks the action — no second assignment call.
    HandOff { target_actor: String },
}

/// The structured answer returned by the policy.
#[derive(Debug, Clone)]
pub enum Decision {
    /// Returned for `DecisionKind::GatewayRoute`. The payload is the
    /// human-readable label from `available_edges`, NOT the `branch_id`.
    /// The engine maps label → `branch_id` after the policy returns.
    EdgeChoice(String),
    /// Returned for `DecisionKind::TaskAssignment` (Phase 2).
    ActorAssignment(String),

    // ── Phase 3 variants ─────────────────────────────────────────────────────

    /// Returned for `DecisionKind::TaskRefusal`.
    ///
    /// `refused = true` means the actor declines the task; the engine then
    /// tries to reassign (bounded at 2 LLM calls per task — see spec §3).
    /// `refused = false` means the actor accepts despite the trigger firing.
    Refusal { refused: bool, reason: String },
    /// Returned for `DecisionKind::PaceDecision`.
    Pace { action: PaceAction, reason: String },
    /// Returned for `DecisionKind::TraceNarration`.
    ///
    /// `text` is raw prose (not JSON). The engine stores it in both
    /// `AgenticDecisions.narration_text` and a `DecisionTrace`.
    Narration { text: String },

    // ── Agentic emergent-variable return variants (Phase 1 types) ────────────

    /// Returned for `DecisionKind::QualityOutcome`.
    Quality(QualityOutcomeDecision),
    /// Returned for `DecisionKind::DurationModulator`.
    Duration(DurationModulatorDecision),
}

/// Telemetry record — one per LLM call. Always populated, even on fallback.
/// Both the LLM-emitted `reason` text and the `state_snapshot` are captured
/// for post-hoc replay and quality analysis.
///
/// Derives `Serialize + Deserialize` so `AgenticDecisions` (which contains
/// `Vec<DecisionTrace>`) can roundtrip through saved-session JSON and
/// test fixtures.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DecisionTrace {
    /// `"gateway_route"` (Phase 1) or `"task_assignment"` (Phase 2).
    pub kind_label: String,
    /// `gateway_id` or `task_id`.
    pub kind_target: String,
    /// e.g., `"gemma4:e4b"`.
    pub model_used: String,
    pub mode: DecisionMode,
    pub latency_ms: u64,
    /// The chosen edge label or actor name.
    pub decision: String,
    /// LLM's justification (empty on fallback).
    pub reason: String,
    /// Input snapshot that drove the decision.
    pub state_snapshot: serde_json::Value,
    pub fallback_used: bool,
    /// `"llm_unavailable" | "malformed" | "out_of_set" | "budget_exhausted"` on fallback.
    pub fallback_reason: Option<String>,

    /// Monte Carlo run index this trace was recorded in. `None` for
    /// pre-Phase-2A traces (legacy). Populated in Phase 2A onwards so that
    /// `decision_traces` can be sorted deterministically regardless of
    /// completion order under the parallel run loop.
    #[serde(default)]
    pub run_idx: Option<u32>,

    /// Within-run sequence number (1-based; first decision in a run is 1,
    /// second is 2, etc). Combined with `run_idx` provides a stable total
    /// ordering across parallelism levels.
    #[serde(default)]
    pub seq_in_run: Option<u32>,

    /// Cache state for this decision: `Some(true)` on hit, `Some(false)` on miss,
    /// `None` for traces produced when the cache layer is disabled / not in chain.
    #[serde(default)]
    pub cache_hit: Option<bool>,

    /// On cache hit: the latency_ms of the ORIGINAL LLM call (so the trace
    /// preserves "what this decision originally cost"). On miss / no cache:
    /// `None`. Used by stats to compute `cache_total_latency_saved_ms`.
    #[serde(default)]
    pub cache_original_latency_ms: Option<u64>,

    /// URL of the Ollama instance that handled this call. `None` for fallback
    /// traces (no LLM hit) or for pre-Phase-4 saved sessions deserialised today.
    /// Phase 4 — for diagnosing per-instance latency variance when dual-instance
    /// routing is configured via PS_AGENTIC_MODE_A_OLLAMA_URL / MODE_B_OLLAMA_URL.
    #[serde(default)]
    pub instance_url: Option<String>,

    /// Phase 5: the full list of edges the LLM was offered when this decision
    /// was made. Required for cache-fingerprint reconstruction during export
    /// pre-warming (spec §4.5). `None` for non-gateway decisions (task
    /// assignment, refusal, pace, narration) and for pre-Phase-5 saved sessions.
    #[serde(default)]
    pub available_edges: Option<Vec<String>>,

    /// Token-counting (cost estimation): the **projected** per-decision input
    /// token count. On a real LLM call this is Ollama's `prompt_eval_count`; on
    /// a cache hit the caching layer fills it from the stored entry so every
    /// decision carries its representative cost ("projected, ignore cache").
    /// `None` on fallback traces (no LLM hit) and pre-token-counting sessions.
    #[serde(default)]
    pub input_tokens: Option<u32>,

    /// Token-counting counterpart of `input_tokens`: the projected per-decision
    /// output token count (`eval_count` on a real call, stored value on a hit).
    #[serde(default)]
    pub output_tokens: Option<u32>,
}

/// Errors a `DecisionPolicy` impl can return. ALL of these trigger the
/// graceful-degrade fallback path; none are programmer errors.
#[derive(Debug, thiserror::Error)]
pub enum DecisionError {
    #[error("LLM unavailable: {0}")]
    LlmUnavailable(String),
    #[error("LLM returned malformed response (could not parse JSON): {0}")]
    MalformedResponse(String),
    #[error("LLM returned a value not in the available set: got {got}, expected one of {expected:?}")]
    InvalidLlmOutput { got: String, expected: Vec<String> },
    /// Prompt + generated output exceeded the configured `num_ctx`. The fix
    /// is to raise `PS_AGENTIC_NUM_CTX` or set a per-request override.
    #[error("LLM context window exhausted (prompt + output exceeded num_ctx)")]
    ContextExhausted,
    /// Generated output (chain-of-thought + JSON) exceeded the configured
    /// `num_predict`. The fix is to raise `PS_AGENTIC_THINK_BUDGET` or to
    /// switch the gateway mode to `think_off`.
    #[error("LLM output budget exhausted (generation hit num_predict)")]
    OutputBudgetExhausted,
    /// Preserved for backward compatibility with external code that
    /// constructs the variant directly and with serialized traces /
    /// fallback_reason strings produced by older simulator versions.
    /// **Internal callers should emit `ContextExhausted` or
    /// `OutputBudgetExhausted` instead.**
    #[error("LLM exhausted token budget without producing a final answer")]
    BudgetExhausted,
}

pub trait DecisionPolicy: Send + Sync {
    /// Synchronous decide. Implementations that internally call async HTTP
    /// (e.g., `OllamaDecisionPolicy`) MUST bridge via
    /// `tokio::task::block_in_place(|| Handle::current().block_on(...))` and
    /// rely on the multi-thread tokio runtime that axum provides by default
    /// (see spec §4.1's "Sync/async bridging" paragraph). `LlmClient` is not
    /// used by `OllamaDecisionPolicy`.
    fn decide(
        &self,
        ctx: &mut DecisionContext<'_>,
        kind: DecisionKind,
    ) -> Result<(Decision, DecisionTrace), DecisionError>;
}
