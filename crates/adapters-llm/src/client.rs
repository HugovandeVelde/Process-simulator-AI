//! OllamaClient struct + LlmConfigSource trait.

use anyhow::{anyhow, Result};
use simulator_domain::ports::llm::{
    CategorizedModels, ChatMessage, ChatOptions, ChatStream, EmbeddingVector, LlmClient,
};
use std::pin::Pin;
use std::sync::Arc;

/// Typed error returned by `OllamaClient::chat_with_overflow_check` when the
/// input prompt was truncated by Ollama (silently or otherwise).
///
/// Detected post-hoc from the response's `prompt_eval_count` / `done_reason`
/// because Ollama 0.23.0 does **not** honour `truncate: false` on `/api/chat`
/// — it silently truncates oversized prompts to whatever `num_ctx` the model
/// is loaded with. The adapter has to detect the signal afterwards.
///
/// Downcastable from an `anyhow::Error` via `err.downcast_ref::<ContextOverflowError>()`.
#[derive(Debug, Clone)]
pub struct ContextOverflowError {
    /// Number of input tokens Ollama actually processed (from `prompt_eval_count`).
    pub prompt_eval_count: u32,
    /// The `num_ctx` value the adapter requested in this call.
    pub num_ctx: u32,
    /// Rough estimate of how many tokens the caller's prompt contained
    /// (chars/4 heuristic). Useful for diagnosis when Ollama uses a different
    /// num_ctx than the caller requested.
    pub estimated_input_tokens: u32,
}

impl std::fmt::Display for ContextOverflowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Ollama context overflow: input was truncated (prompt_eval_count={} for requested num_ctx={}, estimated input ~{} tokens). Trim the prompt or raise num_ctx.",
            self.prompt_eval_count, self.num_ctx, self.estimated_input_tokens
        )
    }
}

impl std::error::Error for ContextOverflowError {}

/// Snapshot of the LLM-relevant configuration the adapter needs.
/// Constructed fresh on each call so runtime mutations of Config take
/// effect immediately.
#[derive(Debug, Clone)]
pub struct LlmConfigSnapshot {
    pub url: String,
    pub model: String,
    pub embedding_model: Option<String>,
    /// Target dimension every embedding is truncated + L2-renormalized to.
    /// Must match the dimension of the Chroma collections the vectors are
    /// stored in. Sourced from `Config.embedding_dim` so a runtime change
    /// takes effect on the next embed without a restart.
    pub embedding_dim: usize,
}

/// Caller-provided source of the current LLM configuration.
/// App impls this over its Arc<ArcSwap<Config>> in Stage 3.3.
pub trait LlmConfigSource: Send + Sync {
    fn snapshot(&self) -> LlmConfigSnapshot;
}

pub struct OllamaClient {
    http: reqwest::Client,
    config_source: Arc<dyn LlmConfigSource>,
}

