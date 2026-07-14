use std::collections::{BTreeSet, HashSet};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use simulator_domain::ports::llm::{ChatMessage, ChatOptions, LlmClient, TokenUsage, UsageSink};

use crate::config::Config;
use simulator_domain::engine_kind::SimulationEngineKind;
use simulator_domain::model::ProcessModel;
use simulator_domain::parameter_set::{
    expected_actor_names, extract_json_from_llm_response, normalize_name, parse_parameter_set,
    ParameterSet, ValidationGap, ValidationResult,
};
use simulator_domain::prompts;

const MAX_CYCLES: usize = 5;

// ---------------------------------------------------------------------------
// Patch-based DTOs
// ---------------------------------------------------------------------------

/// The validator's structured decision response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidatorDecision {
    /// Partial ParameterSet: only actors/tasks being directly fixed.
    pub patch: ParameterSet,
    /// Canonical names whose absence is intentional and should stay removed.
    #[serde(default)]
    pub approved_removals: Vec<String>,
    /// Gap paths the validator cannot fix; escalated to generator.
    #[serde(default)]
    pub generator_followups: Vec<String>,
}

/// Tracks entities the validator has approved for removal.
#[derive(Debug, Clone, Default)]
pub struct SuppressedEntities {
    pub actors: BTreeSet<String>,
    pub tasks: BTreeSet<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentPhase {
    GeneratorInitial,
    Validator,
    GeneratorRetry,
    Fallback,
    /// Phase 4 / Task 17: opt-in LLM gateway-enrichment pass that follows
    /// validation. Surfaces only when `PS_GATEWAY_LLM_AGENT=on`. Frontend
    /// indicators must map this phase or it will appear as "idle".
    GatewayEnrichment,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentRoundTrace {
    pub phase: AgentPhase,
    pub cycle: usize,
    pub complete: bool,
    pub gap_count: usize,
    pub gap_summary: String,
    /// Full structured gap list for this pass.
    pub gaps: Vec<ValidationGap>,
    /// Entity names approved for removal in this pass (validator only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub approved_removals: Vec<String>,
    /// Gap paths escalated to generator in this pass (validator only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub escalated_to_generator: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    Generator,
    Validator,
    /// LLM gateway-enrichment agent (opt-in, see `AgentPhase::GatewayEnrichment`).
    GatewayAgent,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentWorkStatus {
    Working,
    Done,
    Error,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentOutputEvent {
    pub agent: AgentKind,
    pub phase: AgentPhase,
    pub cycle: usize,
    pub chunk: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentStatusEvent {
    pub agent: AgentKind,
    pub phase: AgentPhase,
    pub status: AgentWorkStatus,
    pub cycle: usize,
    pub message: String,
}

#[derive(Debug)]
pub struct AgentResult {
    pub parameter_set: ParameterSet,
    pub validation: ValidationResult,
    /// Backward-compatible alias for older call sites.
    #[allow(dead_code)]
    pub rounds: usize,
    pub cycles: usize,
    pub history: Vec<AgentRoundTrace>,
    pub repaired_fields: Vec<String>,
    pub fallback_fields: Vec<String>,
    pub fallback_applied: bool,
    /// Entities the validator approved for removal (sticky across cycles).
    pub suppressed_entities: Vec<String>,
    /// Token-counting (cost estimation): total input/output tokens summed across
    /// every LLM pass in this generation. Both 0 when Ollama was unavailable.
    pub input_tokens: u64,
    pub output_tokens: u64,
}

/// Token-counting: build a `UsageSink` that adds each LLM call's token usage
/// into the shared accumulator. Used by every parameter-generation pass so the
/// totals reflect the whole multi-cycle generate→validate→repair→enrich flow.
fn make_usage_sink(acc: &Arc<Mutex<TokenUsage>>) -> UsageSink {
    let acc = Arc::clone(acc);
    UsageSink::new(move |u: TokenUsage| {
        let mut a = acc.lock().expect("param-gen usage mutex");
        a.input_tokens += u.input_tokens;
        a.output_tokens += u.output_tokens;
    })
}

pub async fn generate_parameters<F, G>(
    llm: &dyn LlmClient,
    _config: &Config,
    model: &ProcessModel,
    learnings_preamble: &str,
    engine: SimulationEngineKind,
    mut on_output: F,
    mut on_status: G,
) -> Result<AgentResult>
where
    F: FnMut(AgentOutputEvent) + Send,
    G: FnMut(AgentStatusEvent) + Send,
{
    // Token-counting: shared accumulator summed across every LLM pass (initial
    // generator, validator, repair, and the opt-in gateway-enrichment call).
    // The sink rides on the options; cloning the options clones the Arc sink,
    // so every pass reports into the same total.
    let usage_acc = Arc::new(Mutex::new(TokenUsage::default()));

    let generator_opts = ChatOptions {
        emit_thinking: false,
        temperature: 0.25,
        num_predict: 6144,
        usage_sink: Some(make_usage_sink(&usage_acc)),
    };
    let validator_opts = ChatOptions {
        emit_thinking: false,
        temperature: 0.15,
        num_predict: 6144,
        usage_sink: Some(make_usage_sink(&usage_acc)),
    };

    let mut history = Vec::new();
    let mut repaired_fields = BTreeSet::new();
    let mut fallback_fields = Vec::new();
    let mut fallback_applied = false;
    let mut suppressed = SuppressedEntities::default();

    // ── Step 1: Initial generator pass (full-set, unchanged) ─────────────
    let initial_response = run_agent_pass(
        llm,
        prompts::json_param_generation_prompt(model, learnings_preamble, engine),
        generator_opts.clone(),
        AgentPhase::GeneratorInitial,
        1,
        "Generator is drafting the initial parameter set.",
        "Generator finished the initial draft.",
        "Generator failed",
        &mut on_output,
        &mut on_status,
    )
    .await?;
    let mut accepted = parse_or_empty(&initial_response);
    let mut validation = accepted.validate_for_engine(model, engine);
    history.push(trace(AgentPhase::GeneratorInitial, 1, &validation));

    let mut cycles = 1usize;

    // ── Step 2: First validator pass (patch-based) ───────────────────────
    // Always run the Validator once after the initial Generator draft.
    {
        let previous_missing = validation.missing_field_paths();
        let current_json = serialize_parameter_set(&accepted)?;
        let gaps = validation.gap_summary();

        let validator_response = run_agent_pass(
            llm,
            prompts::json_param_validator_prompt(model, &current_json, &gaps, engine),
            validator_opts.clone(),
            AgentPhase::Validator,
            cycles,
            "Validator is reviewing the initial draft for coverage and quality.",
            "Validator finished reviewing the initial draft.",
            "Validator failed",
            &mut on_output,
            &mut on_status,
        )
        .await?;

        apply_validator_response(
            &validator_response,
            &mut accepted,
            &mut validation,
            &mut suppressed,
            model,
            engine,
            &previous_missing,
            &mut repaired_fields,
            &mut history,
            cycles,
        );
    }

    // ── Step 3: Retry loop ───────────────────────────────────────────────
    while !validation.complete && cycles < MAX_CYCLES {
        cycles += 1;

        // Generator retry: send only unsuppressed gaps as work items
        let retry_missing = validation.missing_field_paths();
        let retry_json = serialize_parameter_set(&accepted)?;
        let retry_gaps = validation.gap_summary();
        on_output(AgentOutputEvent {
            agent: AgentKind::Generator,
            phase: AgentPhase::GeneratorRetry,
            cycle: cycles,
            chunk: format!(
                "\n\n[Validator found {} remaining gap(s); asking Generator to patch them]\n",
                validation.gaps.len()
            ),
        });

        let retry_response = run_agent_pass(
            llm,
            prompts::json_param_regeneration_prompt(model, &retry_json, &retry_gaps, engine),
            generator_opts.clone(),
            AgentPhase::GeneratorRetry,
            cycles,
            "Generator is producing a targeted patch for unresolved fields.",
            "Generator finished the targeted patch.",
            "Generator retry failed",
            &mut on_output,
            &mut on_status,
        )
        .await?;

        apply_generator_patch_response(
            &retry_response,
            &mut accepted,
            &mut validation,
            &mut suppressed,
            model,
            engine,
            &retry_missing,
            &mut repaired_fields,
            &mut history,
            cycles,
        );

        if validation.complete {
            break;
        }

        // Validator pass for this retry cycle
        let previous_missing = validation.missing_field_paths();
        let current_json = serialize_parameter_set(&accepted)?;
        let gaps = validation.gap_summary();

        let validator_response = run_agent_pass(
            llm,
            prompts::json_param_validator_prompt(model, &current_json, &gaps, engine),
            validator_opts.clone(),
            AgentPhase::Validator,
            cycles,
            "Validator is checking coverage and repairing gaps.",
            "Validator finished reviewing the current parameter set.",
            "Validator failed",
            &mut on_output,
            &mut on_status,
        )
        .await?;

        apply_validator_response(
            &validator_response,
            &mut accepted,
            &mut validation,
            &mut suppressed,
            model,
            engine,
            &previous_missing,
            &mut repaired_fields,
            &mut history,
            cycles,
        );
    }

    // ── Step 4: Fallback (respects suppression) ──────────────────────────
    if !validation.complete {
        fallback_fields = validation.missing_field_paths();
        send_status(
            &mut on_status,
            AgentPhase::Fallback,
            AgentWorkStatus::Working,
            cycles,
            "Applying deterministic fallback values for the remaining gaps.",
        );
        let skip_actors: HashSet<String> = suppressed.actors.iter().cloned().collect();
        let skip_tasks: HashSet<String> = suppressed.tasks.iter().cloned().collect();
        accepted.fill_defaults_excluding(model, &skip_actors, &skip_tasks, engine);
        validation = validate_with_suppression(&accepted, model, engine, &suppressed);
        fallback_applied = !fallback_fields.is_empty();
        history.push(trace(AgentPhase::Fallback, cycles, &validation));
        send_status(
            &mut on_status,
            AgentPhase::Fallback,
            AgentWorkStatus::Done,
            cycles,
            "Fallback completed.",
        );
    }

    // ── Step 4.5: Phase 2 bridge — populate uniform-default gateways from graph ──
    populate_default_gateways_if_needed(&mut accepted, model);

    // ── Step 5: LLM gateway enrichment (opt-in via PS_GATEWAY_LLM_AGENT=on) ──
    let agent_enabled =
        std::env::var("PS_GATEWAY_LLM_AGENT").as_deref() == Ok("on");
    let accepted = if agent_enabled && model.graph.is_some() && !accepted.gateways.is_empty() {
        enrich_gateways_with_llm(llm, model, accepted, &mut on_status, Arc::clone(&usage_acc))
            .await?
    } else {
        accepted
    };

    // Collect suppressed entity names for diagnostics
    let suppressed_entities: Vec<String> = suppressed
        .actors
        .iter()
        .chain(suppressed.tasks.iter())
        .cloned()
        .collect();

    let token_usage = *usage_acc.lock().expect("param-gen usage mutex");
    Ok(AgentResult {
        parameter_set: accepted,
        validation,
        rounds: cycles,
        cycles,
        history,
        repaired_fields: repaired_fields.into_iter().collect(),
        fallback_fields,
        fallback_applied,
        suppressed_entities,
        input_tokens: token_usage.input_tokens as u64,
        output_tokens: token_usage.output_tokens as u64,
    })
}

/// Apply a validator response: try to parse as a `ValidatorDecision` (patch-based).
/// On failure, fall back to full-set replacement with reconciliation.
#[allow(clippy::too_many_arguments)]
fn apply_validator_response(
    raw: &str,
    accepted: &mut ParameterSet,
    validation: &mut ValidationResult,
    suppressed: &mut SuppressedEntities,
    model: &ProcessModel,
    engine: SimulationEngineKind,
    previous_missing: &[String],
    repaired_fields: &mut BTreeSet<String>,
    history: &mut Vec<AgentRoundTrace>,
    cycle: usize,
) {
    let (mut approved_removals_out, mut escalated_out) = (Vec::new(), Vec::new());

    if let Some(decision) = parse_validator_decision(raw) {
        // Patch-based path: apply structured decision
        approved_removals_out = decision.approved_removals.clone();
        escalated_out = decision.generator_followups.clone();
        apply_approved_removals(suppressed, &decision.approved_removals, model);
        *accepted = merge_patch(accepted, &decision.patch, suppressed);
        *validation = validate_with_suppression(accepted, model, engine, suppressed);
    } else {
        // Fallback: treat as full ParameterSet replacement (backward compat)
        let candidate = parse_or_existing(raw, accepted);
        *accepted = reconcile_with_current(candidate, accepted, model);
        *validation = validate_with_suppression(accepted, model, engine, suppressed);
    }

    note_repaired_fields(
        previous_missing,
        &validation.missing_field_paths(),
        repaired_fields,
    );
    let mut entry = trace(AgentPhase::Validator, cycle, validation);
    entry.approved_removals = approved_removals_out;
    entry.escalated_to_generator = escalated_out;
    history.push(entry);
}

/// Apply a generator patch response: try to parse as a partial ParameterSet and
/// merge into accepted state. On failure, fall back to full-set with reconciliation.
#[allow(clippy::too_many_arguments)]
fn apply_generator_patch_response(
    raw: &str,
    accepted: &mut ParameterSet,
    validation: &mut ValidationResult,
    suppressed: &mut SuppressedEntities,
    model: &ProcessModel,
    engine: SimulationEngineKind,
    previous_missing: &[String],
    repaired_fields: &mut BTreeSet<String>,
    history: &mut Vec<AgentRoundTrace>,
    cycle: usize,
) {
    if let Some(patch) = parse_generator_patch(raw) {
        // Check if the patch looks like a full set (contains most entities) —
        // if so, still merge it as a patch since merge_patch handles both cases.
        *accepted = merge_patch(accepted, &patch, suppressed);
    } else {
        // Fallback: full-set replacement
        let candidate = parse_or_existing(raw, accepted);
        *accepted = reconcile_with_current(candidate, accepted, model);
    }
    *validation = validate_with_suppression(accepted, model, engine, suppressed);
    note_repaired_fields(
        previous_missing,
        &validation.missing_field_paths(),
        repaired_fields,
    );
    history.push(trace(AgentPhase::GeneratorRetry, cycle, validation));
}

fn parse_or_empty(raw: &str) -> ParameterSet {
    if let Some(json) = extract_json_from_llm_response(raw) {
        if let Ok(parsed) = parse_parameter_set(&json) {
            return parsed;
        }
    }
    ParameterSet {
        actors: Vec::new(),
        tasks: Vec::new(),
        throughput_per_hour: None,
        gateways: Vec::new(),
        simulation_window_minutes: None,
        worker_selection_policy: None,
    }
}

fn parse_or_existing(raw: &str, existing: &ParameterSet) -> ParameterSet {
    if let Some(json) = extract_json_from_llm_response(raw) {
        if let Ok(parsed) = parse_parameter_set(&json) {
            return parsed;
        }
    }
    existing.clone()
}

/// Reconcile a candidate `ParameterSet` against the current known-good set so
/// that a Validator/Generator pass cannot accidentally lose entities it did not
/// explicitly touch.
///
/// Rules:
/// - Canonical actors (from `expected_actor_names`) appear in model order.
///   For each canonical actor, the candidate version is preferred; if the
///   candidate omitted it but `current` has it, the current version is restored.
///   If neither has it, it stays absent so validation still reports the gap.
/// - Same logic for canonical tasks (model task order).
/// - Non-canonical extras from the candidate are appended after canonical
///   items so name mismatches remain visible to the validator.
pub fn reconcile_with_current(
    candidate: ParameterSet,
    current: &ParameterSet,
    model: &simulator_domain::model::ProcessModel,
) -> ParameterSet {
    let canonical_actor_names = expected_actor_names(model);
    let canonical_task_names: Vec<&str> = model.tasks.iter().map(|t| t.name.as_str()).collect();

    let normalize = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .flat_map(|c| c.to_lowercase())
            .collect()
    };

    // ── Actors ────────────────────────────────────────────────────────────
    let mut actors = Vec::with_capacity(canonical_actor_names.len());

    for canonical_name in &canonical_actor_names {
        let norm = normalize(canonical_name);
        // Prefer candidate version, fall back to current.
        let entry = candidate
            .actors
            .iter()
            .find(|a| normalize(&a.name) == norm)
            .or_else(|| current.actors.iter().find(|a| normalize(&a.name) == norm));
        if let Some(a) = entry {
            actors.push(a.clone());
        }
        // If neither has it, leave it out so validation reports the gap.
    }

    // Append non-canonical extras from the candidate (name mismatches).
    let canonical_norms: std::collections::HashSet<String> =
        canonical_actor_names.iter().map(|n| normalize(n)).collect();
    for a in &candidate.actors {
        if !canonical_norms.contains(&normalize(&a.name)) {
            actors.push(a.clone());
        }
    }

    // ── Tasks ─────────────────────────────────────────────────────────────
    let mut tasks = Vec::with_capacity(canonical_task_names.len());

    for canonical_name in &canonical_task_names {
        let norm = normalize(canonical_name);
        let entry = candidate
            .tasks
            .iter()
            .find(|t| normalize(&t.task_name) == norm)
            .or_else(|| {
                current
                    .tasks
                    .iter()
                    .find(|t| normalize(&t.task_name) == norm)
            });
        if let Some(t) = entry {
            tasks.push(t.clone());
        }
    }

    // Append non-canonical extras from the candidate.
    let canonical_task_norms: std::collections::HashSet<String> =
        canonical_task_names.iter().map(|n| normalize(n)).collect();
    for t in &candidate.tasks {
        if !canonical_task_norms.contains(&normalize(&t.task_name)) {
            tasks.push(t.clone());
        }
    }

    ParameterSet {
        actors,
        tasks,
        throughput_per_hour: candidate.throughput_per_hour,
        gateways: candidate.gateways.clone(),
        simulation_window_minutes: candidate.simulation_window_minutes,
        worker_selection_policy: candidate.worker_selection_policy,
    }
}

// ---------------------------------------------------------------------------
// Patch-based parsing
// ---------------------------------------------------------------------------

/// Try to parse a validator decision from the raw LLM response.
/// Returns `None` if the JSON doesn't match `ValidatorDecision` shape,
/// allowing the caller to fall back to full-set parsing.
fn parse_validator_decision(raw: &str) -> Option<ValidatorDecision> {
    let json_str = extract_json_from_llm_response(raw)?;
    serde_json::from_str::<ValidatorDecision>(&json_str).ok()
}

/// Parse a generator patch (partial ParameterSet) from raw LLM response.
fn parse_generator_patch(raw: &str) -> Option<ParameterSet> {
    let json_str = extract_json_from_llm_response(raw)?;
    parse_parameter_set(&json_str).ok()
}

// ---------------------------------------------------------------------------
// Merge & suppression
// ---------------------------------------------------------------------------

/// Merge a partial `patch` into the `accepted` state.
///
/// Rules:
/// - Start with actors/tasks from `accepted`.
/// - Replace any actor/task whose normalized name matches one in `patch`.
/// - Append patch actors/tasks not already in `accepted` (handles re-additions).
/// - Skip accepted actors/tasks that are suppressed and not re-added by patch.
/// - Use patch `throughput_per_hour` if present, else keep accepted value.
///
/// Side-effect: removes from `suppressed` any entity explicitly present in `patch`.
fn merge_patch(
    accepted: &ParameterSet,
    patch: &ParameterSet,
    suppressed: &mut SuppressedEntities,
) -> ParameterSet {
    unsuppress_patch_entities(patch, suppressed);

    let actors = merge_patch_actors(accepted, patch, suppressed);
    let tasks = merge_patch_tasks(accepted, patch, suppressed);

    let gateways = merge_patch_gateways(accepted, patch, suppressed);

    ParameterSet {
        actors,
        tasks,
        throughput_per_hour: patch.throughput_per_hour.or(accepted.throughput_per_hour),
        gateways,
        simulation_window_minutes: patch.simulation_window_minutes.or(accepted.simulation_window_minutes),
        worker_selection_policy: patch.worker_selection_policy.or(accepted.worker_selection_policy),
    }
}

fn unsuppress_patch_entities(patch: &ParameterSet, suppressed: &mut SuppressedEntities) {
    for actor in &patch.actors {
        suppressed.actors.remove(&normalize_name(&actor.name));
    }
    for task in &patch.tasks {
        suppressed.tasks.remove(&normalize_name(&task.task_name));
    }
}

fn merge_patch_actors(
    accepted: &ParameterSet,
    patch: &ParameterSet,
    suppressed: &SuppressedEntities,
) -> Vec<simulator_domain::parameter_set::ActorParam> {
    let mut actors = Vec::with_capacity(accepted.actors.len());
    let mut used_patch_actors: HashSet<String> = HashSet::new();

    for accepted_actor in &accepted.actors {
        let norm = normalize_name(&accepted_actor.name);
        if suppressed.actors.contains(&norm) {
            continue;
        }

        if let Some(patch_actor) = find_patch_actor(patch, &norm) {
            actors.push(patch_actor.clone());
            used_patch_actors.insert(norm);
            continue;
        }

        actors.push(accepted_actor.clone());
    }

    append_new_patch_actors(&mut actors, patch, &used_patch_actors);
    actors
}

fn merge_patch_tasks(
    accepted: &ParameterSet,
    patch: &ParameterSet,
    suppressed: &SuppressedEntities,
) -> Vec<simulator_domain::parameter_set::TaskParam> {
    let mut tasks = Vec::with_capacity(accepted.tasks.len());
    let mut used_patch_tasks: HashSet<String> = HashSet::new();

    for accepted_task in &accepted.tasks {
        let norm = normalize_name(&accepted_task.task_name);
        if suppressed.tasks.contains(&norm) {
            continue;
        }

        if let Some(patch_task) = find_patch_task(patch, &norm) {
            tasks.push(patch_task.clone());
            used_patch_tasks.insert(norm);
            continue;
        }

        tasks.push(accepted_task.clone());
    }

    append_new_patch_tasks(&mut tasks, patch, &used_patch_tasks);
    tasks
}

fn find_patch_actor<'a>(
    patch: &'a ParameterSet,
    normalized_name: &str,
) -> Option<&'a simulator_domain::parameter_set::ActorParam> {
    patch
        .actors
        .iter()
        .find(|actor| normalize_name(&actor.name) == normalized_name)
}

fn find_patch_task<'a>(
    patch: &'a ParameterSet,
    normalized_name: &str,
) -> Option<&'a simulator_domain::parameter_set::TaskParam> {
    patch
        .tasks
        .iter()
        .find(|task| normalize_name(&task.task_name) == normalized_name)
}

