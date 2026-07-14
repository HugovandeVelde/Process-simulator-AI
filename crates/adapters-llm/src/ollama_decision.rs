//! `OllamaDecisionPolicy` — LLM adapter for the agentic engine's gateway
//! decisions. Owns its own `reqwest::Client` (does **not** use the existing
//! `LlmClient` port, whose `ChatOptions` lacks `num_ctx` and whose streaming
//! `OllamaChatChunk` strips `done_reason`).
//!
//! Sync API; bridges async-to-sync internally via
//! `tokio::task::block_in_place(|| Handle::current().block_on(async))`.
//! **Requires the multi-thread tokio runtime** that axum uses by default.
//! Single-thread runtimes panic; this is documented in spec §4.1 and
//! enforced by a unit test below.
//!
//! See `docs/superpowers/specs/2026-05-13-agentic-simulation-engine-design.md`
//! §4.1, §4.5, §5.3, §8.1 for the full design.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use simulator_domain::ports::{
    Decision, DecisionContext, DecisionError, DecisionKind, DecisionMode, DecisionPolicy,
    DecisionTrace, PaceAction, TokenUsage,
};

pub struct OllamaDecisionPolicy {
    http: reqwest::Client,
    url_default: String,
    /// Phase 4: optional Mode-A-dedicated Ollama instance URL.
    /// Read from `PS_AGENTIC_MODE_A_OLLAMA_URL`. Falls back to `url_default` when `None`.
    url_mode_a: Option<String>,
    /// Phase 4: optional Mode-B-dedicated Ollama instance URL.
    /// Read from `PS_AGENTIC_MODE_B_OLLAMA_URL`. Falls back to `url_default` when `None`.
    url_mode_b: Option<String>,
    model: String,
    num_ctx: u32,
    num_predict: u32,
}

/// Global counter of Ollama bridge calls started, across all simulations.
/// Monotonic; the SSE layer captures a baseline at simulation start and reports
/// the delta as live progress (also surfaces a runaway: a single run whose
/// count climbs without bound). `Relaxed` is fine — it's a progress signal, not
/// a synchronization point.
pub static OLLAMA_BRIDGE_CALL_COUNT: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Read the global Ollama bridge call count (calls started since process start).
pub fn ollama_bridge_call_count() -> u64 {
    OLLAMA_BRIDGE_CALL_COUNT.load(std::sync::atomic::Ordering::Relaxed)
}

/// Dedicated tokio runtime for Ollama HTTP calls, isolated from the ambient
/// (axum / test) runtime. Lazily built on first use. Having its own IO driver
/// and worker threads is what lets a blocked ambient worker still get its HTTP
/// response — see `OllamaDecisionPolicy::call_ollama_async` for the deadlock
/// this fixes. Two worker threads is plenty: this runtime only drives short
/// HTTP request/response futures.
fn ollama_bridge_runtime() -> &'static tokio::runtime::Runtime {
    static RT: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("ollama-bridge")
            .build()
            .expect("failed to build dedicated ollama-bridge runtime")
    })
}

/// When `PS_AGENTIC_DEBUG` is `1`/`on`/`true`, the bridge logs each Ollama call
/// to stderr (visible in the `cargo run` terminal): `→ call …` before and
/// `← ok in Nms` / `← err: …` after. Lets operators see decisions firing and
/// pinpoint where a run stalls.
fn ollama_bridge_debug() -> bool {
    std::env::var("PS_AGENTIC_DEBUG")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"))
        .unwrap_or(false)
}

/// Owned-argument Ollama chat call. A free function (not a `&self` method) so
/// the returned future is `Send + 'static` and can be spawned onto the
/// dedicated `ollama_bridge_runtime`. Body is the original `call_ollama_async`
/// logic verbatim, reading `model`/`http` from owned params.
async fn ollama_chat(
    http: reqwest::Client,
    model: String,
    prompt: String,
    think: Option<bool>,
    num_ctx: u32,
    num_predict: u32,
    url: String,
) -> Result<(String, u64, TokenUsage), DecisionError> {
    // Both the request body (options.num_ctx) and the `done_reason: "length"`
    // classifier below MUST read from this same `num_ctx` — otherwise a
    // per-request override means the wire sends one window but the classifier
    // compares against another, producing false `ContextExhausted` traces
    // (Phase B B.4 critical coupling).
    let req = ChatRequest {
        model: &model,
        messages: vec![ChatMessage { role: "user", content: prompt }],
        stream: false,
        options: ChatOptions {
            temperature: 0.0,
            num_ctx,
            num_predict,
        },
        think,
    };
    let url = format!("{}/api/chat", url.trim_end_matches('/'));
    let start = std::time::Instant::now();

    let resp = http
        .post(&url)
        .json(&req)
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                DecisionError::LlmUnavailable(format!("request timeout: {e}"))
            } else if e.is_connect() {
                DecisionError::LlmUnavailable(format!("connect timeout: {e}"))
            } else {
                DecisionError::LlmUnavailable(format!("transport error: {e}"))
            }
        })?;

    let status = resp.status();
    if !status.is_success() {
        return Err(DecisionError::LlmUnavailable(format!("HTTP {status}")));
    }

    let body: ChatResponse = resp
        .json()
        .await
        .map_err(|e| DecisionError::MalformedResponse(format!("envelope: {e}")))?;
    let latency_ms = start.elapsed().as_millis() as u64;

    // Token usage for cost estimation: captured on every response (not just the
    // `length` branch). `prompt_eval_count` → input, `eval_count` → output.
    let usage = TokenUsage {
        input_tokens: body.prompt_eval_count.unwrap_or(0),
        output_tokens: body.eval_count.unwrap_or(0),
    };

    // done_reason → outcome mapping per spec §5.3 (unchanged).
    match body.done_reason.as_deref() {
        Some("stop") | None => Ok((body.message.content, latency_ms, usage)),
        Some("length") => {
            let prompt_tokens = usage.input_tokens;
            let eval_tokens = usage.output_tokens;
            if prompt_tokens + eval_tokens >= num_ctx {
                Err(DecisionError::ContextExhausted)
            } else if eval_tokens >= num_predict {
                Err(DecisionError::OutputBudgetExhausted)
            } else {
                Err(DecisionError::OutputBudgetExhausted)
            }
        }
        Some("load") => Err(DecisionError::LlmUnavailable("model lifecycle: load".into())),
        Some("unload") => Err(DecisionError::LlmUnavailable("model lifecycle: unload".into())),
        Some("abort") => Err(DecisionError::LlmUnavailable("aborted".into())),
        Some(other) => Err(DecisionError::MalformedResponse(format!(
            "unknown done_reason: {other}"
        ))),
    }
}

impl OllamaDecisionPolicy {
    /// Construct from explicit values. Prefer `from_env()` in production.
    /// `url` is the full base URL (e.g. `http://localhost:11434`); it becomes
    /// the default URL when no mode-specific URLs are set.
    pub fn new(url: String, model: String, num_ctx: u32, num_predict: u32) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5)) // distinguishes "Ollama isn't running" from "Ollama is slow"
            .timeout(Duration::from_secs(15)) // ~5x Mode B p95 of ~3.4s — generous but bounded
            .build()
            .expect("reqwest client init for OllamaDecisionPolicy");
        Self { http, url_default: url, url_mode_a: None, url_mode_b: None, model, num_ctx, num_predict }
    }

    /// Convenience constructor reading env vars per spec §6:
    /// - `OLLAMA_URL` (default `http://localhost:11434`)
    /// - `PS_AGENTIC_MODEL` (default `gemma4:e4b`)
    /// - `PS_AGENTIC_NUM_CTX` (default `4096`)
    /// - `PS_AGENTIC_THINK_BUDGET` (default `4096`)
    /// - `PS_AGENTIC_MODE_A_OLLAMA_URL` (Phase 4, default unset)
    /// - `PS_AGENTIC_MODE_B_OLLAMA_URL` (Phase 4, default unset)
    ///
    /// **Why `num_ctx` stays at 4096:** doubling the KV cache window doubles
    /// VRAM allocation per loaded model. On a 16 GB single-GPU setup with the
    /// embedding model co-resident (qwen3-embedding:4b adds ~4 GB), the
    /// activation/scratch buffers for the first forward pass at 8192 ctx push
    /// past available VRAM and crash the CUDA driver. Operators on 24 GB+
    /// hardware can opt in via `PS_AGENTIC_NUM_CTX=8192` (or 16384 / 32768 /
    /// 65536) — Phase B will expose this in the settings UI.
    ///
    /// **Why `num_predict` is safe to raise:** it caps how many tokens the
    /// model *generates*, not how many it can hold. Ollama silently clamps
    /// `num_predict` at `num_ctx - prompt_tokens` anyway, so raising it never
    /// allocates beyond `num_ctx`. The bump from 2048 → 4096 just gives Mode B
    /// chain-of-thought more headroom inside the existing window before
    /// triggering an `OutputBudgetExhausted` fallback.
    pub fn from_env() -> Self {
        let url_default =
            std::env::var("OLLAMA_URL").unwrap_or_else(|_| "http://localhost:11434".into());
        Self::from_env_with_default_url(url_default)
    }

    /// Like [`OllamaDecisionPolicy::from_env`], but the caller supplies the
    /// resolved default base URL instead of this constructor reading
    /// `OLLAMA_URL` directly.
    ///
    /// The composition root already resolves the effective Ollama URL into
    /// `Config::ollama_url` with the precedence `--ollama-url` flag > `OLLAMA_URL`
    /// env > default. Passing that value here keeps the agentic decision policy,
    /// the embedding client, and the health pill on a single source of truth.
    /// Otherwise a `--ollama-url` flag silently fails to reach this policy: the
    /// policy falls back to its own `OLLAMA_URL`/localhost default and every
    /// decision call is connection-refused → 100% deterministic fallback, while
    /// the health pill (which reads `Config::ollama_url`) still shows green.
    ///
    /// Mode A/B URLs are still read from the environment
    /// (`PS_AGENTIC_MODE_A_OLLAMA_URL` / `PS_AGENTIC_MODE_B_OLLAMA_URL`); when
    /// unset, both modes use `url_default`.
    pub fn from_env_with_default_url(url_default: String) -> Self {
        let url_mode_a = std::env::var("PS_AGENTIC_MODE_A_OLLAMA_URL").ok();
        let url_mode_b = std::env::var("PS_AGENTIC_MODE_B_OLLAMA_URL").ok();
        let model =
            std::env::var("PS_AGENTIC_MODEL").unwrap_or_else(|_| "gemma4:e4b".into());
        let num_ctx = std::env::var("PS_AGENTIC_NUM_CTX")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(4096);
        let num_predict = std::env::var("PS_AGENTIC_THINK_BUDGET")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(4096);
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .build()
            .expect("reqwest client init for OllamaDecisionPolicy");
        Self { http, url_default, url_mode_a, url_mode_b, model, num_ctx, num_predict }
    }

    /// Phase 4: resolve which Ollama instance URL to use based on the decision mode.
    ///
    /// - `ThinkOff` (Mode A, snap) → `url_mode_a` if set, else `url_default`.
    /// - `ThinkOn`  (Mode B, chain-of-thought) → `url_mode_b` if set, else `url_default`.
    ///
    /// When neither mode-specific env var is set, both modes go to `url_default`
    /// (Phase 1 single-instance behavior preserved).
    fn url_for_mode(&self, mode: DecisionMode) -> &str {
        match mode {
            DecisionMode::ThinkOff => self.url_mode_a.as_deref().unwrap_or(&self.url_default),
            DecisionMode::ThinkOn  => self.url_mode_b.as_deref().unwrap_or(&self.url_default),
        }
    }
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: Vec<ChatMessage<'a>>,
    stream: bool,
    options: ChatOptions,
    /// Phase 1.5: explicit Mode A (think:false) vs Mode B (think omitted).
    /// `None` → field absent in wire JSON (gemma4:e4b's chain-of-thought default).
    /// `Some(false)` → explicit snap-decision mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    think: Option<bool>,
}

#[derive(Serialize)]
struct ChatMessage<'a> {
    role: &'a str,
    content: String,
}

#[derive(Serialize)]
struct ChatOptions {
    temperature: f32,
    num_ctx: u32,
    num_predict: u32,
}

