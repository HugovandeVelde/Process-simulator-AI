use std::convert::Infallible;
use std::sync::{Arc, OnceLock};

use arc_swap::ArcSwap;
use axum::{
    extract::{DefaultBodyLimit, Multipart, Path, State},
    http::{
        header::{CACHE_CONTROL, HOST, ORIGIN, PRAGMA},
        HeaderMap, HeaderValue, StatusCode,
    },
    middleware,
    response::{
        sse::{Event, KeepAlive, Sse},
        Html, Json, Response,
    },
    routing::{get, post},
    Router,
};
use futures_util::StreamExt;
use tokio::sync::{mpsc, Mutex};
use tokio_stream::wrappers::ReceiverStream;
use tower_http::services::ServeDir;

use crate::api_types::{
    AnalyserRunRequest, AnalyserRunResponse, AnalyserSettingsDto, ChromaStatusResponse,
    ClearChromaResponse, ConfigResponse, EventRowDto, EventsListResponse, OllamaModelsResponse,
    OllamaStatusResponse, OllamaUrlStatusDto, ParamsRequest, PreferenceRowDto,
    PreferencesListResponse, ProcessModelDto, RecordCorrectionRequest, RecordCorrectionResponse,
    EmbeddingDimInfoResponse, EmbeddingDimResponse, SimulateRequestV2,
    UpdateAnalyserSettingsRequest, UpdateEmbeddingDimRequest, UpdateEmbeddingModelRequest,
    UpdateModelRequest,
};
use simulator_adapters_learning::{SetupOutcome, VARIANCE_ANNOTATION_THRESHOLD, probe_chroma_heartbeat};
use simulator_domain::learning::{PreferenceScope, Preference, rebuild_preference_record};
use simulator_domain::ports::learning::LearningStore;
use crate::config::{Config, MAX_EMBEDDING_DIM, MIN_EMBEDDING_DIM};
use simulator_adapters_llm::{probe_ollama_health, LlmConfigSnapshot, LlmConfigSource, OllamaClient};
use simulator_domain::learning_helpers::{
    build_match_key, change_magnitude, classify_change, compute_confidence, normalize_entity_name,
};
use simulator_domain::learning::LearningEntry;
use simulator_engines::AgenticEngine;
use simulator_domain::sim_io::SimulationOutput;
use simulator_engines::DesEngine;
use simulator_domain::ports::{ProgressCallback, SimulationEngine, SimulationEngineKind};
use simulator_domain::ports::llm::LlmClient;


// ─────────────────────────────────────────────────────────────────────────────
// LlmConfigSource adapter over Arc<ArcSwap<Config>>
// ─────────────────────────────────────────────────────────────────────────────

/// Adapts the app's Arc<ArcSwap<Config>> into the LlmConfigSource trait the
/// Ollama adapter consumes. snapshot() is synchronous — ArcSwap's lock-free
/// load is what enables this. RwLock would have required .await here, which
/// breaks the adapter's sync trait signature.
struct AppLlmConfigSource(Arc<ArcSwap<Config>>);

impl LlmConfigSource for AppLlmConfigSource {
    fn snapshot(&self) -> LlmConfigSnapshot {
        let cfg = self.0.load();
        LlmConfigSnapshot {
            url: cfg.ollama_url.clone(),
            model: cfg.model.clone(),
            embedding_model: cfg.embedding_model.clone(),
            embedding_dim: cfg.embedding_dim,
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Shared state
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<ArcSwap<Config>>,
    pub llm: Arc<dyn LlmClient>,
    pub last_simulation: Arc<Mutex<Option<SimulationOutput>>>,
    pub learning: Option<Arc<dyn LearningStore>>,
    pub setup_outcome: Arc<SetupOutcome>,
    /// Phase G: inner LLM decision chain (without FallbackDecisionPolicy wrapper).
    /// The fallback wrapper is built per-request in handle_stream_simulate_v2
    /// via `build_fallback_for_request`, which threads in the SelectionPolicy
    /// from the ParameterSet at request time.
    pub inner_decision_policy: Arc<dyn simulator_domain::ports::DecisionPolicy>,
    /// Raw Ollama decision chain without the caching layer. Selected per-request
    /// when `agentic_cache_enabled` is false so every decision is a real LLM
    /// call (the settings-page "decision cache" toggle). Equals
    /// `inner_decision_policy` when the cache is disabled server-side.
    pub uncached_decision_policy: Arc<dyn simulator_domain::ports::DecisionPolicy>,
    /// Registry of cancel tokens for in-flight simulations, keyed by a
    /// per-request `cancel_id`. The simulate handler inserts an entry before it
    /// starts work and removes it (via `CancelGuard`) on every exit path; the
    /// `POST /api/cancel/:id` endpoint looks the token up and flips it. A plain
    /// `std::sync::Mutex` is sufficient — every critical section is a single
    /// map op (insert / get+clone / remove) with no `.await` held across the
    /// lock, so it never blocks the async runtime.
    pub cancel_registry: CancelRegistry,
}

/// Process-wide map of in-flight simulation `cancel_id` → cancellation flag.
pub type CancelRegistry =
    Arc<std::sync::Mutex<std::collections::HashMap<String, simulator_domain::ports::CancelToken>>>;

/// RAII guard that removes a `cancel_id` from the registry when dropped — on
/// normal completion, error, or panic of the simulation task. Without this the
/// registry would leak a dead token per simulation over a long-lived server.
struct CancelGuard {
    id: String,
    registry: CancelRegistry,
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = self.registry.lock() {
            map.remove(&self.id);
        }
    }
}

/// Maximum preference records injected into a single generation prompt.
/// Previously lived in `learning.rs` alongside the JSON store; folded here
/// during the Phase 6 cutover since the web layer is the only consumer.
const MAX_PROMPT_LEARNINGS: usize = 10;

/// Maximum runs requested per single LLM call when batching.
const UI_RUN_DISPLAY_LIMIT: usize = 50;

fn debug_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let raw = std::env::var("PS_DEBUG").unwrap_or_default();
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on" | "debug"
        )
    })
}

fn debug_log(scope: &str, message: &str) {
    if debug_enabled() {
        eprintln!("[ps-debug:{scope}] {message}");
    }
}

fn sanitize_sse_data(data: impl AsRef<str>) -> String {
    data.as_ref().replace('\r', "")
}

fn sse_data_event(data: impl AsRef<str>) -> Event {
    Event::default().data(sanitize_sse_data(data))
}

fn sse_named_event(name: &str, data: impl AsRef<str>) -> Event {
    Event::default().event(name).data(sanitize_sse_data(data))
}

async fn list_categorized_models_for_state(
    state: &AppState,
) -> anyhow::Result<simulator_domain::ports::llm::CategorizedModels> {
    state.llm.list_models().await
}

/// Resolve which simulation engine to use.
///
/// Priority: per-request field → `PS_SIM_ENGINE` env-var default → `Des`.
/// This helper is called from both `handle_stream_params_v2` (for engine-aware
/// param gen) and `handle_stream_simulate_v2` (for simulation routing) so both
/// handlers use identical resolution logic.
fn resolve_engine_kind(
    request_engine: Option<SimulationEngineKind>,
    config: &Config,
) -> SimulationEngineKind {
    request_engine.unwrap_or(config.sim_engine)
}

// ─────────────────────────────────────────────────────────────────────────────
// Server startup
// ─────────────────────────────────────────────────────────────────────────────

pub async fn run_server(
    config: Config,
    port: u16,
    learning: Option<Arc<dyn LearningStore>>,
    inner_decision_policy: Arc<dyn simulator_domain::ports::DecisionPolicy>,
    uncached_decision_policy: Arc<dyn simulator_domain::ports::DecisionPolicy>,
    setup_outcome: SetupOutcome,
) -> anyhow::Result<()> {
    println!(
        "  Debug: {}  (set PS_DEBUG=1 to enable backend debug logs)",
        if debug_enabled() {
            "enabled"
        } else {
            "disabled"
        }
    );
    debug_log(
        "web",
        &format!(
            "Starting server on port {port} with model '{}' and Ollama '{}'",
            config.model, config.ollama_url
        ),
    );
    let config_arc: Arc<ArcSwap<Config>> = Arc::new(ArcSwap::from_pointee(config));
    let llm_config_source: Arc<dyn LlmConfigSource> =
        Arc::new(AppLlmConfigSource(config_arc.clone()));
    let llm: Arc<dyn LlmClient> = Arc::new(OllamaClient::new(llm_config_source));

    let state = AppState {
        config: config_arc,
        llm,
        last_simulation: Arc::new(Mutex::new(None)),
        learning,
        setup_outcome: Arc::new(setup_outcome),
        inner_decision_policy,
        uncached_decision_policy,
        cancel_registry: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
    };

    let app = build_router(state);

    let addr = format!("0.0.0.0:{port}");
    println!("  Serving at  http://localhost:{port}");
    println!("  Press Ctrl+C to stop.\n");
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

pub fn build_router(state: AppState) -> Router {
    // Axum's default request-body cap is 2 MiB. `/api/upload` and
    // `/api/stream/analyser` both accept full file contents (BPMN XML,
    // markdown, JSON, YAML); 2 MiB is too small for many real diagrams and
    // produces an opaque HTTP 413 with no actionable hint in the UI. 32 MiB is
    // comfortably larger than any realistic process model. Scoped per-route
    // (rather than as a router-wide .layer) so unrelated endpoints — config
    // GETs, model lookups, status pings — keep the default tighter cap and
    // the DoS surface stays minimal.
    let upload_body_limit = DefaultBodyLimit::max(32 * 1024 * 1024);
    Router::new()
        .route("/", get(serve_index))
        .route("/settings", get(serve_settings))
        .nest_service("/static", ServeDir::new("static"))
        .route("/api/config", get(handle_config))
        .route("/api/config/model", post(handle_update_model))
        .route("/api/config/embedding-model", post(handle_update_embedding_model))
        .route(
            "/api/config/embedding-dim",
            get(handle_get_embedding_dim).post(handle_update_embedding_dim),
        )
        .route("/api/analyser/settings", get(handle_get_analyser_settings))
        .route("/api/analyser/settings", post(handle_update_analyser_settings))
        .route("/api/analyser/settings/reset", post(handle_reset_analyser_settings))
        .route("/api/ollama/models", get(handle_ollama_models))
        .route("/api/upload", post(handle_upload).layer(upload_body_limit.clone()))
        .route("/api/stream/analyser", post(handle_stream_analyser).layer(upload_body_limit))
        .route("/api/stream/params/v2", post(handle_stream_params_v2))
        .route("/api/stream/simulate/v2", post(handle_stream_simulate_v2))
        .route("/api/cancel/{cancel_id}", post(handle_cancel_simulation))
        .route("/api/corrections", post(handle_record_correction))
        .route("/api/chroma/status", get(handle_chroma_status))
        .route("/api/ollama/status", get(handle_ollama_status))
        .route("/api/chroma/clear", post(handle_clear_chroma))
        .route("/api/learnings/preferences", get(handle_list_preferences))
        .route("/api/learnings/events", get(handle_list_events))
        .route("/database", get(serve_database))
        .route("/api/export/runs", get(handle_export_runs))
        .layer(middleware::map_response(set_no_cache_headers))
        // No CORS layer: frontend and backend share origin, so cross-origin
        // access serves no legitimate purpose. CorsLayer::permissive() used to
        // sit here but violated the project's "never *" rule (see CLAUDE.md)
        // and gave browser-originated attackers room to read responses from
        // read-only endpoints. Destructive endpoints are guarded separately
        // by a per-handler same-origin check — see `is_same_origin` + its use
        // in `handle_clear_chroma`.
        .with_state(state)
}

// ─────────────────────────────────────────────────────────────────────────────
// GET /
// ─────────────────────────────────────────────────────────────────────────────

async fn serve_index() -> Html<&'static str> {
    Html(include_str!("../../../static/index.html"))
}

async fn serve_settings() -> Html<&'static str> {
    Html(include_str!("../../../static/settings.html"))
}

async fn serve_database() -> Html<&'static str> {
    Html(include_str!("../../../static/database.html"))
}

async fn set_no_cache_headers(mut response: Response) -> Response {
    response.headers_mut().insert(
        CACHE_CONTROL,
        HeaderValue::from_static("no-store, no-cache, must-revalidate, max-age=0"),
    );
    response
        .headers_mut()
        .insert(PRAGMA, HeaderValue::from_static("no-cache"));
    response
}

// ─────────────────────────────────────────────────────────────────────────────
// GET /api/config
// ─────────────────────────────────────────────────────────────────────────────

async fn handle_config(State(state): State<AppState>) -> Json<ConfigResponse> {
    let config = active_config_snapshot(&state.config).await;
    Json(ConfigResponse {
        model: config.model,
        embedding_model: config.embedding_model,
    })
}

async fn handle_ollama_models(
    State(state): State<AppState>,
) -> Result<Json<OllamaModelsResponse>, (StatusCode, String)> {
    let config = active_config_snapshot(&state.config).await;
    let categorized = list_categorized_models_for_state(&state)
        .await
        .map_err(internal_error)?;
    Ok(Json(OllamaModelsResponse {
        current_model: config.model,
        current_embedding_model: config.embedding_model,
        inference_models: categorized.inference,
        embedding_models: categorized.embedding,
    }))
}

async fn handle_get_analyser_settings() -> Result<Json<AnalyserSettingsDto>, (StatusCode, String)> {
    crate::analyser::routes::load_settings_dto()
        .map(Json)
        .map_err(internal_error)
}

async fn handle_update_analyser_settings(
    Json(req): Json<UpdateAnalyserSettingsRequest>,
) -> Result<Json<AnalyserSettingsDto>, (StatusCode, String)> {
    crate::analyser::routes::save_settings_dto(&req)
        .map(Json)
        .map_err(internal_error)
}

async fn handle_reset_analyser_settings() -> Result<Json<AnalyserSettingsDto>, (StatusCode, String)>
{
    crate::analyser::routes::reset_settings_dto()
        .map(Json)
        .map_err(internal_error)
}

async fn handle_update_model(
    State(state): State<AppState>,
    Json(req): Json<UpdateModelRequest>,
) -> Result<Json<ConfigResponse>, (StatusCode, String)> {
    let requested = req.model.trim();
    if requested.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "Model name cannot be empty.".to_string(),
        ));
    }

    let categorized = list_categorized_models_for_state(&state)
        .await
        .map_err(internal_error)?;

    if !model_is_installed(&categorized.inference, requested) {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("Model '{requested}' is not an installed inference model."),
        ));
    }

    {
        let current = state.config.load_full();
        let mut new_config = (*current).clone();
        new_config.model = requested.to_string();
        state.config.store(Arc::new(new_config));
    }

    Ok(Json(ConfigResponse {
        model: requested.to_string(),
        embedding_model: state.config.load().embedding_model.clone(),
    }))
}

