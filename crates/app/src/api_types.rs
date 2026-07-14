use serde::{Deserialize, Serialize};

use simulator_adapters_learning::{ChromaEventRecord, ChromaPreferenceRecord};
use simulator_domain::learning::LearningEntry;
use simulator_domain::model::{ProcessElement, ProcessModel};

// ─────────────────────────────────────────────────────────────────────────────
// Serialisable mirrors of internal domain types
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessElementDto {
    pub name: String,
    pub element_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum NodeKindDto {
    Task,
    StartEvent,
    EndEvent,
    IntermediateEvent,
    ExclusiveGateway,
    ParallelGateway,
    Unsupported(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GraphNodeDto {
    pub id: String,
    pub name: String,
    pub kind: NodeKindDto,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GraphEdgeDto {
    pub id: String,
    pub source_id: String,
    pub target_id: String,
    pub name: Option<String>,
    pub condition_expression: Option<String>,
    pub is_default: bool,
    /// Mirrors `GraphEdge::is_message_flow`. `#[serde(default)]` so sessions
    /// saved before this field existed deserialize as `false` (plain sequence
    /// flow) rather than failing to load.
    #[serde(default)]
    pub is_message_flow: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProcessGraphDto {
    pub nodes: Vec<GraphNodeDto>,
    pub edges: Vec<GraphEdgeDto>,
    pub start_node_ids: Vec<String>,
    pub end_node_ids: Vec<String>,
}

impl From<simulator_domain::topology::NodeKind> for NodeKindDto {
    fn from(k: simulator_domain::topology::NodeKind) -> Self {
        use simulator_domain::topology::NodeKind as N;
        match k {
            N::Task => NodeKindDto::Task,
            N::StartEvent => NodeKindDto::StartEvent,
            N::EndEvent => NodeKindDto::EndEvent,
            N::IntermediateEvent => NodeKindDto::IntermediateEvent,
            N::ExclusiveGateway => NodeKindDto::ExclusiveGateway,
            N::ParallelGateway => NodeKindDto::ParallelGateway,
            N::Unsupported(s) => NodeKindDto::Unsupported(s),
        }
    }
}

impl From<NodeKindDto> for simulator_domain::topology::NodeKind {
    fn from(d: NodeKindDto) -> Self {
        use simulator_domain::topology::NodeKind as N;
        match d {
            NodeKindDto::Task => N::Task,
            NodeKindDto::StartEvent => N::StartEvent,
            NodeKindDto::EndEvent => N::EndEvent,
            NodeKindDto::IntermediateEvent => N::IntermediateEvent,
            NodeKindDto::ExclusiveGateway => N::ExclusiveGateway,
            NodeKindDto::ParallelGateway => N::ParallelGateway,
            NodeKindDto::Unsupported(s) => N::Unsupported(s),
        }
    }
}

impl From<simulator_domain::topology::GraphNode> for GraphNodeDto {
    fn from(n: simulator_domain::topology::GraphNode) -> Self {
        GraphNodeDto { id: n.id, name: n.name, kind: n.kind.into() }
    }
}

impl From<GraphNodeDto> for simulator_domain::topology::GraphNode {
    fn from(d: GraphNodeDto) -> Self {
        simulator_domain::topology::GraphNode { id: d.id, name: d.name, kind: d.kind.into() }
    }
}

impl From<simulator_domain::topology::GraphEdge> for GraphEdgeDto {
    fn from(e: simulator_domain::topology::GraphEdge) -> Self {
        GraphEdgeDto {
            id: e.id,
            source_id: e.source_id,
            target_id: e.target_id,
            name: e.name,
            condition_expression: e.condition_expression,
            is_default: e.is_default,
            is_message_flow: e.is_message_flow,
        }
    }
}

impl From<GraphEdgeDto> for simulator_domain::topology::GraphEdge {
    fn from(d: GraphEdgeDto) -> Self {
        simulator_domain::topology::GraphEdge {
            id: d.id,
            source_id: d.source_id,
            target_id: d.target_id,
            name: d.name,
            condition_expression: d.condition_expression,
            is_default: d.is_default,
            is_message_flow: d.is_message_flow,
        }
    }
}

impl From<simulator_domain::topology::ProcessGraph> for ProcessGraphDto {
    fn from(g: simulator_domain::topology::ProcessGraph) -> Self {
        ProcessGraphDto {
            nodes: g.nodes.into_iter().map(Into::into).collect(),
            edges: g.edges.into_iter().map(Into::into).collect(),
            start_node_ids: g.start_node_ids,
            end_node_ids: g.end_node_ids,
        }
    }
}

impl From<ProcessGraphDto> for simulator_domain::topology::ProcessGraph {
    fn from(d: ProcessGraphDto) -> Self {
        simulator_domain::topology::ProcessGraph {
            nodes: d.nodes.into_iter().map(Into::into).collect(),
            edges: d.edges.into_iter().map(Into::into).collect(),
            start_node_ids: d.start_node_ids,
            end_node_ids: d.end_node_ids,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessModelDto {
    pub title: String,
    pub overview: String,
    pub participants: Vec<String>,
    pub pools_and_lanes: Vec<String>,
    pub tasks: Vec<ProcessElementDto>,
    pub events: Vec<ProcessElementDto>,
    pub gateways: Vec<ProcessElementDto>,
    pub flows: Vec<String>,
    pub message_flows: Vec<String>,
    pub data_objects: Vec<String>,
    pub process_logic: String,
    pub summary: String,
    pub raw_xml: Option<String>,
    pub changes: Option<String>,
    pub n_runs: usize,
    /// Canonical actor/role names as computed by the backend's `expected_actor_names`.
    /// The frontend uses this list to seed resource rows so actor matching is
    /// always aligned with what the backend prompts and validates against.
    #[serde(default)]
    pub expected_actor_names: Vec<String>,
    #[serde(default)]
    pub graph: Option<ProcessGraphDto>,
}

impl From<ProcessModel> for ProcessModelDto {
    fn from(m: ProcessModel) -> Self {
        let expected_actor_names = simulator_domain::parameter_set::expected_actor_names(&m);
        ProcessModelDto {
            title: m.title,
            overview: m.overview,
            participants: m.participants,
            pools_and_lanes: m.pools_and_lanes,
            tasks: m.tasks.into_iter().map(elem_to_dto).collect(),
            events: m.events.into_iter().map(elem_to_dto).collect(),
            gateways: m.gateways.into_iter().map(elem_to_dto).collect(),
            flows: m.flows,
            message_flows: m.message_flows,
            data_objects: m.data_objects,
            process_logic: m.process_logic,
            summary: m.summary,
            raw_xml: m.raw_xml,
            changes: m.changes,
            n_runs: m.n_runs,
            expected_actor_names,
            graph: m.graph.map(Into::into),
        }
    }
}

impl From<ProcessModelDto> for ProcessModel {
    fn from(d: ProcessModelDto) -> Self {
        ProcessModel {
            title: d.title,
            overview: d.overview,
            participants: d.participants,
            pools_and_lanes: d.pools_and_lanes,
            tasks: d.tasks.into_iter().map(dto_to_elem).collect(),
            events: d.events.into_iter().map(dto_to_elem).collect(),
            gateways: d.gateways.into_iter().map(dto_to_elem).collect(),
            flows: d.flows,
            message_flows: d.message_flows,
            data_objects: d.data_objects,
            process_logic: d.process_logic,
            summary: d.summary,
            raw_xml: d.raw_xml,
            changes: d.changes,
            n_runs: d.n_runs,
            graph: d.graph.map(Into::into),
        }
    }
}

fn elem_to_dto(e: ProcessElement) -> ProcessElementDto {
    ProcessElementDto {
        name: e.name,
        element_type: e.element_type,
    }
}

fn dto_to_elem(d: ProcessElementDto) -> ProcessElement {
    ProcessElement {
        name: d.name,
        element_type: d.element_type,
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// API request types
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct ParamsRequest {
    pub model: ProcessModelDto,
    /// Which simulation engine to use. Defaults to the server's
    /// `PS_SIM_ENGINE` env var (which itself defaults to `Des`).
    /// Unknown values silently fall back to `Des`.
    #[serde(default, deserialize_with = "deserialize_optional_engine_kind")]
    pub engine: Option<simulator_domain::ports::SimulationEngineKind>,
}

#[derive(Debug, Deserialize)]
pub struct SimulateRequestV2 {
    pub model: ProcessModelDto,
    pub parameter_set: simulator_domain::parameter_set::ParameterSet,
    pub runs: Option<usize>,
    /// Which simulation engine to use. Defaults to the server's
    /// `PS_SIM_ENGINE` env var (which itself defaults to `Des`).
    /// Unknown values silently fall back to `Des`.
    #[serde(default, deserialize_with = "deserialize_optional_engine_kind")]
    pub engine: Option<simulator_domain::ports::SimulationEngineKind>,
    /// Per-request override for the agentic gateway decision mode.
    /// Accepts `"think_on"` or `"think_off"` (case-insensitive).
    /// `null` / absent falls back to `PS_AGENTIC_GATEWAY_MODE_DEFAULT` env var.
    /// Unknown values produce HTTP 400 (unlike the env-var path which warns + coerces).
    #[serde(default, deserialize_with = "deserialize_optional_agentic_gateway_mode")]
    pub agentic_gateway_mode: Option<simulator_domain::ports::DecisionMode>,

    // ── Phase 3: per-request feature-flag overrides (spec §7.1 / F3.3) ──────

    /// Phase 3: per-request override for `PS_AGENTIC_REFUSAL_ENABLED`.
    /// `null` / absent falls back to the env var (then to `false`).
    /// Per-request value always wins over env var.
    #[serde(default)]
    pub agentic_refusal_enabled: Option<bool>,
    /// Phase 3: per-request override for `PS_AGENTIC_PACE_ENABLED`.
    /// `null` / absent falls back to the env var (then to `false`).
    #[serde(default)]
    pub agentic_pace_enabled: Option<bool>,
    /// Phase 3: per-request override for `PS_AGENTIC_NARRATION_ENABLED`.
    /// `null` / absent falls back to the env var (then to `false`).
    #[serde(default)]
    pub agentic_narration_enabled: Option<bool>,

    // ── Phase 6: per-request num_ctx / num_predict overrides ────────────────

    /// Phase 6: per-request override for `PS_AGENTIC_NUM_CTX`.
    /// `null` / absent falls back to the env-var-resolved policy default.
    /// Server-side clamp: `[1024, 131072]`. Applies uniformly to Mode A and
    /// Mode B (both share the same Ollama context window).
    #[serde(default)]
    pub agentic_num_ctx: Option<u32>,
    /// Phase 6: per-request override for `PS_AGENTIC_THINK_BUDGET`.
    /// `null` / absent falls back to the env-var-resolved policy default.
    /// **Mode B only** — Mode A's hardcoded `MODE_A_NUM_PREDICT = 256` is
    /// intentionally unaffected by this override. Server-side clamp:
    /// `[64, 32768]`.
    #[serde(default)]
    pub agentic_think_budget: Option<u32>,

    // ── Agentic emergent-variable controls (spec §6.1 / §8.2) ────────────────

    /// Per-request realism strength dial for `QualityOutcome` and
    /// `DurationModulator` decisions. Range [0.0, 1.0]:
    ///   - 0.0 = both effects collapse to identity (no issues, multiplier 1.0).
    ///   - 1.0 = full LLM judgment honored (still subject to engine-side clamps).
    ///
    /// `null` / absent falls back to `PS_AGENTIC_REALISM_STRENGTH` env var
    /// (default 0.5). Only wired to the engine in Phase 5; Phase 1 accepts and
    /// stores the field so the API schema is stable.
    #[serde(default)]
    pub agentic_realism_strength: Option<f64>,

    /// Per-request override for the agentic decision cache. `true` / absent uses
    /// the cached chain (the server default — fast, replays one LLM answer per
    /// bucketed context). `false` selects the uncached chain so every decision
    /// is a real LLM call (slow but exercises genuine per-call behavior). Surfaced
    /// as the "decision cache" checkbox on the settings page; lets operators
    /// toggle the cache without restarting with `PS_AGENTIC_CACHE_DIR=off`.
    #[serde(default)]
    pub agentic_cache_enabled: Option<bool>,
}

fn deserialize_optional_agentic_gateway_mode<'de, D>(
    deserializer: D,
) -> Result<Option<simulator_domain::ports::DecisionMode>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Error;
    use simulator_domain::ports::DecisionMode;
    let raw = Option::<String>::deserialize(deserializer)?;
    match raw {
        None => Ok(None),
        Some(value) => match value.trim().to_ascii_lowercase().as_str() {
            "think_on" => Ok(Some(DecisionMode::ThinkOn)),
            "think_off" => Ok(Some(DecisionMode::ThinkOff)),
            other => Err(D::Error::custom(format!(
                "agentic_gateway_mode must be \"think_on\" or \"think_off\"; got \"{other}\""
            ))),
        },
    }
}

fn deserialize_optional_engine_kind<'de, D>(
    deserializer: D,
) -> Result<Option<simulator_domain::ports::SimulationEngineKind>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Error;
    let raw = Option::<String>::deserialize(deserializer)?;
    match raw {
        Some(value) => {
            let normalized = value.trim().to_ascii_lowercase();
            if normalized == "abs" {
                return Err(D::Error::custom(
                    "unknown engine \"abs\"; agentic engine is now called \"agentic\"",
                ));
            }
            Ok(Some(simulator_domain::ports::SimulationEngineKind::from_str(&value)))
        }
        None => Ok(None),
    }
}

#[derive(Debug, Serialize)]
pub struct ConfigResponse {
    pub model: String,
    pub embedding_model: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct OllamaModelsResponse {
    pub current_model: String,
    pub current_embedding_model: Option<String>,
    pub inference_models: Vec<String>,
    pub embedding_models: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateModelRequest {
    pub model: String,
}

#[derive(Debug, Deserialize)]
pub struct UpdateEmbeddingModelRequest {
    pub model: String,
}

/// Request to change the embedding dimension. The value is clamped server-side
/// to `[MIN_EMBEDDING_DIM, MAX_EMBEDDING_DIM]`.
#[derive(Debug, Deserialize)]
pub struct UpdateEmbeddingDimRequest {
    pub dim: usize,
}

/// Response after an embedding-dimension change. `embedding_dim` is the
/// effective (clamped) value; `learning_store_rebuilt` is true when a Chroma
/// store was present and its collections were dropped + recreated.
/// `native_dim` is the model's true output dimension when it could be probed;
/// `truncating` is true when the effective dim is below native (only valid for
/// Matryoshka models — the UI/log warns).
#[derive(Debug, Serialize)]
pub struct EmbeddingDimResponse {
    pub embedding_dim: usize,
    pub learning_store_rebuilt: bool,
    pub native_dim: Option<usize>,
    pub truncating: bool,
}

/// GET response describing the current embedding dimension and the active
/// model's native (maximum) dimension, so the settings UI can bound its input.
/// `native_dim` is `None` when no model is configured or Ollama is unreachable.
#[derive(Debug, Serialize)]
pub struct EmbeddingDimInfoResponse {
    pub embedding_dim: usize,
    pub native_dim: Option<usize>,
    pub embedding_model: Option<String>,
    pub min_dim: usize,
    pub max_dim: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalyserAgentConfigDto {
    pub name: String,
    pub instructions: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalyserSettingsDto {
    pub parallel_execution: bool,
    pub actor_agent: AnalyserAgentConfigDto,
    pub structure_agent: AnalyserAgentConfigDto,
    pub flow_agent: AnalyserAgentConfigDto,
    pub data_agent: AnalyserAgentConfigDto,
    pub reporter_agent: AnalyserAgentConfigDto,
    pub template_markdown: String,
}

#[derive(Debug, Deserialize)]
pub struct UpdateAnalyserSettingsRequest {
    pub parallel_execution: bool,
    pub actor_agent: AnalyserAgentConfigDto,
    pub structure_agent: AnalyserAgentConfigDto,
    pub flow_agent: AnalyserAgentConfigDto,
    pub data_agent: AnalyserAgentConfigDto,
    pub reporter_agent: AnalyserAgentConfigDto,
    pub template_markdown: String,
}

#[derive(Debug, Deserialize)]
pub struct AnalyserRunRequest {
    pub filename: String,
    pub content: String,
}

#[derive(Debug, Serialize)]
pub struct AnalyserRunResponse {
    pub detected_format: String,
    pub format_name: String,
    pub markdown: String,
    pub model: ProcessModelDto,
    /// Token-counting (cost estimation): total input/output tokens spent across
    /// the analyser's LLM agent stages. The frontend stashes these to show on
    /// the results page. Both 0 when Ollama was unavailable.
    pub input_tokens: u64,
    pub output_tokens: u64,
}

// ─────────────────────────────────────────────────────────────────────────────
// Learning / correction API types
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct RecordCorrectionRequest {
    pub process_title: String,
    /// Internal field key, e.g. "task:order-pizza:dist"
    pub field_key: String,
    /// Human-readable label shown to the AI
    pub field_label: String,
    pub ai_value: String,
    pub user_value: String,
    pub entity_type: String,
    pub entity_name: String,
    pub field_kind: String,
    /// UUID v4 idempotency key (prevents duplicate corrections)
    #[serde(default)]
    pub idempotency_key: String,
    /// Ollama model name that generated the AI value
    #[serde(default)]
    pub model_name: String,
}

#[derive(Debug, Serialize)]
pub struct RecordCorrectionResponse {
    pub reasoning: String,
    /// Whether this correction was a duplicate (already recorded)
    pub duplicate: bool,
}

#[derive(Debug, Serialize)]
pub struct ChromaStatusResponse {
    pub chroma_url: String,
    pub tenant: String,
    pub database: String,
    pub embedding_model: Option<String>,
    pub embedding_native_dim: Option<usize>,
    pub embedding_target_dim: usize,
    pub events_collection: Option<String>,
    pub preferences_collection: Option<String>,
    pub heartbeat_ok: bool,
    pub embedding_probe_ok: bool,
    pub diagnostics_probe_ok: bool,
    pub collections_ready: bool,
    pub failed_embeddings_since_start: u64,
    /// Number of times a cached collection handle has been reopened at runtime
    /// because the underlying collection was dropped externally. Non-zero
    /// indicates an admin/ops action touched Chroma directly.
    pub collection_reopens_since_start: u64,
    pub notes: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct OllamaUrlStatusDto {
    pub url: String,
    /// "default" | "mode_a" | "mode_b"
    pub role: String,
    pub reachable: bool,
    pub version: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct OllamaStatusResponse {
    /// True iff every configured URL responded 2xx.
    pub overall_reachable: bool,
    /// True iff at least one configured URL responded 2xx. Drives the
    /// amber-vs-red distinction in the header pill.
    pub any_reachable: bool,
    pub urls: Vec<OllamaUrlStatusDto>,
    pub notes: Vec<String>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Database inspection DTOs
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Serialize)]
pub struct PreferenceRowDto {
    pub match_key: String,
    pub process_title: String,
    pub entity_type: String,
    pub entity_name: String,
    pub field_kind: String,
    pub preferred_value: String,
    pub correction_count: u32,
    pub retrieval_count: u64,
    pub avg_confidence: f64,
    pub variance_score: f64,
    pub scope: String,
    pub scope_confidence: f64,
    pub source_process_titles: Vec<String>,
    pub last_seen_at: String,
}

impl From<ChromaPreferenceRecord> for PreferenceRowDto {
    fn from(r: ChromaPreferenceRecord) -> Self {
        PreferenceRowDto {
            match_key: r.match_key,
            process_title: r.process_title,
            entity_type: r.entity_type,
            entity_name: r.entity_name,
            field_kind: r.field_kind,
            preferred_value: r.preferred_value,
            correction_count: r.correction_count,
            retrieval_count: r.retrieval_count,
            avg_confidence: r.avg_confidence,
            variance_score: r.variance_score,
            scope: r.scope.as_str().to_string(),
            scope_confidence: r.scope_confidence,
            source_process_titles: r.source_process_titles,
            last_seen_at: r.last_seen_at,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct EventRowDto {
    pub event_id: String,
    pub process_title: String,
    pub field_key: String,
    pub field_label: String,
    pub entity_type: String,
    pub entity_name: String,
    pub field_kind: String,
    pub match_key: String,
    pub ai_value: String,
    pub user_value: String,
    pub change_kind: String,
    pub change_magnitude: f64,
    pub model_name: String,
    pub confidence: f64,
    pub timestamp: String,
    pub idempotency_key: String,
    pub reasoning: String,
}

impl From<ChromaEventRecord> for EventRowDto {
    fn from(r: ChromaEventRecord) -> Self {
        EventRowDto {
            event_id: r.event_id,
            process_title: r.process_title,
            field_key: r.field_key,
            field_label: r.field_label,
            entity_type: r.entity_type,
            entity_name: r.entity_name,
            field_kind: r.field_kind,
            match_key: r.match_key,
            ai_value: r.ai_value,
            user_value: r.user_value,
            change_kind: r.change_kind,
            change_magnitude: r.change_magnitude,
            model_name: r.model_name,
            confidence: r.confidence,
            timestamp: r.timestamp,
            idempotency_key: r.idempotency_key,
            reasoning: r.reasoning,
        }
    }
}

impl From<LearningEntry> for EventRowDto {
    fn from(e: LearningEntry) -> Self {
        let confidence = e.effective_confidence();
        EventRowDto {
            // LearningEntry uses idempotency_key as the stable event identifier.
            event_id: e.idempotency_key.clone(),
            process_title: e.process_title,
            field_key: e.field_key,
            field_label: e.field_label,
            entity_type: e.entity_type,
            entity_name: e.entity_name,
            field_kind: e.field_kind,
            match_key: e.match_key,
            ai_value: e.ai_value,
            user_value: e.user_value,
            change_kind: e.change_kind,
            change_magnitude: e.change_magnitude,
            model_name: e.model_name,
            confidence,
            timestamp: e.timestamp,
            idempotency_key: e.idempotency_key,
            reasoning: e.reasoning,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct PreferencesListResponse {
    pub count: usize,
    pub rows: Vec<PreferenceRowDto>,
}

#[derive(Debug, Serialize)]
pub struct EventsListResponse {
    pub count: usize,
    pub rows: Vec<EventRowDto>,
}

#[derive(Debug, Serialize)]
pub struct ClearChromaResponse {
    pub events_deleted: u64,
    pub preferences_deleted: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use simulator_domain::model::{ProcessElement, ProcessModel};

    fn make_element(name: &str, element_type: &str) -> ProcessElement {
        ProcessElement { name: name.to_string(), element_type: element_type.to_string() }
    }

    fn make_model() -> ProcessModel {
        ProcessModel {
            title: "Pizza Ordering".to_string(),
            overview: "A pizza ordering process.".to_string(),
            participants: vec!["Customer".to_string(), "Kitchen".to_string()],
            pools_and_lanes: vec!["Delivery Driver".to_string()],
            tasks: vec![make_element("Place Order", "task"), make_element("Deliver Pizza", "task")],
            events: vec![make_element("Start", "startEvent")],
            gateways: vec![make_element("In Stock?", "exclusiveGateway")],
            flows: vec!["Start → Place Order".to_string()],
            message_flows: vec!["Kitchen → Customer".to_string()],
            data_objects: vec!["Order Form".to_string()],
            process_logic: "1. Customer places order.".to_string(),
            summary: "Pizza ordering summary.".to_string(),
            raw_xml: Some("<xml/>".to_string()),
            changes: None,
            n_runs: 3,
            graph: None,
        }
    }

    #[test]
    fn process_model_to_dto_preserves_fields() {
        let model = make_model();
        let dto: ProcessModelDto = model.clone().into();

        assert_eq!(dto.title, "Pizza Ordering");
        assert_eq!(dto.overview, "A pizza ordering process.");
        assert_eq!(dto.participants, vec!["Customer", "Kitchen"]);
        assert_eq!(dto.pools_and_lanes, vec!["Delivery Driver"]);
        assert_eq!(dto.tasks.len(), 2);
        assert_eq!(dto.tasks[0].name, "Place Order");
        assert_eq!(dto.tasks[0].element_type, "task");
        assert_eq!(dto.events.len(), 1);
        assert_eq!(dto.gateways.len(), 1);
        assert_eq!(dto.flows, vec!["Start → Place Order"]);
        assert_eq!(dto.message_flows, vec!["Kitchen → Customer"]);
        assert_eq!(dto.data_objects, vec!["Order Form"]);
        assert_eq!(dto.process_logic, "1. Customer places order.");
        assert_eq!(dto.summary, "Pizza ordering summary.");
        assert_eq!(dto.raw_xml, Some("<xml/>".to_string()));
        assert_eq!(dto.changes, None);
        assert_eq!(dto.n_runs, 3);
    }

    #[test]
    fn process_model_to_dto_populates_expected_actor_names() {
        let model = make_model();
        let dto: ProcessModelDto = model.into();
        // participants + pools_and_lanes, deduped
        assert!(dto.expected_actor_names.contains(&"Customer".to_string()));
        assert!(dto.expected_actor_names.contains(&"Kitchen".to_string()));
        assert!(dto.expected_actor_names.contains(&"Delivery Driver".to_string()));
        assert_eq!(dto.expected_actor_names.len(), 3);
    }

    #[test]
    fn dto_to_process_model_round_trips() {
        let model = make_model();
        let dto: ProcessModelDto = model.clone().into();
        let back: ProcessModel = dto.into();

        assert_eq!(back.title, model.title);
        assert_eq!(back.participants, model.participants);
        assert_eq!(back.tasks.len(), model.tasks.len());
        assert_eq!(back.tasks[1].name, "Deliver Pizza");
        assert_eq!(back.n_runs, model.n_runs);
    }

    #[test]
    fn dto_expected_actor_names_deduplicates() {
        let model = ProcessModel {
            participants: vec!["Customer".to_string(), "Customer".to_string()],
            pools_and_lanes: vec!["customer".to_string()], // normalized duplicate
            ..Default::default()
        };
        let dto: ProcessModelDto = model.into();
        // All three normalize to "customer" — only first original kept
        assert_eq!(dto.expected_actor_names.len(), 1);
    }

    #[test]
    fn dto_round_trips_graph() {
        use simulator_domain::topology::{ProcessGraph, GraphNode, GraphEdge, NodeKind};
        let mut model = make_model();
        model.graph = Some(ProcessGraph {
            nodes: vec![
                GraphNode {
                    id: "T1".to_string(),
                    name: "Task 1".to_string(),
                    kind: NodeKind::Task,
                },
                GraphNode {
                    id: "GW".to_string(),
                    name: "Decide".to_string(),
                    kind: NodeKind::ExclusiveGateway,
                },
            ],
            edges: vec![GraphEdge {
                id: "F1".to_string(),
                source_id: "T1".to_string(),
                target_id: "GW".to_string(),
                name: Some("ok".to_string()),
                condition_expression: None,
                is_default: true,
                is_message_flow: false,
            }],
            start_node_ids: vec!["T1".to_string()],
            end_node_ids: vec![],
        });

        let dto: ProcessModelDto = model.clone().into();
        let back: ProcessModel = dto.into();

        assert_eq!(back.graph, model.graph, "graph round-trips through DTO");
    }

    #[test]
    fn dto_graph_field_serializes_to_json_with_default_none() {
        let model = make_model(); // graph = None by default in make_model
        let dto: ProcessModelDto = model.into();
        let json = serde_json::to_string(&dto).expect("serializes");
        // Either the field is absent or is `"graph":null` — both acceptable so long as
        // deserialization round-trips. We assert the deserialized form has graph=None.
        let back: ProcessModelDto = serde_json::from_str(&json).expect("deserializes");
        assert!(back.graph.is_none());
    }

    #[test]
    fn node_kind_dto_unit_variant_roundtrip() {
        let v = NodeKindDto::ExclusiveGateway;
        let s = serde_json::to_string(&v).unwrap();
        assert_eq!(s, r#"{"kind":"exclusive_gateway"}"#);
        let back: NodeKindDto = serde_json::from_str(&s).unwrap();
        assert_eq!(back, v);
    }

    #[test]
    fn node_kind_dto_unsupported_roundtrip() {
        let v = NodeKindDto::Unsupported("eventBasedGateway".to_string());
        let s = serde_json::to_string(&v).unwrap();
        assert_eq!(s, r#"{"kind":"unsupported","value":"eventBasedGateway"}"#);
        let back: NodeKindDto = serde_json::from_str(&s).unwrap();
        assert_eq!(back, v);
    }

    fn simulate_request_json(engine: Option<serde_json::Value>) -> serde_json::Value {
        let mut value = serde_json::json!({
            "model": {
                "title": "Test",
                "overview": "",
                "participants": [],
                "pools_and_lanes": [],
                "tasks": [],
                "events": [],
                "gateways": [],
                "flows": [],
                "message_flows": [],
                "data_objects": [],
                "process_logic": "",
                "summary": "",
                "raw_xml": null,
                "changes": null,
                "n_runs": 1
            },
            "parameter_set": {
                "actors": [],
                "tasks": []
            },
            "runs": 1
        });
        if let Some(engine) = engine {
            value["engine"] = engine;
        }
        value
    }

    #[test]
    fn simulate_request_engine_deserializes_known_value() {
        let req: SimulateRequestV2 =
            serde_json::from_value(simulate_request_json(Some(serde_json::json!("agentic"))))
                .unwrap();
        assert_eq!(req.engine, Some(simulator_domain::ports::SimulationEngineKind::Agentic));
    }

    #[test]
    fn simulate_request_engine_unknown_string_falls_back_to_des() {
        let req: SimulateRequestV2 =
            serde_json::from_value(simulate_request_json(Some(serde_json::json!("nonsense"))))
                .unwrap();
        assert_eq!(req.engine, Some(simulator_domain::ports::SimulationEngineKind::Des));
    }

    #[test]
    fn simulate_request_engine_absent_or_null_uses_server_default_later() {
        let absent: SimulateRequestV2 =
            serde_json::from_value(simulate_request_json(None)).unwrap();
        assert_eq!(absent.engine, None);

        let null: SimulateRequestV2 =
            serde_json::from_value(simulate_request_json(Some(serde_json::Value::Null)))
                .unwrap();
        assert_eq!(null.engine, None);
    }

    #[test]
    fn simulate_request_accepts_think_on() {
        let req: SimulateRequestV2 =
            serde_json::from_value(serde_json::json!({
                "model": {
                    "title": "Test", "overview": "", "participants": [],
                    "pools_and_lanes": [], "tasks": [], "events": [], "gateways": [],
                    "flows": [], "message_flows": [], "data_objects": [],
                    "process_logic": "", "summary": "", "raw_xml": null, "changes": null,
                    "n_runs": 1
                },
                "parameter_set": {"actors": [], "tasks": []},
                "agentic_gateway_mode": "think_on"
            }))
            .expect("valid");
        assert_eq!(
            req.agentic_gateway_mode,
            Some(simulator_domain::ports::DecisionMode::ThinkOn)
        );
    }

    #[test]
    fn simulate_request_accepts_omitted_agentic_gateway_mode() {
        let req: SimulateRequestV2 =
            serde_json::from_value(simulate_request_json(None)).expect("valid");
        assert_eq!(req.agentic_gateway_mode, None);
    }

    /// P3.0: the three Phase 3 boolean overrides must be `None` when absent from
    /// the request JSON (backward-compatible default). They must not require presence.
    #[test]
    fn simulate_request_three_bool_fields_optional_in_json() {
        // Use the existing helper which does NOT include the three new fields.
        let req: SimulateRequestV2 =
            serde_json::from_value(simulate_request_json(None)).expect("valid");
        assert_eq!(
            req.agentic_refusal_enabled, None,
            "agentic_refusal_enabled must be None when absent"
        );
        assert_eq!(
            req.agentic_pace_enabled, None,
            "agentic_pace_enabled must be None when absent"
        );
        assert_eq!(
            req.agentic_narration_enabled, None,
            "agentic_narration_enabled must be None when absent"
        );
    }

    /// The decision-cache toggle must be `None` when absent (so the handler's
    /// `unwrap_or(true)` keeps the cached chain) and must round-trip `false`
    /// when the settings page sends an explicit opt-out.
    #[test]
    fn simulate_request_agentic_cache_enabled_optional_and_roundtrips() {
        let omitted: SimulateRequestV2 =
            serde_json::from_value(simulate_request_json(None)).expect("valid");
        assert_eq!(
            omitted.agentic_cache_enabled, None,
            "agentic_cache_enabled must be None when absent"
        );

        let mut json = simulate_request_json(None);
        json.as_object_mut()
            .unwrap()
            .insert("agentic_cache_enabled".into(), serde_json::json!(false));
        let opted_out: SimulateRequestV2 = serde_json::from_value(json).expect("valid");
        assert_eq!(opted_out.agentic_cache_enabled, Some(false));
    }

    #[test]
    fn simulate_request_rejects_unknown_agentic_gateway_mode() {
        let err = serde_json::from_value::<SimulateRequestV2>(serde_json::json!({
            "model": {
                "title": "Test", "overview": "", "participants": [],
                "pools_and_lanes": [], "tasks": [], "events": [], "gateways": [],
                "flows": [], "message_flows": [], "data_objects": [],
                "process_logic": "", "summary": "", "raw_xml": null, "changes": null,
                "n_runs": 1
            },
            "parameter_set": {"actors": [], "tasks": []},
            "agentic_gateway_mode": "bananas"
        }))
        .expect_err("invalid mode should fail");
        let msg = err.to_string();
        assert!(msg.contains("agentic_gateway_mode must be"), "msg: {msg}");
        assert!(msg.contains("bananas"), "msg: {msg}");
    }
}