fn append_new_patch_actors(
    actors: &mut Vec<simulator_domain::parameter_set::ActorParam>,
    patch: &ParameterSet,
    used_patch_actors: &HashSet<String>,
) {
    for patch_actor in &patch.actors {
        let norm = normalize_name(&patch_actor.name);
        if !used_patch_actors.contains(&norm) {
            actors.push(patch_actor.clone());
        }
    }
}

fn append_new_patch_tasks(
    tasks: &mut Vec<simulator_domain::parameter_set::TaskParam>,
    patch: &ParameterSet,
    used_patch_tasks: &HashSet<String>,
) {
    for patch_task in &patch.tasks {
        let norm = normalize_name(&patch_task.task_name);
        if !used_patch_tasks.contains(&norm) {
            tasks.push(patch_task.clone());
        }
    }
}

/// Merge gateway entries from `patch` into `accepted`, keyed by `gateway_id`.
///
/// Rules:
/// - For each gateway in `accepted`, replace it with the patch version if a matching
///   `gateway_id` exists in `patch`; otherwise keep the accepted version.
/// - Append gateways from `patch` that have no counterpart in `accepted` (new additions).
/// - Order is preserved: accepted entries come first (in their original order), then
///   patch-only entries are appended.
///
/// The `_suppressed` parameter is accepted for symmetry with `merge_patch_tasks` and
/// `merge_patch_actors` but is not used.
fn merge_patch_gateways(
    accepted: &ParameterSet,
    patch: &ParameterSet,
    _suppressed: &mut SuppressedEntities,
) -> Vec<simulator_domain::parameter_set::GatewayParam> {
    let mut gateways = Vec::with_capacity(accepted.gateways.len());
    let mut used_patch_ids: HashSet<String> = HashSet::new();

    for accepted_gw in &accepted.gateways {
        if let Some(patch_gw) = patch
            .gateways
            .iter()
            .find(|gw| gw.gateway_id == accepted_gw.gateway_id)
        {
            gateways.push(patch_gw.clone());
            used_patch_ids.insert(accepted_gw.gateway_id.clone());
        } else {
            gateways.push(accepted_gw.clone());
        }
    }

    // Append patch entries that have no accepted counterpart.
    for patch_gw in &patch.gateways {
        if !used_patch_ids.contains(&patch_gw.gateway_id) {
            gateways.push(patch_gw.clone());
        }
    }

    gateways
}