async fn handle_update_embedding_model(
    State(state): State<AppState>,
    Json(req): Json<UpdateEmbeddingModelRequest>,
) -> Result<Json<ConfigResponse>, (StatusCode, String)> {
    let requested = req.model.trim();

    if requested.is_empty() {
        let current = state.config.load_full();
        let mut new_config = (*current).clone();
        new_config.embedding_model = None;
        state.config.store(Arc::new(new_config.clone()));
        return Ok(Json(ConfigResponse {
            model: new_config.model,
            embedding_model: None,
        }));
    }

    let categorized = list_categorized_models_for_state(&state)
        .await
        .map_err(internal_error)?;

    if !model_is_installed(&categorized.embedding, requested) {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("Model '{requested}' is not an installed embedding model."),
        ));
    }

    {
        let current = state.config.load_full();
        let mut new_config = (*current).clone();
        new_config.embedding_model = Some(requested.to_string());
        state.config.store(Arc::new(new_config));
    }

    Ok(Json(ConfigResponse {
        model: state.config.load().model.clone(),
        embedding_model: Some(requested.to_string()),
    }))
}

/// How long the settings page is willing to wait for a native-dimension probe.
/// Kept short so opening settings never stalls: on a VRAM-constrained host the
/// probe can trigger a model load/swap that takes many seconds, and we'd rather
/// degrade to "native unknown" than hang the page.
const NATIVE_DIM_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(4);

/// Probe the active embedding model's native (untruncated) dimension.
/// Returns `None` when no embedding model is configured, Ollama is unreachable,
/// or the probe exceeds `NATIVE_DIM_PROBE_TIMEOUT` — callers degrade gracefully
/// rather than failing or blocking.
async fn probe_active_native_dim(state: &AppState) -> Option<usize> {
    let cfg = state.config.load();
    let model = cfg.embedding_model.clone()?;
    let probe = simulator_adapters_llm::probe_native_dim(&cfg.ollama_url, &model);
    match tokio::time::timeout(NATIVE_DIM_PROBE_TIMEOUT, probe).await {
        Ok(Ok(dim)) => Some(dim),
        Ok(Err(e)) => {
            debug_log("learning", &format!("native-dim probe failed for '{model}': {e}"));
            None
        }
        Err(_) => {
            debug_log(
                "learning",
                &format!("native-dim probe for '{model}' timed out after {NATIVE_DIM_PROBE_TIMEOUT:?}"),
            );
            None
        }
    }
}

/// GET /api/config/embedding-dim
///
/// Report the current embedding dimension plus the active model's native
/// (maximum) dimension, so the settings UI can bound its numeric input and warn
/// about sub-native truncation. `native_dim` is null when no model is set or
/// Ollama is down.
async fn handle_get_embedding_dim(
    State(state): State<AppState>,
) -> Json<EmbeddingDimInfoResponse> {
    let cfg = state.config.load_full();
    let native_dim = probe_active_native_dim(&state).await;
    Json(EmbeddingDimInfoResponse {
        embedding_dim: cfg.embedding_dim,
        native_dim,
        embedding_model: cfg.embedding_model.clone(),
        min_dim: MIN_EMBEDDING_DIM,
        max_dim: MAX_EMBEDDING_DIM,
    })
}

/// POST /api/config/embedding-dim
///
/// Change the embedding dimension at runtime. Because a ChromaDB collection's
/// vector dimension is fixed once populated, this **destructively rebuilds the
/// learning store**: all stored events and preferences are dropped and the
/// collections are recreated empty at the new dimension. The new value is
/// clamped to `[MIN_EMBEDDING_DIM, MAX_EMBEDDING_DIM]` and persisted in the
/// runtime config so subsequent embeds truncate to it — no restart needed.
///
/// Validation against the model's native dimension (when probeable):
/// - `target > native` → 422, because every subsequent embed would error
///   ("need at least N dims") and the rebuilt collection would be unusable.
/// - `target < native` → allowed but flagged `truncating: true` and logged,
///   since leading-dimension truncation is only valid for Matryoshka models.
async fn handle_update_embedding_dim(
    State(state): State<AppState>,
    Json(req): Json<UpdateEmbeddingDimRequest>,
) -> Result<Json<EmbeddingDimResponse>, (StatusCode, String)> {
    let target_dim = Config::clamp_embedding_dim(req.dim);

    // Probe native dim up front. When probeable, reject an over-native target
    // (it would break every embed) before any destructive rebuild.
    let native_dim = probe_active_native_dim(&state).await;
    if let Some(native) = native_dim {
        if target_dim > native {
            return Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                format!(
                    "requested dimension {target_dim} exceeds the model's native dimension {native}; \
                     pick a value ≤ {native}"
                ),
            ));
        }
    }
    let truncating = native_dim.map(|n| target_dim < n).unwrap_or(false);
    if truncating {
        eprintln!(
            "[embedding] WARNING: target dim {target_dim} < model native {}; \
             leading-dimension truncation is only valid for Matryoshka-trained models. \
             Retrieval quality will degrade if this model is not Matryoshka.",
            native_dim.unwrap_or(0)
        );
    }

    // Update the runtime config first so any embed that races the rebuild
    // truncates to the new dimension (matching the freshly recreated empty
    // collection).
    {
        let current = state.config.load_full();
        let mut new_config = (*current).clone();
        new_config.embedding_dim = target_dim;
        state.config.store(Arc::new(new_config));
    }

    // Rebuild the collections if a learning store is configured. Without one
    // there is nothing to rebuild — the dimension change still took effect for
    // future embeds, so this is success, not an error.
    if let Some(store) = state.learning.as_ref() {
        store
            .rebuild_for_dimension(target_dim)
            .await
            .map_err(|e| (StatusCode::BAD_GATEWAY, format!("collection rebuild failed: {e}")))?;
        debug_log(
            "learning",
            &format!("Embedding dimension changed to {target_dim}; learning store rebuilt"),
        );
    }

    Ok(Json(EmbeddingDimResponse {
        embedding_dim: target_dim,
        learning_store_rebuilt: state.learning.is_some(),
        native_dim,
        truncating,
    }))
}

// ─────────────────────────────────────────────────────────────────────────────
// POST /api/upload
// ─────────────────────────────────────────────────────────────────────────────

async fn handle_upload(
    mut multipart: Multipart,
) -> Result<Json<ProcessModelDto>, (StatusCode, String)> {
    let mut md_text: Option<String> = None;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("Multipart error: {e}")))?
    {
        let name = field.name().unwrap_or("").to_string();
        let bytes = field.bytes().await.map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                format!("Failed to read field '{name}': {e}"),
            )
        })?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        debug_log(
            "upload",
            &format!("Received multipart field '{name}' ({} bytes)", bytes.len()),
        );
        if name == "md" {
            md_text = Some(text);
        }
    }

    let md_content = md_text.ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "Missing 'md' field in upload".to_string(),
        )
    })?;

    let mut model = crate::parser::parse_md_content(&md_content)
        .map_err(|e| (StatusCode::UNPROCESSABLE_ENTITY, e.to_string()))?;
    debug_log(
        "upload",
        &format!(
            "Parsed model '{}' (tasks={}, participants={}, lanes={})",
            model.title,
            model.tasks.len(),
            model.participants.len(),
            model.pools_and_lanes.len()
        ),
    );

    model.n_runs = 1;

    Ok(Json(ProcessModelDto::from(model)))
}

async fn handle_stream_analyser(
    State(state): State<AppState>,
    Json(req): Json<AnalyserRunRequest>,
) -> Sse<impl futures_util::Stream<Item = Result<Event, Infallible>>> {
    let (tx, rx) = mpsc::channel::<Event>(512);

    tokio::spawn(async move {
        let on_output: Arc<dyn Fn(crate::analyser::types::AgentOutputEvent) + Send + Sync> = {
            let tx = tx.clone();
            Arc::new(move |event| {
                if let Ok(json) = serde_json::to_string(&event) {
                    let _ = tx.try_send(sse_named_event("agent_output", json));
                }
            })
        };
        let on_status: Arc<dyn Fn(crate::analyser::types::AgentStatusEvent) + Send + Sync> = {
            let tx = tx.clone();
            Arc::new(move |status| {
                if let Ok(json) = serde_json::to_string(&status) {
                    let _ = tx.try_send(sse_named_event("agent_status", json));
                }
            })
        };

        match crate::analyser::runner::run_analysis(state.llm.as_ref(), &req, on_output, on_status).await {
            Ok(result) => {
                let payload = AnalyserRunResponse {
                    detected_format: result.detected_format,
                    format_name: result.format_name,
                    markdown: result.markdown,
                    model: ProcessModelDto::from(result.model),
                    input_tokens: result.input_tokens,
                    output_tokens: result.output_tokens,
                };
                if let Ok(json) = serde_json::to_string(&payload) {
                    let _ = tx.send(sse_named_event("analysis_result", json)).await;
                }
            }
            Err(e) => {
                let error_status = serde_json::json!({
                    "agent": "reporter",
                    "label": "Analyser",
                    "phase": "reporter",
                    "status": "error",
                    "cycle": 1,
                    "message": format!("Analyser failed: {e}"),
                });
                let _ = tx
                    .send(sse_named_event("agent_status", error_status.to_string()))
                    .await;
                let _ = tx
                    .send(sse_data_event(format!("\n\n❌ Error: {e}")))
                    .await;
            }
        }
    });

    let stream = ReceiverStream::new(rx).map(|ev| Ok::<Event, Infallible>(ev));
    Sse::new(stream).keep_alive(KeepAlive::default())
}

// ─────────────────────────────────────────────────────────────────────────────
// POST /api/stream/params/v2  (SSE — JSON-mode 2-agent completion loop)
// ─────────────────────────────────────────────────────────────────────────────

async fn handle_stream_params_v2(
    State(state): State<AppState>,
    Json(req): Json<ParamsRequest>,
) -> Sse<impl futures_util::Stream<Item = Result<Event, Infallible>>> {
    let (tx, rx) = mpsc::channel::<Event>(512);
    let config = active_config_snapshot(&state.config).await;
    let engine = resolve_engine_kind(req.engine, &config);
    let model: simulator_domain::model::ProcessModel = req.model.into();
    debug_log(
        "params-v2",
        &format!(
            "JSON params request for '{}' (tasks={}, engine={})",
            model.title,
            model.tasks.len(),
            engine,
        ),
    );

    let learnings_preamble = build_learnings_preamble(&state, &model).await;
    let llm = Arc::clone(&state.llm);

    tokio::spawn(async move {
        let on_output = {
            let tx = tx.clone();
            move |event: crate::param_agents::AgentOutputEvent| {
                if let Ok(json) = serde_json::to_string(&event) {
                    let _ = tx.try_send(sse_named_event("agent_output", json));
                }
            }
        };
        let on_status = {
            let tx = tx.clone();
            move |status: crate::param_agents::AgentStatusEvent| {
                if let Ok(json) = serde_json::to_string(&status) {
                    let _ = tx.try_send(sse_named_event("agent_status", json));
                }
            }
        };

        match crate::param_agents::generate_parameters(
            llm.as_ref(),
            &config,
            &model,
            &learnings_preamble,
            engine,
            on_output,
            on_status,
        )
        .await
        {
            Ok(result) => {
                debug_log(
                    "params-v2",
                    &format!(
                        "Agent loop completed: cycles={}, complete={}",
                        result.cycles, result.validation.complete
                    ),
                );

                // Emit the validated ParameterSet as a named SSE event
                match serde_json::to_string(&result.parameter_set) {
                    Ok(json) => {
                        let _ = tx.send(sse_named_event("params_json", json)).await;
                    }
                    Err(e) => {
                        let _ = tx
                            .send(sse_data_event(format!(
                                "\n\n❌ Error serializing parameters: {e}"
                            )))
                            .await;
                    }
                }

                // Emit diagnostics
                let diagnostics = serde_json::json!({
                    "cycles": result.cycles,
                    "complete": result.validation.complete,
                    // Structured gap list — primary gap view for the UI.
                    "final_gaps": result.validation.gaps,
                    // Legacy fields kept for backward-compat and secondary UI sections.
                    "missing_tasks": result.validation.missing_tasks,
                    "missing_actors": result.validation.missing_actors,
                    "tasks_missing_issues": result.validation.tasks_missing_issues,
                    "warnings": result.validation.warnings,
                    "actor_audits": result.validation.actor_audits,
                    "task_audits": result.validation.task_audits,
                    "unknown_actor_names": result.validation.unknown_actor_names,
                    // history now includes per-pass gap items via AgentRoundTrace.gaps
                    "history": result.history,
                    "repaired_fields": result.repaired_fields,
                    "fallback_fields": result.fallback_fields,
                    "fallback_applied": result.fallback_applied,
                    "suppressed_entities": result.suppressed_entities,
                    // Token-counting (cost estimation) — stashed by the frontend
                    // to show on the results page.
                    "input_tokens": result.input_tokens,
                    "output_tokens": result.output_tokens,
                });
                let _ = tx
                    .send(sse_named_event("diagnostics", diagnostics.to_string()))
                    .await;
            }
            Err(e) => {
                debug_log("params-v2", &format!("Agent loop failed: {e}"));
                let error_status = serde_json::json!({
                    "agent": "generator",
                    "phase": "generator_initial",
                    "status": "error",
                    "cycle": 1,
                    "message": format!("Agent loop failed: {e}"),
                });
                let _ = tx
                    .send(sse_named_event("agent_status", error_status.to_string()))
                    .await;
                let _ = tx.send(sse_data_event(format!("\n\n❌ Error: {e}"))).await;
            }
        }
        // tx drops → stream ends
    });

    let stream = ReceiverStream::new(rx).map(|ev| Ok::<Event, Infallible>(ev));

    Sse::new(stream).keep_alive(KeepAlive::default())
}

// ─────────────────────────────────────────────────────────────────────────────
// ABS: precompute actor-task affinity via embeddings
// ─────────────────────────────────────────────────────────────────────────────

/// Precompute the actor-task affinity map used by the ABS skill-match policy.
///
/// Embeds every unique actor name and task name, then computes cosine similarity
/// for each (actor, task) pair.  Results are cached within this call so each
/// unique string is embedded at most once.
///
/// Returns `None` on any embedding failure — the ABS engine will fall back to
/// binary role-name eligibility.
async fn precompute_actor_task_affinity(
    actors: &[simulator_domain::sim_io::ActorSpec],
    tasks: &[simulator_domain::sim_io::TaskSpec],
    config: &Config,
    llm: &dyn LlmClient,
    sse: &mpsc::Sender<Event>,
    cancel: &Option<simulator_domain::ports::CancelToken>,
) -> Option<simulator_domain::sim_io::ActorTaskAffinity> {
    use simulator_domain::sim_io::ActorTaskAffinity;
    use std::collections::HashMap;

    // If no embedding model is configured, skip precompute entirely — the ABS
    // engine will fall back to role-eligibility.
    if config.embedding_model.is_none() {
        eprintln!("[learning] WARNING: ABS skill-match: no embedding model configured — falling back to role eligibility");
        return None;
    }

    let total = actors.len().saturating_mul(tasks.len());
    if total == 0 {
        return Some(ActorTaskAffinity::new());
    }

    let mut actor_embedding_cache: HashMap<String, Vec<f32>> = HashMap::new();
    let mut task_embedding_cache: HashMap<String, Vec<f32>> = HashMap::new();
    let mut map: ActorTaskAffinity = HashMap::with_capacity(actors.len());

    for (actor_idx, actor) in actors.iter().enumerate() {
        for (task_idx, task) in tasks.iter().enumerate() {
            let completed = actor_idx * tasks.len() + task_idx + 1;

            // Cooperative cancellation: precompute runs before the engine loop
            // and can be the longest phase (many embedding calls), so honour the
            // Stop button here too. Return the partial map built so far — the
            // handler re-checks the token after this returns and skips the
            // engine run entirely, so the partial map is never actually used.
            if simulator_domain::ports::is_cancelled(cancel) {
                return Some(map);
            }

            if !ensure_pair_embeddings(
                &mut actor_embedding_cache,
                &mut task_embedding_cache,
                &actor.name,
                &task.task_name,
                llm,
            )
            .await
            {
                return None;
            }

            insert_affinity_score(
                &mut map,
                actor,
                task,
                tasks.len(),
                &actor_embedding_cache,
                &task_embedding_cache,
            );

            send_precompute_progress(sse, completed, total);
        }
    }

    Some(map)
}