impl OllamaClient {
    pub fn new(config_source: Arc<dyn LlmConfigSource>) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(15))
            .timeout(std::time::Duration::from_secs(1800))
            .build()
            .expect("reqwest client init");
        Self { http, config_source }
    }

    /// Used by the chat_stream and embed methods; exposed inside the crate so
    /// the ollama/embedding modules can read the active config.
    pub(crate) fn snapshot(&self) -> LlmConfigSnapshot {
        self.config_source.snapshot()
    }

    /// Exposed inside the crate so the ollama/embedding modules can reuse
    /// the connection pool.
    pub(crate) fn http(&self) -> &reqwest::Client {
        &self.http
    }

    /// Chat completion with explicit `num_ctx`, `truncate: false`, and
    /// post-response overflow detection. Returns `Err` downcastable to
    /// `ContextOverflowError` when the input prompt was truncated by Ollama
    /// (either silently or via an HTTP error response, depending on the
    /// Ollama version).
    ///
    /// **Sibling method, not part of the `LlmClient` port** — the port's
    /// `ChatOptions` deliberately lacks a `num_ctx` field (see
    /// `OllamaDecisionPolicy`'s file header) and changing that would break 28
    /// existing call-sites. This method exists so the adapter can demonstrate
    /// overflow-detection capability without rippling a breaking change
    /// through the codebase. Production paths can adopt it incrementally.
    ///
    /// Uses non-streaming `stream: false` so the post-response metadata
    /// (`prompt_eval_count`, `done_reason`) is available before the result is
    /// returned to the caller.
    pub async fn chat_with_overflow_check(
        &self,
        messages: Vec<ChatMessage>,
        options: ChatOptions,
        num_ctx: u32,
    ) -> Result<String> {
        let snap = self.snapshot();
        let url = format!("{}/api/chat", snap.url.trim_end_matches('/'));

        let wire_messages: Vec<serde_json::Value> = messages
            .iter()
            .map(|m| serde_json::json!({ "role": m.role, "content": m.content }))
            .collect();

        let payload = serde_json::json!({
            "model": snap.model,
            "messages": wire_messages,
            "stream": false,
            "think": options.emit_thinking,
            "options": {
                "temperature": options.temperature,
                "num_predict": options.num_predict,
                "num_ctx": num_ctx,
                "truncate": false,
            }
        });

        // chars/4 is a conservative English-token heuristic — it under-estimates
        // (true tokenization usually yields fewer tokens for the same text), so
        // the comparison `prompt_eval_count < estimated * 0.9` only fires when
        // truncation is clear, not on tokenizer-quirk false positives.
        let total_chars: usize = messages.iter().map(|m| m.content.len()).sum();
        let estimated_input_tokens = (total_chars / 4) as u32;

        let response = self
            .http
            .post(&url)
            .json(&payload)
            .send()
            .await
            .map_err(|e| anyhow!("Failed to reach Ollama at {url}: {e}"))?;

        let status = response.status();
        let body_text = response
            .text()
            .await
            .map_err(|e| anyhow!("Failed to read Ollama body: {e}"))?;

        // Some future Ollama versions may honour truncate:false and return
        // HTTP 400 with a "too long" message. Detect that first.
        if !status.is_success() {
            if status.as_u16() == 400 && body_text.to_lowercase().contains("too long") {
                return Err(anyhow::Error::new(ContextOverflowError {
                    prompt_eval_count: 0,
                    num_ctx,
                    estimated_input_tokens,
                }));
            }
            return Err(anyhow!("Ollama returned HTTP {status}: {body_text}"));
        }

        let parsed: serde_json::Value = serde_json::from_str(&body_text)
            .map_err(|e| anyhow!("Failed to parse Ollama response: {e}"))?;

        let prompt_eval_count = parsed
            .get("prompt_eval_count")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as u32;
        let done_reason = parsed
            .get("done_reason")
            .and_then(|v| v.as_str())
            .unwrap_or("");

        // Overflow detection — purely based on the `prompt_eval_count`
        // discrepancy, NOT on `done_reason`. Empirically, when Ollama truncates
        // a 18k-token prompt to fit a 2k num_ctx and then the model emits "OK"
        // as a natural answer, `done_reason` is `"stop"` (not `"length"`) —
        // because generation stopped on EOS, not on hitting the output cap.
        // The truncation signal lives in `prompt_eval_count`:
        //   (a) `prompt_eval_count >= num_ctx`: Ollama filled the requested
        //       context to capacity — input was definitely truncated.
        //   (b) `prompt_eval_count + slop < estimated_input_tokens * 0.7`:
        //       Ollama used some other num_ctx and silently truncated. The
        //       0.7 factor + 200-token slop tolerates tokenizer-quirk
        //       variance so brief prompts don't false-positive.
        let _ = done_reason; // kept for future use; explicitly unused for now
        let truncated_to_requested_ctx = prompt_eval_count >= num_ctx;
        let processed_far_below_estimate = estimated_input_tokens > 200
            && (prompt_eval_count + 200) < (estimated_input_tokens * 7 / 10);

        if truncated_to_requested_ctx || processed_far_below_estimate {
            return Err(anyhow::Error::new(ContextOverflowError {
                prompt_eval_count,
                num_ctx,
                estimated_input_tokens,
            }));
        }

        let content = parsed
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_str())
            .unwrap_or("")
            .to_string();

        Ok(content)
    }
}