#[derive(Deserialize)]
struct ChatResponse {
    message: ResponseMessage,
    #[serde(default)]
    done_reason: Option<String>,
    /// Number of tokens in the prompt as evaluated by Ollama. Used together
    /// with `eval_count` to distinguish context-window exhaustion from
    /// output-budget exhaustion when `done_reason == "length"`.
    #[serde(default)]
    prompt_eval_count: Option<u32>,
    /// Number of tokens generated by the model (chain-of-thought + JSON answer
    /// in Mode B). Compared against `num_predict` to detect output-budget
    /// exhaustion specifically.
    #[serde(default)]
    eval_count: Option<u32>,
}

#[derive(Deserialize)]
struct ResponseMessage {
    content: String,
}

#[derive(Deserialize)]
struct DecisionJson {
    edge: String,
    #[serde(default)]
    reason: String,
}

/// JSON shape for task-assignment responses (Phase 2C.B).
#[derive(Deserialize)]
struct TaskAssignmentJson {
    actor: String,
    #[serde(default)]
    reason: String,
}

/// JSON shape for task-refusal responses (Phase 3.1).
#[derive(Deserialize)]
struct RefusalJson {
    refuse: serde_json::Value, // must be a JSON boolean (not "true" string)
    #[serde(default)]
    reason: String,
}

/// JSON shape for pace-decision responses (Phase 3.2).
#[derive(Deserialize)]
struct PaceJson {
    action: String,
    /// Present when action == "hand_off"; null or absent otherwise.
    #[serde(default)]
    target_actor: Option<String>,
    #[serde(default)]
    reason: String,
}

impl OllamaDecisionPolicy {
    /// Build the task-assignment prompt for Mode A / Mode B (Phase 2C.B).
    ///
    /// Both modes use the same JSON contract (`{"actor": "...", "reason": "..."}`);
    /// Mode A instructs the LLM to skip chain-of-thought (spec §4.2 F2C.2).
    fn build_task_assignment_prompt(
        task_id: &str,
        eligible_actors: &[String],
        state_snapshot: &serde_json::Value,
        mode: DecisionMode,
    ) -> String {
        let actor_list = eligible_actors.join(", ");
        let state_json =
            serde_json::to_string(state_snapshot).unwrap_or_else(|_| "{}".into());
        let instruction = match mode {
            DecisionMode::ThinkOff => {
                "Respond exactly in the JSON format below — no thinking, no preamble."
            }
            DecisionMode::ThinkOn => {
                "Think briefly about who is best suited, then respond exactly in the JSON format below."
            }
        };
        format!(
            "You are assigning a task to one of several eligible actors in a \
            business-process simulation. Pick the actor most suited based on \
            current workload and recent activity.\n\n\
            Task: {task_id}\n\
            Eligible actors: {actor_list}\n\
            Current state: {state_json}\n\n\
            {instruction}\n\
            {{\"actor\": \"<actor_name_from_eligible_actors>\", \"reason\": \"<short justification>\"}}"
        )
    }

    fn parse_and_validate_actor(
        content: &str,
        eligible_actors: &[String],
    ) -> Result<TaskAssignmentJson, DecisionError> {
        let parsed: TaskAssignmentJson = serde_json::from_str(content)
            .map_err(|e| DecisionError::MalformedResponse(format!("task assignment JSON: {e}")))?;
        if !eligible_actors.contains(&parsed.actor) {
            return Err(DecisionError::InvalidLlmOutput {
                got: parsed.actor,
                expected: eligible_actors.to_vec(),
            });
        }
        Ok(parsed)
    }

    fn build_gateway_prompt(
        gateway_id: &str,
        available_edges: &[String],
        state_snapshot: &serde_json::Value,
    ) -> String {
        let edge_list = available_edges.join(", ");
        let state_json =
            serde_json::to_string(state_snapshot).unwrap_or_else(|_| "{}".into());
        // Mode B chain-of-thought prompt per spec §4.5.
        format!(
            "You are deciding which outgoing edge an exclusive gateway should take in a \
            business-process simulation.\n\n\
            Gateway: {gateway_id}\n\
            Available edges: {edge_list}\n\
            Current state: {state_json}\n\n\
            Decide which edge to take. Respond on one line:\n\
            {{\"edge\": \"<edge_label_from_available_edges>\", \"reason\": \"<short justification>\"}}"
        )
    }

    /// Drive an Ollama chat call to completion, bridging async→sync **safely**.
    ///
    /// The HTTP request runs on a DEDICATED tokio runtime (its own IO driver and
    /// worker threads — see `ollama_bridge_runtime`), NOT the ambient axum/test
    /// runtime. The caller's `block_in_place(|| Handle::current().block_on(
    /// call_ollama_async(...)))` therefore only awaits a oneshot fulfilled by
    /// that dedicated runtime; it never depends on the ambient runtime's IO
    /// driver making progress.
    ///
    /// This is the fix for the hard deadlock that occurred once Ollama calls
    /// began *succeeding*: the engine's run loop is a sync function that blocks
    /// an ambient worker, and the in-flight HTTP socket needed that same runtime's
    /// IO driver to advance — a circular wait. Routing the HTTP onto an
    /// independent runtime breaks the cycle. (The deadlock was masked while every
    /// call failed fast on the markdown-fence parse error — no call ever suspended
    /// on IO.)
    async fn call_ollama_async(
        &self,
        prompt: String,
        think: Option<bool>,
        num_ctx: u32,
        num_predict: u32,
        url: &str,
    ) -> Result<(String, u64, TokenUsage), DecisionError> {
        OLLAMA_BRIDGE_CALL_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let http = self.http.clone();
        let model = self.model.clone();
        let url = url.to_string();
        let debug = ollama_bridge_debug();
        if debug {
            eprintln!(
                "[ollama-bridge] → call model={model} url={url} num_ctx={num_ctx} num_predict={num_predict}"
            );
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        ollama_bridge_runtime().spawn(async move {
            let result = ollama_chat(http, model, prompt, think, num_ctx, num_predict, url).await;
            let _ = tx.send(result);
        });
        let result = rx.await.unwrap_or_else(|_| {
            Err(DecisionError::LlmUnavailable(
                "dedicated ollama runtime task dropped before responding".into(),
            ))
        });
        if debug {
            match &result {
                Ok((_, ms, _)) => eprintln!("[ollama-bridge] ← ok in {ms}ms"),
                Err(e) => eprintln!("[ollama-bridge] ← err: {e}"),
            }
        }
        result
    }

    /// Build the task-refusal prompt for Phase 3.1.
    ///
    /// Both Mode A and Mode B share the same JSON contract
    /// (`{"refuse": <bool>, "reason": "..."}`). Mode A instructs the LLM to
    /// skip chain-of-thought (snap decision per spec §3 non-goal).
    fn build_refusal_prompt(
        task_id: &str,
        actor_id: &str,
        queue_length: usize,
        fatigue: f64,
        trigger_reason: &str,
        mode: DecisionMode,
    ) -> String {
        let instruction = match mode {
            DecisionMode::ThinkOff => {
                "Respond exactly in the JSON format below — no thinking, no preamble."
            }
            DecisionMode::ThinkOn => {
                "Think briefly about whether to refuse, then respond exactly in the JSON format below."
            }
        };
        let fatigue_pct = (fatigue * 100.0).round() as u64;
        format!(
            "You are actor {actor_id} in a business-process simulation deciding whether \
            to refuse or accept a task. Refusing escalates the task to a peer (the engine \
            will pick the next eligible actor automatically).\n\n\
            Task: {task_id}\n\
            Your queue: {queue_length} tasks\n\
            Your fatigue: {fatigue_pct}%\n\
            Trigger reason: {trigger_reason}\n\n\
            {instruction}\n\
            {{\"refuse\": <true|false>, \"reason\": \"<short justification>\"}}"
        )
    }

    /// Parse and validate a refusal response.
    ///
    /// `refuse` must be a JSON boolean (`true` or `false`), not a string.
    /// A string `"true"` is rejected as `MalformedResponse` per spec §3.
    fn parse_refusal_response(content: &str) -> Result<RefusalJson, DecisionError> {
        let parsed: RefusalJson = serde_json::from_str(content)
            .map_err(|e| DecisionError::MalformedResponse(format!("refusal JSON: {e}")))?;
        // Validate that `refuse` is a JSON boolean, not a string like "true".
        if !parsed.refuse.is_boolean() {
            return Err(DecisionError::MalformedResponse(format!(
                "refusal.refuse must be a JSON boolean, got: {}",
                parsed.refuse
            )));
        }
        Ok(parsed)
    }

    /// Build the pace-decision prompt for Phase 3.2.
    ///
    /// When `peer_actors` is non-empty, `hand_off` is included as an action option
    /// and the response format includes `target_actor`. When `peer_actors` is empty,
    /// `hand_off` is omitted entirely — the LLM has no recipient to name (F3-pass2).
    fn build_pace_prompt(
        actor_id: &str,
        fatigue: f64,
        shift_position: f64,
        peer_actors: &[String],
        mode: DecisionMode,
    ) -> String {
        let peers_label = if peer_actors.is_empty() {
            "none".to_string()
        } else {
            peer_actors.join(", ")
        };
        let action_options = if peer_actors.is_empty() {
            "continue|slow_down|break"
        } else {
            "continue|slow_down|break|hand_off"
        };
        let target_actor_clause = if peer_actors.is_empty() {
            String::new()
        } else {
            " \"target_actor\": \"<from peers when action=hand_off; null otherwise>\",".to_string()
        };
        let instruction = match mode {
            DecisionMode::ThinkOff => {
                "Respond exactly in the JSON format below — no thinking, no preamble."
            }
            DecisionMode::ThinkOn => {
                "Think briefly, then respond exactly in the JSON format below."
            }
        };
        // Pre-format percentages before the main format! call since Rust's
        // format! does not support the `%` format specifier.
        let fatigue_pct = format!("{:.0}%", fatigue * 100.0);
        let shift_pct = format!("{:.0}%", shift_position * 100.0);
        format!(
            "You are actor {actor_id} in a business-process simulation deciding your \
            pace for the next task. You can continue normally, slow down, take a break, \
            or hand off your queue to a peer.\n\n\
            Your fatigue: {fatigue_pct}\n\
            Your position in shift: {shift_pct}\n\
            Peers who could take over: {peers_label}\n\n\
            {instruction}\n\
            {{\"action\": \"<{action_options}>\",{target_actor_clause} \"reason\": \"<short justification>\"}}"
        )
    }

    /// Parse and validate a pace-decision response.
    ///
    /// - `action` must be one of: `continue`, `slow_down`, `break`, `hand_off`.
    ///   Out-of-set → `InvalidLlmOutput`.
    /// - If `action == "hand_off"`: `target_actor` MUST be a non-null string AND
    ///   MUST be in `peer_actors`. Either condition fails → `InvalidLlmOutput`
    ///   (caller's `FallbackDecisionPolicy` will return `Continue`).
    /// - If `action != "hand_off"`: `target_actor` may be null/missing — accepted.
    fn parse_pace_response(
        content: &str,
        peer_actors: &[String],
    ) -> Result<(PaceAction, String), DecisionError> {
        let parsed: PaceJson = serde_json::from_str(content)
            .map_err(|e| DecisionError::MalformedResponse(format!("pace JSON: {e}")))?;

        let action = match parsed.action.as_str() {
            "continue" => PaceAction::Continue,
            "slow_down" => PaceAction::SlowDown,
            "break" => PaceAction::Break,
            "hand_off" => {
                let target = parsed.target_actor.filter(|s| !s.is_empty()).ok_or_else(|| {
                    DecisionError::InvalidLlmOutput {
                        got: "hand_off with null/missing target_actor".into(),
                        expected: peer_actors.to_vec(),
                    }
                })?;
                if !peer_actors.contains(&target) {
                    return Err(DecisionError::InvalidLlmOutput {
                        got: target,
                        expected: peer_actors.to_vec(),
                    });
                }
                PaceAction::HandOff { target_actor: target }
            }
            other => {
                return Err(DecisionError::InvalidLlmOutput {
                    got: other.to_string(),
                    expected: vec![
                        "continue".into(),
                        "slow_down".into(),
                        "break".into(),
                        "hand_off".into(),
                    ],
                })
            }
        };

        Ok((action, parsed.reason))
    }

    /// Serialize a `PaceAction` to a short display string for `DecisionTrace.decision`.
    ///
    /// - `Continue` → `"continue"`
    /// - `SlowDown` → `"slow_down"`
    /// - `Break` → `"break"`
    /// - `HandOff { target_actor }` → `"hand_off:<target_actor>"`
    fn serialize_pace_action_short(action: &PaceAction) -> String {
        match action {
            PaceAction::Continue => "continue".into(),
            PaceAction::SlowDown => "slow_down".into(),
            PaceAction::Break => "break".into(),
            PaceAction::HandOff { target_actor } => format!("hand_off:{target_actor}"),
        }
    }

    fn parse_and_validate_edge(
        content: &str,
        available_edges: &[String],
    ) -> Result<DecisionJson, DecisionError> {
        let parsed: DecisionJson = serde_json::from_str(content)
            .map_err(|e| DecisionError::MalformedResponse(format!("decision JSON: {e}")))?;
        if !available_edges.contains(&parsed.edge) {
            return Err(DecisionError::InvalidLlmOutput {
                got: parsed.edge,
                expected: available_edges.to_vec(),
            });
        }
        Ok(parsed)
    }
}

impl DecisionPolicy for OllamaDecisionPolicy {
    fn decide(
        &self,
        ctx: &mut DecisionContext<'_>,
        kind: DecisionKind,
    ) -> Result<(Decision, DecisionTrace), DecisionError> {
        // Mode A snap-decision budget is hardcoded — JSON answers fit in <100 tokens;
        // 256 is generous headroom. Mode B uses the full PS_AGENTIC_THINK_BUDGET (2048 default).
        const MODE_A_NUM_PREDICT: u32 = 256;

        // Phase B B.4: per-request overrides.
        //
        // `num_ctx_override` applies to both modes (the context window is
        // mode-agnostic — the same KV cache reservation backs Mode A and
        // Mode B equally).
        //
        // `num_predict_override` applies to Mode B only. Mode A's hardcoded
        // 256-token cap stays pinned — Mode A is a snap decision returning
        // tiny JSON, and inflating its budget would just allocate unused
        // generation slack while losing the latency win Mode A is designed
        // for.
        let num_ctx = ctx.num_ctx_override.unwrap_or(self.num_ctx);
        let effective_predict_mode_b = ctx
            .num_predict_override
            .unwrap_or(self.num_predict);

        let (think_flag, num_predict) = match ctx.mode {
            DecisionMode::ThinkOn => {
                // Cross-field invariant (Phase B B.5): an output budget bigger
                // than the context window is logically unreachable — Ollama
                // silently clamps `num_predict` at `num_ctx - prompt_tokens`
                // anyway. Cap explicitly at `num_ctx / 2` and warn so
                // operators see the coercion in logs (mirrors the env-var
                // coercion pattern in `web.rs`).
                let capped = if effective_predict_mode_b > num_ctx {
                    eprintln!(
                        "[agentic] num_predict ({}) > num_ctx ({}); capping at num_ctx/2",
                        effective_predict_mode_b, num_ctx
                    );
                    num_ctx / 2
                } else {
                    effective_predict_mode_b
                };
                (None, capped)
            }
            DecisionMode::ThinkOff => (Some(false), MODE_A_NUM_PREDICT),
        };

        // Phase 4: resolve the target URL for this mode before dispatching.
        let url = self.url_for_mode(ctx.mode).to_string();

        match &kind {
            DecisionKind::GatewayRoute { gateway_id, available_edges } => {
                let prompt = Self::build_gateway_prompt(
                    gateway_id, available_edges, &ctx.state_snapshot,
                );

                // Bridge async-to-sync. Requires multi-thread tokio runtime.
                // Spec §4.1: this panics on current_thread runtimes — that's a documented
                // precondition, tested below.
                let result: Result<(String, u64, TokenUsage), DecisionError> = tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current()
                        .block_on(self.call_ollama_async(prompt, think_flag, num_ctx, num_predict, &url))
                });
                let (content, latency_ms, usage) = result?;

                let parsed = Self::parse_and_validate_edge(&content, available_edges)?;

                let decision = Decision::EdgeChoice(parsed.edge.clone());
                let trace = DecisionTrace {
                    kind_label: "gateway_route".into(),
                    kind_target: gateway_id.clone(),
                    model_used: self.model.clone(),
                    mode: ctx.mode,
                    latency_ms,
                    decision: parsed.edge,
                    reason: parsed.reason,
                    state_snapshot: ctx.state_snapshot.clone(),
                    fallback_used: false,
                    fallback_reason: None,
                    run_idx: None,
                    seq_in_run: None,
                    cache_hit: None,
                    cache_original_latency_ms: None,
                    instance_url: Some(url),
                    // Phase 5: record available_edges so cache fingerprint can be
                    // reconstructed exactly during export pre-warming (spec §4.5).
                    available_edges: Some(available_edges.clone()),
                    input_tokens: Some(usage.input_tokens),
                    output_tokens: Some(usage.output_tokens),
                };
                Ok((decision, trace))
            }