/// Embed the actor and task names into their caches if missing. Returns
/// `false` on any embedding failure. Extracted from
/// `precompute_actor_task_affinity` to keep that function within the Sonar
/// cognitive-complexity threshold.
async fn ensure_pair_embeddings(
    actor_cache: &mut std::collections::HashMap<String, Vec<f32>>,
    task_cache: &mut std::collections::HashMap<String, Vec<f32>>,
    actor_name: &str,
    task_name: &str,
    llm: &dyn LlmClient,
) -> bool {
    ensure_embedding(actor_cache, "actor", actor_name, llm).await
        && ensure_embedding(task_cache, "task", task_name, llm).await
}

/// Send SSE precompute progress every 10 pairs and on the final pair.
fn send_precompute_progress(sse: &mpsc::Sender<Event>, completed: usize, total: usize) {
    if (completed - 1) % 10 == 0 || completed == total {
        let _ = sse.try_send(sse_named_event(
            "precompute_progress",
            format!("{completed}/{total}"),
        ));
    }
}

async fn ensure_embedding(
    cache: &mut std::collections::HashMap<String, Vec<f32>>,
    label: &str,
    name: &str,
    llm: &dyn LlmClient,
) -> bool {
    if cache.contains_key(name) {
        return true;
    }

    match llm.embed(name).await {
        Ok(v) => {
            cache.insert(name.to_owned(), v);
            true
        }
        Err(e) => {
            eprintln!("[learning] WARNING: ABS embedding failed for {label} '{name}': {e} — falling back to role eligibility");
            false
        }
    }
}

fn insert_affinity_score(
    map: &mut simulator_domain::sim_io::ActorTaskAffinity,
    actor: &simulator_domain::sim_io::ActorSpec,
    task: &simulator_domain::sim_io::TaskSpec,
    task_count: usize,
    actor_embedding_cache: &std::collections::HashMap<String, Vec<f32>>,
    task_embedding_cache: &std::collections::HashMap<String, Vec<f32>>,
) {
    let actor_vec = actor_embedding_cache
        .get(&actor.name)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let task_vec = task_embedding_cache
        .get(&task.task_name)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let score = simulator_domain::scoring::cosine_similarity(actor_vec, task_vec);
    map.entry(actor.name.clone())
        .or_insert_with(|| std::collections::HashMap::with_capacity(task_count))
        .insert(
            task.task_name.clone(),
            simulator_domain::sim_io::AffinityScore {
                score,
                source: simulator_domain::sim_io::AffinitySource::Computed,
            },
        );
}

// POST /api/stream/simulate/v2  (SSE — accepts ParameterSet JSON directly)
// ─────────────────────────────────────────────────────────────────────────────

/// Returns Some(gap_array) if the parameter set should fail validation
/// before simulation runs. None means simulation may proceed.
fn check_branch_dep_validation(
    parameter_set: &simulator_domain::parameter_set::ParameterSet,
    model: &simulator_domain::model::ProcessModel,
    engine_kind: SimulationEngineKind,
) -> Option<Vec<simulator_domain::parameter_set::ValidationGap>> {
    let validation = parameter_set.validate(model);

    // Hard-block on branch-dependency reference errors (broken gateway or
    // branch references). Other gap kinds (placeholder values, missing
    // actors, etc.) are advisory-only and must not prevent simulation from
    // running.
    let branch_dep_gaps: Vec<simulator_domain::parameter_set::ValidationGap> = validation
        .gaps
        .iter()
        .filter(|g| {
            matches!(
                g.kind,
                simulator_domain::parameter_set::GapKind::BranchDepGatewayMissing
                    | simulator_domain::parameter_set::GapKind::BranchDepBranchMissing
                    | simulator_domain::parameter_set::GapKind::GatewayDepGatewayMissing
                    | simulator_domain::parameter_set::GapKind::GatewayDepBranchMissing
                    | simulator_domain::parameter_set::GapKind::GatewayDepTaskMissing
                    | simulator_domain::parameter_set::GapKind::GatewayDepSelfReference
            )
        })
        .cloned()
        .collect();
    if !branch_dep_gaps.is_empty() {
        return Some(branch_dep_gaps);
    }

    // Engine-eligibility guard: branch_dependencies are honored ONLY by the
    // graph executor (DES engine + non-empty graph + at least one gateway).
    // If the user has branch deps configured but the chosen engine or model
    // cannot honor them, emit a hard validation_failed event so they see an
    // explicit error instead of silently wrong results.
    let any_task_branch_deps = parameter_set
        .tasks
        .iter()
        .any(|t| !t.branch_dependencies.is_empty());
    let any_gateway_deps = parameter_set
        .gateways
        .iter()
        .any(|g| !g.branch_dependencies.is_empty() || !g.task_dependencies.is_empty());
    let graph_eligible = model.graph.is_some()
        && !parameter_set.gateways.is_empty()
        && (engine_kind == SimulationEngineKind::Des
            || engine_kind == SimulationEngineKind::Agentic);

    if any_task_branch_deps && !graph_eligible {
        let reason = engine_unsupported_reason(
            engine_kind,
            model,
            "Tasks have branch_dependencies",
            "Branch-conditional task scheduling",
        );
        return Some(vec![simulator_domain::parameter_set::ValidationGap {
            path: "parameter_set.tasks[*].branch_dependencies".into(),
            message: reason,
            kind: simulator_domain::parameter_set::GapKind::BranchDepEngineUnsupported,
        }]);
    }

    if any_gateway_deps && !graph_eligible {
        let reason = engine_unsupported_reason(
            engine_kind,
            model,
            "Gateways have branch_dependencies or task_dependencies",
            "Gateway runs-after scheduling",
        );
        return Some(vec![simulator_domain::parameter_set::ValidationGap {
            path: "parameter_set.gateways[*].branch_dependencies".into(),
            message: reason,
            kind: simulator_domain::parameter_set::GapKind::GatewayDepEngineUnsupported,
        }]);
    }

    None
}

fn engine_unsupported_reason(
    engine_kind: SimulationEngineKind,
    model: &simulator_domain::model::ProcessModel,
    subject: &str,
    feature: &str,
) -> String {
    if engine_kind == SimulationEngineKind::Agentic {
        format!(
            "{subject} but the chosen engine ({engine_kind:?}) cannot honor them. \
             {feature} requires the DES graph executor with a non-empty graph and gateways.",
        )
    } else if model.graph.is_none() {
        format!(
            "{subject} but the model is markdown-only (no process graph). \
             {feature} requires the DES graph executor with a non-empty graph and gateways.",
        )
    } else {
        format!(
            "{subject} but the parameter set has no gateways configured. \
             {feature} requires the DES graph executor with a non-empty graph and gateways.",
        )
    }
}

/// Phase B helper: emit the `simulation_summary` named SSE event when arrival
/// streams produced any cases (completed or in-flight). Extracted from the
/// main handler to keep its cognitive complexity within Sonar's threshold.
async fn try_emit_phase_b_summary_event(
    tx: &tokio::sync::mpsc::Sender<axum::response::sse::Event>,
    summary: &simulator_domain::sim_io::SummaryResult,
) {
    let arrivals_active = summary.total_cases_completed_across_runs > 0
        || summary.total_cases_still_in_flight_across_runs > 0;
    if !arrivals_active {
        return;
    }
    match serde_json::to_string(summary) {
        Ok(payload) => {
            let _ = tx.send(sse_named_event("simulation_summary", payload)).await;
        }
        Err(e) => {
            eprintln!("[simulate-v2] failed to serialize simulation_summary: {e}");
        }
    }
}

/// Emit the `agentic_decisions` named SSE event before the markdown terminal
/// event. DES runs have `None` here — skip entirely rather than emitting an
/// empty event. Extracted from `handle_stream_simulate_v2` to keep that
/// handler within the Sonar cognitive-complexity threshold.
async fn try_emit_agentic_decisions_event(
    tx: &mpsc::Sender<Event>,
    output: &simulator_domain::sim_io::SimulationOutput,
) {
    let Some(extras) = output.agentic_decisions.as_ref() else {
        return;
    };
    match serde_json::to_string(extras) {
        Ok(payload) => {
            let _ = tx.send(sse_named_event("agentic_decisions", payload)).await;
        }
        Err(e) => {
            eprintln!("[simulate-v2] failed to serialize agentic_decisions: {e}");
        }
    }
}

/// Spawn a 2s heartbeat task that streams `run_heartbeat` SSE events carrying
/// the live Ollama bridge call count + elapsed seconds. `engine.run_with_progress`
/// is synchronous and can run for minutes (one LLM call per task-start/-completion
/// across many cases); its per-run progress callback alone can leave the SSE
/// connection idle long enough to drop ("Error in input stream"). The heartbeat
/// keeps it alive, shows real progress, and makes a runaway visible (count
/// climbing without bound). Returns a done-flag the caller sets once the engine
/// returns to stop the loop (it also stops if the client disconnects). Extracted
/// from `handle_stream_simulate_v2` to keep that handler within the Sonar
/// cognitive-complexity threshold.
fn spawn_run_heartbeat(tx: mpsc::Sender<Event>) -> Arc<std::sync::atomic::AtomicBool> {
    use std::sync::atomic::Ordering;
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done_for_task = Arc::clone(&done);
    let base_calls = simulator_adapters_llm::ollama_bridge_call_count();
    let started = std::time::Instant::now();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            if done_for_task.load(Ordering::Relaxed) {
                break;
            }
            let calls = simulator_adapters_llm::ollama_bridge_call_count().saturating_sub(base_calls);
            let secs = started.elapsed().as_secs();
            if tx
                .try_send(sse_named_event(
                    "run_heartbeat",
                    format!("{calls} LLM decisions · {secs}s"),
                ))
                .is_err()
            {
                // Channel full or receiver gone — stop heartbeating.
                break;
            }
        }
    });
    done
}

/// Select the inner decision-policy chain for a request. Returns the cached
/// chain by default, or the uncached chain when the request opts out via the
/// settings-page "decision cache" toggle (`agentic_cache_enabled: false`), so
/// every decision is a real LLM call. When the cache is disabled server-side
/// both Arcs are equal and this is a no-op. Extracted from
/// `handle_stream_simulate_v2` to keep that handler within the Sonar
/// cognitive-complexity threshold (the branch's nesting penalty resets here).
fn select_inner_decision_chain(
    state: &AppState,
    cache_enabled: bool,
) -> Arc<dyn simulator_domain::ports::DecisionPolicy> {
    if cache_enabled {
        Arc::clone(&state.inner_decision_policy)
    } else {
        Arc::clone(&state.uncached_decision_policy)
    }
}