impl LlmClient for OllamaClient {
    fn chat_stream(
        &self,
        messages: Vec<ChatMessage>,
        options: ChatOptions,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<ChatStream>> + Send + '_>> {
        Box::pin(async move {
            let snap = self.snapshot();
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Result<String>>();
            let http = self.http().clone();
            let url = snap.url.clone();
            let model = snap.model.clone();

            // Spawn the background task that drives the HTTP stream and pushes
            // tokens into the channel. If the streaming fn returns Err, push it
            // to the channel as a final Err item then close.
            tokio::spawn(async move {
                if let Err(e) = crate::ollama::ollama_stream_to_channel(
                    &http, &url, &model, messages, options, tx.clone(),
                )
                .await
                {
                    let _ = tx.send(Err(e));
                }
                // Dropping tx here closes the receiver-side stream cleanly.
            });

            let stream = tokio_stream::wrappers::UnboundedReceiverStream::new(rx);
            Ok(Box::pin(stream) as ChatStream)
        })
    }

    fn embed(
        &self,
        text: &str,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<EmbeddingVector>> + Send + '_>> {
        let text = text.to_owned();
        Box::pin(async move {
            let snap = self.snapshot();
            crate::embedding::embed_with(
                self.http(),
                &snap.url,
                snap.embedding_model.as_deref(),
                &text,
                snap.embedding_dim,
            )
            .await
        })
    }