            DecisionKind::TaskAssignment { task_id, eligible_actors } => {
                // Phase 2C.B: LLM-driven task assignment.
                // Mode defaults to ThinkOff per spec §6 (snap decisions; simpler
                // reasoning surface than gateway routing).
                let prompt = Self::build_task_assignment_prompt(
                    task_id, eligible_actors, &ctx.state_snapshot, ctx.mode,
                );

                let result: Result<(String, u64, TokenUsage), DecisionError> = tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current()
                        .block_on(self.call_ollama_async(prompt, think_flag, num_ctx, num_predict, &url))
                });
                let (content, latency_ms, usage) = result?;

                let parsed = Self::parse_and_validate_actor(&content, eligible_actors)?;

                let decision = Decision::ActorAssignment(parsed.actor.clone());
                let trace = DecisionTrace {
                    kind_label: "task_assignment".into(),
                    kind_target: task_id.clone(),
                    model_used: self.model.clone(),
                    mode: ctx.mode,
                    latency_ms,
                    decision: parsed.actor,
                    reason: parsed.reason,
                    state_snapshot: ctx.state_snapshot.clone(),
                    fallback_used: false,
                    fallback_reason: None,
                    run_idx: None,
                    seq_in_run: None,
                    cache_hit: None,
                    cache_original_latency_ms: None,
                    instance_url: Some(url),
                    available_edges: None,
                    input_tokens: Some(usage.input_tokens),
                    output_tokens: Some(usage.output_tokens),
                };
                Ok((decision, trace))
            }

            // Phase 3.1 — Task Refusal surface.
            // The refusal surface always uses Mode A (ThinkOff) per spec §3 non-goal.
            // We honour whatever `ctx.mode` was set to by the caller, but the caller
            // (graph_executor::maybe_consult_refusal_policy) sets ThinkOff.
            DecisionKind::TaskRefusal { task_id, actor_id, trigger_reason } => {
                // Read queue_length and fatigue from state_snapshot.
                // The engine populates these in the state_snapshot passed to ctx.
                let queue_length = ctx
                    .state_snapshot
                    .get("queue_length")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as usize;
                let fatigue = ctx
                    .state_snapshot
                    .get("fatigue")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0);

                let prompt = Self::build_refusal_prompt(
                    task_id,
                    actor_id,
                    queue_length,
                    fatigue,
                    trigger_reason,
                    ctx.mode,
                );

                let result: Result<(String, u64, TokenUsage), DecisionError> =
                    tokio::task::block_in_place(|| {
                        tokio::runtime::Handle::current()
                            .block_on(self.call_ollama_async(prompt, think_flag, num_ctx, num_predict, &url))
                    });
                let (content, latency_ms, usage) = result?;

                let parsed = Self::parse_refusal_response(&content)?;
                let refused = parsed.refuse.as_bool().unwrap(); // validated above

                let decision_str = if refused { "refused" } else { "accepted" }.to_string();
                let decision = Decision::Refusal { refused, reason: parsed.reason.clone() };
                let trace = DecisionTrace {
                    kind_label: "task_refusal".into(),
                    kind_target: task_id.clone(),
                    model_used: self.model.clone(),
                    mode: ctx.mode,
                    latency_ms,
                    decision: decision_str,
                    reason: parsed.reason,
                    state_snapshot: ctx.state_snapshot.clone(),
                    fallback_used: false,
                    fallback_reason: None,
                    run_idx: None,
                    seq_in_run: None,
                    cache_hit: None,
                    cache_original_latency_ms: None,
                    instance_url: Some(url),
                    available_edges: None,
                    input_tokens: Some(usage.input_tokens),
                    output_tokens: Some(usage.output_tokens),
                };
                Ok((decision, trace))
            }
            DecisionKind::PaceDecision { actor_id, fatigue_level, shift_position, peer_actors } => {
                // Pace surface always uses Mode A (ThinkOff) — snap decision per spec §4.3.
                // We honour whatever ctx.mode was set to by the caller, but the caller
                // (graph_executor::maybe_consult_pace_policy) sets ThinkOff.
                let prompt = Self::build_pace_prompt(
                    actor_id,
                    *fatigue_level,
                    *shift_position,
                    peer_actors,
                    ctx.mode,
                );

                let result: Result<(String, u64, TokenUsage), DecisionError> =
                    tokio::task::block_in_place(|| {
                        tokio::runtime::Handle::current()
                            .block_on(self.call_ollama_async(prompt, think_flag, num_ctx, num_predict, &url))
                    });
                let (content, latency_ms, usage) = result?;

                let (action, reason) = Self::parse_pace_response(&content, peer_actors)?;

                let decision_str = Self::serialize_pace_action_short(&action);
                let decision = Decision::Pace { action: action.clone(), reason: reason.clone() };
                let trace = DecisionTrace {
                    kind_label: "pace_decision".into(),
                    kind_target: actor_id.clone(),
                    model_used: self.model.clone(),
                    mode: ctx.mode,
                    latency_ms,
                    decision: decision_str,
                    reason,
                    state_snapshot: ctx.state_snapshot.clone(),
                    fallback_used: false,
                    fallback_reason: None,
                    run_idx: None,
                    seq_in_run: None,
                    cache_hit: None,
                    cache_original_latency_ms: None,
                    instance_url: Some(url),
                    available_edges: None,
                    input_tokens: Some(usage.input_tokens),
                    output_tokens: Some(usage.output_tokens),
                };
                Ok((decision, trace))
            }
            // Phase 2: QualityOutcome — real implementation.
            // Calls `decide_quality_outcome` helper below. On error, the
            // FallbackDecisionPolicy wrapper converts to issue_probability 0.0
            // (identity fallback, spec §6.4).
            DecisionKind::QualityOutcome {
                task_id,
                actor_id,
                issue_hint,
                rework_count,
                max_rework,
            } => {
                return Self::decide_quality_outcome(
                    self, ctx, task_id, actor_id, issue_hint, *rework_count, *max_rework,
                    think_flag, num_ctx, num_predict, &url,
                );
            }
            // Phase 3: DurationModulator — real implementation.
            // Calls `decide_duration_modulator` below. On error, the
            // FallbackDecisionPolicy wrapper converts to multiplier 1.0
            // (identity fallback, spec §6.4).
            DecisionKind::DurationModulator {
                task_id,
                actor_id,
                sampled_duration_min,
                volatility_hint,
            } => {
                return Self::decide_duration_modulator(
                    self, ctx, task_id, actor_id, *sampled_duration_min, volatility_hint,
                    think_flag, num_ctx, num_predict, &url,
                );
            }
            DecisionKind::TraceNarration { simulation_summary } => {
                // Phase 3.3: narration returns RAW TEXT, not JSON.
                // Use ThinkOff budget (short prose fits easily) unless the caller
                // explicitly set ThinkOn via ctx.mode. The narration-specific
                // num_predict is derived from the same MODE_A_NUM_PREDICT /
                // num_predict pairing already computed above, which is correct:
                // Mode A → 256 tokens (tight but enough for 2-3 sentences),
                // Mode B → self.num_predict (allows chain-of-thought preamble).
                let prompt = Self::build_narration_prompt(simulation_summary, ctx.mode);

                let result: Result<(String, u64, TokenUsage), DecisionError> =
                    tokio::task::block_in_place(|| {
                        tokio::runtime::Handle::current()
                            .block_on(self.call_ollama_async(prompt, think_flag, num_ctx, num_predict, &url))
                    });
                let (content, latency_ms, usage) = result?;

                // Raw-text parse: trim whitespace and surrounding quotes; empty = failure.
                let text = content.trim().trim_matches('"').trim().to_string();
                if text.is_empty() {
                    return Err(DecisionError::InvalidLlmOutput {
                        got: String::new(),
                        expected: vec!["non-empty narration text".into()],
                    });
                }

                let trace = DecisionTrace {
                    kind_label: "trace_narration".into(),
                    kind_target: "run_summary".into(),
                    model_used: self.model.clone(),
                    mode: ctx.mode,
                    latency_ms,
                    decision: text.clone(),
                    reason: String::new(),
                    state_snapshot: simulation_summary.clone(),
                    fallback_used: false,
                    fallback_reason: None,
                    run_idx: None,
                    seq_in_run: None,
                    cache_hit: None,
                    cache_original_latency_ms: None,
                    instance_url: Some(url),
                    available_edges: None,
                    input_tokens: Some(usage.input_tokens),
                    output_tokens: Some(usage.output_tokens),
                };
                Ok((Decision::Narration { text }, trace))
            }
        }
    }
}