async fn handle_stream_simulate_v2(
    State(state): State<AppState>,
    Json(req): Json<SimulateRequestV2>,
) -> Sse<impl futures_util::Stream<Item = Result<Event, Infallible>>> {
    let (tx, rx) = mpsc::channel::<Event>(512);
    let runs = req.runs.unwrap_or(1).max(1).min(1000000);
    let mut model: simulator_domain::model::ProcessModel = req.model.into();
    model.n_runs = runs;
    let last_simulation = Arc::clone(&state.last_simulation);
    let llm = Arc::clone(&state.llm);
    let config_snapshot = active_config_snapshot(&state.config).await;
    let scheduling_mode = config_snapshot.scheduling_mode;

    // Resolve which engine to use: request field → env-var default → Des.
    let engine_kind = resolve_engine_kind(req.engine, &config_snapshot);

    // Extract per-request overrides before consuming the rest of req.
    let req_agentic_gateway_mode = req.agentic_gateway_mode;
    let req_agentic_refusal_enabled = req.agentic_refusal_enabled;
    let req_agentic_pace_enabled = req.agentic_pace_enabled;
    let req_agentic_narration_enabled = req.agentic_narration_enabled;

    // Phase 6 B.5: per-request num_ctx / num_predict overrides, each clamped
    // server-side to absolute bounds. The cross-field invariant
    // (`num_predict <= num_ctx`) is enforced separately inside
    // `OllamaDecisionPolicy::decide()` after resolving effective values —
    // the handler cannot enforce it here because the policy's env-var
    // defaults aren't visible at this layer. Clamping independently is
    // necessary so a request setting only one of the two fields still gets
    // validated (matches the `runs` clamp pattern at line 862 above).
    let req_agentic_num_ctx = req.agentic_num_ctx.map(|v| v.clamp(1024, 131072));
    let req_agentic_think_budget = req.agentic_think_budget.map(|v| v.clamp(64, 32768));
    // Phase 5: per-request realism strength override, clamped server-side to [0.0, 1.0].
    let req_agentic_realism_strength = req.agentic_realism_strength.map(|v| v.clamp(0.0, 1.0));

    let mut parameter_set = req.parameter_set;
    debug_log(
        "simulate-v2",
        &format!(
            "JSON simulate request for '{}' (runs={}, tasks={}, scheduling={}, engine={})",
            model.title,
            runs,
            parameter_set.tasks.len(),
            scheduling_mode,
            engine_kind,
        ),
    );

    let normalize_warnings = parameter_set.normalize();
    for w in &normalize_warnings {
        eprintln!("[normalize] {w}");
    }

    // Check branch-dependency validation before spawning the simulation task.
    if let Some(gaps) = check_branch_dep_validation(&parameter_set, &model, engine_kind) {
        let payload = serde_json::json!({
            "type": "validation_failed",
            "gaps": gaps,
        });
        let event = Event::default()
            .event("validation_failed")
            .data(payload.to_string());
        let _ = tx.send(event).await;
        // drop(tx) happens implicitly; stream closes.
    } else {
        // Cooperative cancellation: register a token BEFORE spawning so the
        // POST /api/cancel/:id endpoint can flip it, and emit the id as the
        // FIRST SSE event so the client knows what to cancel.
        let cancel_id = uuid::Uuid::new_v4().to_string();
        let cancel_token: simulator_domain::ports::CancelToken =
            Arc::new(std::sync::atomic::AtomicBool::new(false));
        if let Ok(mut map) = state.cancel_registry.lock() {
            map.insert(cancel_id.clone(), Arc::clone(&cancel_token));
        }
        let _ = tx.send(sse_named_event("sim_id", cancel_id.clone())).await;
        let cancel_registry = Arc::clone(&state.cancel_registry);

        tokio::spawn(async move {
            // RAII: remove the registry entry on every exit path (normal
            // completion, error, or panic) so the registry never leaks tokens.
            let _cancel_guard = CancelGuard { id: cancel_id, registry: cancel_registry };
            let mut input = parameter_set.into_simulation_input(scheduling_mode, engine_kind);
            // Thread per-request overrides into SimulationInput.
            // None means fall back to the corresponding env var (handled in AgenticEngine).
            input.agentic_gateway_mode = req_agentic_gateway_mode;
            input.agentic_refusal_enabled = req_agentic_refusal_enabled;
            input.agentic_pace_enabled = req_agentic_pace_enabled;
            input.agentic_narration_enabled = req_agentic_narration_enabled;
            input.agentic_num_ctx = req_agentic_num_ctx;
            input.agentic_think_budget = req_agentic_think_budget;
            input.agentic_realism_strength = req_agentic_realism_strength;

            // For agentic engine, precompute actor-task affinity before running.
            // For DES, affinity stays None (engine ignores it).
            if engine_kind == SimulationEngineKind::Agentic {
                let affinity = precompute_actor_task_affinity(
                    &input.actors,
                    &input.tasks,
                    &config_snapshot,
                    llm.as_ref(),
                    &tx,
                    &Some(Arc::clone(&cancel_token)),
                )
                .await;
                input.actor_task_affinity = affinity;
            }

            // Phase G: build the per-request fallback wrapper with the resolved
            // SelectionPolicy from the ParameterSet. Inner LLM chain stays global;
            // only the outer Fallback is request-scoped so the policy can vary
            // per-request without mutating shared state.
            //
            // Decision-cache toggle: when the request opts out
            // (`agentic_cache_enabled: Some(false)`) select the uncached chain so
            // every decision is a real LLM call. Absent/true keeps the cached
            // chain. When the cache is disabled server-side both Arcs are equal,
            // so the toggle is a harmless no-op.
            let cache_enabled = req.agentic_cache_enabled.unwrap_or(true);
            let inner_chain = select_inner_decision_chain(&state, cache_enabled);
            let decision_policy = crate::composition::build_fallback_for_request(
                inner_chain,
                input.worker_selection_policy,
                engine_kind,
            );

            let engine: Box<dyn SimulationEngine> = match engine_kind {
                SimulationEngineKind::Des => Box::new(DesEngine::default()),
                SimulationEngineKind::Agentic => Box::new(AgenticEngine::new(
                    Arc::clone(&decision_policy),
                    std::env::var("PS_AGENTIC_TRACE_LIMIT")
                        .ok()
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(1000),
                )),
            };

            // Build a throttled progress callback that streams `run_progress`
            // SSE events to the client. The engine itself rate-limits invocations
            // to ~100 per simulation, so `try_send` rarely back-pressures; any
            // dropped event just means the UI skips an intermediate tick.
            let tx_progress = tx.clone();
            let runs_total = runs;
            let progress: ProgressCallback = Arc::new(move |done: usize| {
                let _ = tx_progress.try_send(sse_named_event(
                    "run_progress",
                    format!("{done}/{runs_total}"),
                ));
            });

            // Heartbeat keeps the SSE connection alive during long synchronous
            // runs and surfaces live progress; see `spawn_run_heartbeat`.
            let heartbeat_done = spawn_run_heartbeat(tx.clone());

            let output = engine.run_with_progress(
                &model,
                &input,
                runs,
                Some(progress),
                Some(Arc::clone(&cancel_token)),
            );
            heartbeat_done.store(true, std::sync::atomic::Ordering::Relaxed);
            *last_simulation.lock().await = Some(output.clone());

            // Emit agentic_decisions named SSE event before the markdown
            // terminal event (helper skips DES runs, where it is None).
            try_emit_agentic_decisions_event(&tx, &output).await;

            // Phase B: emit simulation_summary named SSE event when arrival streams
            // are active. Extracted to a helper to keep this handler's cognitive
            // complexity within the Sonar threshold.
            try_emit_phase_b_summary_event(&tx, &output.summary).await;

            let markdown = simulator_domain::sim_render::render_markdown(&output, Some(UI_RUN_DISPLAY_LIMIT));
            if tx.send(sse_data_event(markdown)).await.is_err() {
                let _ = tx
                    .send(sse_data_event(
                        "\n\n❌ Error: failed to stream simulation output.",
                    ))
                    .await;
            }
            debug_log("simulate-v2", &format!("Simulation completed (engine={engine_kind})"));
            // tx drops → stream ends
        });
    }

    let stream = ReceiverStream::new(rx).map(|ev| Ok::<Event, Infallible>(ev));

    Sse::new(stream).keep_alive(KeepAlive::default())
}

// ─────────────────────────────────────────────────────────────────────────────
// GET /api/export/runs  (download step-by-step run details as .txt)
// ─────────────────────────────────────────────────────────────────────────────

async fn handle_export_runs(State(state): State<AppState>) -> Response {
    use axum::body::Body;
    use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};

    let guard = state.last_simulation.lock().await;
    match guard.as_ref() {
        None => Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Body::from(
                "No simulation data available. Run a simulation first.",
            ))
            .unwrap(),
        Some(output) => {
            let txt = simulator_domain::sim_render::render_detailed_txt(output);
            Response::builder()
                .status(StatusCode::OK)
                .header(CONTENT_TYPE, "text/plain; charset=utf-8")
                .header(
                    CONTENT_DISPOSITION,
                    "attachment; filename=\"simulation-runs.txt\"",
                )
                .body(Body::from(txt))
                .unwrap()
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// POST /api/corrections  (self-learning: record a user override)
// ─────────────────────────────────────────────────────────────────────────────

async fn handle_record_correction(
    State(state): State<AppState>,
    Json(req): Json<RecordCorrectionRequest>,
) -> Result<Json<RecordCorrectionResponse>, (StatusCode, String)> {
    if req.process_title.trim().is_empty() {
        debug_log("learning", "Rejected correction: empty process_title");
        return Err((
            StatusCode::BAD_REQUEST,
            "process_title is required".to_string(),
        ));
    }
    if req.field_key.trim().is_empty() {
        debug_log("learning", "Rejected correction: empty field_key");
        return Err((StatusCode::BAD_REQUEST, "field_key is required".to_string()));
    }
    if req.field_label.trim().is_empty() {
        debug_log("learning", "Rejected correction: empty field_label");
        return Err((
            StatusCode::BAD_REQUEST,
            "field_label is required".to_string(),
        ));
    }
    if req.ai_value.trim() == req.user_value.trim() {
        debug_log(
            "learning",
            &format!(
                "Rejected correction: no-op value for key '{}' (ai='{}', user='{}')",
                req.field_key, req.ai_value, req.user_value
            ),
        );
        return Err((
            StatusCode::BAD_REQUEST,
            "ai_value and user_value are identical".to_string(),
        ));
    }

    debug_log(
        "learning",
        &format!(
            "Correction request field='{}' process='{}' model='{}'",
            req.field_key, req.process_title, req.model_name
        ),
    );

    // Compute v2 metadata
    let confidence = compute_confidence(&req.ai_value, &req.user_value);
    let change_kind = classify_change(&req.ai_value, &req.user_value);
    let magnitude = change_magnitude(&req.ai_value, &req.user_value);

    // Generate idempotency key if client didn't provide one. Chroma's
    // upsert-by-event-id makes same-key replays a no-op, so we no longer
    // short-circuit on a pre-check here.
    let idempotency_key = if req.idempotency_key.is_empty() {
        uuid::Uuid::new_v4().to_string()
    } else {
        req.idempotency_key
    };

    let entry = LearningEntry {
        process_title: req.process_title,
        field_key: req.field_key,
        field_label: req.field_label,
        ai_value: req.ai_value,
        user_value: req.user_value,
        entity_type: req.entity_type.trim().to_ascii_lowercase(),
        entity_name: normalize_entity_name(&req.entity_name),
        field_kind: req.field_kind.trim().to_ascii_lowercase(),
        match_key: build_match_key(&req.entity_type, &req.entity_name, &req.field_kind),
        reasoning: String::new(),
        timestamp: chrono::Utc::now().to_rfc3339(),
        idempotency_key,
        change_kind,
        change_magnitude: magnitude,
        model_name: req.model_name,
        confidence,
        version: 2,
    };

    // Post-cutover: Chroma is the sole learning store. The write is awaited
    // synchronously so any embedding/Chroma failure surfaces to the client
    // as 503 instead of silently dropping the correction behind a false-
    // success 200. Partial-write safety: events are idempotent by event_id
    // and the preference aggregate is rebuilt from events on retry.
    let Some(learning) = state.learning.clone() else {
        eprintln!("[learning] WARNING: Chroma not configured — correction dropped");
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "Learning storage is unavailable; correction was not recorded".to_string(),
        ));
    };
    if let Err(e) = write_correction_to_chroma(state.llm.as_ref(), learning.as_ref(), entry).await {
        eprintln!("[learning] correction write failed: {e}");
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "Learning storage write failed; correction was not recorded".to_string(),
        ));
    }

    Ok(Json(RecordCorrectionResponse {
        reasoning: String::new(),
        duplicate: false,
    }))
}

async fn handle_chroma_status(State(state): State<AppState>) -> Json<ChromaStatusResponse> {
    let outcome = state.setup_outcome.as_ref();
    let failed_embeddings = state
        .learning
        .as_ref()
        .map(|store| store.failed_embeddings_since_start())
        .unwrap_or(0);
    let collection_reopens = state
        .learning
        .as_ref()
        .map(|store| store.collection_reopens_since_start())
        .unwrap_or(0);

    // Reachable = live probe of the Chroma heartbeat endpoint. The cached
    // `outcome.heartbeat_ok` only reflects startup; polling for live state
    // is what the dashboard needs.
    let live_heartbeat = probe_chroma_heartbeat(&outcome.chroma_url).await;

    // Even with heartbeat_ok, the cached collection handles can be orphaned by
    // an external collection drop. Probe them directly so status reports what
    // a write/read would actually see.
    let mut notes = outcome.notes.clone();
    let live_collections_alive = if live_heartbeat {
        if let Some(store) = state.learning.as_ref() {
            match store.collections_alive().await {
                Ok(()) => true,
                Err(e) => {
                    notes.push(format!("collections_alive probe failed: {e}"));
                    false
                }
            }
        } else {
            false
        }
    } else {
        false
    };

    Json(ChromaStatusResponse {
        chroma_url: outcome.chroma_url.clone(),
        tenant: outcome.tenant.clone(),
        database: outcome.database.clone(),
        embedding_model: outcome.embedding_model.clone(),
        embedding_native_dim: outcome.embedding_native_dim,
        embedding_target_dim: outcome.embedding_target_dim,
        events_collection: outcome.events_collection.clone(),
        preferences_collection: outcome.preferences_collection.clone(),
        heartbeat_ok: live_heartbeat,
        embedding_probe_ok: outcome.embedding_probe_ok,
        diagnostics_probe_ok: outcome.diagnostics_probe_ok,
        // Collections are usable right now only if (a) they were opened at
        // startup, (b) Chroma is reachable, and (c) the handles actually point
        // at live collections (not orphaned by an external drop).
        collections_ready: outcome.collections_ready
            && live_heartbeat
            && live_collections_alive,
        failed_embeddings_since_start: failed_embeddings,
        collection_reopens_since_start: collection_reopens,
        notes,
    })
}

/// Graceful-degradation contract: always HTTP 200. Upstream unreachability is
/// reflected in `overall_reachable: false` and per-URL `error: Some(...)`.
/// The header pill renders the failure; a 5xx here would render as a fetch
/// error in the browser, which is the wrong signal.
///
/// Reads the effective default URL from `state.config.load().ollama_url`
/// (NOT `OLLAMA_URL` directly) so the CLI `--ollama-url` override is honoured.
async fn handle_ollama_status(State(state): State<AppState>) -> Json<OllamaStatusResponse> {
    let default_url = state.config.load().ollama_url.clone();
    let report = probe_ollama_health(&default_url).await;
    Json(OllamaStatusResponse {
        overall_reachable: report.overall_reachable,
        any_reachable: report.any_reachable,
        urls: report
            .urls
            .into_iter()
            .map(|u| OllamaUrlStatusDto {
                url: u.url,
                role: u.role.to_string(),
                reachable: u.reachable,
                version: u.version,
                error: u.error,
            })
            .collect(),
        notes: report.notes,
    })
}

async fn handle_list_preferences(
    State(state): State<AppState>,
) -> Result<Json<PreferencesListResponse>, (StatusCode, String)> {
    let Some(store) = state.learning.as_ref() else {
        return Err((StatusCode::SERVICE_UNAVAILABLE, "ChromaDB is not configured".into()));
    };
    let records = store
        .list_all_preferences()
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
    let rows: Vec<PreferenceRowDto> = records.into_iter().map(Into::into).collect();
    Ok(Json(PreferencesListResponse { count: rows.len(), rows }))
}

async fn handle_list_events(
    State(state): State<AppState>,
) -> Result<Json<EventsListResponse>, (StatusCode, String)> {
    let Some(store) = state.learning.as_ref() else {
        return Err((StatusCode::SERVICE_UNAVAILABLE, "ChromaDB is not configured".into()));
    };
    let records = store
        .list_all_events()
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
    let rows: Vec<EventRowDto> = records.into_iter().map(Into::into).collect();
    Ok(Json(EventsListResponse { count: rows.len(), rows }))
}

/// CSRF defense for destructive POSTs: returns true unless the request is a
/// genuine cross-origin browser request.
///
/// The real question we need to answer is "did this request come from a page
/// the server itself served?" — i.e. is it *same-origin*? We answer it by
/// comparing the `Origin` header's authority (host:port) against the request's
/// own `Host` header. A legitimate Database-page fetch always has matching
/// Origin and Host whether the server is reached via `http://localhost:3001`
/// **or** via a LAN address like `http://192.168.1.50:3001`. A cross-site
/// attacker's page has `Origin: http://evil.com` while `Host` is the
/// simulator's own authority — the mismatch is rejected.
///
/// This deliberately replaces the older loopback-only allowlist, which 403'd
/// the legitimate page whenever the server was reached by any non-loopback
/// address (the LAN-deployment bug).
///
/// Requests with no `Origin` header (curl, integration tests, server-to-server)
/// are allowed through, matching the previous behavior — browsers always send
/// `Origin` on state-mutating requests, so its absence means "not a browser."
///
/// NOTE: this is a CSRF defense, not authentication. On a LAN, anyone who can
/// reach the host can call these endpoints; add real auth if the network is
/// untrusted.
fn is_same_origin(headers: &HeaderMap) -> bool {
    // No Origin → non-browser client. Allowed, as before.
    let Some(origin) = headers.get(ORIGIN).and_then(|v| v.to_str().ok()) else {
        return true;
    };

    // Strip the scheme to get the Origin's authority (host[:port]).
    let origin_authority = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"));

    // The request's own authority, as the server saw it.
    let host_authority = headers.get(HOST).and_then(|v| v.to_str().ok());

    matches!(
        (origin_authority, host_authority),
        (Some(o), Some(h)) if !o.is_empty() && o == h
    )
}