// ---------------------------------------------------------------------------
// LLM gateway-enrichment agent
// ---------------------------------------------------------------------------

/// Response shape expected from the gateway-enrichment LLM call.
#[derive(Debug, Deserialize)]
struct GatewayAgentResponse {
    gateways: Vec<GatewaySuggestion>,
}

#[derive(Debug, Deserialize)]
struct GatewaySuggestion {
    gateway_id: String,
    #[serde(default)]
    branches: Vec<BranchSuggestion>,
    #[serde(default)]
    max_iterations: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct BranchSuggestion {
    #[serde(alias = "edge_id")]
    branch_id: String,
    probability: f64,
}

/// Phase 2 bridge: when the model has a BPMN graph but the parameter set has
/// empty gateways, fill in uniform-default gateway params via
/// `synthesize_default_gateways`. Without this, the frontend gateways card
/// stays hidden and `should_use_graph_executor` falls back to topo-sort
/// because `input.gateways.is_empty()` short-circuits.
fn populate_default_gateways_if_needed(accepted: &mut ParameterSet, model: &ProcessModel) {
    if let Some(graph) = model.graph.as_ref() {
        if accepted.gateways.is_empty() {
            accepted.gateways = simulator_domain::parameter_set::synthesize_default_gateways(graph);
        }
    }
}

/// Call the Ollama LLM to suggest realistic branch probabilities and max-iterations
/// for each gateway in `current`. Gracefully degrades on any failure (network,
/// parse, or empty result) by returning `current` unchanged.
///
/// Returns early (no LLM call) when `model.graph` is `None` or `current.gateways`
/// is empty — neither condition can produce useful suggestions. In both early-return
/// cases no status events are emitted because no work happened.
///
/// Status-event contract (see `AgentPhase::GatewayEnrichment`):
/// - On entry to the LLM call: emits `Working`.
/// - On success (Ollama OK + parse OK): emits `Done`.
/// - On any failure (Ollama Err or parse Err) that falls through to the
///   "return input unchanged" graceful-degrade path: emits `Error` *before*
///   returning so the frontend indicator clears instead of stalling.
pub async fn enrich_gateways_with_llm<G>(
    llm: &dyn LlmClient,
    model: &simulator_domain::model::ProcessModel,
    current: simulator_domain::parameter_set::ParameterSet,
    on_status: &mut G,
    usage_acc: Arc<Mutex<TokenUsage>>,
) -> Result<simulator_domain::parameter_set::ParameterSet>
where
    G: FnMut(AgentStatusEvent) + Send,
{
    if model.graph.is_none() || current.gateways.is_empty() {
        return Ok(current);
    }

    // Cycle = 0 here because gateway enrichment is a single post-validation
    // pass, not part of the generator/validator retry loop.
    let cycle = 0usize;

    send_status(
        on_status,
        AgentPhase::GatewayEnrichment,
        AgentWorkStatus::Working,
        cycle,
        "Gateway agent is suggesting branch probabilities…",
    );

    let messages = json_messages_to_chat(prompts::gateway_agent_prompt(model, &current));
    let opts = ChatOptions {
        emit_thinking: false,
        temperature: 0.15,
        num_predict: 2048,
        usage_sink: Some(make_usage_sink(&usage_acc)),
    };

    let response = match simulator_domain::ports::llm::collect_chat(llm, messages, opts).await {
        Ok(r) => r,
        Err(e) => {
            eprintln!(
                "[gateway_agent] Ollama call failed: {e}; keeping uniform defaults"
            );
            send_status(
                on_status,
                AgentPhase::GatewayEnrichment,
                AgentWorkStatus::Error,
                cycle,
                &format!("Gateway agent failed: {e}"),
            );
            return Ok(current);
        }
    };

    finish_gateway_enrichment(current, &response, on_status, cycle)
}

/// Shared post-Ollama tail: parse the response, apply suggestions, and emit
/// the terminal `Done`/`Error` status. Extracted so the test stub and the
/// real Ollama path share parse/error semantics — keeps the contract honest.
fn finish_gateway_enrichment<G>(
    current: simulator_domain::parameter_set::ParameterSet,
    response: &str,
    on_status: &mut G,
    cycle: usize,
) -> Result<simulator_domain::parameter_set::ParameterSet>
where
    G: FnMut(AgentStatusEvent) + Send,
{
    let parsed = match parse_gateway_response(response) {
        Ok(p) => p,
        Err(e) => {
            eprintln!(
                "[gateway_agent] response parse failed: {e}; keeping uniform defaults"
            );
            send_status(
                on_status,
                AgentPhase::GatewayEnrichment,
                AgentWorkStatus::Error,
                cycle,
                &format!("Gateway agent response unparseable: {e}"),
            );
            return Ok(current);
        }
    };

    let mut enriched = current;
    for gw in &mut enriched.gateways {
        if let Some(suggestion) = parsed
            .gateways
            .iter()
            .find(|s| s.gateway_id == gw.gateway_id)
        {
            apply_gateway_suggestion(gw, suggestion);
        }
    }

    send_status(
        on_status,
        AgentPhase::GatewayEnrichment,
        AgentWorkStatus::Done,
        cycle,
        "Gateway agent finished.",
    );
    Ok(enriched)
}

/// Strip code fences and parse the LLM response as a `GatewayAgentResponse`.
fn parse_gateway_response(raw: &str) -> Result<GatewayAgentResponse> {
    let trimmed = raw.trim();
    // Strip leading ```json or ``` fence
    let without_leading = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .unwrap_or(trimmed);
    // Strip trailing ``` fence
    let cleaned = without_leading
        .trim()
        .strip_suffix("```")
        .unwrap_or(without_leading.trim());
    serde_json::from_str(cleaned.trim())
        .map_err(|e| anyhow::anyhow!("gateway response parse error: {e}"))
}

/// Apply a `GatewaySuggestion` to a `GatewayParam` in place.
///
/// Per-branch probabilities are clamped to `[0, 1]` and then renormalized so
/// the gateway's branches always sum to 1.0. If the LLM produces an all-zero
/// suggestion, falls back to uniform distribution. If `max_iterations` is
/// suggested, it is clamped to `>= 1` (the executor enforces an upper safety
/// cap downstream); a suggestion of `0` would otherwise trigger immediate
/// cap-hit on first visit, since `step_xor_gateway` checks
/// `iter_count_val > effective_max` before sampling a branch.
fn apply_gateway_suggestion(
    gw: &mut simulator_domain::parameter_set::GatewayParam,
    suggestion: &GatewaySuggestion,
) {
    // Apply per-branch probability suggestions.
    for branch in &mut gw.branches {
        if let Some(b_sugg) = suggestion
            .branches
            .iter()
            .find(|x| x.branch_id == branch.branch_id)
        {
            branch.probability = b_sugg.probability.clamp(0.0, 1.0);
        }
    }

    // Renormalize so probabilities sum to 1.0 — defensive against LLM math errors.
    let total: f64 = gw.branches.iter().map(|b| b.probability).sum();
    let n = gw.branches.len();
    if total <= 0.0 {
        // All-zero fallback: uniform distribution.
        let uniform = if n > 0 { 1.0 / n as f64 } else { 0.0 };
        for b in &mut gw.branches {
            b.probability = uniform;
        }
    } else if (total - 1.0).abs() > 0.01 {
        for b in &mut gw.branches {
            b.probability /= total;
        }
    }

    // Apply max_iterations if suggested. Clamp to >= 1 — a value of 0 would
    // make the executor cap-hit on the gateway's first visit. Upper bound is
    // enforced by the executor's GLOBAL_SAFETY_CAP (200) downstream.
    if let Some(mi) = suggestion.max_iterations {
        gw.max_iterations = Some(mi.max(1));
    }
}

/// Apply approved removals from a validator decision to the suppressed set.
fn apply_approved_removals(
    suppressed: &mut SuppressedEntities,
    names: &[String],
    model: &ProcessModel,
) {
    let canonical_actors: HashSet<String> = expected_actor_names(model)
        .into_iter()
        .map(|n| normalize_name(&n))
        .collect();
    let canonical_tasks: HashSet<String> = model
        .tasks
        .iter()
        .map(|t| normalize_name(&t.name))
        .collect();

    for name in names {
        let norm = normalize_name(name);
        if canonical_actors.contains(&norm) {
            suppressed.actors.insert(norm);
        } else if canonical_tasks.contains(&norm) {
            suppressed.tasks.insert(norm);
        } else {
            // Could be either — suppress from both to be safe
            suppressed.actors.insert(norm.clone());
            suppressed.tasks.insert(norm);
        }
    }
}

/// Validate with suppression: run normal validation then filter out gaps
/// for entities the validator has approved for removal.
fn validate_with_suppression(
    ps: &ParameterSet,
    model: &ProcessModel,
    engine: SimulationEngineKind,
    suppressed: &SuppressedEntities,
) -> ValidationResult {
    let mut result = ps.validate_for_engine(model, engine);
    if suppressed.actors.is_empty() && suppressed.tasks.is_empty() {
        return result;
    }
    result
        .gaps
        .retain(|gap| !is_gap_for_suppressed_entity(gap, suppressed));
    result
        .missing_actors
        .retain(|a| !suppressed.actors.contains(&normalize_name(a)));
    result
        .missing_tasks
        .retain(|t| !suppressed.tasks.contains(&normalize_name(t)));
    result.complete = result.gaps.is_empty();
    result
}

/// Check if a gap path refers to a suppressed entity.
/// Paths look like "actor:NAME:field" or "task:NAME:field".
fn is_gap_for_suppressed_entity(gap: &ValidationGap, suppressed: &SuppressedEntities) -> bool {
    let path = &gap.path;
    if let Some(rest) = path.strip_prefix("actor:") {
        if let Some(name) = rest.split(':').next() {
            return suppressed.actors.contains(&normalize_name(name));
        }
    }
    if let Some(rest) = path.strip_prefix("task:") {
        if let Some(name) = rest.split(':').next() {
            return suppressed.tasks.contains(&normalize_name(name));
        }
    }
    false
}

fn serialize_parameter_set(parameter_set: &ParameterSet) -> Result<String> {
    Ok(serde_json::to_string(parameter_set)?)
}

async fn run_agent_pass<F, G>(
    llm: &dyn LlmClient,
    messages: Vec<serde_json::Value>,
    opts: ChatOptions,
    phase: AgentPhase,
    cycle: usize,
    working_message: &str,
    done_message: &str,
    error_prefix: &str,
    on_output: &mut F,
    on_status: &mut G,
) -> Result<String>
where
    F: FnMut(AgentOutputEvent) + Send,
    G: FnMut(AgentStatusEvent) + Send,
{
    send_status(
        on_status,
        phase.clone(),
        AgentWorkStatus::Working,
        cycle,
        working_message,
    );

    let output_phase = phase.clone();
    let output_agent = agent_for_phase(&phase);
    let port_messages = json_messages_to_chat(messages);
    let result = async {
        let mut stream = llm.chat_stream(port_messages, opts).await?;
        let mut full = String::new();
        while let Some(chunk) = stream.next().await {
            let chunk: String = chunk?;
            on_output(AgentOutputEvent {
                agent: output_agent.clone(),
                phase: output_phase.clone(),
                cycle,
                chunk: chunk.clone(),
            });
            full.push_str(&chunk);
        }
        if full.is_empty() {
            return Err(anyhow::anyhow!(
                "LLM returned an empty response"
            ));
        }
        Ok(full)
    }
    .await;

    if let Err(ref e) = result {
        send_status(
            on_status,
            phase.clone(),
            AgentWorkStatus::Error,
            cycle,
            &format!("{error_prefix}: {e}"),
        );
    }

    let response = result?;
    send_status(on_status, phase, AgentWorkStatus::Done, cycle, done_message);
    Ok(response)
}

fn note_repaired_fields(previous: &[String], current: &[String], repaired: &mut BTreeSet<String>) {
    let current_set: BTreeSet<&String> = current.iter().collect();
    for field in previous {
        if !current_set.contains(field) {
            repaired.insert(field.clone());
        }
    }
}

fn trace(phase: AgentPhase, cycle: usize, validation: &ValidationResult) -> AgentRoundTrace {
    AgentRoundTrace {
        phase,
        cycle,
        complete: validation.complete,
        gap_count: validation.gaps.len(),
        gap_summary: validation.gap_summary(),
        gaps: validation.gaps.clone(),
        approved_removals: Vec::new(),
        escalated_to_generator: Vec::new(),
    }
}

fn send_status<G>(
    on_status: &mut G,
    phase: AgentPhase,
    status: AgentWorkStatus,
    cycle: usize,
    message: &str,
) where
    G: FnMut(AgentStatusEvent) + Send,
{
    on_status(AgentStatusEvent {
        agent: agent_for_phase(&phase),
        phase,
        status,
        cycle,
        message: message.to_string(),
    });
}

fn agent_for_phase(phase: &AgentPhase) -> AgentKind {
    match phase {
        AgentPhase::Validator => AgentKind::Validator,
        AgentPhase::GatewayEnrichment => AgentKind::GatewayAgent,
        AgentPhase::GeneratorInitial | AgentPhase::GeneratorRetry | AgentPhase::Fallback => {
            AgentKind::Generator
        }
    }
}

/// Convert prompt messages (built as `serde_json::Value` with `role`/`content` fields)
/// into the port's `ChatMessage` type. Messages that lack a string `role` or `content`
/// field are silently dropped — this mirrors the previous Ollama wire path which would
/// have sent them verbatim and let the server ignore malformed entries.
fn json_messages_to_chat(messages: Vec<serde_json::Value>) -> Vec<ChatMessage> {
    messages
        .into_iter()
        .filter_map(|m| {
            let role = m["role"].as_str()?.to_string();
            let content = m["content"].as_str()?.to_string();
            Some(ChatMessage { role, content })
        })
        .collect()
}


#[cfg(test)]
mod tests {
    use super::{
        apply_approved_removals, apply_generator_patch_response, apply_validator_response,
        generate_parameters, merge_patch, merge_patch_gateways,
        normalize_name, parse_generator_patch, parse_validator_decision,
        populate_default_gateways_if_needed, reconcile_with_current, validate_with_suppression,
        AgentKind, AgentPhase, AgentRoundTrace, AgentWorkStatus, SuppressedEntities,
    };
    use crate::config::Config;
    use simulator_domain::model::{ProcessElement, ProcessModel};
    use simulator_domain::parameter_set::{
        ActorParam, BranchParam, Distribution, GatewayKind, GatewayParam, ImpactSpec, IssueParam,
        JoinMode, ParameterSet, TaskParam, ValidationResult,
    };
    use simulator_domain::sim_io::SchedulingMode;
    use simulator_domain::test_utils::FakeLlmClient;