impl OllamaDecisionPolicy {
    // ── Phase 2: QualityOutcome ───────────────────────────────────────────────

    /// Build the `QualityOutcome` prompt per spec §4.5.
    ///
    /// The prompt lists candidate ancestor task names as `rework_to` choices so
    /// the LLM picks from a closed set; the engine maps name → node id
    /// post-call (mirroring the gateway edge-label → branch_id mapping).
    fn build_quality_outcome_prompt(
        task_name: &str,
        actor_name: &str,
        issue_hint: &simulator_domain::parameter_set::IssueLikelihoodHint,
        rework_count: u32,
        max_rework: u32,
        state_snapshot: &serde_json::Value,
        ancestor_names: &[String],
        mode: DecisionMode,
    ) -> String {
        use simulator_domain::parameter_set::IssueLikelihoodHint;
        let (hint_label, base_pct) = match issue_hint {
            IssueLikelihoodHint::Low    => ("Low",    "1"),
            IssueLikelihoodHint::Medium => ("Medium", "5"),
            IssueLikelihoodHint::High   => ("High",   "15"),
            IssueLikelihoodHint::Custom(p) => {
                let pct = (*p * 100.0).round() as u64;
                // We can't return a ref to a temporary, so format into owned Strings below.
                let _ = pct; // handle via the else branch
                ("Custom", "")
            }
        };
        let hint_display = if let IssueLikelihoodHint::Custom(p) = issue_hint {
            let pct = (*p * 100.0).round() as u64;
            format!("Custom ({pct}%)")
        } else {
            format!("{hint_label} (base rate ~{base_pct}%)")
        };

        let tasks_today = state_snapshot.get("tasks_today").and_then(|v| v.as_u64()).unwrap_or(0);
        let queue_depth = state_snapshot.get("queue_depth").and_then(|v| v.as_u64()).unwrap_or(0);
        let sim_time = state_snapshot.get("sim_time_min").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let shift_pos = state_snapshot.get("shift_position").and_then(|v| v.as_str()).unwrap_or("unknown");

        let rework_clause = if ancestor_names.is_empty() {
            "No upstream tasks are available as rework destinations.".to_string()
        } else {
            format!(
                "Eligible rework destinations (tasks this case already passed through): {}",
                ancestor_names.join(", ")
            )
        };

        let instruction = match mode {
            DecisionMode::ThinkOff => {
                "Respond exactly in the JSON format below — no thinking, no preamble."
            }
            DecisionMode::ThinkOn => {
                "Think briefly about the context, then respond exactly in the JSON format below."
            }
        };

        format!(
            "Estimate how likely the following task instance is to have produced a quality issue.\n\n\
            TASK: {task_name}\n\
            ACTOR: {actor_name}\n\n\
            CONTEXT\n\
            - Actor has completed {tasks_today} tasks today.\n\
            - Current queue depth across system: {queue_depth}.\n\
            - Simulated time: {sim_time:.1} min ({shift_pos} of shift).\n\
            - Issue likelihood hint for this task type: {hint_display}.\n\
            - Reworks already on this case for {task_name}: {rework_count} of {max_rework}.\n\
            - {rework_clause}\n\n\
            Estimate the PROBABILITY this instance has an issue (0.0–1.0), anchored on the base rate \
            above and adjusted for context. Then describe the issue that WOULD apply if it occurs. \
            The simulator decides occurrence itself from your probability — do not output a yes/no.\n\n\
            Pick a realistic kind/severity for THIS task type and THIS context. If rework is warranted, \
            name one of the eligible rework destinations above (use the exact task name).\n\n\
            {instruction}\n\
            {{\n  \
            \"issue_probability\": float (0.0–1.0),\n  \
            \"issue_kind\": string | null,\n  \
            \"category\": \"none\"|\"data\"|\"process\"|\"resource\"|\"external\",\n  \
            \"severity\": \"low\"|\"medium\"|\"high\",\n  \
            \"added_delay_min\": float (delay in minutes if issue occurs; 0.0 if none),\n  \
            \"rework_to\": string | null,\n  \
            \"reasoning_summary\": string\n\
            }}"
        )
    }

    /// Parse the LLM's JSON response into a `QualityOutcomeDecision`.
    ///
    /// Maps `rework_to` name → node id using `ancestor_name_to_id`. If the
    /// name is not found (LLM hallucinated an unknown task), sets `rework_to`
    /// to `None` — the engine's ancestor-path check will reject it anyway, but
    /// this is an extra safety layer at the policy boundary.
    fn parse_quality_outcome_response(
        content: &str,
        ancestor_name_to_id: &std::collections::HashMap<String, String>,
    ) -> Result<simulator_domain::sim_io::QualityOutcomeDecision, DecisionError> {
        use simulator_domain::sim_io::{IssueCategory, QualityOutcomeDecision, Severity};

        // JSON shape mirrors the prompt OUTPUT block exactly.
        #[derive(serde::Deserialize)]
        struct QoJson {
            issue_probability: f64,
            #[serde(default)]
            issue_kind: Option<String>,
            category: String,
            severity: String,
            #[serde(default)]
            added_delay_min: f64,
            #[serde(default)]
            rework_to: Option<String>,
            #[serde(default)]
            reasoning_summary: String,
        }

        // gemma4:e4b (and other models) wrap the JSON in a ```json markdown
        // fence even in think_off mode. Strip it before parsing — a raw
        // from_str on the fenced string fails and forces an identity fallback
        // (this was the cause of 100% quality-outcome fallbacks).
        let json = simulator_domain::parameter_set::extract_json_from_llm_response(content)
            .unwrap_or_else(|| content.to_string());
        let raw: QoJson = serde_json::from_str(&json)
            .map_err(|e| DecisionError::MalformedResponse(format!("quality_outcome JSON: {e}")))?;

        // Validate `issue_probability` in [0.0, 1.0].
        if !(0.0..=1.0).contains(&raw.issue_probability) {
            return Err(DecisionError::MalformedResponse(format!(
                "issue_probability {} out of [0.0, 1.0]",
                raw.issue_probability
            )));
        }

        let category = match raw.category.as_str() {
            "none"     => IssueCategory::None,
            "data"     => IssueCategory::Data,
            "process"  => IssueCategory::Process,
            "resource" => IssueCategory::Resource,
            "external" => IssueCategory::External,
            other => return Err(DecisionError::InvalidLlmOutput {
                got: other.to_string(),
                expected: vec![
                    "none".into(), "data".into(), "process".into(),
                    "resource".into(), "external".into(),
                ],
            }),
        };

        let severity = match raw.severity.as_str() {
            "low"    => Severity::Low,
            "medium" => Severity::Medium,
            "high"   => Severity::High,
            other => return Err(DecisionError::InvalidLlmOutput {
                got: other.to_string(),
                expected: vec!["low".into(), "medium".into(), "high".into()],
            }),
        };

        // Map rework_to name → node_id. If the name is not in the ancestor set,
        // pass it through unchanged — the engine's ancestor-path check will
        // reject it anyway (spec §4.4). We keep the value so the trace shows
        // what the LLM said even when the engine rejects it.
        let rework_to = raw.rework_to.map(|name| {
            ancestor_name_to_id
                .get(&name)
                .cloned()
                .unwrap_or(name)
        });

        Ok(QualityOutcomeDecision {
            issue_probability: raw.issue_probability,
            issue_kind: raw.issue_kind,
            category,
            severity,
            added_delay_min: raw.added_delay_min.max(0.0),
            rework_to,
            reasoning_summary: raw.reasoning_summary,
        })
    }