/// POST /api/cancel/:cancel_id — flip the cancel flag for an in-flight
/// simulation. The engine notices it between runs and returns the aggregate
/// over completed runs; this endpoint only sets the flag and returns
/// immediately (it does not wait for the run to stop).
///
/// CSRF defense mirrors `handle_clear_chroma`: this is a state-mutating POST, so
/// browser-originated cross-origin requests are rejected. CORS alone can't
/// protect a simple POST. Non-browser clients (curl, tests) send no Origin and
/// are allowed through. An unknown id (or a run that already finished — a benign
/// race) returns 404, which the client treats as "stop already acknowledged".
async fn handle_cancel_simulation(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(cancel_id): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    if !is_same_origin(&headers) {
        let origin_str = headers
            .get(ORIGIN)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        return Err((
            StatusCode::FORBIDDEN,
            format!("cross-origin requests not allowed (origin: {origin_str})"),
        ));
    }

    let token = state
        .cancel_registry
        .lock()
        .ok()
        .and_then(|map| map.get(&cancel_id).cloned());

    match token {
        Some(token) => {
            token.store(true, std::sync::atomic::Ordering::Relaxed);
            debug_log("simulate-v2", &format!("Cancellation requested for {cancel_id}"));
            Ok(StatusCode::OK)
        }
        None => Err((
            StatusCode::NOT_FOUND,
            "no running simulation with that id".to_string(),
        )),
    }
}

