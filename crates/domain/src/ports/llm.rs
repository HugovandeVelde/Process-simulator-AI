//! LlmClient port — inference + embedding + model discovery.
//!
//! The adapter (simulator-adapters-llm in Stage 3) holds runtime configuration
//! internally and re-reads the active model name per call so that
//! `POST /api/config/model` takes effect on subsequent calls without restart.
//! The trait does NOT carry model identifiers per call; callers don't reach
//! around the port to learn which model is currently active.
//!
//! Errors propagate as `anyhow::Result`. Callers decide whether to fall back
//! (graceful Ollama-absent paths) or propagate.

use anyhow::Result;
use futures::Stream;
use serde::{Deserialize, Serialize};
use std::pin::Pin;
use std::sync::Arc;

/// A single chat message routed to an LLM. `role` mirrors Ollama's
/// "system"/"user"/"assistant" convention but is opaque to the domain.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

/// Token usage reported by the backend for a single chat completion.
///
/// `input_tokens` mirrors Ollama's `prompt_eval_count`, `output_tokens` its
/// `eval_count`. Used for cloud-API cost estimation surfaced on the results
/// page. Both default to 0 when the backend omits them.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u32,
    pub output_tokens: u32,
}

/// Optional callback invoked once per chat completion with the backend's token
/// usage. Wrapped in a newtype so `ChatOptions` can keep deriving `Debug`
/// (the boxed closure is opaque) without coupling the domain to any runtime.
#[derive(Clone)]
pub struct UsageSink(Arc<dyn Fn(TokenUsage) + Send + Sync>);

impl UsageSink {
    pub fn new(f: impl Fn(TokenUsage) + Send + Sync + 'static) -> Self {
        UsageSink(Arc::new(f))
    }

    /// Report usage to the sink. No-op-safe: callers hold an `Option<UsageSink>`
    /// and only invoke this when a sink is present.
    pub fn report(&self, usage: TokenUsage) {
        (self.0)(usage)
    }
}

impl std::fmt::Debug for UsageSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("UsageSink(<fn>)")
    }
}

/// Per-call options. Adapters translate to their backend's shape.
#[derive(Debug, Clone, Default)]
pub struct ChatOptions {
    pub temperature: f32,
    pub num_predict: u32,
    /// Whether to pass through "thinking" tokens from reasoning models.
    /// Off by default (matches current production callers).
    pub emit_thinking: bool,
    /// Optional sink for backend-reported token usage. Adapters invoke it once
    /// when the final response envelope arrives. `None` for callers that don't
    /// track token usage (the default).
    pub usage_sink: Option<UsageSink>,
}

/// A boxed dynamic stream of token strings. Each `Ok(String)` is a chunk; an
/// `Err` aborts the stream.
pub type ChatStream = Pin<Box<dyn Stream<Item = Result<String>> + Send>>;

/// Native dimensionality vector returned by an embedding model.
pub type EmbeddingVector = Vec<f32>;

/// Categorized model list returned by `/api/ollama/models`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CategorizedModels {
    pub inference: Vec<String>,
    pub embedding: Vec<String>,
}

/// Port for inference + embedding services.
///
/// **Method object-safety:** uses hand-written `Pin<Box<dyn Future>>` returns
/// (not native AFIT) because we need `Arc<dyn LlmClient>` in AppState. Native
/// AFIT does not support `dyn` traits in stable Rust as of Jan 2026.
pub trait LlmClient: Send + Sync {
    /// Stream a chat completion. The returned stream yields token chunks as
    /// they arrive. The adapter MUST drop the stream cleanly if the consumer
    /// stops polling.
    fn chat_stream(
        &self,
        messages: Vec<ChatMessage>,
        options: ChatOptions,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<ChatStream>> + Send + '_>>;

    /// Embed a single text into a fixed-dimensionality vector. The dimension
    /// is determined by the embedding model the adapter is configured with.
    fn embed(
        &self,
        text: &str,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<EmbeddingVector>> + Send + '_>>;

    /// List installed models, categorized by capability. Used by the model
    /// picker UI.
    fn list_models(
        &self,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<CategorizedModels>> + Send + '_>>;
}

/// Helper to collect a chat stream into a single `String`, bridging the
/// streaming API to call sites that only need the final response (e.g. the
/// Validator).
pub async fn collect_chat(
    client: &dyn LlmClient,
    messages: Vec<ChatMessage>,
    options: ChatOptions,
) -> Result<String> {
    use futures::StreamExt;
    let mut stream = client.chat_stream(messages, options).await?;
    let mut out = String::new();
    while let Some(chunk) = stream.next().await {
        out.push_str(&chunk?);
    }
    Ok(out)
}