    /// Phase 2: invoke the LLM for a `QualityOutcome` decision.
    ///
    /// Builds the prompt from spec §4.5, calls Ollama, parses the JSON
    /// response, and returns a `(Decision::Quality(...), DecisionTrace)`.
    /// On any error the caller's `FallbackDecisionPolicy` wrapper degrades
    /// to `issue_probability = 0.0` (spec §6.4).
    #[allow(clippy::too_many_arguments)]
    fn decide_quality_outcome(
        &self,
        ctx: &mut DecisionContext<'_>,
        task_id: &str,
        actor_id: &str,
        issue_hint: &simulator_domain::parameter_set::IssueLikelihoodHint,
        rework_count: u32,
        max_rework: u32,
        think_flag: Option<bool>,
        num_ctx: u32,
        num_predict: u32,
        url: &str,
    ) -> Result<(Decision, simulator_domain::ports::DecisionTrace), DecisionError> {
        // Extract ancestor information from the state_snapshot.
        // The graph executor populates these fields when building the snapshot.
        let ancestor_names: Vec<String> = ctx
            .state_snapshot
            .get("ancestor_names")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();

        // Map name → node_id (for rework_to resolution). In Phase 2 the
        // ancestor names ARE the node ids (the engine passes task_name as the
        // display name). The state_snapshot doesn't carry the id→name map
        // separately, so we use a passthrough here. Phase 4 can extend this.
        let ancestor_name_to_id: std::collections::HashMap<String, String> =
            ancestor_names.iter().map(|n| (n.clone(), n.clone())).collect();

        let task_name = ctx
            .state_snapshot
            .get("task_name")
            .and_then(|v| v.as_str())
            .unwrap_or(task_id);

        let actor_name = ctx
            .state_snapshot
            .get("actor_name")
            .and_then(|v| v.as_str())
            .unwrap_or(actor_id);

        let prompt = Self::build_quality_outcome_prompt(
            task_name,
            actor_name,
            issue_hint,
            rework_count,
            max_rework,
            &ctx.state_snapshot,
            &ancestor_names,
            ctx.mode,
        );

        let result: Result<(String, u64, TokenUsage), DecisionError> = tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current()
                .block_on(self.call_ollama_async(prompt, think_flag, num_ctx, num_predict, url))
        });
        let (content, latency_ms, usage) = result?;

        let qd = Self::parse_quality_outcome_response(&content, &ancestor_name_to_id)?;

        let decision_str = format!("p={:.3}", qd.issue_probability);
        let trace = simulator_domain::ports::DecisionTrace {
            kind_label: "quality_outcome".into(),
            kind_target: task_id.to_string(),
            model_used: self.model.clone(),
            mode: ctx.mode,
            latency_ms,
            decision: decision_str,
            reason: qd.reasoning_summary.clone(),
            state_snapshot: ctx.state_snapshot.clone(),
            fallback_used: false,
            fallback_reason: None,
            run_idx: None,
            seq_in_run: None,
            cache_hit: None,
            cache_original_latency_ms: None,
            instance_url: Some(url.to_string()),
            available_edges: None,
            input_tokens: Some(usage.input_tokens),
            output_tokens: Some(usage.output_tokens),
        };
        Ok((Decision::Quality(qd), trace))
    }

    /// Phase 3: build the DurationModulator prompt (spec §5.4). Asks the LLM for
    /// a multiplier scaling the task's sampled duration given runtime context.
    fn build_duration_modulator_prompt(
        task_name: &str,
        actor_name: &str,
        sampled_duration_min: f64,
        volatility_hint: &simulator_domain::parameter_set::DurationVolatilityHint,
        state_snapshot: &serde_json::Value,
        mode: DecisionMode,
    ) -> String {
        use simulator_domain::parameter_set::DurationVolatilityHint;
        let volatility_label = match volatility_hint {
            DurationVolatilityHint::Low => "Low (stay near 1.0)",
            DurationVolatilityHint::Medium => "Medium (moderate context sensitivity)",
            DurationVolatilityHint::High => "High (strong context sensitivity)",
        };
        let tasks_today = state_snapshot.get("tasks_today").and_then(|v| v.as_u64()).unwrap_or(0);
        let queue_depth = state_snapshot.get("queue_depth").and_then(|v| v.as_u64()).unwrap_or(0);
        let shift_pos = state_snapshot.get("shift_position").and_then(|v| v.as_str()).unwrap_or("unknown");

        let instruction = match mode {
            DecisionMode::ThinkOff => {
                "Respond exactly in the JSON format below — no thinking, no preamble."
            }
            DecisionMode::ThinkOn => {
                "Think briefly about the context, then respond exactly in the JSON format below."
            }
        };

        format!(
            "A task is starting. Decide how the current context affects its duration relative to the baseline.\n\n\
            TASK: {task_name} (baseline duration this run: {sampled_duration_min:.1} min)\n\
            ACTOR: {actor_name}\n\n\
            CONTEXT\n\
            - Actor has completed {tasks_today} tasks today.\n\
            - Current queue depth: {queue_depth}.\n\
            - Shift position: {shift_pos}.\n\
            - Volatility hint for this task: {volatility_label}.\n\n\
            Return a multiplier:\n\
            - 1.0 = baseline (no adjustment)\n\
            - < 1.0 = faster than baseline (e.g. warmed up, focused)\n\
            - > 1.0 = slower than baseline (e.g. fatigued, distracted)\n\
            - Stay close to 1.0 unless the context clearly justifies otherwise.\n\
            - The engine clamps your value to [0.5, 2.0] regardless.\n\n\
            {instruction}\n\
            {{ \"multiplier\": float, \"reasoning_summary\": string }}"
        )
    }

    /// Parse the LLM's JSON response into a `DurationModulatorDecision`.
    /// The engine clamps the multiplier to `[0.5, 2.0]`, so parsing only needs
    /// the raw value plus a sanity check that it is finite.
    fn parse_duration_modulator_response(
        content: &str,
    ) -> Result<simulator_domain::sim_io::DurationModulatorDecision, DecisionError> {
        use simulator_domain::sim_io::DurationModulatorDecision;

        #[derive(serde::Deserialize)]
        struct DmJson {
            multiplier: f64,
            #[serde(default)]
            reasoning_summary: String,
        }

        // Strip any ```json markdown fence before parsing (see the
        // quality-outcome parser — same model behavior, same fix).
        let json = simulator_domain::parameter_set::extract_json_from_llm_response(content)
            .unwrap_or_else(|| content.to_string());
        let parsed: DmJson = serde_json::from_str(&json)
            .map_err(|e| DecisionError::MalformedResponse(format!("duration_modulator JSON: {e}")))?;

        if !parsed.multiplier.is_finite() {
            return Err(DecisionError::MalformedResponse(format!(
                "multiplier not finite: {}",
                parsed.multiplier
            )));
        }

        Ok(DurationModulatorDecision {
            multiplier: parsed.multiplier,
            reasoning_summary: parsed.reasoning_summary,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn decide_duration_modulator(
        &self,
        ctx: &mut DecisionContext<'_>,
        task_id: &str,
        actor_id: &str,
        sampled_duration_min: f64,
        volatility_hint: &simulator_domain::parameter_set::DurationVolatilityHint,
        think_flag: Option<bool>,
        num_ctx: u32,
        num_predict: u32,
        url: &str,
    ) -> Result<(Decision, simulator_domain::ports::DecisionTrace), DecisionError> {
        let task_name = ctx
            .state_snapshot
            .get("task_name")
            .and_then(|v| v.as_str())
            .unwrap_or(task_id);
        let actor_name = ctx
            .state_snapshot
            .get("actor_name")
            .and_then(|v| v.as_str())
            .unwrap_or(actor_id);

        let prompt = Self::build_duration_modulator_prompt(
            task_name,
            actor_name,
            sampled_duration_min,
            volatility_hint,
            &ctx.state_snapshot,
            ctx.mode,
        );

        let result: Result<(String, u64, TokenUsage), DecisionError> = tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current()
                .block_on(self.call_ollama_async(prompt, think_flag, num_ctx, num_predict, url))
        });
        let (content, latency_ms, usage) = result?;

        let dd = Self::parse_duration_modulator_response(&content)?;

        let decision_str = format!("x={:.3}", dd.multiplier);
        let trace = simulator_domain::ports::DecisionTrace {
            kind_label: "duration_modulator".into(),
            kind_target: task_id.to_string(),
            model_used: self.model.clone(),
            mode: ctx.mode,
            latency_ms,
            decision: decision_str,
            reason: dd.reasoning_summary.clone(),
            state_snapshot: ctx.state_snapshot.clone(),
            fallback_used: false,
            fallback_reason: None,
            run_idx: None,
            seq_in_run: None,
            cache_hit: None,
            cache_original_latency_ms: None,
            instance_url: Some(url.to_string()),
            available_edges: None,
            input_tokens: Some(usage.input_tokens),
            output_tokens: Some(usage.output_tokens),
        };
        Ok((Decision::Duration(dd), trace))
    }

    /// Phase 3.3: build the end-of-simulation narration prompt.
    ///
    /// Returns raw prose — NOT JSON. The prompt explicitly instructs the LLM
    /// to skip JSON and markdown so the raw response can be used verbatim.
    fn build_narration_prompt(
        simulation_summary: &serde_json::Value,
        mode: DecisionMode,
    ) -> String {
        let summary_json = serde_json::to_string_pretty(simulation_summary)
            .unwrap_or_else(|_| "{}".into());
        let instruction = match mode {
            DecisionMode::ThinkOff => "Write a 2-3 sentence narration in plain English.",
            DecisionMode::ThinkOn => {
                "Think briefly about the most notable observations, then write a 2-3 sentence \
                narration in plain English."
            }
        };
        format!(
            "You are summarising the results of a business-process simulation run for \
            a stakeholder report.\n\n\
            Summary data:\n{summary_json}\n\n\
            {instruction}\n\
            Respond with the text only — no JSON, no markdown."
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::Arc;
    use std::time::Duration;

    use axum::{routing::post, Json, Router};
    use serde_json::Value;
    use tokio::net::TcpListener;

    /// Spawn a mock Ollama server returning a canned JSON response.
    /// Returns the base URL the policy should hit.
    async fn spawn_mock(response_body: Value) -> String {
        let body = Arc::new(response_body);
        let body_clone = body.clone();
        let app = Router::new().route(
            "/api/chat",
            post(move |Json(_req): Json<Value>| {
                let b = body_clone.clone();
                async move { Json((*b).clone()) }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}")
    }

    /// Spawn a mock that sleeps for `sleep_secs` before responding — used for
    /// the request-timeout test (sleep > timeout to exercise the timeout path).
    async fn spawn_slow_mock(sleep_secs: u64) -> String {
        let app = Router::new().route(
            "/api/chat",
            post(move |Json(_req): Json<Value>| async move {
                tokio::time::sleep(Duration::from_secs(sleep_secs)).await;
                Json(serde_json::json!({
                    "message": {"content": "{\"edge\":\"Yes\",\"reason\":\"x\"}"},
                    "done_reason": "stop"
                }))
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}")
    }

    /// Spawn a mock server that captures the request body for inspection.
    /// Returns (URL, body_receiver) — call .lock() on the Arc<Mutex<Option<Value>>>
    /// to retrieve the most recent body after the policy fires.
    async fn spawn_mock_capturing_body(
        response_body: Value,
    ) -> (String, Arc<std::sync::Mutex<Option<Value>>>) {
        let captured: Arc<std::sync::Mutex<Option<Value>>> =
            Arc::new(std::sync::Mutex::new(None));
        let captured_clone = captured.clone();
        let body = Arc::new(response_body);
        let body_clone = body.clone();
        let app = Router::new().route(
            "/api/chat",
            post(move |Json(req): Json<Value>| {
                let cap = captured_clone.clone();
                let b = body_clone.clone();
                async move {
                    *cap.lock().unwrap() = Some(req);
                    Json((*b).clone())
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), captured)
    }

    struct NoopRng;
    impl simulator_domain::ports::DecisionRng for NoopRng {
        fn next_f64(&mut self) -> f64 {
            0.0
        }
    }

    fn empty_model() -> simulator_domain::model::ProcessModel {
        simulator_domain::model::ProcessModel::default()
    }

    fn make_ctx<'a>(
        model: &'a simulator_domain::model::ProcessModel,
        rng: &'a mut dyn simulator_domain::ports::DecisionRng,
    ) -> DecisionContext<'a> {
        make_ctx_with_mode(model, rng, simulator_domain::ports::DecisionMode::ThinkOn)
    }

    fn make_ctx_with_mode<'a>(
        model: &'a simulator_domain::model::ProcessModel,
        rng: &'a mut dyn simulator_domain::ports::DecisionRng,
        mode: simulator_domain::ports::DecisionMode,
    ) -> DecisionContext<'a> {
        DecisionContext {
            iteration: 1,
            clock: 0.0,
            mode,
            model,
            state_snapshot: Value::Null,
            rng,
            fallback_branch_probs: &[],
            num_ctx_override: None,
            num_predict_override: None,
        }
    }

    fn gateway_kind() -> DecisionKind {
        DecisionKind::GatewayRoute {
            gateway_id: "G1".into(),
            available_edges: vec!["Yes".into(), "No".into()],
        }
    }

    // ── done_reason variants ─────────────────────────────────────────────────

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn done_reason_stop_with_valid_edge_returns_decision() {
        let url = spawn_mock(serde_json::json!({
            "message": {"content": "{\"edge\":\"Yes\",\"reason\":\"ok\"}"},
            "done_reason": "stop"
        }))
        .await;

        let policy = OllamaDecisionPolicy::new(url, "test-model".into(), 4096, 256);
        let model = empty_model();
        let mut rng = NoopRng;
        let mut ctx = make_ctx(&model, &mut rng);

        let (decision, trace) = policy.decide(&mut ctx, gateway_kind()).unwrap();
        match decision {
            Decision::EdgeChoice(e) => assert_eq!(e, "Yes"),
            _ => panic!("expected EdgeChoice"),
        }
        assert_eq!(trace.decision, "Yes");
        assert_eq!(trace.reason, "ok");
        assert_eq!(trace.mode, DecisionMode::ThinkOn);
        assert!(!trace.fallback_used);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn done_reason_stop_with_out_of_set_edge_returns_invalid_llm_output() {
        let url = spawn_mock(serde_json::json!({
            "message": {"content": "{\"edge\":\"Maybe\",\"reason\":\"x\"}"},
            "done_reason": "stop"
        }))
        .await;
        let policy = OllamaDecisionPolicy::new(url, "test".into(), 4096, 256);
        let model = empty_model();
        let mut rng = NoopRng;
        let mut ctx = make_ctx(&model, &mut rng);

        match policy.decide(&mut ctx, gateway_kind()) {
            Err(DecisionError::InvalidLlmOutput { got, expected }) => {
                assert_eq!(got, "Maybe");
                assert_eq!(expected, vec!["Yes".to_string(), "No".to_string()]);
            }
            other => panic!("expected InvalidLlmOutput, got {other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn done_reason_length_without_counts_defaults_to_output_exhausted() {
        // Mock omits prompt_eval_count and eval_count. Per A.4 dispatch logic,
        // we can't tell which budget overflowed, so we default to the more
        // common Mode-B case (output budget = num_predict).
        let url = spawn_mock(serde_json::json!({
            "message": {"content": "{}"}, "done_reason": "length"
        }))
        .await;
        let policy = OllamaDecisionPolicy::new(url, "test".into(), 4096, 256);
        let model = empty_model();
        let mut rng = NoopRng;
        let mut ctx = make_ctx(&model, &mut rng);

        assert!(matches!(
            policy.decide(&mut ctx, gateway_kind()),
            Err(DecisionError::OutputBudgetExhausted)
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn done_reason_length_with_context_overflow_returns_context_exhausted() {
        // prompt_eval_count + eval_count == num_ctx → context window overflow.
        // num_ctx=4096, prompt_eval_count=3500, eval_count=600, sum=4100 >= 4096.
        // eval_count=600 < num_predict=2048, so it's NOT output-budget exhaustion.
        let url = spawn_mock(serde_json::json!({
            "message": {"content": "{}"},
            "done_reason": "length",
            "prompt_eval_count": 3500,
            "eval_count": 600,
        }))
        .await;
        let policy = OllamaDecisionPolicy::new(url, "test".into(), 4096, 2048);
        let model = empty_model();
        let mut rng = NoopRng;
        let mut ctx = make_ctx(&model, &mut rng);

        assert!(matches!(
            policy.decide(&mut ctx, gateway_kind()),
            Err(DecisionError::ContextExhausted)
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn done_reason_length_with_output_overflow_returns_output_exhausted() {
        // eval_count >= num_predict → output budget exhausted. Prompt+output
        // (300+256=556) is well under num_ctx (4096), so it's NOT context
        // exhaustion. This is the most common real-world failure for Mode B
        // when the chain-of-thought is too verbose.
        let url = spawn_mock(serde_json::json!({
            "message": {"content": "{}"},
            "done_reason": "length",
            "prompt_eval_count": 300,
            "eval_count": 256,
        }))
        .await;
        let policy = OllamaDecisionPolicy::new(url, "test".into(), 4096, 256);
        let model = empty_model();
        let mut rng = NoopRng;
        let mut ctx = make_ctx(&model, &mut rng);

        assert!(matches!(
            policy.decide(&mut ctx, gateway_kind()),
            Err(DecisionError::OutputBudgetExhausted)
        ));
    }

    // ── Phase 6 B.4: per-request num_ctx / num_predict overrides ─────────────

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn override_replaces_policy_defaults_in_wire_request_mode_b() {
        // Policy defaults: num_ctx=4096, num_predict=2048.
        // Override: num_ctx=8192, num_predict=3072.
        // Wire body must show the override values, not the policy defaults.
        let (url, captured) = spawn_mock_capturing_body(serde_json::json!({
            "message": {"content": "{\"edge\":\"Yes\",\"reason\":\"x\"}"},
            "done_reason": "stop"
        }))
        .await;
        let policy = OllamaDecisionPolicy::new(url, "test".into(), 4096, 2048);
        let model = empty_model();
        let mut rng = NoopRng;
        let mut ctx = make_ctx(&model, &mut rng);
        ctx.num_ctx_override = Some(8192);
        ctx.num_predict_override = Some(3072);

        let _ = policy.decide(&mut ctx, gateway_kind());

        let body = captured.lock().unwrap().clone().expect("request captured");
        let options = body.get("options").expect("options");
        assert_eq!(options.get("num_ctx").and_then(|v| v.as_u64()), Some(8192));
        assert_eq!(options.get("num_predict").and_then(|v| v.as_u64()), Some(3072));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn num_predict_override_does_not_leak_into_mode_a() {
        // Critical invariant: Mode A's hardcoded MODE_A_NUM_PREDICT=256 is
        // pinned. Even with num_predict_override=Some(8192) set, a ThinkOff
        // decision must send num_predict=256 on the wire — anything else
        // would inflate Mode A's snap-decision budget and waste generation
        // slack with no quality benefit.
        let (url, captured) = spawn_mock_capturing_body(serde_json::json!({
            "message": {"content": "{\"edge\":\"Yes\",\"reason\":\"x\"}"},
            "done_reason": "stop"
        }))
        .await;
        let policy = OllamaDecisionPolicy::new(url, "test".into(), 4096, 2048);
        let model = empty_model();
        let mut rng = NoopRng;
        let mut ctx = make_ctx_with_mode(&model, &mut rng, DecisionMode::ThinkOff);
        ctx.num_predict_override = Some(8192);

        let _ = policy.decide(&mut ctx, gateway_kind());

        let body = captured.lock().unwrap().clone().expect("request captured");
        let options = body.get("options").expect("options");
        assert_eq!(
            options.get("num_predict").and_then(|v| v.as_u64()),
            Some(256),
            "Mode A must use hardcoded MODE_A_NUM_PREDICT, never the override"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn num_predict_capped_at_half_num_ctx_when_override_exceeds_window() {
        // Cross-field invariant: an output budget larger than the KV cache
        // is logically unreachable — Ollama silently clamps anyway. The
        // policy enforces the cap explicitly with a stderr warning so the
        // coercion is visible to operators.
        let (url, captured) = spawn_mock_capturing_body(serde_json::json!({
            "message": {"content": "{\"edge\":\"Yes\",\"reason\":\"x\"}"},
            "done_reason": "stop"
        }))
        .await;
        let policy = OllamaDecisionPolicy::new(url, "test".into(), 4096, 2048);
        let model = empty_model();
        let mut rng = NoopRng;
        let mut ctx = make_ctx(&model, &mut rng);
        // ThinkOn so the invariant applies (Mode A is exempt; pinned to 256).
        ctx.num_ctx_override = Some(4096);
        ctx.num_predict_override = Some(16384); // > num_ctx, must be capped

        let _ = policy.decide(&mut ctx, gateway_kind());

        let body = captured.lock().unwrap().clone().expect("request captured");
        let options = body.get("options").expect("options");
        assert_eq!(options.get("num_ctx").and_then(|v| v.as_u64()), Some(4096));
        assert_eq!(
            options.get("num_predict").and_then(|v| v.as_u64()),
            Some(2048), // num_ctx / 2
            "num_predict must be capped at num_ctx/2 when override exceeds window"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn done_reason_load_returns_llm_unavailable_with_lifecycle_msg() {
        let url = spawn_mock(serde_json::json!({
            "message": {"content": "{}"}, "done_reason": "load"
        }))
        .await;
        let policy = OllamaDecisionPolicy::new(url, "test".into(), 4096, 256);
        let model = empty_model();
        let mut rng = NoopRng;
        let mut ctx = make_ctx(&model, &mut rng);

        match policy.decide(&mut ctx, gateway_kind()) {
            Err(DecisionError::LlmUnavailable(msg)) => assert!(msg.contains("load")),
            other => panic!("expected LlmUnavailable, got {other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn done_reason_unload_returns_llm_unavailable() {
        let url = spawn_mock(serde_json::json!({
            "message": {"content": "{}"}, "done_reason": "unload"
        }))
        .await;
        let policy = OllamaDecisionPolicy::new(url, "test".into(), 4096, 256);
        let model = empty_model();
        let mut rng = NoopRng;
        let mut ctx = make_ctx(&model, &mut rng);

        match policy.decide(&mut ctx, gateway_kind()) {
            Err(DecisionError::LlmUnavailable(msg)) => assert!(msg.contains("unload")),
            other => panic!("expected LlmUnavailable, got {other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn done_reason_abort_returns_llm_unavailable() {
        let url = spawn_mock(serde_json::json!({
            "message": {"content": "{}"}, "done_reason": "abort"
        }))
        .await;
        let policy = OllamaDecisionPolicy::new(url, "test".into(), 4096, 256);
        let model = empty_model();
        let mut rng = NoopRng;
        let mut ctx = make_ctx(&model, &mut rng);

        match policy.decide(&mut ctx, gateway_kind()) {
            Err(DecisionError::LlmUnavailable(msg)) => assert!(msg.contains("aborted")),
            other => panic!("expected LlmUnavailable, got {other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn done_reason_unknown_returns_malformed_response() {
        let url = spawn_mock(serde_json::json!({
            "message": {"content": "{}"}, "done_reason": "rocket_failure"
        }))
        .await;
        let policy = OllamaDecisionPolicy::new(url, "test".into(), 4096, 256);
        let model = empty_model();
        let mut rng = NoopRng;
        let mut ctx = make_ctx(&model, &mut rng);

        match policy.decide(&mut ctx, gateway_kind()) {
            Err(DecisionError::MalformedResponse(msg)) => {
                assert!(msg.contains("rocket_failure"))
            }
            other => panic!("expected MalformedResponse, got {other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn malformed_inner_json_returns_malformed_response() {
        let url = spawn_mock(serde_json::json!({
            "message": {"content": "not valid json"}, "done_reason": "stop"
        }))
        .await;
        let policy = OllamaDecisionPolicy::new(url, "test".into(), 4096, 256);
        let model = empty_model();
        let mut rng = NoopRng;
        let mut ctx = make_ctx(&model, &mut rng);

        match policy.decide(&mut ctx, gateway_kind()) {
            Err(DecisionError::MalformedResponse(_)) => {}
            other => panic!("expected MalformedResponse, got {other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn connect_refused_returns_llm_unavailable() {
        // Port :1 is reserved and won't accept connections.
        let policy = OllamaDecisionPolicy::new(
            "http://127.0.0.1:1".into(),
            "test".into(),
            4096,
            256,
        );
        let model = empty_model();
        let mut rng = NoopRng;
        let mut ctx = make_ctx(&model, &mut rng);

        match policy.decide(&mut ctx, gateway_kind()) {
            Err(DecisionError::LlmUnavailable(_)) => {}
            other => panic!("expected LlmUnavailable, got {other:?}"),
        }
    }

    /// F6 from pass-6 codex review: request-timeout behaviour.
    /// Mock sleeps 20s; policy's 15s timeout must fire and map to LlmUnavailable.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn request_timeout_maps_to_llm_unavailable_within_timeout_window() {
        let url = spawn_slow_mock(20).await;
        let policy = OllamaDecisionPolicy::new(url, "test".into(), 4096, 256);
        let model = empty_model();
        let mut rng = NoopRng;
        let mut ctx = make_ctx(&model, &mut rng);

        let start = std::time::Instant::now();
        let result = policy.decide(&mut ctx, gateway_kind());
        let elapsed = start.elapsed();

        match result {
            Err(DecisionError::LlmUnavailable(msg)) => {
                assert!(msg.contains("timeout"), "msg: {msg}")
            }
            other => panic!("expected LlmUnavailable(timeout), got {other:?}"),
        }
        // Tolerance: must fire within timeout + slack (≥14s, <19s) to prove
        // the 15s timeout fired (not the 20s mock sleep).
        assert!(
            elapsed.as_secs() >= 14,
            "timeout fired too early: {:?}",
            elapsed
        );
        assert!(
            elapsed.as_secs() < 19,
            "timeout fired too late (mock served full sleep): {:?}",
            elapsed
        );
    }

    /// H1b from codex review: async-bridge happy path under multi-thread runtime.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_bridge_works_under_multi_thread_runtime() {
        let url = spawn_mock(serde_json::json!({
            "message": {"content": "{\"edge\":\"Yes\",\"reason\":\"x\"}"},
            "done_reason": "stop"
        }))
        .await;

        // Call from inside a spawn_blocking block — emulates the SSE handler
        // dispatch path. Must complete without deadlock.
        // model, rng and ctx must be owned inside the closure to satisfy 'static.
        let result = tokio::task::spawn_blocking(move || {
            let policy = OllamaDecisionPolicy::new(url, "test".into(), 4096, 256);
            let model = empty_model();
            let mut rng = NoopRng;
            let mut ctx = DecisionContext {
                iteration: 1,
                clock: 0.0,
                mode: simulator_domain::ports::DecisionMode::ThinkOn,
                model: &model,
                state_snapshot: serde_json::Value::Null,
                rng: &mut rng,
                fallback_branch_probs: &[],
                num_ctx_override: None,
                num_predict_override: None,
            };
            policy
                .decide(&mut ctx, gateway_kind())
                .map(|(d, _)| match d {
                    Decision::EdgeChoice(e) => e,
                    _ => panic!("expected EdgeChoice"),
                })
        });
        let edge = result.await.expect("spawn_blocking joined").expect("decide returned ok");
        assert_eq!(edge, "Yes");
    }

    // ── Mode A / Mode B wire-level differentiation (Phase 1.5) ─────────────────

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ollama_decision_omits_think_when_mode_on() {
        let (url, captured) = spawn_mock_capturing_body(serde_json::json!({
            "message": {"content": "{\"edge\":\"Yes\",\"reason\":\"x\"}"},
            "done_reason": "stop"
        }))
        .await;
        let policy = OllamaDecisionPolicy::new(url, "test".into(), 4096, 2048);
        let model = empty_model();
        let mut rng = NoopRng;
        let mut ctx = make_ctx_with_mode(&model, &mut rng, DecisionMode::ThinkOn);

        let (_, _) = policy.decide(&mut ctx, gateway_kind()).unwrap();

        let body = captured.lock().unwrap().clone().expect("mock did not receive request");
        // think field must be ABSENT (not null) for gemma4:e4b chain-of-thought default
        assert!(
            body.get("think").is_none(),
            "expected think field absent for Mode B; got: {body}"
        );
        let num_predict = body["options"]["num_predict"].as_u64().expect("num_predict missing");
        assert_eq!(
            num_predict, 2048,
            "Mode B should use self.num_predict (PS_AGENTIC_THINK_BUDGET)"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ollama_decision_sends_think_false_when_mode_off() {
        let (url, captured) = spawn_mock_capturing_body(serde_json::json!({
            "message": {"content": "{\"edge\":\"Yes\",\"reason\":\"x\"}"},
            "done_reason": "stop"
        }))
        .await;
        let policy = OllamaDecisionPolicy::new(url, "test".into(), 4096, 2048);
        let model = empty_model();
        let mut rng = NoopRng;
        let mut ctx = make_ctx_with_mode(&model, &mut rng, DecisionMode::ThinkOff);

        let (_, trace) = policy.decide(&mut ctx, gateway_kind()).unwrap();

        let body = captured.lock().unwrap().clone().expect("mock did not receive request");
        assert_eq!(
            body.get("think"),
            Some(&serde_json::Value::Bool(false)),
            "expected think:false for Mode A; got: {body}"
        );
        let num_predict = body["options"]["num_predict"].as_u64().expect("num_predict missing");
        assert_eq!(
            num_predict, 256,
            "Mode A should use hardcoded MODE_A_NUM_PREDICT (256)"
        );
        // Trace should also reflect ThinkOff
        assert_eq!(trace.mode, DecisionMode::ThinkOff);
    }

    /// Documents the multi-thread runtime precondition (spec §4.1). On a
    /// current_thread runtime, `block_in_place` panics — verifies the failure
    /// is loud rather than silent.
    #[test]
    fn current_thread_runtime_panics_on_block_in_place() {
        use std::panic::{catch_unwind, AssertUnwindSafe};

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        // Inside the runtime, call decide() — this should panic during block_in_place.
        let panic_result = rt.block_on(async {
            // Use a URL we won't actually reach — the panic should happen before
            // the request is sent.
            let policy = OllamaDecisionPolicy::new(
                "http://127.0.0.1:1".into(),
                "test".into(),
                4096,
                256,
            );
            let model = empty_model();
            let mut rng = NoopRng;
            let mut ctx = make_ctx(&model, &mut rng);
            catch_unwind(AssertUnwindSafe(|| {
                let _ = policy.decide(&mut ctx, gateway_kind());
            }))
        });
        assert!(panic_result.is_err(), "expected panic on current_thread runtime");
    }

    /// Spec §8 unit test: verify the rendered prompt contains the actor list,
    /// task_id, state JSON, JSON response format string, and the appropriate
    /// mode instruction (one assertion per mode).
    #[test]
    fn build_task_assignment_prompt_includes_actors_state_and_format_instruction() {
        let task_id = "ReviewOrder";
        let actors = vec!["Alice".to_string(), "Bob".to_string()];
        let state = serde_json::json!({"clock_minutes": 42.0});

        // ThinkOff: no thinking preamble
        let prompt_off = OllamaDecisionPolicy::build_task_assignment_prompt(
            task_id,
            &actors,
            &state,
            DecisionMode::ThinkOff,
        );
        assert!(prompt_off.contains("ReviewOrder"), "prompt must contain task_id");
        assert!(prompt_off.contains("Alice"), "prompt must contain first actor");
        assert!(prompt_off.contains("Bob"), "prompt must contain second actor");
        assert!(prompt_off.contains("clock_minutes"), "prompt must contain state JSON");
        assert!(
            prompt_off.contains("\"actor\""),
            "prompt must contain JSON response format"
        );
        assert!(
            prompt_off.contains("no thinking, no preamble"),
            "ThinkOff prompt must contain snap-decision instruction"
        );

        // ThinkOn: chain-of-thought instruction
        let prompt_on = OllamaDecisionPolicy::build_task_assignment_prompt(
            task_id,
            &actors,
            &state,
            DecisionMode::ThinkOn,
        );
        assert!(
            prompt_on.contains("Think briefly"),
            "ThinkOn prompt must contain reasoning instruction"
        );
        assert!(
            prompt_on.contains("\"actor\""),
            "ThinkOn prompt must also contain JSON format"
        );
    }

    // ── Phase 4: dual-instance URL routing tests ─────────────────────────────

    /// Both url_mode_a and url_mode_b are None → url_for_mode returns url_default
    /// for both ThinkOff and ThinkOn.
    #[test]
    fn url_for_mode_falls_back_when_envs_unset() {
        let policy = OllamaDecisionPolicy {
            http: reqwest::Client::new(),
            url_default: "http://default:11434".into(),
            url_mode_a: None,
            url_mode_b: None,
            model: "test".into(),
            num_ctx: 4096,
            num_predict: 2048,
        };
        assert_eq!(policy.url_for_mode(DecisionMode::ThinkOff), "http://default:11434");
        assert_eq!(policy.url_for_mode(DecisionMode::ThinkOn), "http://default:11434");
    }

    /// Regression: `from_env_with_default_url` must use the caller-supplied URL
    /// as `url_default` (NOT re-read `OLLAMA_URL`). This is the wiring that lets
    /// the `--ollama-url` CLI flag reach the agentic decision policy via
    /// `Config::ollama_url`. Before the fix, a `--ollama-url` deployment fell
    /// back to localhost and produced 100% deterministic fallbacks while the
    /// health pill showed green. The assertion targets `url_default` directly so
    /// it is independent of any Mode A/B env vars set in the test environment.
    #[test]
    fn from_env_with_default_url_uses_supplied_url_as_default() {
        let policy =
            OllamaDecisionPolicy::from_env_with_default_url("http://192.168.88.248:11434".into());
        assert_eq!(policy.url_default, "http://192.168.88.248:11434");
    }

    /// url_mode_a is set, url_mode_b is None.
    /// ThinkOff → url_mode_a; ThinkOn → url_default.
    #[test]
    fn url_for_mode_routes_to_mode_a_when_only_a_set() {
        let policy = OllamaDecisionPolicy {
            http: reqwest::Client::new(),
            url_default: "http://default:11434".into(),
            url_mode_a: Some("http://mode-a:11434".into()),
            url_mode_b: None,
            model: "test".into(),
            num_ctx: 4096,
            num_predict: 2048,
        };
        assert_eq!(policy.url_for_mode(DecisionMode::ThinkOff), "http://mode-a:11434");
        assert_eq!(policy.url_for_mode(DecisionMode::ThinkOn), "http://default:11434");
    }

    /// Both url_mode_a and url_mode_b are set to different URLs.
    /// Each mode routes to its dedicated URL.
    #[test]
    fn url_for_mode_routes_per_mode_when_both_set() {
        let policy = OllamaDecisionPolicy {
            http: reqwest::Client::new(),
            url_default: "http://default:11434".into(),
            url_mode_a: Some("http://mode-a:11434".into()),
            url_mode_b: Some("http://mode-b:11435".into()),
            model: "test".into(),
            num_ctx: 4096,
            num_predict: 2048,
        };
        assert_eq!(policy.url_for_mode(DecisionMode::ThinkOff), "http://mode-a:11434");
        assert_eq!(policy.url_for_mode(DecisionMode::ThinkOn), "http://mode-b:11435");
    }

    /// Spin up a mock server, point url_mode_a at it, issue a ThinkOff
    /// TaskAssignment call, and verify trace.instance_url == Some(mock_url).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn trace_records_instance_url_when_dual_instance_configured() {
        let mock_url = spawn_mock(serde_json::json!({
            "message": {"content": "{\"actor\":\"Alice\",\"reason\":\"available\"}"},
            "done_reason": "stop"
        }))
        .await;

        let policy = OllamaDecisionPolicy {
            http: reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(5))
                .timeout(std::time::Duration::from_secs(15))
                .build()
                .unwrap(),
            url_default: "http://127.0.0.1:1".into(), // unreachable; Mode A must NOT hit this
            url_mode_a: Some(mock_url.clone()),
            url_mode_b: None,
            model: "test".into(),
            num_ctx: 4096,
            num_predict: 2048,
        };
        let model = empty_model();
        let mut rng = NoopRng;
        let mut ctx = make_ctx_with_mode(&model, &mut rng, DecisionMode::ThinkOff);

        let kind = DecisionKind::TaskAssignment {
            task_id: "T1".into(),
            eligible_actors: vec!["Alice".into(), "Bob".into()],
        };
        let (_, trace) = policy.decide(&mut ctx, kind).unwrap();
        assert_eq!(
            trace.instance_url,
            Some(mock_url),
            "trace must record the URL of the Ollama instance that handled the call"
        );
    }

    /// Default URL points to a mock; mode_a and mode_b are both None.
    /// Any decide call should record instance_url == Some(default_url).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn trace_instance_url_falls_back_to_default_url_when_modes_unset() {
        let mock_url = spawn_mock(serde_json::json!({
            "message": {"content": "{\"edge\":\"Yes\",\"reason\":\"ok\"}"},
            "done_reason": "stop"
        }))
        .await;

        let policy = OllamaDecisionPolicy {
            http: reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(5))
                .timeout(std::time::Duration::from_secs(15))
                .build()
                .unwrap(),
            url_default: mock_url.clone(),
            url_mode_a: None,
            url_mode_b: None,
            model: "test".into(),
            num_ctx: 4096,
            num_predict: 2048,
        };
        let model = empty_model();
        let mut rng = NoopRng;
        // Use ThinkOn to confirm fallback applies to Mode B too.
        let mut ctx = make_ctx_with_mode(&model, &mut rng, DecisionMode::ThinkOn);

        let (_, trace) = policy.decide(&mut ctx, gateway_kind()).unwrap();
        assert_eq!(
            trace.instance_url,
            Some(mock_url),
            "trace must record the default URL when no mode-specific URLs are configured"
        );
    }

    // =========================================================================
    // Pure helper coverage: parsers, validators, prompt builders.
    // These need no Ollama and no runtime — they exercise the branch-heavy
    // validation logic directly.
    // =========================================================================

    use simulator_domain::parameter_set::{DurationVolatilityHint, IssueLikelihoodHint};

    fn matches_malformed(err: &DecisionError) -> bool {
        matches!(err, DecisionError::MalformedResponse(_))
    }
    fn matches_invalid(err: &DecisionError) -> bool {
        matches!(err, DecisionError::InvalidLlmOutput { .. })
    }

    // ─────────────── parse_and_validate_edge ───────────────

    #[test]
    fn validate_edge_accepts_in_set_and_rejects_out_of_set() {
        // Note: DecisionJson/TaskAssignmentJson/RefusalJson don't derive Debug,
        // so we pattern-match rather than calling unwrap()/unwrap_err().
        let edges = vec!["Yes".to_string(), "No".to_string()];
        match OllamaDecisionPolicy::parse_and_validate_edge(r#"{"edge":"Yes","reason":"r"}"#, &edges) {
            Ok(ok) => assert_eq!(ok.edge, "Yes"),
            Err(e) => panic!("expected Ok, got {e:?}"),
        }

        let out = OllamaDecisionPolicy::parse_and_validate_edge(r#"{"edge":"Maybe"}"#, &edges);
        assert!(matches!(out, Err(ref e) if matches_invalid(e)));

        let bad = OllamaDecisionPolicy::parse_and_validate_edge("not json", &edges);
        assert!(matches!(bad, Err(ref e) if matches_malformed(e)));
    }

    // ─────────────── parse_and_validate_actor ───────────────

    #[test]
    fn validate_actor_accepts_in_set_and_rejects_out_of_set() {
        let actors = vec!["Alice".to_string(), "Bob".to_string()];
        match OllamaDecisionPolicy::parse_and_validate_actor(r#"{"actor":"Bob","reason":"r"}"#, &actors) {
            Ok(ok) => assert_eq!(ok.actor, "Bob"),
            Err(e) => panic!("expected Ok, got {e:?}"),
        }

        let out = OllamaDecisionPolicy::parse_and_validate_actor(r#"{"actor":"Carol"}"#, &actors);
        assert!(matches!(out, Err(ref e) if matches_invalid(e)));

        let bad = OllamaDecisionPolicy::parse_and_validate_actor("{", &actors);
        assert!(matches!(bad, Err(ref e) if matches_malformed(e)));
    }

    // ─────────────── parse_refusal_response ───────────────

    #[test]
    fn refusal_accepts_json_boolean_both_ways() {
        match OllamaDecisionPolicy::parse_refusal_response(r#"{"refuse":true}"#) {
            Ok(t) => assert_eq!(t.refuse.as_bool(), Some(true)),
            Err(e) => panic!("expected Ok, got {e:?}"),
        }
        match OllamaDecisionPolicy::parse_refusal_response(r#"{"refuse":false,"reason":"ok"}"#) {
            Ok(f) => assert_eq!(f.refuse.as_bool(), Some(false)),
            Err(e) => panic!("expected Ok, got {e:?}"),
        }
    }

    #[test]
    fn refusal_rejects_string_bool_and_garbage() {
        // String "true" is not a JSON boolean → MalformedResponse.
        let s = OllamaDecisionPolicy::parse_refusal_response(r#"{"refuse":"true"}"#);
        assert!(matches!(s, Err(ref e) if matches_malformed(e)));
        let g = OllamaDecisionPolicy::parse_refusal_response("nope");
        assert!(matches!(g, Err(ref e) if matches_malformed(e)));
    }

    // ─────────────── parse_pace_response ───────────────

    #[test]
    fn pace_parses_simple_actions() {
        let peers: Vec<String> = vec![];
        for (raw, expect) in [
            (r#"{"action":"continue"}"#, PaceAction::Continue),
            (r#"{"action":"slow_down"}"#, PaceAction::SlowDown),
            (r#"{"action":"break"}"#, PaceAction::Break),
        ] {
            let (action, _) =
                OllamaDecisionPolicy::parse_pace_response(raw, &peers).unwrap();
            assert_eq!(action, expect);
        }
    }

    #[test]
    fn pace_hand_off_requires_valid_target_in_peers() {
        let peers = vec!["Dana".to_string()];
        // Valid hand_off.
        let (action, _) = OllamaDecisionPolicy::parse_pace_response(
            r#"{"action":"hand_off","target_actor":"Dana"}"#,
            &peers,
        )
        .unwrap();
        assert_eq!(action, PaceAction::HandOff { target_actor: "Dana".into() });

        // Null target → invalid.
        let null_target = OllamaDecisionPolicy::parse_pace_response(
            r#"{"action":"hand_off","target_actor":null}"#,
            &peers,
        )
        .unwrap_err();
        assert!(matches_invalid(&null_target));

        // Empty-string target → filtered to None → invalid.
        let empty_target = OllamaDecisionPolicy::parse_pace_response(
            r#"{"action":"hand_off","target_actor":""}"#,
            &peers,
        )
        .unwrap_err();
        assert!(matches_invalid(&empty_target));

        // Target not among peers → invalid.
        let unknown = OllamaDecisionPolicy::parse_pace_response(
            r#"{"action":"hand_off","target_actor":"Zed"}"#,
            &peers,
        )
        .unwrap_err();
        assert!(matches_invalid(&unknown));
    }

    #[test]
    fn pace_rejects_unknown_action_and_garbage() {
        let peers: Vec<String> = vec![];
        let unknown = OllamaDecisionPolicy::parse_pace_response(
            r#"{"action":"nap"}"#,
            &peers,
        )
        .unwrap_err();
        assert!(matches_invalid(&unknown));
        let garbage = OllamaDecisionPolicy::parse_pace_response("xx", &peers).unwrap_err();
        assert!(matches_malformed(&garbage));
    }

    // ─────────────── serialize_pace_action_short ───────────────

    #[test]
    fn serialize_pace_action_short_covers_all_variants() {
        assert_eq!(
            OllamaDecisionPolicy::serialize_pace_action_short(&PaceAction::Continue),
            "continue"
        );
        assert_eq!(
            OllamaDecisionPolicy::serialize_pace_action_short(&PaceAction::SlowDown),
            "slow_down"
        );
        assert_eq!(
            OllamaDecisionPolicy::serialize_pace_action_short(&PaceAction::Break),
            "break"
        );
        assert_eq!(
            OllamaDecisionPolicy::serialize_pace_action_short(&PaceAction::HandOff {
                target_actor: "Dana".into()
            }),
            "hand_off:Dana"
        );
    }

    // ─────────────── parse_quality_outcome_response ───────────────

    fn empty_ancestor_map() -> std::collections::HashMap<String, String> {
        std::collections::HashMap::new()
    }

    #[test]
    fn quality_outcome_parses_all_categories_and_severities() {
        for cat in ["none", "data", "process", "resource", "external"] {
            let json = format!(
                r#"{{"issue_probability":0.2,"category":"{cat}","severity":"low"}}"#
            );
            let out = OllamaDecisionPolicy::parse_quality_outcome_response(
                &json,
                &empty_ancestor_map(),
            )
            .unwrap();
            assert!((out.issue_probability - 0.2).abs() < 1e-9);
        }
        for sev in ["low", "medium", "high"] {
            let json = format!(
                r#"{{"issue_probability":0.2,"category":"data","severity":"{sev}"}}"#
            );
            assert!(OllamaDecisionPolicy::parse_quality_outcome_response(
                &json,
                &empty_ancestor_map()
            )
            .is_ok());
        }
    }

    #[test]
    fn quality_outcome_clamps_negative_delay_and_strips_fence() {
        // Markdown-fenced JSON with a negative delay → clamped to 0.0.
        let fenced = "```json\n{\"issue_probability\":0.5,\"category\":\"data\",\"severity\":\"high\",\"added_delay_min\":-9.0}\n```";
        let out = OllamaDecisionPolicy::parse_quality_outcome_response(
            fenced,
            &empty_ancestor_map(),
        )
        .unwrap();
        assert_eq!(out.added_delay_min, 0.0);
    }

    #[test]
    fn quality_outcome_maps_rework_to_via_ancestor_map_and_passthrough() {
        let mut map = std::collections::HashMap::new();
        map.insert("Bake".to_string(), "node-7".to_string());
        // Known name → mapped id.
        let mapped = OllamaDecisionPolicy::parse_quality_outcome_response(
            r#"{"issue_probability":0.1,"category":"process","severity":"low","rework_to":"Bake"}"#,
            &map,
        )
        .unwrap();
        assert_eq!(mapped.rework_to.as_deref(), Some("node-7"));
        // Unknown name → passthrough unchanged.
        let passthrough = OllamaDecisionPolicy::parse_quality_outcome_response(
            r#"{"issue_probability":0.1,"category":"process","severity":"low","rework_to":"Ghost"}"#,
            &map,
        )
        .unwrap();
        assert_eq!(passthrough.rework_to.as_deref(), Some("Ghost"));
    }

    #[test]
    fn quality_outcome_rejects_bad_inputs() {
        // Probability out of range.
        let oob = OllamaDecisionPolicy::parse_quality_outcome_response(
            r#"{"issue_probability":1.5,"category":"data","severity":"low"}"#,
            &empty_ancestor_map(),
        )
        .unwrap_err();
        assert!(matches_malformed(&oob));
        // Unknown category.
        let cat = OllamaDecisionPolicy::parse_quality_outcome_response(
            r#"{"issue_probability":0.2,"category":"weird","severity":"low"}"#,
            &empty_ancestor_map(),
        )
        .unwrap_err();
        assert!(matches_invalid(&cat));
        // Unknown severity.
        let sev = OllamaDecisionPolicy::parse_quality_outcome_response(
            r#"{"issue_probability":0.2,"category":"data","severity":"extreme"}"#,
            &empty_ancestor_map(),
        )
        .unwrap_err();
        assert!(matches_invalid(&sev));
        // Garbage JSON.
        let bad = OllamaDecisionPolicy::parse_quality_outcome_response(
            "definitely not json",
            &empty_ancestor_map(),
        )
        .unwrap_err();
        assert!(matches_malformed(&bad));
    }

    // ─────────────── parse_duration_modulator_response ───────────────

    #[test]
    fn duration_modulator_parses_value_and_strips_fence() {
        let plain = OllamaDecisionPolicy::parse_duration_modulator_response(
            r#"{"multiplier":1.3,"reasoning_summary":"busy"}"#,
        )
        .unwrap();
        assert!((plain.multiplier - 1.3).abs() < 1e-9);

        let fenced = OllamaDecisionPolicy::parse_duration_modulator_response(
            "```json\n{\"multiplier\":0.8}\n```",
        )
        .unwrap();
        assert!((fenced.multiplier - 0.8).abs() < 1e-9);
    }

    #[test]
    fn duration_modulator_rejects_garbage() {
        let bad = OllamaDecisionPolicy::parse_duration_modulator_response("oops").unwrap_err();
        assert!(matches_malformed(&bad));
    }

    // ─────────────── prompt builders (mode + optional-section branches) ───────────────

    #[test]
    fn refusal_prompt_switches_instruction_by_mode() {
        let off = OllamaDecisionPolicy::build_refusal_prompt(
            "T", "A", 3, 0.5, "queue", DecisionMode::ThinkOff,
        );
        assert!(off.contains("no thinking"));
        assert!(off.contains("Your fatigue: 50%"));
        let on = OllamaDecisionPolicy::build_refusal_prompt(
            "T", "A", 3, 0.5, "queue", DecisionMode::ThinkOn,
        );
        assert!(on.contains("Think briefly"));
    }

    #[test]
    fn pace_prompt_includes_hand_off_only_with_peers() {
        let no_peers = OllamaDecisionPolicy::build_pace_prompt(
            "A", 0.2, 0.4, &[], DecisionMode::ThinkOff,
        );
        assert!(no_peers.contains("Peers who could take over: none"));
        assert!(!no_peers.contains("hand_off"));
        assert!(!no_peers.contains("target_actor"));

        let peers = vec!["Bob".to_string()];
        let with_peers = OllamaDecisionPolicy::build_pace_prompt(
            "A", 0.2, 0.4, &peers, DecisionMode::ThinkOn,
        );
        assert!(with_peers.contains("hand_off"));
        assert!(with_peers.contains("target_actor"));
        assert!(with_peers.contains("Bob"));
        assert!(with_peers.contains("Think briefly"));
    }

    #[test]
    fn gateway_prompt_lists_edges_and_state() {
        let edges = vec!["Yes".to_string(), "No".to_string()];
        let prompt = OllamaDecisionPolicy::build_gateway_prompt(
            "G1",
            &edges,
            &serde_json::json!({"k": "v"}),
        );
        assert!(prompt.contains("Gateway: G1"));
        assert!(prompt.contains("Yes, No"));
        assert!(prompt.contains("\"k\":\"v\""));
    }

    #[test]
    fn quality_outcome_prompt_handles_hint_variants_and_rework_clause() {
        let snap = serde_json::json!({"tasks_today": 4, "queue_depth": 2});
        // Named hint + no ancestors → "No upstream tasks" clause.
        let low = OllamaDecisionPolicy::build_quality_outcome_prompt(
            "Bake", "Alice", &IssueLikelihoodHint::Low, 0, 2, &snap, &[], DecisionMode::ThinkOff,
        );
        assert!(low.contains("Low (base rate ~1%)"));
        assert!(low.contains("No upstream tasks"));
        // Custom hint + ancestors → custom percent + rework destinations clause.
        let ancestors = vec!["Prep".to_string()];
        let custom = OllamaDecisionPolicy::build_quality_outcome_prompt(
            "Bake", "Alice", &IssueLikelihoodHint::Custom(0.25), 1, 2, &snap, &ancestors,
            DecisionMode::ThinkOn,
        );
        assert!(custom.contains("Custom (25%)"));
        assert!(custom.contains("Eligible rework destinations"));
        assert!(custom.contains("Prep"));
        assert!(custom.contains("Think briefly"));
    }

    #[test]
    fn duration_modulator_prompt_covers_volatility_labels() {
        let snap = serde_json::json!({});
        for hint in [
            DurationVolatilityHint::Low,
            DurationVolatilityHint::Medium,
            DurationVolatilityHint::High,
        ] {
            let p = OllamaDecisionPolicy::build_duration_modulator_prompt(
                "T", "A", 12.5, &hint, &snap, DecisionMode::ThinkOff,
            );
            assert!(p.contains("multiplier"));
            assert!(p.contains("baseline duration this run: 12.5 min"));
        }
    }

    #[test]
    fn narration_prompt_switches_by_mode() {
        let summary = serde_json::json!({"runs": 100});
        let off = OllamaDecisionPolicy::build_narration_prompt(&summary, DecisionMode::ThinkOff);
        assert!(off.contains("2-3 sentence"));
        let on = OllamaDecisionPolicy::build_narration_prompt(&summary, DecisionMode::ThinkOn);
        assert!(on.contains("Think briefly"));
    }
}