async fn handle_clear_chroma(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ClearChromaResponse>, (StatusCode, String)> {
    // CSRF defense: reject browser-originated cross-origin POSTs. A simple
    // CORS request (no preflight) will still hit this handler, so CORS alone
    // can't protect a destructive endpoint — we have to check Origin here.
    // Non-browser clients (curl, integration tests, server-to-server) don't
    // send an Origin header and are allowed through.
    if !is_same_origin(&headers) {
        let origin_str = headers
            .get(ORIGIN)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        return Err((
            StatusCode::FORBIDDEN,
            format!("cross-origin requests not allowed (origin: {origin_str})"),
        ));
    }

    let Some(store) = state.learning.as_ref() else {
        return Err((StatusCode::SERVICE_UNAVAILABLE, "ChromaDB is not configured".into()));
    };
    let outcome = store
        .clear_all()
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
    debug_log(
        "learning",
        &format!(
            "Chroma cleared by user: {} events, {} preferences deleted",
            outcome.events_deleted, outcome.preferences_deleted
        ),
    );
    Ok(Json(ClearChromaResponse {
        events_deleted: outcome.events_deleted,
        preferences_deleted: outcome.preferences_deleted,
    }))
}

async fn active_config_snapshot(active: &Arc<ArcSwap<Config>>) -> Config {
    active.load().as_ref().clone()
}

async fn build_learnings_preamble(state: &AppState, model: &simulator_domain::model::ProcessModel) -> String {
    let Some(store) = state.learning.clone() else {
        eprintln!("[learning] WARNING: Chroma is not configured, no learnings injected");
        debug_log(
            "learning",
            "WARNING: Chroma is not configured — preamble is empty",
        );
        return String::new();
    };
    let config = active_config_snapshot(&state.config).await;
    match build_chroma_preamble(&config, state.llm.as_ref(), Arc::clone(&store), model).await {
        Ok(Some(preamble)) => preamble,
        Ok(None) => {
            debug_log(
                "learning",
                "Chroma returned no matching preferences; preamble is empty",
            );
            String::new()
        }
        Err(e) => {
            store.record_failed_embedding();
            eprintln!("[learning] WARNING: Chroma unavailable, no learnings injected: {e}");
            debug_log(
                "learning",
                &format!("WARNING: Chroma preamble build failed, preamble is empty: {e}"),
            );
            String::new()
        }
    }
}

/// Write a correction to Chroma: upsert the raw event, then rebuild and
/// upsert the aggregated preference record for the affected `match_key`.
/// Returns `Err` on any embedding or Chroma failure so the caller can
/// surface the failure to the client as HTTP 503. Partial writes (e.g.
/// event saved, preference upsert failed) are self-healing on retry:
/// the event is idempotent by `event_id` and the preference aggregate
/// is rebuilt from events on every subsequent correction to the same
/// `match_key`.
///
/// Post-Phase-6: this is the sole write path (previously called
/// `dual_write_correction_to_chroma` when the JSON store still existed).
async fn write_correction_to_chroma(
    llm: &dyn LlmClient,
    learning: &dyn LearningStore,
    entry: LearningEntry,
) -> Result<(), String> {
    let event_text = format!(
        "Learning event in process '{}' for slot '{}' on {} '{}': AI '{}' → user '{}'.",
        entry.process_title,
        entry.field_kind,
        entry.entity_type,
        entry.entity_name,
        entry.ai_value,
        entry.user_value,
    );

    let event_embedding = match llm.embed(&event_text).await {
        Ok(v) => v,
        Err(e) => {
            learning.record_failed_embedding();
            let msg = format!("event embedding failed for match_key={}: {e}", entry.match_key);
            debug_log("learning", &format!("[chroma] {msg}"));
            return Err(msg);
        }
    };

    if let Err(e) = learning.upsert_event(entry.clone(), event_embedding).await {
        let msg = format!("event upsert failed for {}: {e}", entry.idempotency_key);
        debug_log("learning", &format!("[chroma] {msg}"));
        return Err(msg);
    }

    let match_key = entry.match_key.clone();

    let mut events = match learning.events_for_match_key(&match_key).await {
        Ok(v) => v,
        Err(e) => {
            let msg = format!("events_for_match_key failed for {match_key}: {e}");
            debug_log("learning", &format!("[chroma] {msg}"));
            return Err(msg);
        }
    };
    if !events.iter().any(|e| e.idempotency_key == entry.idempotency_key) {
        events.push(entry.clone());
    }

    let previous_retrieval_count = match learning.preference_for_match_key(&match_key).await {
        Ok(Some(prev)) => prev.retrieval_count,
        Ok(None) => 0,
        Err(e) => {
            let msg = format!("preference_for_match_key failed for {match_key}: {e}");
            debug_log("learning", &format!("[chroma] {msg}"));
            return Err(msg);
        }
    };

    let Some(record) = rebuild_preference_record(&events, previous_retrieval_count) else {
        return Ok(());
    };

    let preference_text = record.embedding_text(&[], &[]);
    let preference_embedding = match llm.embed(&preference_text).await {
        Ok(v) => v,
        Err(e) => {
            learning.record_failed_embedding();
            let msg = format!("preference embedding failed for {match_key}: {e}");
            debug_log("learning", &format!("[chroma] {msg}"));
            return Err(msg);
        }
    };

    if let Err(e) = learning
        .upsert_preference(record, preference_text.clone(), preference_embedding)
        .await
    {
        let msg = format!("preference upsert failed for {match_key}: {e}");
        debug_log("learning", &format!("[chroma] {msg}"));
        return Err(msg);
    }

    Ok(())
}

/// Phase 4 — query the learning store for semantically similar preference
/// records, re-rank with the new scoring formula, apply scope filtering, and
/// format for prompt injection. Returns `None` if no matches survive scope
/// filter; returns `Err` if the store or LLM are unreachable (caller returns
/// an empty preamble).
///
/// Takes `Arc<dyn LearningStore>` (not `&dyn`) so the fire-and-forget
/// retrieval-count increment can move a clone into the spawned task.
async fn build_chroma_preamble(
    config: &Config,
    llm: &dyn LlmClient,
    learning: Arc<dyn LearningStore>,
    model: &simulator_domain::model::ProcessModel,
) -> anyhow::Result<Option<String>> {
    let query_text = build_instruction_query_text(model);
    let query_embedding = llm.embed(&query_text).await?;

    const CANDIDATE_POOL_SIZE: usize = 50;
    let hits = learning
        .query_preferences(query_embedding, CANDIDATE_POOL_SIZE)
        .await?;
    if hits.is_empty() {
        return Ok(None);
    }

    let now = chrono::Utc::now();
    let half_life = config.learning_recency_half_life_days.max(1.0);
    let process_title_normalized =
        simulator_domain::learning_helpers::normalize_entity_name(&model.title);

    let mut scored: Vec<ScoredPreference> = hits
        .into_iter()
        .filter_map(|hit| {
            let record = hit.preference;
            let distance = hit.distance;
            if matches!(record.scope, PreferenceScope::Local) {
                let permitted = record
                    .source_process_titles
                    .iter()
                    .any(|title| {
                        simulator_domain::learning_helpers::normalize_entity_name(title) == process_title_normalized
                    });
                if !permitted {
                    return None;
                }
            }
            let similarity = cosine_similarity_from_distance(distance);
            let recency = recency_weight(&record.last_seen_at, &now, half_life);
            let correction_weight = (record.correction_count as f64 / 5.0).min(1.0);
            let stability = compute_stability(record.retrieval_count, record.correction_count);
            let score = similarity * 0.5 + recency * 0.3 + correction_weight * 0.1 + stability * 0.1;
            Some(ScoredPreference {
                record,
                score,
                similarity,
            })
        })
        .collect();

    // Deduplicate by match_key — keep the highest-scoring record per key.
    scored.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    let mut seen = std::collections::HashSet::new();
    scored.retain(|s| seen.insert(s.record.match_key.clone()));
    scored.truncate(MAX_PROMPT_LEARNINGS);

    if scored.is_empty() {
        return Ok(None);
    }

    // Fire-and-forget retrieval_count increment for each returned match.
    let store_clone = Arc::clone(&learning);
    let match_keys: Vec<String> =
        scored.iter().map(|s| s.record.match_key.clone()).collect();
    tokio::spawn(async move {
        for key in match_keys {
            if let Err(e) = store_clone.increment_retrieval_count(&key).await {
                debug_log(
                    "learning",
                    &format!("[chroma] retrieval_count bump failed for {key}: {e}"),
                );
            }
        }
    });

    Ok(Some(format_chroma_preamble(&scored)))
}

struct ScoredPreference {
    record: Preference,
    score: f64,
    similarity: f64,
}

fn cosine_similarity_from_distance(distance: f32) -> f64 {
    // Chroma's default distance is cosine distance (1 - cos_sim), bounded in
    // [0, 2]. Map it back to a 0..=1 similarity score. Clamp to guard against
    // numerical drift pushing slightly outside the theoretical range.
    let cos_sim = 1.0 - (distance as f64);
    cos_sim.clamp(0.0, 1.0)
}

fn recency_weight(
    timestamp: &str,
    now: &chrono::DateTime<chrono::Utc>,
    half_life_days: f64,
) -> f64 {
    let parsed = chrono::DateTime::parse_from_rfc3339(timestamp)
        .map(|dt| dt.with_timezone(&chrono::Utc))
        .unwrap_or(*now);
    let age_days = ((*now - parsed).num_hours() as f64 / 24.0).max(0.0);
    let ln2 = std::f64::consts::LN_2;
    (-ln2 * age_days / half_life_days).exp().clamp(0.0, 1.0)
}

fn compute_stability(retrieval_count: u64, correction_count: u32) -> f64 {
    let retrievals = retrieval_count as f64;
    let corrections = correction_count as f64;
    let total = retrievals + corrections;
    if total <= 0.0 {
        0.5
    } else {
        (retrievals / total).clamp(0.0, 1.0)
    }
}

fn build_instruction_query_text(model: &simulator_domain::model::ProcessModel) -> String {
    let tasks = model
        .tasks
        .iter()
        .map(|t| t.name.clone())
        .collect::<Vec<_>>()
        .join(", ");
    let resources = model
        .participants
        .iter()
        .chain(model.pools_and_lanes.iter())
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    let task_clause = if tasks.is_empty() {
        String::new()
    } else {
        format!(" Tasks: {tasks}.")
    };
    let resource_clause = if resources.is_empty() {
        String::new()
    } else {
        format!(" Resources: {resources}.")
    };
    format!(
        "Instruct: Retrieve past user preference records relevant for setting simulation parameters in a business process.\nQuery: Process \"{}\".{task_clause}{resource_clause} Need guidance for task durations, resource counts, and costs.",
        model.title
    )
}

fn format_chroma_preamble(scored: &[ScoredPreference]) -> String {
    let mut out = String::from(
        "\n\n## Past User Preferences (SOFT GUIDANCE)\nApply these corrections when the context matches. Small deviations are OK.\n",
    );
    for (i, entry) in scored.iter().enumerate() {
        let record = &entry.record;
        let count_hint = if record.correction_count > 1 {
            format!(" (corrected {}x)", record.correction_count)
        } else {
            String::new()
        };
        let source = if matches!(record.scope, PreferenceScope::Local) {
            "same process"
        } else {
            "similar process"
        };
        out.push_str(&format!(
            "{}. {} for '{}': prefer `{}`{} [{}] (sim={:.2})\n",
            i + 1,
            record.field_kind,
            record.entity_name,
            record.preferred_value,
            count_hint,
            source,
            entry.similarity,
        ));
        if record.variance_score > VARIANCE_ANNOTATION_THRESHOLD {
            out.push_str(
                "   ⚠ This preference varies across corrections — apply with lower confidence.\n",
            );
        }
        if matches!(record.scope, PreferenceScope::Local) {
            out.push_str(
                "   ⚠ User preferences for this slot conflict across processes — apply only to similar contexts.\n",
            );
        }
    }
    out
}

fn model_is_installed(models: &[String], requested: &str) -> bool {
    models.iter().any(|model| model == requested)
}

fn internal_error(error: anyhow::Error) -> (StatusCode, String) {
    (StatusCode::BAD_GATEWAY, error.to_string())
}

#[cfg(test)]
mod tests {
    use super::{
        active_config_snapshot, build_router, handle_cancel_simulation, handle_config,
        handle_export_runs, handle_get_embedding_dim, handle_list_events, handle_list_preferences,
        handle_ollama_models, handle_record_correction, handle_stream_params_v2,
        handle_stream_simulate_v2, handle_update_embedding_dim, handle_update_embedding_model,
        handle_update_model, internal_error, model_is_installed, AppState,
    };
    use arc_swap::ArcSwap;
    use crate::api_types::{EventsListResponse, OllamaModelsResponse, PreferencesListResponse, RecordCorrectionRequest};
    use crate::config::{Config, MAX_EMBEDDING_DIM, MIN_EMBEDDING_DIM};
    use simulator_domain::parameter_set::{ActorParam, Distribution, ImpactSpec, IssueParam, JoinMode, ParameterSet, TaskParam};
    use simulator_domain::ports::llm::LlmClient;
    use simulator_domain::ports::DecisionPolicy;
    use simulator_domain::sim_io::{DistributionSpec, SchedulingMode, SimulationInput, TaskSpec, TimeUnit};
    use simulator_domain::test_utils::FakeLlmClient;
    use simulator_engines::run_monte_carlo;
    use simulator_engines::test_support::FakeDecisionPolicy;
    use axum::body::to_bytes;
    use axum::extract::State;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::Json;
    use std::sync::Arc;
    use tower::util::ServiceExt;
    use tokio::sync::Mutex;

    fn test_state_with_llm(llm: Arc<dyn LlmClient>) -> AppState {
        // Phase G: store the inner chain (FakeDecisionPolicy) as inner_decision_policy.
        // The FallbackDecisionPolicy wrapper is built per-request in
        // handle_stream_simulate_v2 via build_fallback_for_request.
        let inner_decision_policy: Arc<dyn DecisionPolicy> =
            Arc::new(FakeDecisionPolicy::new(vec![]));
        AppState {
            config: Arc::new(ArcSwap::from_pointee(Config {
                ollama_url: "http://localhost:11434".to_string(),
                model: "gpt-oss:20b".to_string(),
                embedding_model: None,
                embedding_dim: 1024,
                scheduling_mode: SchedulingMode::ResourceAware,
                chroma_url: "http://localhost:8080".to_string(),
                chroma_event_collection_prefix: "simulator-learning-events".to_string(),
                chroma_preference_collection_prefix: "simulator-learning-preferences"
                    .to_string(),
                learning_recency_half_life_days: 30.0,
                sim_engine: Default::default(),
            })),
            llm,
            last_simulation: Arc::new(Mutex::new(None)),
            learning: None,
            setup_outcome: Arc::new(simulator_adapters_learning::SetupOutcome {
                chroma_url: "http://localhost:8080".to_string(),
                tenant: simulator_adapters_learning::DEFAULT_TENANT.to_string(),
                database: simulator_adapters_learning::DEFAULT_DATABASE.to_string(),
                embedding_model: None,
                embedding_native_dim: None,
                embedding_target_dim: simulator_domain::EMBEDDING_DIMENSIONS,
                events_collection: None,
                preferences_collection: None,
                heartbeat_ok: false,
                embedding_probe_ok: false,
                diagnostics_probe_ok: false,
                collections_ready: false,
                notes: Vec::new(),
            }),
            uncached_decision_policy: Arc::clone(&inner_decision_policy),
            cancel_registry: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            inner_decision_policy,
        }
    }

    fn test_state() -> AppState {
        test_state_with_llm(Arc::new(FakeLlmClient::new()))
    }

    #[tokio::test]
    async fn cancel_endpoint_flips_token_404s_unknown_and_403s_cross_origin() {
        use axum::extract::{Path, State};
        use axum::http::{header::ORIGIN, HeaderMap, StatusCode};
        use std::sync::atomic::{AtomicBool, Ordering};

        let state = test_state();
        let token: simulator_domain::ports::CancelToken = Arc::new(AtomicBool::new(false));
        state
            .cancel_registry
            .lock()
            .unwrap()
            .insert("sim-1".to_string(), Arc::clone(&token));

        // Known id, no Origin (non-browser) → 200 and the token flips.
        let res = handle_cancel_simulation(
            State(state.clone()),
            HeaderMap::new(),
            Path("sim-1".to_string()),
        )
        .await;
        assert!(res.is_ok());
        assert!(token.load(Ordering::Relaxed), "token must be set after cancel");

        // Unknown id → 404 (benign race: run already finished).
        let res = handle_cancel_simulation(
            State(state.clone()),
            HeaderMap::new(),
            Path("does-not-exist".to_string()),
        )
        .await;
        assert!(matches!(res, Err((StatusCode::NOT_FOUND, _))));

        // Cross-origin browser POST → 403, even for a valid id.
        let mut headers = HeaderMap::new();
        headers.insert(ORIGIN, "http://evil.example.com".parse().unwrap());
        let res = handle_cancel_simulation(
            State(state.clone()),
            headers,
            Path("sim-1".to_string()),
        )
        .await;
        assert!(matches!(res, Err((StatusCode::FORBIDDEN, _))));
    }

    fn valid_parameter_set() -> ParameterSet {
        ParameterSet {
            actors: vec![ActorParam {
                name: "Chef".to_string(),
                count_distribution: Some(Distribution::Fixed { value: 1.0 }),
                cost_distribution: Some(Distribution::Fixed { value: 20.0 }),
                availability_weekly: None,
                queue_discipline: None,
            }],
            tasks: vec![TaskParam {
                task_name: "Bake".to_string(),
                duration: Distribution::Fixed { value: 5.0 },
                unit: "minutes".to_string(),
                resource: Some("Chef".to_string()),
                ignore_duration: false,
                cost_distribution: Some(Distribution::Fixed { value: 0.0 }),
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
            }],
            throughput_per_hour: Some(8.0),
            gateways: Vec::new(),
            simulation_window_minutes: None,
            worker_selection_policy: None,
        }
    }

    #[tokio::test]
    async fn config_snapshot_is_stable_after_runtime_model_change() {
        let active = Arc::new(ArcSwap::from_pointee(Config {
            ollama_url: "http://localhost:11434".to_string(),
            model: "gpt-oss:20b".to_string(),
            embedding_model: None,
            embedding_dim: 1024,
            scheduling_mode: Default::default(),
            chroma_url: "http://localhost:8080".to_string(),
            chroma_event_collection_prefix: "simulator-learning-events".to_string(),
            chroma_preference_collection_prefix: "simulator-learning-preferences".to_string(),
            learning_recency_half_life_days: 30.0,
            sim_engine: Default::default(),
        }));

        let snapshot = active_config_snapshot(&active).await;

        {
            let current = active.load_full();
            let mut new_config = (*current).clone();
            new_config.model = "llama3.2:3b".to_string();
            active.store(Arc::new(new_config));
        }

        assert_eq!(snapshot.model, "gpt-oss:20b");
        assert_eq!(active.load().model, "llama3.2:3b");
    }

    #[test]
    fn model_validation_rejects_unknown_name() {
        let models = vec!["gpt-oss:20b".to_string(), "llama3.2:3b".to_string()];
        assert!(model_is_installed(&models, "gpt-oss:20b"));
        assert!(!model_is_installed(&models, "missing:model"));
    }

    #[tokio::test]
    async fn handle_config_returns_current_model() {
        let state = test_state();
        let Json(response) = handle_config(State(state)).await;
        assert_eq!(response.model, "gpt-oss:20b");
    }

    #[tokio::test]
    async fn build_app_serves_config_and_no_cache_headers() {
        let app = build_router(test_state());
        let response = app
            .oneshot(axum::http::Request::get("/api/config").body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(axum::http::header::CACHE_CONTROL).unwrap(),
            "no-store, no-cache, must-revalidate, max-age=0"
        );
    }

    /// Smoke-test the /api/ollama/status wiring: HTTP 200, valid JSON shape,
    /// default URL always present. This layer is responsible for wiring,
    /// not for probe logic — the probe-module tests
    /// (ollama_health::tests) cover reachability against in-process mock
    /// servers. Here we deliberately point at 127.0.0.1:1 so the test is
    /// hermetic (won't probe whatever happens to be on the dev box's
    /// :11434) and fast (connection refused returns in ms, not the 2s
    /// probe-client timeout).
    #[tokio::test]
    async fn build_app_serves_ollama_status_with_expected_shape() {
        let state = test_state();
        let mut cfg = (*state.config.load_full()).clone();
        cfg.ollama_url = "http://127.0.0.1:1".into();
        state.config.store(Arc::new(cfg));
        let app = build_router(state);
        let response = app
            .oneshot(
                axum::http::Request::get("/api/ollama/status")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(v["overall_reachable"].is_boolean());
        assert!(v["any_reachable"].is_boolean());
        assert!(v["notes"].is_array());
        let urls = v["urls"].as_array().expect("urls is array");
        assert!(!urls.is_empty(), "default URL must always be present");
        let first = &urls[0];
        assert_eq!(first["role"], "default");
        assert!(first["url"].is_string());
        assert!(first["reachable"].is_boolean());
    }

    #[tokio::test]
    async fn build_app_accepts_multipart_upload() {
        let boundary = "X-BOUNDARY";
        let body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"md\"; filename=\"pizza.md\"\r\nContent-Type: text/markdown\r\n\r\n# Pizza\n\n## Process Logic\nBake pizza.\n\r\n--{boundary}--\r\n"
        );
        let app = build_router(test_state());
        let response = app
            .oneshot(
                axum::http::Request::post("/api/upload")
                    .header(
                        axum::http::header::CONTENT_TYPE,
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .body(axum::body::Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    fn make_categorized(inference: Vec<&str>, embedding: Vec<&str>) -> simulator_domain::ports::llm::CategorizedModels {
        simulator_domain::ports::llm::CategorizedModels {
            inference: inference.into_iter().map(|s| s.to_string()).collect(),
            embedding: embedding.into_iter().map(|s| s.to_string()).collect(),
        }
    }

    #[tokio::test]
    async fn handle_ollama_models_returns_categorized_lists() {
        let llm = FakeLlmClient::new();
        llm.enqueue_list_models(Ok(make_categorized(
            vec!["mistral", "gpt-oss:20b"],
            vec!["qwen3-embedding:4b"],
        )));
        let state = test_state_with_llm(Arc::new(llm));
        let Json(response): Json<OllamaModelsResponse> =
            handle_ollama_models(State(state.clone())).await.unwrap();
        assert_eq!(response.current_model, "gpt-oss:20b");
        assert!(response.inference_models.contains(&"mistral".to_string()));
        assert!(response.embedding_models.contains(&"qwen3-embedding:4b".to_string()));
        assert_eq!(response.current_embedding_model, None);
    }

    #[tokio::test]
    async fn handle_update_model_accepts_inference_model() {
        let llm = FakeLlmClient::new();
        llm.enqueue_list_models(Ok(make_categorized(
            vec!["mistral", "gpt-oss:20b"],
            vec![],
        )));
        let state = test_state_with_llm(Arc::new(llm));
        let Json(updated): Json<crate::api_types::ConfigResponse> = handle_update_model(
            State(state.clone()),
            Json(crate::api_types::UpdateModelRequest {
                model: "mistral".to_string(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(updated.model, "mistral");
    }

    #[tokio::test]
    async fn handle_update_model_rejects_unknown_model() {
        let llm = FakeLlmClient::new();
        llm.enqueue_list_models(Ok(make_categorized(vec!["gpt-oss:20b"], vec![])));
        let state = test_state_with_llm(Arc::new(llm));
        let err = handle_update_model(
            State(state),
            Json(crate::api_types::UpdateModelRequest {
                model: "missing".to_string(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn handle_update_embedding_model_sets_and_clears_embedding_model() {
        let llm = FakeLlmClient::new();
        llm.enqueue_list_models(Ok(make_categorized(
            vec![],
            vec!["qwen3-embedding:4b"],
        )));
        let state = test_state_with_llm(Arc::new(llm));
        let Json(response) = handle_update_embedding_model(
            State(state.clone()),
            Json(crate::api_types::UpdateEmbeddingModelRequest {
                model: "qwen3-embedding:4b".to_string(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(response.embedding_model, Some("qwen3-embedding:4b".to_string()));

        // Clear it (no LLM call needed for empty-string clear)
        let Json(cleared) = handle_update_embedding_model(
            State(state),
            Json(crate::api_types::UpdateEmbeddingModelRequest {
                model: "".to_string(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(cleared.embedding_model, None);
    }

    #[tokio::test]
    async fn handle_update_embedding_model_rejects_non_embedding_model() {
        let llm = FakeLlmClient::new();
        llm.enqueue_list_models(Ok(make_categorized(
            vec![],
            vec!["qwen3-embedding:4b"],
        )));
        let state = test_state_with_llm(Arc::new(llm));
        let err = handle_update_embedding_model(
            State(state),
            Json(crate::api_types::UpdateEmbeddingModelRequest {
                model: "not-embedding".to_string(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn handle_update_embedding_dim_updates_config_and_clamps() {
        // test_state's ollama_url is unreachable, so the native-dim probe
        // returns None: no over-native rejection, truncating=false, and (no
        // chroma store) learning_store_rebuilt=false.
        let state = test_state();

        let Json(resp) = handle_update_embedding_dim(
            State(state.clone()),
            Json(crate::api_types::UpdateEmbeddingDimRequest { dim: 512 }),
        )
        .await
        .unwrap();
        assert_eq!(resp.embedding_dim, 512);
        assert_eq!(resp.native_dim, None);
        assert!(!resp.truncating);
        assert!(!resp.learning_store_rebuilt);
        // Runtime config was actually updated.
        assert_eq!(state.config.load().embedding_dim, 512);

        // Below-minimum requests clamp up to MIN_EMBEDDING_DIM.
        let Json(clamped) = handle_update_embedding_dim(
            State(state.clone()),
            Json(crate::api_types::UpdateEmbeddingDimRequest { dim: 1 }),
        )
        .await
        .unwrap();
        assert_eq!(clamped.embedding_dim, MIN_EMBEDDING_DIM);
        assert_eq!(state.config.load().embedding_dim, MIN_EMBEDDING_DIM);
    }

    #[tokio::test]
    async fn handle_get_embedding_dim_reports_bounds() {
        let state = test_state();
        let Json(info) = handle_get_embedding_dim(State(state)).await;
        assert_eq!(info.min_dim, MIN_EMBEDDING_DIM);
        assert_eq!(info.max_dim, MAX_EMBEDDING_DIM);
        // Ollama unreachable in tests → native dimension cannot be probed.
        assert_eq!(info.native_dim, None);
    }

    #[tokio::test]
    async fn handle_export_runs_returns_not_found_without_simulation() {
        let state = test_state();
        let response = handle_export_runs(State(state)).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn handle_export_runs_returns_text_when_simulation_exists() {
        let state = test_state();
        let model = simulator_domain::model::ProcessModel {
            title: "Pizza".to_string(),
            tasks: vec![simulator_domain::model::ProcessElement {
                name: "Bake".to_string(),
                element_type: "Task".to_string(),
            }],
            ..Default::default()
        };
        let input = SimulationInput {
            tasks: vec![TaskSpec {
                task_name: "Bake".to_string(),
                distribution: DistributionSpec::Fixed { value: 5.0 },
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
            }],
            ..Default::default()
        };
        *state.last_simulation.lock().await = Some(run_monte_carlo(&model, &input, 1));

        let response = handle_export_runs(State(state)).await;
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn handle_list_preferences_returns_service_unavailable_when_chroma_none() {
        let state = test_state();
        let result: Result<Json<PreferencesListResponse>, (StatusCode, String)> =
            handle_list_preferences(State(state)).await;
        assert!(result.is_err());
        let (status, _) = result.unwrap_err();
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn handle_list_events_returns_service_unavailable_when_chroma_none() {
        let state = test_state();
        let result: Result<Json<EventsListResponse>, (StatusCode, String)> =
            handle_list_events(State(state)).await;
        assert!(result.is_err());
        let (status, _) = result.unwrap_err();
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn handle_clear_chroma_rejects_cross_origin_post() {
        // CSRF regression: a POST with `Origin: http://evil.com` must be
        // rejected with 403 before any clear attempt, even when chroma_store
        // is None (the Origin check runs first).
        use super::handle_clear_chroma;
        use axum::http::{header::ORIGIN, HeaderMap, HeaderValue};

        let state = test_state();
        let mut headers = HeaderMap::new();
        headers.insert(ORIGIN, HeaderValue::from_static("http://evil.com"));

        let result = handle_clear_chroma(State(state), headers).await;
        assert!(result.is_err());
        let (status, message) = result.unwrap_err();
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(
            message.contains("cross-origin"),
            "expected a cross-origin rejection message, got: {message:?}",
        );
    }

    #[tokio::test]
    async fn handle_clear_chroma_allows_same_origin_localhost_post() {
        // Positive case: a same-origin localhost POST (Origin authority matches
        // the Host header) must pass the Origin check. With `chroma_store =
        // None` in test_state, the handler then returns 503 — proving that the
        // Origin gate did not block us.
        use super::handle_clear_chroma;
        use axum::http::{
            header::{HOST, ORIGIN},
            HeaderMap, HeaderValue,
        };

        let state = test_state();
        let mut headers = HeaderMap::new();
        headers.insert(ORIGIN, HeaderValue::from_static("http://localhost:3001"));
        headers.insert(HOST, HeaderValue::from_static("localhost:3001"));

        let result = handle_clear_chroma(State(state), headers).await;
        assert!(result.is_err());
        let (status, _) = result.unwrap_err();
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "expected 503 from the chroma_store=None path, not a 403 from Origin gate",
        );
    }

    #[tokio::test]
    async fn handle_clear_chroma_allows_same_origin_lan_post() {
        // The LAN-deployment regression: when the server is reached by a
        // non-loopback address, the page's Origin is that LAN authority and so
        // is Host. Same-origin → must pass the gate (503 from the None store,
        // not a 403). The old loopback-only allowlist 403'd this case.
        use super::handle_clear_chroma;
        use axum::http::{
            header::{HOST, ORIGIN},
            HeaderMap, HeaderValue,
        };

        let state = test_state();
        let mut headers = HeaderMap::new();
        headers.insert(ORIGIN, HeaderValue::from_static("http://192.168.1.50:3001"));
        headers.insert(HOST, HeaderValue::from_static("192.168.1.50:3001"));

        let result = handle_clear_chroma(State(state), headers).await;
        assert!(result.is_err());
        let (status, _) = result.unwrap_err();
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "LAN same-origin POST must pass the Origin gate (regression for the loopback-only bug)",
        );
    }

    #[tokio::test]
    async fn handle_clear_chroma_allows_post_with_no_origin_header() {
        // Non-browser clients (curl, integration tests, CLI workflows) don't
        // send an Origin header. Those must pass the Origin gate.
        use super::handle_clear_chroma;
        use axum::http::HeaderMap;

        let state = test_state();
        let headers = HeaderMap::new();

        let result = handle_clear_chroma(State(state), headers).await;
        assert!(result.is_err());
        let (status, _) = result.unwrap_err();
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "expected 503 from the chroma_store=None path, not a 403 from Origin gate",
        );
    }

    #[test]
    fn is_same_origin_accepts_matching_authority_rejects_mismatches() {
        use super::is_same_origin;
        use axum::http::{
            header::{HOST, ORIGIN},
            HeaderMap, HeaderValue,
        };

        // Helper: build a HeaderMap from optional Origin / Host values.
        fn hm(origin: Option<&'static str>, host: Option<&'static str>) -> HeaderMap {
            let mut h = HeaderMap::new();
            if let Some(o) = origin {
                h.insert(ORIGIN, HeaderValue::from_static(o));
            }
            if let Some(host_val) = host {
                h.insert(HOST, HeaderValue::from_static(host_val));
            }
            h
        }

        // No Origin → non-browser client, always allowed.
        assert!(is_same_origin(&hm(None, None)));
        assert!(is_same_origin(&hm(None, Some("localhost:3001"))));

        // Same-origin: Origin authority equals Host. Works for loopback AND LAN.
        assert!(is_same_origin(&hm(
            Some("http://localhost:3001"),
            Some("localhost:3001")
        )));
        assert!(is_same_origin(&hm(
            Some("http://127.0.0.1:3001"),
            Some("127.0.0.1:3001")
        )));
        assert!(is_same_origin(&hm(
            Some("http://192.168.1.50:3001"),
            Some("192.168.1.50:3001")
        )));
        // https scheme is also fine as long as the authority matches.
        assert!(is_same_origin(&hm(
            Some("https://192.168.1.50:3001"),
            Some("192.168.1.50:3001")
        )));

        // Cross-origin: Origin authority differs from Host → rejected.
        assert!(!is_same_origin(&hm(
            Some("http://evil.com"),
            Some("192.168.1.50:3001")
        )));
        // Bypass attempt: attacker host that merely prefixes our host.
        assert!(!is_same_origin(&hm(
            Some("http://localhost.evil.com:3001"),
            Some("localhost:3001")
        )));
        // Origin present but Host missing → cannot confirm same-origin → reject.
        assert!(!is_same_origin(&hm(Some("http://localhost:3001"), None)));
        // Empty Origin string → reject.
        assert!(!is_same_origin(&hm(Some(""), Some("localhost:3001"))));
        // Port mismatch on the same host → different origin → reject.
        assert!(!is_same_origin(&hm(
            Some("http://localhost:9999"),
            Some("localhost:3001")
        )));
    }

    #[tokio::test]
    async fn handle_record_correction_rejects_invalid_requests_before_network_work() {
        let state = test_state();

        let err = handle_record_correction(
            State(state.clone()),
            Json(RecordCorrectionRequest {
                process_title: String::new(),
                field_key: "general:throughput".to_string(),
                field_label: "Throughput".to_string(),
                ai_value: "10".to_string(),
                user_value: "12".to_string(),
                entity_type: "general".to_string(),
                entity_name: String::new(),
                field_kind: "throughput_per_hour".to_string(),
                idempotency_key: String::new(),
                model_name: String::new(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.0, StatusCode::BAD_REQUEST);

        let err = handle_record_correction(
            State(state.clone()),
            Json(RecordCorrectionRequest {
                process_title: "Pizza".to_string(),
                field_key: String::new(),
                field_label: "Throughput".to_string(),
                ai_value: "10".to_string(),
                user_value: "12".to_string(),
                entity_type: "general".to_string(),
                entity_name: String::new(),
                field_kind: "throughput_per_hour".to_string(),
                idempotency_key: String::new(),
                model_name: String::new(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.0, StatusCode::BAD_REQUEST);

        let err = handle_record_correction(
            State(state),
            Json(RecordCorrectionRequest {
                process_title: "Pizza".to_string(),
                field_key: "general:throughput".to_string(),
                field_label: String::new(),
                ai_value: "10".to_string(),
                user_value: "10".to_string(),
                entity_type: "general".to_string(),
                entity_name: String::new(),
                field_kind: "throughput_per_hour".to_string(),
                idempotency_key: String::new(),
                model_name: String::new(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn stream_handlers_emit_expected_output_with_stubbed_backends() {
        // Enqueue the two LLM responses that generate_parameters needs for a
        // single-cycle happy path: generator produces a valid set, validator
        // returns a no-op patch confirming it is complete.
        let generator_response = serde_json::json!({
            "actors": [
                {"name": "Chef", "count_distribution": {"type": "fixed", "value": 1.0},
                 "cost_distribution": {"type": "normal", "mean": 25.0, "stddev": 5.0}}
            ],
            "tasks": [
                {"task_name": "Bake", "duration": {"type": "fixed", "value": 5.0},
                 "unit": "minutes", "resource": "Chef",
                 "cost_distribution": {"type": "normal", "mean": 5.0, "stddev": 1.0},
                 "issues": [{"chance_pct": 5.0, "description": "Delay",
                              "impact": {"type": "delay_minutes", "value": 1.0}}],
                 "dependencies": [], "conditions": [], "branch_dependencies": [],
                 "ignore_duration": false}
            ],
            "throughput_per_hour": 8.0,
            "gateways": []
        })
        .to_string();
        let validator_response = serde_json::json!({
            "patch": {"actors": [], "tasks": [], "throughput_per_hour": null, "gateways": []},
            "approved_removals": [],
            "generator_followups": []
        })
        .to_string();
        let llm = FakeLlmClient::new();
        llm.enqueue_chat(generator_response);
        llm.enqueue_chat(validator_response);
        let state = test_state_with_llm(Arc::new(llm));

        let model_dto = crate::api_types::ProcessModelDto {
            title: "Pizza".to_string(),
            overview: String::new(),
            participants: Vec::new(),
            pools_and_lanes: vec!["Chef".to_string()],
            tasks: vec![crate::api_types::ProcessElementDto {
                name: "Bake".to_string(),
                element_type: "Task".to_string(),
            }],
            events: Vec::new(),
            gateways: Vec::new(),
            flows: Vec::new(),
            message_flows: Vec::new(),
            data_objects: Vec::new(),
            process_logic: "Chef bakes pizza".to_string(),
            summary: String::new(),
            raw_xml: None,
            changes: None,
            n_runs: 1,
            expected_actor_names: vec!["Chef".to_string()],
            graph: None,
        };

        let params_body = to_bytes(
            handle_stream_params_v2(
                State(state.clone()),
                Json(crate::api_types::ParamsRequest {
                    model: model_dto.clone(),
                    engine: None,
                }),
            )
            .await
            .into_response()
            .into_body(),
            usize::MAX,
        )
            .await
            .unwrap();
        let params_text = String::from_utf8_lossy(&params_body);
        assert!(params_text.contains("params_json"));
        assert!(params_text.contains("diagnostics"));

        let simulate_body = to_bytes(
            handle_stream_simulate_v2(
                State(state.clone()),
                Json(crate::api_types::SimulateRequestV2 {
                    model: model_dto,
                    parameter_set: valid_parameter_set(),
                    runs: Some(1),
                    engine: None,
                    agentic_gateway_mode: None,
                    agentic_refusal_enabled: None,
                    agentic_pace_enabled: None,
                    agentic_narration_enabled: None,
                    agentic_num_ctx: None,
                    agentic_think_budget: None,
                    agentic_realism_strength: None,
                    agentic_cache_enabled: None,
                }),
            )
            .await
            .into_response()
            .into_body(),
            usize::MAX,
        )
            .await
            .unwrap();
        let simulate_text = String::from_utf8_lossy(&simulate_body);
        assert!(simulate_text.contains("Simulation Runs"));
        assert!(state.last_simulation.lock().await.is_some());
    }

    #[test]
    fn internal_error_maps_to_bad_gateway() {
        let (status, message) = internal_error(anyhow::anyhow!("upstream failed"));
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert!(message.contains("upstream failed"));
    }

    #[tokio::test]
    async fn build_learnings_preamble_returns_empty_without_chroma_store() {
        // Post-Phase-6: with chroma_store = None, the preamble is empty and a
        // WARNING is logged. This test pins the "no silent JSON fallback"
        // contract established by C3 — a regression here would reintroduce the
        // fallback behavior we just removed.
        let state = test_state();
        let model = simulator_domain::model::ProcessModel::default();
        let preamble = super::build_learnings_preamble(&state, &model).await;
        assert!(
            preamble.is_empty(),
            "expected empty preamble when chroma_store is None, got: {preamble:?}"
        );
    }

    // ── Pure scoring helpers ────────────────────────────────────────────────

    #[test]
    fn cosine_similarity_from_distance_handles_canonical_and_drifted_inputs() {
        use super::cosine_similarity_from_distance;
        // Perfect match: distance 0 → similarity 1.
        assert!((cosine_similarity_from_distance(0.0) - 1.0).abs() < 1e-9);
        // Cosine distance bounded at 2 (opposite vectors): clamped to 0.
        assert_eq!(cosine_similarity_from_distance(2.0), 0.0);
        // Mid-range: 1.0 → 0.0 similarity.
        assert!((cosine_similarity_from_distance(1.0) - 0.0).abs() < 1e-9);
        // Numerical drift below 0 → clamp upward to 1.0 (the upper-bound clamp).
        assert_eq!(cosine_similarity_from_distance(-0.0001), 1.0);
        // Drift above 2 → clamp downward to 0.0 (the lower-bound clamp).
        assert_eq!(cosine_similarity_from_distance(2.5), 0.0);
    }

    #[test]
    fn recency_weight_decays_geometrically_per_half_life() {
        use chrono::{Duration, TimeZone, Utc};
        use super::recency_weight;
        let now = Utc.with_ymd_and_hms(2026, 4, 30, 12, 0, 0).unwrap();

        // age = 0 → weight = exp(0) = 1.
        let now_ts = now.to_rfc3339();
        let w_now = recency_weight(&now_ts, &now, 30.0);
        assert!((w_now - 1.0).abs() < 1e-9);

        // age = half_life → weight = exp(-ln2) = 0.5.
        let half_life_ago = (now - Duration::days(30)).to_rfc3339();
        let w_half = recency_weight(&half_life_ago, &now, 30.0);
        assert!((w_half - 0.5).abs() < 1e-3);

        // Very old age → weight collapses toward 0.
        let ancient = (now - Duration::days(365 * 10)).to_rfc3339();
        let w_old = recency_weight(&ancient, &now, 30.0);
        assert!(w_old < 1e-6);
    }

    #[test]
    fn recency_weight_falls_back_to_now_when_timestamp_unparseable() {
        use chrono::{TimeZone, Utc};
        use super::recency_weight;
        // Hits the `unwrap_or(*now)` fallback — non-RFC3339 input produces age=0
        // and therefore weight=1.0 rather than crashing.
        let now = Utc.with_ymd_and_hms(2026, 4, 30, 12, 0, 0).unwrap();
        let weight = recency_weight("not-a-date", &now, 30.0);
        assert!((weight - 1.0).abs() < 1e-9);
    }

    #[test]
    fn recency_weight_treats_future_timestamps_as_age_zero() {
        // `.max(0.0)` on age_days ensures clock skew or future events don't
        // produce weights > 1.
        use chrono::{Duration, TimeZone, Utc};
        use super::recency_weight;
        let now = Utc.with_ymd_and_hms(2026, 4, 30, 12, 0, 0).unwrap();
        let future = (now + Duration::days(7)).to_rfc3339();
        let weight = recency_weight(&future, &now, 30.0);
        assert!((weight - 1.0).abs() < 1e-9);
    }

    #[test]
    fn compute_stability_returns_default_when_no_signals() {
        use super::compute_stability;
        // (0, 0) → total ≤ 0 → returns the 0.5 sentinel (the if-branch).
        assert_eq!(compute_stability(0, 0), 0.5);
    }

    #[test]
    fn compute_stability_saturates_at_endpoints_and_scales_linearly() {
        use super::compute_stability;
        // All retrievals, no corrections → fully stable.
        assert_eq!(compute_stability(10, 0), 1.0);
        // All corrections, no retrievals → unstable.
        assert_eq!(compute_stability(0, 5), 0.0);
        // Mixed: 3 / (3+1) = 0.75.
        assert!((compute_stability(3, 1) - 0.75).abs() < 1e-9);
    }

    // ── build_instruction_query_text: 4-way clause matrix ───────────────────

    #[test]
    fn build_instruction_query_text_omits_clauses_for_empty_model() {
        use super::build_instruction_query_text;
        let model = simulator_domain::model::ProcessModel {
            title: "Empty".into(),
            ..Default::default()
        };
        let text = build_instruction_query_text(&model);
        // Title surfaces; neither Tasks nor Resources clause appears.
        assert!(text.contains("Process \"Empty\""));
        assert!(!text.contains("Tasks:"));
        assert!(!text.contains("Resources:"));
    }

    #[test]
    fn build_instruction_query_text_emits_only_present_clauses() {
        use super::build_instruction_query_text;
        use simulator_domain::model::ProcessElement;
        let tasks_only = simulator_domain::model::ProcessModel {
            title: "T".into(),
            tasks: vec![ProcessElement { name: "Take Order".into(), element_type: "task".into() }],
            ..Default::default()
        };
        let text = build_instruction_query_text(&tasks_only);
        assert!(text.contains("Tasks: Take Order."));
        assert!(!text.contains("Resources:"));

        // Resources branch is fed by participants + pools_and_lanes chained.
        let resources_only = simulator_domain::model::ProcessModel {
            title: "R".into(),
            participants: vec!["Customer".into()],
            pools_and_lanes: vec!["Bar".into()],
            ..Default::default()
        };
        let text = build_instruction_query_text(&resources_only);
        assert!(!text.contains("Tasks:"));
        assert!(text.contains("Resources: Customer, Bar."));
    }

    // ── format_chroma_preamble: header + per-entry decorations ──────────────

    fn make_scored(
        field_kind: &str,
        entity_name: &str,
        preferred: &str,
        correction_count: u32,
        variance_score: f64,
        scope: super::PreferenceScope,
        similarity: f64,
    ) -> super::ScoredPreference {
        super::ScoredPreference {
            record: simulator_adapters_learning::ChromaPreferenceRecord {
                match_key: "k".into(),
                process_title: "P".into(),
                entity_type: "task".into(),
                entity_name: entity_name.into(),
                field_kind: field_kind.into(),
                preferred_value: preferred.into(),
                correction_count,
                retrieval_count: 0,
                avg_confidence: 0.5,
                variance_score,
                scope,
                scope_confidence: 0.5,
                source_process_titles: vec![],
                last_seen_at: "2026-04-01T00:00:00Z".into(),
            },
            score: 0.0,
            similarity,
        }
    }

    #[test]
    fn format_chroma_preamble_emits_header_only_when_scored_is_empty() {
        use super::format_chroma_preamble;
        let out = format_chroma_preamble(&[]);
        assert!(out.contains("Past User Preferences (SOFT GUIDANCE)"));
        // No numbered entries.
        assert!(!out.contains("1. "));
    }

    #[test]
    fn format_chroma_preamble_appends_correction_count_and_global_label() {
        use super::format_chroma_preamble;
        let scored = vec![make_scored(
            "task_duration_distribution",
            "Take Order",
            "Fixed(value=5)",
            3,                                 // > 1 → emits "(corrected 3x)"
            0.1,                               // ≤ threshold → no variance warning
            super::PreferenceScope::Global,    // → "similar process"
            0.92,
        )];
        let out = format_chroma_preamble(&scored);
        assert!(out.contains("(corrected 3x)"));
        assert!(out.contains("[similar process]"));
        assert!(out.contains("(sim=0.92)"));
        assert!(!out.contains("varies across corrections"));
        assert!(!out.contains("conflict across processes"));
    }

    #[test]
    fn format_chroma_preamble_omits_count_hint_when_correction_count_is_one() {
        use super::format_chroma_preamble;
        let scored = vec![make_scored(
            "task_duration_distribution", "Take Order", "Fixed(5)", 1, 0.0,
            super::PreferenceScope::Global, 0.5,
        )];
        let out = format_chroma_preamble(&scored);
        // Single correction → no "(corrected Nx)" suffix.
        assert!(!out.contains("(corrected"));
    }

    #[test]
    fn format_chroma_preamble_appends_variance_warning_when_above_threshold() {
        use super::format_chroma_preamble;
        // VARIANCE_ANNOTATION_THRESHOLD = 0.3 → use 0.5 to trigger the warning.
        let scored = vec![make_scored(
            "task_duration_distribution", "Take Order", "Fixed(5)", 4, 0.5,
            super::PreferenceScope::Global, 0.7,
        )];
        let out = format_chroma_preamble(&scored);
        assert!(out.contains("varies across corrections"));
    }

    #[test]
    fn format_chroma_preamble_marks_local_scope_with_same_process_and_warning() {
        use super::format_chroma_preamble;
        let scored = vec![make_scored(
            "task_duration_distribution", "Take Order", "Fixed(5)", 2, 0.0,
            super::PreferenceScope::Local, 0.8,
        )];
        let out = format_chroma_preamble(&scored);
        assert!(out.contains("[same process]"));
        assert!(out.contains("conflict across processes"));
    }

    // ── More pure helpers + early-return branches ───────────────────────────

    #[test]
    fn sanitize_sse_data_strips_carriage_returns_only() {
        use super::sanitize_sse_data;
        // CRs are stripped so an SSE "data:" line never gets cut short by a stray \r.
        assert_eq!(sanitize_sse_data("a\r\nb"), "a\nb");
        assert_eq!(sanitize_sse_data("\r\r\r"), "");
        // Other whitespace and the LF terminator survive unchanged.
        assert_eq!(sanitize_sse_data("a\tb\nc"), "a\tb\nc");
        // No CRs at all → identity (the no-op branch of String::replace).
        assert_eq!(sanitize_sse_data("plain"), "plain");
    }

    #[tokio::test]
    async fn handle_update_model_rejects_empty_string() {
        // Hits the `if requested.is_empty()` early return at line 339-343.
        let state = test_state();
        let resp = handle_update_model(
            State(state),
            Json(crate::api_types::UpdateModelRequest { model: "   ".into() }),
        )
        .await;
        let (status, body) = resp.expect_err("expected empty-string rejection");
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body.contains("cannot be empty"));
    }

    #[tokio::test]
    async fn handle_stream_params_v2_emits_error_event_when_agent_loop_fails() {
        // Empty FakeLlmClient → first chat_stream call returns an error, which
        // causes generate_parameters to fail. The stream handler should emit an
        // `agent_status` event with status="error". This covers the Err arm of
        // the `match generate_parameters` block.
        let state = test_state_with_llm(Arc::new(FakeLlmClient::new()));

        let model_dto = crate::api_types::ProcessModelDto {
            title: "Pizza".into(),
            overview: String::new(),
            participants: vec![],
            pools_and_lanes: vec!["Chef".into()],
            tasks: vec![crate::api_types::ProcessElementDto {
                name: "Bake".into(),
                element_type: "Task".into(),
            }],
            events: vec![],
            gateways: vec![],
            flows: vec![],
            message_flows: vec![],
            data_objects: vec![],
            process_logic: "x".into(),
            summary: String::new(),
            raw_xml: None,
            changes: None,
            n_runs: 1,
            expected_actor_names: vec!["Chef".into()],
            graph: None,
        };

        let body = to_bytes(
            handle_stream_params_v2(
                State(state),
                Json(crate::api_types::ParamsRequest { model: model_dto, engine: None }),
            )
            .await
            .into_response()
            .into_body(),
            usize::MAX,
        )
        .await
        .unwrap();
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("\"status\":\"error\""));
        // The diagnostics event from the happy path must NOT appear.
        assert!(!text.contains("\"event\": \"diagnostics\""));
    }

    #[tokio::test]
    async fn handle_record_correction_returns_503_when_chroma_store_is_none() {
        // Provide a request that passes ALL validation early-returns, then check
        // the `let Some(learning) = state.learning.clone() else` branch —
        // the test_state has learning=None so this 503 path is the only reachable
        // terminus.
        let state = test_state();
        let req = RecordCorrectionRequest {
            process_title: "Order Pizza".into(),
            field_key: "task:bake-pizza:duration".into(),
            field_label: "Duration for Bake Pizza".into(),
            ai_value: "Normal(5,1)".into(),
            user_value: "Fixed(value=5)".into(),
            entity_type: "task".into(),
            entity_name: "Bake Pizza".into(),
            field_kind: "task_duration_distribution".into(),
            idempotency_key: String::new(),
            model_name: "gpt-oss:20b".into(),
        };
        let resp = handle_record_correction(State(state), Json(req)).await;
        let (status, body) = resp.expect_err("expected 503");
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(body.contains("Learning storage is unavailable"));
    }

    #[tokio::test]
    async fn handle_chroma_status_reports_offline_state_when_chroma_unconfigured() {
        // test_state() points setup_outcome.chroma_url at localhost:8080, which
        // is exactly where developers running this project keep their Chroma
        // container — that would make handle_chroma_status' live heartbeat probe
        // succeed and flip the test result depending on what's running on the
        // host. Build a custom state pinned at 127.0.0.1:1 (refused
        // immediately) so the offline path is deterministic.
        // Phase G: store the inner chain as inner_decision_policy.
        let inner_decision_policy: Arc<dyn DecisionPolicy> =
            Arc::new(FakeDecisionPolicy::new(vec![]));
        let state = AppState {
            config: Arc::new(ArcSwap::from_pointee(Config {
                ollama_url: "http://localhost:11434".to_string(),
                model: "gpt-oss:20b".to_string(),
                embedding_model: None,
                embedding_dim: 1024,
                scheduling_mode: SchedulingMode::ResourceAware,
                chroma_url: "http://127.0.0.1:1".to_string(),
                chroma_event_collection_prefix: "simulator-learning-events".to_string(),
                chroma_preference_collection_prefix: "simulator-learning-preferences"
                    .to_string(),
                learning_recency_half_life_days: 30.0,
                sim_engine: Default::default(),
            })),
            llm: Arc::new(FakeLlmClient::new()),
            last_simulation: Arc::new(Mutex::new(None)),
            learning: None,
            setup_outcome: Arc::new(simulator_adapters_learning::SetupOutcome {
                chroma_url: "http://127.0.0.1:1".to_string(),
                tenant: simulator_adapters_learning::DEFAULT_TENANT.to_string(),
                database: simulator_adapters_learning::DEFAULT_DATABASE.to_string(),
                embedding_model: None,
                embedding_native_dim: None,
                embedding_target_dim: simulator_domain::EMBEDDING_DIMENSIONS,
                events_collection: None,
                preferences_collection: None,
                heartbeat_ok: false,
                embedding_probe_ok: false,
                diagnostics_probe_ok: false,
                collections_ready: false,
                notes: Vec::new(),
            }),
            uncached_decision_policy: Arc::clone(&inner_decision_policy),
            cancel_registry: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            inner_decision_policy,
        };
        let Json(resp) = super::handle_chroma_status(State(state)).await;
        // Cache fields surface verbatim from setup_outcome.
        assert_eq!(resp.chroma_url, "http://127.0.0.1:1");
        assert_eq!(resp.tenant, simulator_adapters_learning::DEFAULT_TENANT);
        // Heartbeat probe must report offline since :1 refuses connections.
        assert!(!resp.heartbeat_ok);
        // Stats counters default to 0 when no store is attached.
        assert_eq!(resp.failed_embeddings_since_start, 0);
        assert_eq!(resp.collection_reopens_since_start, 0);
        // collections_ready requires (a) startup ok AND (b) live heartbeat AND
        // (c) live collections — heartbeat alone is enough to fail this.
        assert!(!resp.collections_ready);
    }

    // ─────────────────────────────────────────────────────────────────────────
    // ABS integration tests
    // ─────────────────────────────────────────────────────────────────────────

    fn abs_model_dto() -> crate::api_types::ProcessModelDto {
        crate::api_types::ProcessModelDto {
            title: "Pizza".to_string(),
            overview: String::new(),
            participants: vec!["Chef".to_string()],
            pools_and_lanes: Vec::new(),
            tasks: vec![crate::api_types::ProcessElementDto {
                name: "Bake".to_string(),
                element_type: "Task".to_string(),
            }],
            events: Vec::new(),
            gateways: Vec::new(),
            flows: Vec::new(),
            message_flows: Vec::new(),
            data_objects: Vec::new(),
            process_logic: "Chef bakes pizza".to_string(),
            summary: String::new(),
            raw_xml: None,
            changes: None,
            n_runs: 1,
            expected_actor_names: vec!["Chef".to_string()],
            graph: None,
        }
    }

    /// Helper: run the simulate handler with a given engine kind string and
    /// return the raw SSE body as a string.
    async fn run_simulate_with_engine(
        state: AppState,
        engine: Option<simulator_domain::ports::SimulationEngineKind>,
    ) -> String {
        let body = to_bytes(
            handle_stream_simulate_v2(
                State(state),
                Json(crate::api_types::SimulateRequestV2 {
                    model: abs_model_dto(),
                    parameter_set: valid_parameter_set(),
                    runs: Some(1),
                    engine,
                    agentic_gateway_mode: None,
                    agentic_refusal_enabled: None,
                    agentic_pace_enabled: None,
                    agentic_narration_enabled: None,
                    agentic_num_ctx: None,
                    agentic_think_budget: None,
                    agentic_realism_strength: None,
                    agentic_cache_enabled: None,
                }),
            )
            .await
            .into_response()
            .into_body(),
            usize::MAX,
        )
        .await
        .unwrap();
        String::from_utf8_lossy(&body).to_string()
    }

    #[tokio::test]
    async fn simulate_v2_with_engine_agentic_returns_agentic_decisions() {
        // Agentic engine with no Ollama (embedding_model: None → affinity=None →
        // fallback mode) should still complete and produce Agentic Decisions in the
        // markdown output.
        let state = test_state(); // embedding_model: None → no Ollama needed
        let text = run_simulate_with_engine(
            state,
            Some(simulator_domain::ports::SimulationEngineKind::Agentic),
        )
        .await;
        assert!(
            text.contains("Agentic Decisions"),
            "Agentic run should include 'Agentic Decisions' section; got:\n{text}"
        );
        assert!(
            text.contains("Simulation Runs"),
            "Agentic output should still have run table"
        );
    }

    #[tokio::test]
    async fn simulate_v2_with_no_engine_falls_back_to_des() {
        // No engine field → uses server default (Des) → no Agentic Decisions.
        let state = test_state();
        let text = run_simulate_with_engine(state, None).await;
        assert!(
            text.contains("Simulation Runs"),
            "DES output should have run table"
        );
        assert!(
            !text.contains("Agentic Decisions"),
            "DES run should NOT include Agentic Decisions"
        );
    }

    #[tokio::test]
    async fn simulate_v2_with_agentic_and_no_ollama_uses_role_fallback() {
        // embedding_model: None → precompute_actor_task_affinity returns None →
        // agentic engine uses role-eligibility fallback. Should complete with fallback note.
        let state = test_state(); // has embedding_model: None
        let text = run_simulate_with_engine(
            state,
            Some(simulator_domain::ports::SimulationEngineKind::Agentic),
        )
        .await;
        // The markdown should contain the fallback note.
        assert!(
            text.contains("fallback mode"),
            "Should mention fallback mode when Ollama unavailable; got:\n{text}"
        );
    }

    #[tokio::test]
    async fn simulate_v2_seed_produces_identical_agentic_output_across_two_calls() {
        let state = test_state();

        // Run 1.
        let text1 = run_simulate_with_engine(
            state.clone(),
            Some(simulator_domain::ports::SimulationEngineKind::Agentic),
        )
        .await;

        // Run 2 — same state, same input.
        let text2 = run_simulate_with_engine(
            state,
            Some(simulator_domain::ports::SimulationEngineKind::Agentic),
        )
        .await;

        // The `sim_id` SSE event carries a fresh per-request UUID (the cancel
        // handle) and is therefore intentionally non-deterministic. Strip that
        // event before comparing — the determinism guarantee is about the
        // simulation OUTPUT, not the per-request cancel id.
        let strip_sim_id = |s: &str| -> String {
            s.split("\n\n")
                .filter(|chunk| !chunk.starts_with("event: sim_id"))
                .collect::<Vec<_>>()
                .join("\n\n")
        };

        // Both outputs should be identical (deterministic agentic engine).
        assert_eq!(
            strip_sim_id(&text1),
            strip_sim_id(&text2),
            "Agentic output should be byte-identical across two calls with the same input"
        );
    }
}