    fn list_models(
        &self,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<CategorizedModels>> + Send + '_>> {
        Box::pin(async move {
            let snap = self.snapshot();
            crate::ollama::list_categorized_models_with(self.http(), &snap.url).await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;

    struct FakeConfigSource(LlmConfigSnapshot);

    impl LlmConfigSource for FakeConfigSource {
        fn snapshot(&self) -> LlmConfigSnapshot {
            self.0.clone()
        }
    }

    fn unreachable_source() -> Arc<dyn LlmConfigSource> {
        Arc::new(FakeConfigSource(LlmConfigSnapshot {
            url: "http://127.0.0.1:1".to_string(),
            model: "stub-model".to_string(),
            embedding_model: Some("stub-embed".to_string()),
            embedding_dim: 1024,
        }))
    }

    #[tokio::test]
    async fn chat_stream_against_unreachable_url_yields_error_then_closes() {
        let client = OllamaClient::new(unreachable_source());
        let mut stream = client
            .chat_stream(
                vec![ChatMessage { role: "user".into(), content: "hi".into() }],
                ChatOptions::default(),
            )
            .await
            .expect("chat_stream should return a stream even when URL is bad");

        // Expect at least one Err (connection refused) and then end-of-stream.
        let mut saw_err = false;
        while let Some(item) = stream.next().await {
            if item.is_err() {
                saw_err = true;
                break;
            }
        }
        assert!(saw_err, "expected at least one Err from unreachable URL");
    }

    #[tokio::test]
    async fn embed_against_unreachable_url_returns_err() {
        let client = OllamaClient::new(unreachable_source());
        let result = client.embed("hello").await;
        assert!(result.is_err(), "expected Err from unreachable URL");
    }

    // ── chat_with_overflow_check via in-process mock /api/chat ──

    fn source_for_url(url: &str) -> Arc<dyn LlmConfigSource> {
        Arc::new(FakeConfigSource(LlmConfigSnapshot {
            url: url.to_string(),
            model: "stub-model".to_string(),
            embedding_model: None,
            embedding_dim: 1024,
        }))
    }

    /// Spawn a mock `/api/chat`. `status` is the HTTP status; `body` the body.
    async fn spawn_chat(status: axum::http::StatusCode, body: serde_json::Value) -> String {
        use axum::{routing::post, Router};
        use tokio::net::TcpListener;
        let body = std::sync::Arc::new(body);
        let app = Router::new().route(
            "/api/chat",
            post(move || {
                let body = body.clone();
                async move { (status, axum::Json((*body).clone())) }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}")
    }

    fn msg(content: &str) -> Vec<ChatMessage> {
        vec![ChatMessage { role: "user".into(), content: content.into() }]
    }

    #[tokio::test]
    async fn overflow_check_returns_content_on_clean_response() {
        let url = spawn_chat(
            axum::http::StatusCode::OK,
            serde_json::json!({
                "message": {"content": "all good"},
                "prompt_eval_count": 10,
                "done_reason": "stop"
            }),
        )
        .await;
        let client = OllamaClient::new(source_for_url(&url));
        let out = client
            .chat_with_overflow_check(msg("hi"), ChatOptions::default(), 8192)
            .await
            .unwrap();
        assert_eq!(out, "all good");
    }

    #[tokio::test]
    async fn overflow_check_detects_prompt_eval_at_num_ctx() {
        // prompt_eval_count >= num_ctx → truncated_to_requested_ctx branch.
        let url = spawn_chat(
            axum::http::StatusCode::OK,
            serde_json::json!({"message": {"content": "x"}, "prompt_eval_count": 100}),
        )
        .await;
        let client = OllamaClient::new(source_for_url(&url));
        let err = client
            .chat_with_overflow_check(msg("hi"), ChatOptions::default(), 100)
            .await
            .unwrap_err();
        let overflow = err.downcast_ref::<ContextOverflowError>().expect("overflow error");
        assert_eq!(overflow.num_ctx, 100);
        assert_eq!(overflow.prompt_eval_count, 100);
    }

    #[tokio::test]
    async fn overflow_check_detects_processing_far_below_estimate() {
        // Large input (est > 200 tokens) but tiny prompt_eval_count → silent truncation.
        let big_prompt = "word ".repeat(1000); // ~5000 chars → est ~1250 tokens
        let url = spawn_chat(
            axum::http::StatusCode::OK,
            serde_json::json!({"message": {"content": "x"}, "prompt_eval_count": 5}),
        )
        .await;
        let client = OllamaClient::new(source_for_url(&url));
        let err = client
            .chat_with_overflow_check(msg(&big_prompt), ChatOptions::default(), 8192)
            .await
            .unwrap_err();
        assert!(err.downcast_ref::<ContextOverflowError>().is_some());
    }

    #[tokio::test]
    async fn overflow_check_maps_http_400_too_long_to_overflow_error() {
        let url = spawn_chat(
            axum::http::StatusCode::BAD_REQUEST,
            serde_json::json!({"error": "input is too long for this model"}),
        )
        .await;
        let client = OllamaClient::new(source_for_url(&url));
        let err = client
            .chat_with_overflow_check(msg("hi"), ChatOptions::default(), 4096)
            .await
            .unwrap_err();
        assert!(err.downcast_ref::<ContextOverflowError>().is_some());
    }

    #[tokio::test]
    async fn overflow_check_generic_http_error_is_not_overflow() {
        let url = spawn_chat(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({"error": "boom"}),
        )
        .await;
        let client = OllamaClient::new(source_for_url(&url));
        let err = client
            .chat_with_overflow_check(msg("hi"), ChatOptions::default(), 4096)
            .await
            .unwrap_err();
        assert!(err.downcast_ref::<ContextOverflowError>().is_none());
        assert!(err.to_string().contains("HTTP 500"));
    }

    #[test]
    fn context_overflow_error_display_is_descriptive() {
        let e = ContextOverflowError {
            prompt_eval_count: 2048,
            num_ctx: 2048,
            estimated_input_tokens: 9000,
        };
        let s = e.to_string();
        assert!(s.contains("prompt_eval_count=2048"));
        assert!(s.contains("num_ctx=2048"));
        assert!(s.contains("~9000 tokens"));
    }
}