    fn test_model() -> ProcessModel {
        ProcessModel {
            participants: vec!["Customer".to_string()],
            pools_and_lanes: vec!["Chef".to_string(), "Driver".to_string()],
            tasks: vec![
                ProcessElement {
                    name: "Take Order".to_string(),
                    element_type: "Task".to_string(),
                },
                ProcessElement {
                    name: "Deliver Order".to_string(),
                    element_type: "Task".to_string(),
                },
            ],
            ..ProcessModel::default()
        }
    }

    fn actor(name: &str, count: f64, cost: f64) -> ActorParam {
        ActorParam {
            name: name.to_string(),
            count_distribution: Some(Distribution::Fixed { value: count }),
            cost_distribution: Some(Distribution::Fixed { value: cost }),
            availability_weekly: None,
            queue_discipline: None,
        }
    }

    fn task(name: &str, resource: Option<&str>, duration: f64) -> TaskParam {
        TaskParam {
            task_name: name.to_string(),
            duration: Distribution::Fixed { value: duration },
            unit: "minutes".to_string(),
            resource: resource.map(str::to_string),
            ignore_duration: false,
            cost_distribution: Some(Distribution::Normal {
                mean: 5.0,
                stddev: 1.0,
            }),
            dependencies: Vec::new(),
            limitation: None,
            conditions: Vec::new(),
            issues: vec![IssueParam {
                chance_pct: 5.0,
                description: "Delay".to_string(),
                solution: Some("Retry".to_string()),
                impact: ImpactSpec::DelayMinutes { value: 1.0 },
            }],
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

    fn accepted_parameter_set() -> ParameterSet {
        ParameterSet {
            actors: vec![
                actor("Customer", 1.0, 0.0),
                actor("Chef", 1.0, 25.0),
                actor("Driver", 1.0, 15.0),
            ],
            tasks: vec![
                task("Take Order", Some("Chef"), 5.0),
                task("Deliver Order", Some("Driver"), 10.0),
            ],
            throughput_per_hour: Some(8.0),
            gateways: Vec::new(),
            simulation_window_minutes: None,
            worker_selection_policy: None,
        }
    }

    fn config() -> Config {
        Config {
            ollama_url: "http://localhost:11434".to_string(),
            model: "test-model".to_string(),
            embedding_model: None,
            embedding_dim: 1024,
            scheduling_mode: SchedulingMode::ResourceAware,
            chroma_url: "http://localhost:8080".to_string(),
            chroma_event_collection_prefix: "simulator-learning-events".to_string(),
            chroma_preference_collection_prefix: "simulator-learning-preferences".to_string(),
            learning_recency_half_life_days: 30.0,
            sim_engine: Default::default(),
        }
    }

    fn parameter_set_json(ps: &ParameterSet) -> String {
        serde_json::to_string(ps).unwrap()
    }

    #[test]
    fn merge_patch_replaces_normalized_matches_and_preserves_throughput_when_missing() {
        let accepted = accepted_parameter_set();
        let patch = ParameterSet {
            actors: vec![actor("chef", 2.0, 30.0)],
            tasks: vec![task("deliverorder", Some("Driver"), 12.0)],
            throughput_per_hour: None,
            gateways: Vec::new(),
            simulation_window_minutes: None,
            worker_selection_policy: None,
        };

        let merged = merge_patch(&accepted, &patch, &mut SuppressedEntities::default());

        assert_eq!(merged.throughput_per_hour, Some(8.0));
        assert_eq!(
            merged
                .actors
                .iter()
                .find(|actor| normalize_name(&actor.name) == "chef")
                .and_then(|actor| actor.cost_distribution.as_ref())
                .and_then(|dist| match dist {
                    Distribution::Fixed { value } => Some(*value),
                    _ => None,
                }),
            Some(30.0)
        );
        assert_eq!(
            merged
                .tasks
                .iter()
                .find(|task| normalize_name(&task.task_name) == "deliverorder")
                .and_then(|task| match task.duration {
                    Distribution::Fixed { value } => Some(value),
                    _ => None,
                }),
            Some(12.0)
        );
    }

    #[test]
    fn merge_patch_appends_new_entities_and_overrides_throughput_when_present() {
        let accepted = accepted_parameter_set();
        let patch = ParameterSet {
            actors: vec![actor("Dispatcher", 1.0, 20.0)],
            tasks: vec![task("Call Customer", Some("Customer"), 2.0)],
            throughput_per_hour: Some(11.0),
            gateways: Vec::new(),
            simulation_window_minutes: None,
            worker_selection_policy: None,
        };

        let merged = merge_patch(&accepted, &patch, &mut SuppressedEntities::default());

        assert!(merged.actors.iter().any(|actor| actor.name == "Dispatcher"));
        assert!(merged
            .tasks
            .iter()
            .any(|task| task.task_name == "Call Customer"));
        assert_eq!(merged.throughput_per_hour, Some(11.0));
    }

    #[test]
    fn merge_patch_keeps_suppressed_entities_removed_when_not_readded() {
        let accepted = accepted_parameter_set();
        let patch = ParameterSet {
            actors: vec![],
            tasks: vec![],
            throughput_per_hour: None,
            gateways: Vec::new(),
            simulation_window_minutes: None,
            worker_selection_policy: None,
        };
        let mut suppressed = SuppressedEntities::default();
        suppressed.actors.insert(normalize_name("Driver"));
        suppressed.tasks.insert(normalize_name("Deliver Order"));

        let merged = merge_patch(&accepted, &patch, &mut suppressed);

        assert!(!merged.actors.iter().any(|actor| actor.name == "Driver"));
        assert!(!merged
            .tasks
            .iter()
            .any(|task| task.task_name == "Deliver Order"));
    }

    #[test]
    fn merge_patch_readding_entity_clears_suppression() {
        let accepted = accepted_parameter_set();
        let patch = ParameterSet {
            actors: vec![actor("Driver", 2.0, 18.0)],
            tasks: vec![task("Deliver Order", Some("Driver"), 9.0)],
            throughput_per_hour: None,
            gateways: Vec::new(),
            simulation_window_minutes: None,
            worker_selection_policy: None,
        };
        let mut suppressed = SuppressedEntities::default();
        suppressed.actors.insert(normalize_name("Driver"));
        suppressed.tasks.insert(normalize_name("Deliver Order"));

        let merged = merge_patch(&accepted, &patch, &mut suppressed);

        assert!(!suppressed.actors.contains(&normalize_name("Driver")));
        assert!(!suppressed.tasks.contains(&normalize_name("Deliver Order")));
        assert!(merged.actors.iter().any(|actor| actor.name == "Driver"));
        assert!(merged
            .tasks
            .iter()
            .any(|task| task.task_name == "Deliver Order"));
    }

    #[test]
    fn apply_approved_removals_suppresses_canonical_entities() {
        let mut suppressed = SuppressedEntities::default();

        apply_approved_removals(
            &mut suppressed,
            &["Chef".to_string(), "Deliver Order".to_string()],
            &test_model(),
        );

        assert!(suppressed.actors.contains(&normalize_name("Chef")));
        assert!(suppressed.tasks.contains(&normalize_name("Deliver Order")));
    }

    #[test]
    fn validate_with_suppression_filters_missing_lists_and_gaps() {
        let mut ps = accepted_parameter_set();
        ps.actors.retain(|actor| actor.name != "Driver");
        ps.tasks.retain(|task| task.task_name != "Deliver Order");

        let mut suppressed = SuppressedEntities::default();
        suppressed.actors.insert(normalize_name("Driver"));
        suppressed.tasks.insert(normalize_name("Deliver Order"));

        let validation = validate_with_suppression(&ps, &test_model(), simulator_domain::engine_kind::SimulationEngineKind::Des, &suppressed);

        assert!(!validation
            .missing_actors
            .iter()
            .any(|name| name == "Driver"));
        assert!(!validation
            .missing_tasks
            .iter()
            .any(|name| name == "Deliver Order"));
        assert!(!validation
            .gaps
            .iter()
            .any(|gap| gap.path.starts_with("actor:Driver:")));
        assert!(!validation
            .gaps
            .iter()
            .any(|gap| gap.path.starts_with("task:Deliver Order:")));
        assert!(validation.complete);
    }

    #[tokio::test]
    async fn generate_parameters_records_status_and_completes_without_fallback_for_valid_draft() {
        let llm = FakeLlmClient::new();
        llm.enqueue_chat(parameter_set_json(&accepted_parameter_set()));
        llm.enqueue_chat(
            serde_json::json!({
                "patch": { "actors": [], "tasks": [], "throughput_per_hour": null },
                "approved_removals": [],
                "generator_followups": []
            })
            .to_string(),
        );

        let mut outputs = Vec::new();
        let mut statuses = Vec::new();
        let result = generate_parameters(
            &llm,
            &config(),
            &test_model(),
            "",
            simulator_domain::engine_kind::SimulationEngineKind::Des,
            |event| outputs.push(event),
            |status| statuses.push(status),
        )
        .await
        .unwrap();

        assert!(result.validation.complete);
        assert_eq!(result.cycles, 1);
        assert!(!result.fallback_applied);
        assert_eq!(result.parameter_set.actors.len(), 3);
        assert!(outputs
            .iter()
            .any(|event| matches!(event.agent, AgentKind::Generator)));
        assert!(statuses
            .iter()
            .any(|status| matches!(status.status, AgentWorkStatus::Working)));
        assert!(statuses
            .iter()
            .any(|status| matches!(status.status, AgentWorkStatus::Done)));
    }

    #[tokio::test]
    async fn generate_parameters_uses_fallback_for_unresolved_gaps() {
        let empty = serde_json::json!({
            "actors": [],
            "tasks": [],
            "throughput_per_hour": null
        })
        .to_string();
        let validator_noop = serde_json::json!({
            "patch": { "actors": [], "tasks": [], "throughput_per_hour": null },
            "approved_removals": [],
            "generator_followups": ["actor:Chef:count_distribution"]
        })
        .to_string();

        // Queue one (empty-generator, no-op-validator) pair per allowed cycle so
        // the loop exhausts its budget without converging — that's what triggers
        // the fallback path this test exercises. Derived from MAX_CYCLES so the
        // test stays correct when the cycle limit is tuned.
        let llm = FakeLlmClient::new();
        for _ in 0..super::MAX_CYCLES {
            llm.enqueue_chat(empty.clone());
            llm.enqueue_chat(validator_noop.clone());
        }

        let result = generate_parameters(&llm, &config(), &test_model(), "", simulator_domain::engine_kind::SimulationEngineKind::Des, |_| {}, |_| {})
            .await
            .unwrap();

        assert!(result.fallback_applied);
        assert!(!result.fallback_fields.is_empty());
        assert!(result
            .history
            .iter()
            .any(|entry| matches!(entry.phase, AgentPhase::Fallback)));
        assert!(result.parameter_set.actors.iter().any(|actor| actor.name == "Chef"));
        assert!(result
            .parameter_set
            .tasks
            .iter()
            .any(|task| task.task_name == "Take Order"));
    }

    #[test]
    fn parser_helpers_extract_validator_and_generator_json() {
        let decision = parse_validator_decision(
            r#"```json
            {
              "patch":{"actors":[],"tasks":[],"throughput_per_hour":null},
              "approved_removals":["Driver"],
              "generator_followups":["actor:Chef:cost_distribution"]
            }
            ```"#,
        )
        .unwrap();
        assert_eq!(decision.approved_removals, vec!["Driver"]);

        let patch =
            parse_generator_patch(r#"{"actors":[],"tasks":[],"throughput_per_hour":12}"#).unwrap();
        assert_eq!(patch.throughput_per_hour, Some(12.0));
    }

    #[test]
    fn reconcile_with_current_restores_missing_canonical_entities_and_keeps_extras() {
        let current = accepted_parameter_set();
        let candidate = ParameterSet {
            actors: vec![actor("Chef", 2.0, 30.0), actor("Temp Worker", 1.0, 10.0)],
            tasks: vec![task("Take Order", Some("Chef"), 7.0), task("Odd Task", None, 1.0)],
            throughput_per_hour: Some(9.0),
            gateways: Vec::new(),
            simulation_window_minutes: None,
            worker_selection_policy: None,
        };

        let reconciled = reconcile_with_current(candidate, &current, &test_model());

        assert!(reconciled.actors.iter().any(|actor| actor.name == "Driver"));
        assert!(reconciled.actors.iter().any(|actor| actor.name == "Temp Worker"));
        assert!(reconciled
            .tasks
            .iter()
            .any(|task| task.task_name == "Deliver Order"));
        assert!(reconciled.tasks.iter().any(|task| task.task_name == "Odd Task"));
    }

    #[test]
    fn apply_response_helpers_track_repairs_and_removals() {
        let mut accepted = accepted_parameter_set();
        let mut validation = ValidationResult {
            complete: false,
            gaps: Vec::new(),
            missing_tasks: Vec::new(),
            missing_actors: vec!["Driver".to_string()],
            tasks_missing_issues: Vec::new(),
            dependency_cycles: Vec::new(),
            warnings: Vec::new(),
            actor_audits: Vec::new(),
            task_audits: Vec::new(),
            unknown_actor_names: Vec::new(),
        };
        let mut suppressed = SuppressedEntities::default();
        let mut repaired = std::collections::BTreeSet::new();
        let mut history: Vec<AgentRoundTrace> = Vec::new();

        apply_validator_response(
            r#"{
              "patch":{"actors":[],"tasks":[],"throughput_per_hour":null},
              "approved_removals":["Driver"],
              "generator_followups":[]
            }"#,
            &mut accepted,
            &mut validation,
            &mut suppressed,
            &test_model(),
            simulator_domain::engine_kind::SimulationEngineKind::Des,
            &["Driver".to_string()],
            &mut repaired,
            &mut history,
            1,
        );

        assert!(suppressed.actors.contains(&normalize_name("Driver")));
        assert!(repaired.contains("Driver"));
        assert_eq!(history.len(), 1);

        apply_generator_patch_response(
            r#"{"actors":[{"name":"Chef","count_distribution":{"type":"fixed","value":2},"cost_distribution":{"type":"fixed","value":30}}],"tasks":[],"throughput_per_hour":10}"#,
            &mut accepted,
            &mut validation,
            &mut suppressed,
            &test_model(),
            simulator_domain::engine_kind::SimulationEngineKind::Des,
            &[],
            &mut repaired,
            &mut history,
            2,
        );

        assert_eq!(accepted.throughput_per_hour, Some(10.0));
        assert_eq!(history.len(), 2);
    }

    // ── merge_patch_gateways tests ────────────────────────────────────────────

    fn gw(id: &str, prob_a: f64, prob_b: f64) -> GatewayParam {
        GatewayParam {
            gateway_id: id.to_string(),
            gateway_name: format!("{id} name"),
            kind: GatewayKind::Exclusive,
            branches: vec![
                BranchParam {
                    branch_id: "E1".to_string(),
                    branch_label: None,
                    target_node_id: "T1".to_string(),
                    probability: prob_a,
                    is_loop_back: false,
                },
                BranchParam {
                    branch_id: "E2".to_string(),
                    branch_label: None,
                    target_node_id: "T2".to_string(),
                    probability: prob_b,
                    is_loop_back: false,
                },
            ],
            max_iterations: None,
            branch_dependencies: vec![],
            task_dependencies: vec![],
        }
    }

    fn ps_with_gateways(gateways: Vec<GatewayParam>) -> ParameterSet {
        ParameterSet {
            actors: Vec::new(),
            tasks: Vec::new(),
            throughput_per_hour: None,
            gateways,
            simulation_window_minutes: None,
            worker_selection_policy: None,
        }
    }

    #[test]
    fn merge_patch_gateways_replaces_by_id() {
        let accepted = ps_with_gateways(vec![gw("GW1", 0.5, 0.5), gw("GW2", 0.3, 0.7)]);
        let patch = ps_with_gateways(vec![gw("GW1", 0.7, 0.3)]);
        let mut suppressed = SuppressedEntities::default();

        let result = merge_patch_gateways(&accepted, &patch, &mut suppressed);

        assert_eq!(result.len(), 2, "both gateways present");
        // GW1 replaced with patch values
        assert_eq!(result[0].gateway_id, "GW1");
        assert!((result[0].branches[0].probability - 0.7).abs() < 1e-9, "GW1 branch E1 = 0.7");
        assert!((result[0].branches[1].probability - 0.3).abs() < 1e-9, "GW1 branch E2 = 0.3");
        // GW2 preserved in second position
        assert_eq!(result[1].gateway_id, "GW2");
        assert!((result[1].branches[0].probability - 0.3).abs() < 1e-9, "GW2 branch E1 = 0.3");
    }

    #[test]
    fn merge_patch_gateways_preserves_order_and_appends_new() {
        let accepted = ps_with_gateways(vec![gw("GW1", 0.5, 0.5), gw("GW2", 0.4, 0.6)]);
        let patch = ps_with_gateways(vec![gw("GW3", 0.2, 0.8)]);
        let mut suppressed = SuppressedEntities::default();

        let result = merge_patch_gateways(&accepted, &patch, &mut suppressed);

        assert_eq!(result.len(), 3);
        // Accepted order preserved
        assert_eq!(result[0].gateway_id, "GW1");
        assert_eq!(result[1].gateway_id, "GW2");
        // GW3 appended from patch
        assert_eq!(result[2].gateway_id, "GW3");
        assert!((result[2].branches[0].probability - 0.2).abs() < 1e-9);
    }

    // ── Task 5 integration tests ──────────────────────────────────────────────

    #[test]
    fn merge_patch_preserves_gateways_in_full_patch() {
        // accepted has GW1 at 50/50; patch has GW1 at 70/30; merged must have 70/30
        let accepted = ParameterSet {
            actors: Vec::new(),
            tasks: Vec::new(),
            throughput_per_hour: None,
            gateways: vec![gw("GW1", 0.5, 0.5)],
            simulation_window_minutes: None,
            worker_selection_policy: None,
        };
        let patch = ParameterSet {
            actors: Vec::new(),
            tasks: Vec::new(),
            throughput_per_hour: None,
            gateways: vec![gw("GW1", 0.7, 0.3)],
            simulation_window_minutes: None,
            worker_selection_policy: None,
        };
        let mut suppressed = SuppressedEntities::default();

        let merged = merge_patch(&accepted, &patch, &mut suppressed);

        assert_eq!(merged.gateways.len(), 1);
        assert_eq!(merged.gateways[0].gateway_id, "GW1");
        assert!(
            (merged.gateways[0].branches[0].probability - 0.7).abs() < 1e-9,
            "branch E1 should be 0.7 after patch"
        );
        assert!(
            (merged.gateways[0].branches[1].probability - 0.3).abs() < 1e-9,
            "branch E2 should be 0.3 after patch"
        );
    }

    #[test]
    fn reconcile_with_current_preserves_gateways_from_candidate() {
        // candidate has GW1; current has none; reconciled should keep GW1
        let candidate = ParameterSet {
            actors: vec![actor("Customer", 1.0, 0.0)],
            tasks: vec![task("Take Order", Some("Chef"), 5.0)],
            throughput_per_hour: Some(8.0),
            gateways: vec![gw("GW1", 0.6, 0.4)],
            simulation_window_minutes: None,
            worker_selection_policy: None,
        };
        let current = ParameterSet {
            actors: vec![actor("Customer", 1.0, 0.0)],
            tasks: vec![task("Take Order", Some("Chef"), 5.0)],
            throughput_per_hour: Some(8.0),
            gateways: Vec::new(),
            simulation_window_minutes: None,
            worker_selection_policy: None,
        };

        let reconciled = reconcile_with_current(candidate, &current, &test_model());

        assert_eq!(reconciled.gateways.len(), 1, "GW1 must survive reconcile");
        assert_eq!(reconciled.gateways[0].gateway_id, "GW1");
        assert!(
            (reconciled.gateways[0].branches[0].probability - 0.6).abs() < 1e-9,
            "branch E1 probability preserved"
        );
    }

    // ── Task 19: gateway-agent early-return and helper unit tests ────────────

    use super::{apply_gateway_suggestion, enrich_gateways_with_llm, parse_gateway_response};

    fn graph_equipped_model() -> ProcessModel {
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        ProcessModel {
            graph: Some(ProcessGraph {
                nodes: vec![
                    GraphNode {
                        id: "gw_test".to_string(),
                        name: "Test GW".to_string(),
                        kind: NodeKind::ExclusiveGateway,
                    },
                ],
                edges: vec![
                    GraphEdge {
                        id: "E1".to_string(),
                        source_id: "gw_test".to_string(),
                        target_id: "T1".to_string(),
                        name: None,
                        condition_expression: None,
                        is_default: false,
                        is_message_flow: false,
                    },
                    GraphEdge {
                        id: "E2".to_string(),
                        source_id: "gw_test".to_string(),
                        target_id: "T2".to_string(),
                        name: None,
                        condition_expression: None,
                        is_default: false,
                        is_message_flow: false,
                    },
                ],
                start_node_ids: vec![],
                end_node_ids: vec![],
            }),
            ..ProcessModel::default()
        }
    }

    #[tokio::test]
    async fn enrich_gateways_returns_unchanged_when_no_graph() {
        let llm = FakeLlmClient::new();
        let model = ProcessModel::default(); // graph is None
        let input = ParameterSet {
            gateways: vec![gw("GW1", 0.5, 0.5)],
            ..ParameterSet::default()
        };
        let mut events: Vec<super::AgentStatusEvent> = Vec::new();
        let out = enrich_gateways_with_llm(&llm, &model, input.clone(), &mut |e| {
            events.push(e)
        }, std::sync::Arc::new(std::sync::Mutex::new(simulator_domain::ports::llm::TokenUsage::default())))
        .await
        .unwrap();
        assert_eq!(out.gateways, input.gateways, "should return unchanged when graph is None");
        assert!(
            events.is_empty(),
            "no work happened (early return) → no status events should be emitted"
        );
    }

    #[tokio::test]
    async fn enrich_gateways_returns_unchanged_when_no_gateways() {
        let llm = FakeLlmClient::new();
        let model = graph_equipped_model();
        let input = ParameterSet {
            gateways: vec![],
            ..ParameterSet::default()
        };
        let mut events: Vec<super::AgentStatusEvent> = Vec::new();
        let out = enrich_gateways_with_llm(&llm, &model, input.clone(), &mut |e| {
            events.push(e)
        }, std::sync::Arc::new(std::sync::Mutex::new(simulator_domain::ports::llm::TokenUsage::default())))
        .await
        .unwrap();
        assert_eq!(out.gateways, input.gateways, "should return unchanged when gateways is empty");
        assert!(events.is_empty(), "early return must emit zero status events");
    }

    #[test]
    fn parse_gateway_response_strips_code_fences() {
        let raw = "```json\n{\"gateways\":[{\"gateway_id\":\"GW1\",\"branches\":[{\"edge_id\":\"E1\",\"probability\":0.6}]}]}\n```";
        let p = parse_gateway_response(raw).unwrap();
        assert_eq!(p.gateways.len(), 1);
        assert_eq!(p.gateways[0].gateway_id, "GW1");
        assert_eq!(p.gateways[0].branches[0].branch_id, "E1");
        assert!((p.gateways[0].branches[0].probability - 0.6).abs() < 1e-9);
    }

    #[test]
    fn parse_gateway_response_rejects_malformed_json() {
        let result = parse_gateway_response("this is not json at all {{{{");
        assert!(result.is_err(), "malformed JSON should return Err");
    }

    #[test]
    fn apply_gateway_suggestion_renormalizes_probabilities() {
        use super::{BranchSuggestion, GatewaySuggestion};

        let mut gw_param = gw("GW1", 0.5, 0.5); // two branches at 50/50
        let suggestion = GatewaySuggestion {
            gateway_id: "GW1".to_string(),
            branches: vec![
                BranchSuggestion { branch_id: "E1".to_string(), probability: 0.8 },
                BranchSuggestion { branch_id: "E2".to_string(), probability: 0.4 }, // sums to 1.2
            ],
            max_iterations: Some(5),
        };
        apply_gateway_suggestion(&mut gw_param, &suggestion);

        let total: f64 = gw_param.branches.iter().map(|b| b.probability).sum();
        assert!(
            (total - 1.0).abs() < 0.001,
            "probabilities must renormalize to 1.0; got {total}"
        );
        assert_eq!(gw_param.max_iterations, Some(5), "max_iterations should be applied");
    }

    #[test]
    fn apply_gateway_suggestion_handles_zero_sum_via_uniform_fallback() {
        use super::{BranchSuggestion, GatewaySuggestion};

        let mut gw_param = gw("GW1", 0.5, 0.5); // two branches
        let suggestion = GatewaySuggestion {
            gateway_id: "GW1".to_string(),
            branches: vec![
                BranchSuggestion { branch_id: "E1".to_string(), probability: 0.0 },
                BranchSuggestion { branch_id: "E2".to_string(), probability: 0.0 },
            ],
            max_iterations: None,
        };
        apply_gateway_suggestion(&mut gw_param, &suggestion);

        // Both branches should be uniform 0.5 each
        for branch in &gw_param.branches {
            assert!(
                (branch.probability - 0.5).abs() < 1e-9,
                "all-zero suggestion should fall back to uniform 0.5; got {}",
                branch.probability
            );
        }
    }

    #[test]
    fn apply_gateway_suggestion_clamps_max_iterations_zero_to_one() {
        // The LLM could return max_iterations=0; without clamping, the graph
        // executor would cap-hit on first visit (iter_count_val=1 > 0) and
        // never sample a branch. Clamp protects the executor from bad
        // upstream input.
        use super::{BranchSuggestion, GatewaySuggestion};

        let mut gw_param = gw("GW1", 0.5, 0.5);
        let suggestion = GatewaySuggestion {
            gateway_id: "GW1".to_string(),
            branches: vec![
                BranchSuggestion { branch_id: "E1".to_string(), probability: 0.5 },
                BranchSuggestion { branch_id: "E2".to_string(), probability: 0.5 },
            ],
            max_iterations: Some(0),
        };
        apply_gateway_suggestion(&mut gw_param, &suggestion);
        assert_eq!(
            gw_param.max_iterations,
            Some(1),
            "max_iterations=0 from the LLM must be clamped to 1 to avoid immediate cap-hit"
        );
    }

    // ── Task: gateway-enrichment status visibility (Working/Done/Error) ─────

    /// Happy path: queue a valid response via the test stub and verify the
    /// emitted sequence is `[Working, Done]` with the new GatewayEnrichment
    /// phase. Both events must carry `AgentKind::GatewayAgent`.
    #[tokio::test]
    async fn enrich_gateways_emits_working_then_done_on_success() {
        // Stub LLM with a parseable response that touches GW1.
        let stub_response = r#"{"gateways":[{"gateway_id":"GW1","branches":[{"branch_id":"E1","probability":0.7},{"branch_id":"E2","probability":0.3}],"max_iterations":3}]}"#;
        let llm = FakeLlmClient::new();
        llm.enqueue_chat(stub_response);

        // Use a model with a graph so we don't hit the early-return path.
        let model = graph_equipped_model();
        let input = ParameterSet {
            gateways: vec![gw("GW1", 0.5, 0.5)],
            ..ParameterSet::default()
        };

        let mut events: Vec<super::AgentStatusEvent> = Vec::new();
        let out = enrich_gateways_with_llm(&llm, &model, input.clone(), &mut |e| {
            events.push(e)
        }, std::sync::Arc::new(std::sync::Mutex::new(simulator_domain::ports::llm::TokenUsage::default())))
        .await
        .unwrap();

        // Suggestions applied (probability moved off 0.5/0.5).
        assert!(
            (out.gateways[0].branches[0].probability - 0.7).abs() < 1e-9,
            "patch should have shifted E1 to 0.7"
        );

        // Sequence: Working then Done.
        assert_eq!(events.len(), 2, "expected Working+Done, got {events:?}");
        assert!(matches!(events[0].status, AgentWorkStatus::Working));
        assert!(matches!(events[0].phase, AgentPhase::GatewayEnrichment));
        assert!(matches!(events[0].agent, AgentKind::GatewayAgent));
        assert!(matches!(events[1].status, AgentWorkStatus::Done));
        assert!(matches!(events[1].phase, AgentPhase::GatewayEnrichment));
        assert!(matches!(events[1].agent, AgentKind::GatewayAgent));
    }

    /// Error path: empty queue → FakeLlmClient returns an error immediately.
    /// The function must still return the input ParameterSet unchanged (graceful-degrade contract).
    #[tokio::test]
    async fn enrich_gateways_emits_error_and_returns_input_on_ollama_failure() {
        // Empty queue causes FakeLlmClient to return an error — deterministic failure.
        let llm = FakeLlmClient::new();

        let model = graph_equipped_model();
        let original_gateways = vec![gw("GW1", 0.5, 0.5)];
        let input = ParameterSet {
            gateways: original_gateways.clone(),
            ..ParameterSet::default()
        };

        let mut events: Vec<super::AgentStatusEvent> = Vec::new();
        let out = enrich_gateways_with_llm(&llm, &model, input, &mut |e| events.push(e), std::sync::Arc::new(std::sync::Mutex::new(simulator_domain::ports::llm::TokenUsage::default())))
            .await
            .expect("graceful-degrade contract: errors must not propagate");

        // Input returned unchanged.
        assert_eq!(
            out.gateways, original_gateways,
            "on Ollama failure the gateways must be returned unchanged"
        );

        // Sequence ends with Error (typically [Working, Error]).
        assert!(!events.is_empty(), "must emit at least one status event");
        let last = events.last().unwrap();
        assert!(
            matches!(last.status, AgentWorkStatus::Error),
            "last event must be Error so the spinner clears; got {:?}",
            last.status
        );
        assert!(matches!(last.phase, AgentPhase::GatewayEnrichment));
        assert!(matches!(last.agent, AgentKind::GatewayAgent));
        // The `Working` event must still come first so the indicator had a
        // chance to show progress before flipping to error.
        assert!(matches!(events[0].status, AgentWorkStatus::Working));
    }

    /// Parse-error path: stub LLM with a response the gateway parser
    /// rejects. We must emit Error and return the input unchanged.
    #[tokio::test]
    async fn enrich_gateways_emits_error_on_parse_failure() {
        let llm = FakeLlmClient::new();
        llm.enqueue_chat("this is definitely not json {{{");

        let model = graph_equipped_model();
        let original_gateways = vec![gw("GW1", 0.5, 0.5)];
        let input = ParameterSet {
            gateways: original_gateways.clone(),
            ..ParameterSet::default()
        };

        let mut events: Vec<super::AgentStatusEvent> = Vec::new();
        let out = enrich_gateways_with_llm(&llm, &model, input, &mut |e| events.push(e), std::sync::Arc::new(std::sync::Mutex::new(simulator_domain::ports::llm::TokenUsage::default())))
            .await
            .unwrap();

        assert_eq!(out.gateways, original_gateways);
        let last = events.last().unwrap();
        assert!(matches!(last.status, AgentWorkStatus::Error));
        assert!(matches!(events[0].status, AgentWorkStatus::Working));
    }

    // ── Phase 2 bridge: populate_default_gateways_if_needed ──

    fn graph_with_one_xor() -> simulator_domain::topology::ProcessGraph {
        use simulator_domain::topology::{GraphEdge, GraphNode, NodeKind, ProcessGraph};
        ProcessGraph {
            nodes: vec![
                GraphNode { id: "S".to_string(),  name: "".to_string(),    kind: NodeKind::StartEvent },
                GraphNode { id: "GW".to_string(), name: "review".to_string(), kind: NodeKind::ExclusiveGateway },
                GraphNode { id: "E".to_string(),  name: "".to_string(),    kind: NodeKind::EndEvent },
            ],
            edges: vec![
                GraphEdge { id: "f1".to_string(), source_id: "S".to_string(),  target_id: "GW".to_string(), name: None, condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "f2".to_string(), source_id: "GW".to_string(), target_id: "E".to_string(),  name: Some("Yes".to_string()), condition_expression: None, is_default: false, is_message_flow: false },
                GraphEdge { id: "f3".to_string(), source_id: "GW".to_string(), target_id: "E".to_string(),  name: Some("No".to_string()),  condition_expression: None, is_default: false, is_message_flow: false },
            ],
            start_node_ids: vec!["S".to_string()],
            end_node_ids: vec!["E".to_string()],
        }
    }

    #[test]
    fn populate_default_gateways_fills_when_graph_present_and_gateways_empty() {
        let mut ps = ParameterSet::default();
        let model = ProcessModel { graph: Some(graph_with_one_xor()), ..Default::default() };
        assert!(ps.gateways.is_empty());
        populate_default_gateways_if_needed(&mut ps, &model);
        assert!(!ps.gateways.is_empty(), "synthesis bridge must populate gateways when graph present and ps.gateways empty");
        assert_eq!(ps.gateways[0].gateway_id, "GW");
        assert_eq!(ps.gateways[0].branches.len(), 2);
    }

    #[test]
    fn populate_default_gateways_no_op_when_gateways_already_present() {
        let mut ps = ParameterSet {
            gateways: vec![gw("GW", 0.7, 0.3)],
            ..Default::default()
        };
        let model = ProcessModel { graph: Some(graph_with_one_xor()), ..Default::default() };
        let before = ps.gateways.clone();
        populate_default_gateways_if_needed(&mut ps, &model);
        assert_eq!(ps.gateways, before, "must not overwrite existing gateways (would clobber user/LLM edits)");
    }

    #[test]
    fn populate_default_gateways_no_op_when_graph_absent() {
        let mut ps = ParameterSet::default();
        let model = ProcessModel::default(); // graph = None
        populate_default_gateways_if_needed(&mut ps, &model);
        assert!(ps.gateways.is_empty(), "no graph → no synthesis (md-only models keep empty gateways)");
    }
}
