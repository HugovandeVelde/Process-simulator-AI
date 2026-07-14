//! Chat-streaming and model-discovery HTTP calls to Ollama.

use anyhow::{anyhow, Result};
use futures::StreamExt;
use serde::Deserialize;
use simulator_domain::ports::llm::{CategorizedModels, ChatMessage, ChatOptions, TokenUsage};
use std::collections::BTreeSet;
use tokio::sync::mpsc::UnboundedSender;

// ─────────────────────────────────────────────────────────────────────────────
// Wire types (only the fields we care about)
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Deserialize, Debug)]
struct OllamaChatChunk {
    message: Option<OllamaMessageWire>,
    done: Option<bool>,
    /// Token counts — only present on the final (`done: true`) chunk. Used to
    /// report `TokenUsage` to the optional sink for cost estimation.
    #[serde(default)]
    prompt_eval_count: Option<u32>,
    #[serde(default)]
    eval_count: Option<u32>,
}

#[derive(Deserialize, Debug)]
struct OllamaMessageWire {
    content: String,
    #[serde(default)]
    thinking: String,
}

#[derive(Deserialize, Debug)]
struct OllamaTagsResponse {
    #[serde(default)]
    models: Vec<OllamaModelTag>,
}

#[derive(Deserialize, Debug)]
struct OllamaModelTag {
    name: String,
}

#[derive(Deserialize, Debug, Default)]
struct OllamaShowResponse {
    #[serde(default)]
    capabilities: Vec<String>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Helpers (mirrors the private helpers in crates/app/src/ollama.rs)
// ─────────────────────────────────────────────────────────────────────────────

fn token_from_chunk<'c>(chunk: &'c OllamaChatChunk, emit_thinking: bool) -> Option<&'c str> {
    let msg = chunk.message.as_ref()?;
    if !msg.content.is_empty() {
        Some(&msg.content)
    } else if emit_thinking && !msg.thinking.is_empty() {
        Some(&msg.thinking)
    } else {
        Some("")
    }
}

fn parse_stream_line(line: &str) -> Option<OllamaChatChunk> {
    serde_json::from_str::<OllamaChatChunk>(line).ok()
}

fn parse_model_names(body: &str) -> Result<Vec<String>> {
    let parsed: OllamaTagsResponse = serde_json::from_str(body)
        .map_err(|e| anyhow!("Failed to parse Ollama model list: {e}"))?;
    let names = parsed
        .models
        .into_iter()
        .filter_map(|m| {
            let name = m.name.trim().to_string();
            if name.is_empty() { None } else { Some(name) }
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    Ok(names)
}

fn is_embedding_model(show: &OllamaShowResponse) -> bool {
    show.capabilities
        .iter()
        .any(|c| c.to_lowercase().contains("embedding"))
}

async fn show_model(
    http: &reqwest::Client,
    base_url: &str,
    model_name: &str,
) -> Result<OllamaShowResponse> {
    let url = format!("{}/api/show", base_url.trim_end_matches('/'));
    let payload = serde_json::json!({ "name": model_name });
    let response = http
        .post(&url)
        .json(&payload)
        .send()
        .await
        .map_err(|e| anyhow!("Failed to reach Ollama at {url}: {e}"))?;

    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        return Err(anyhow!("Ollama /api/show returned HTTP {status}: {body}"));
    }

    let body = response.text().await?;
    serde_json::from_str::<OllamaShowResponse>(&body)
        .map_err(|e| anyhow!("Failed to parse Ollama show response: {e}"))
}

// ─────────────────────────────────────────────────────────────────────────────
// Public(crate) API
// ─────────────────────────────────────────────────────────────────────────────

/// Stream a chat completion from Ollama, pushing each token chunk into the
/// channel. The caller (OllamaClient::chat_stream) wraps the receiver in a
/// futures::Stream. If the receiver is dropped, sends will fail silently
/// and this fn returns Ok (graceful early-exit).
pub(crate) async fn ollama_stream_to_channel(
    http: &reqwest::Client,
    url: &str,
    model: &str,
    messages: Vec<ChatMessage>,
    options: ChatOptions,
    tx: UnboundedSender<Result<String>>,
) -> Result<()> {
    let endpoint = format!("{}/api/chat", url.trim_end_matches('/'));

    // Build the request body mirroring app's build_payload.
    let wire_messages: Vec<serde_json::Value> = messages
        .into_iter()
        .map(|m| serde_json::json!({ "role": m.role, "content": m.content }))
        .collect();

    let payload = serde_json::json!({
        "model": model,
        "messages": wire_messages,
        "stream": true,
        "think": options.emit_thinking,
        "options": {
            "temperature": options.temperature,
            "num_predict": options.num_predict
        }
    });

    let response = match http.post(&endpoint).json(&payload).send().await {
        Ok(r) => r,
        Err(e) => {
            let _ = tx.send(Err(anyhow!(
                "Failed to reach Ollama at {endpoint}: {e}"
            )));
            return Ok(());
        }
    };

    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        let _ = tx.send(Err(anyhow!("Ollama returned HTTP {status}: {body}")));
        return Ok(());
    }

    let mut stream = response.bytes_stream();
    let mut buffer = String::new();
    let emit_thinking = options.emit_thinking;

    'outer: while let Some(chunk_result) = stream.next().await {
        let bytes = match chunk_result {
            Ok(b) => b,
            Err(e) => {
                let _ = tx.send(Err(anyhow!("Stream read error: {e}")));
                return Ok(());
            }
        };
        let text = String::from_utf8_lossy(&bytes);
        buffer.push_str(&text);

        // Drain complete newline-terminated lines from the buffer.
        // Use String::drain rather than `buffer = buffer[n+1..].to_string()`:
        // the latter allocates a fresh String and frees the old one on every
        // line, turning a long stream into O(N²) work with K allocator
        // round-trips. `drain(..=n)` shifts the remainder in place, no alloc.
        while let Some(newline_pos) = buffer.find('\n') {
            let line = buffer[..newline_pos].trim().to_string();
            buffer.drain(..=newline_pos);

            if line.is_empty() {
                continue;
            }

            if let Some(parsed) = parse_stream_line(&line) {
                if let Some(token) = token_from_chunk(&parsed, emit_thinking) {
                    // Send every token (including empty strings) so the caller
                    // gets the same sequence as the callback-based app version.
                    if tx.send(Ok(token.to_string())).is_err() {
                        // Receiver dropped — exit gracefully.
                        return Ok(());
                    }
                }
                if parsed.done.unwrap_or(false) {
                    // Final chunk carries the token counts — report to the sink
                    // (if any) for cost estimation before exiting.
                    if let Some(sink) = options.usage_sink.as_ref() {
                        sink.report(TokenUsage {
                            input_tokens: parsed.prompt_eval_count.unwrap_or(0),
                            output_tokens: parsed.eval_count.unwrap_or(0),
                        });
                    }
                    break 'outer;
                }
            }
        }
    }

    Ok(())
}

/// List installed Ollama models, categorized by capability.
///
/// Calls /api/show for each model in parallel to detect embedding capability.
/// On per-model errors, the model defaults to the inference list (same
/// conservative behavior as app's list_categorized_models).
pub(crate) async fn list_categorized_models_with(
    http: &reqwest::Client,
    url: &str,
) -> Result<CategorizedModels> {
    let all_models = list_models_with(http, url).await?;

    let show_futures: Vec<_> = all_models
        .iter()
        .map(|name| show_model(http, url, name))
        .collect();
    let results = futures::future::join_all(show_futures).await;

    let mut inference = Vec::new();
    let mut embedding = Vec::new();
    for (name, result) in all_models.into_iter().zip(results) {
        match result {
            Ok(ref show) if is_embedding_model(show) => embedding.push(name),
            _ => inference.push(name),
        }
    }

    Ok(CategorizedModels { inference, embedding })
}

async fn list_models_with(http: &reqwest::Client, url: &str) -> Result<Vec<String>> {
    let endpoint = format!("{}/api/tags", url.trim_end_matches('/'));
    let response = http
        .get(&endpoint)
        .send()
        .await
        .map_err(|e| anyhow!("Failed to reach Ollama at {endpoint}: {e}"))?;

    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        return Err(anyhow!("Ollama returned HTTP {status}: {body}"));
    }

    let body = response.text().await?;
    parse_model_names(&body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::{get, post}, Router};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;

    fn chunk(content: &str, thinking: &str) -> OllamaChatChunk {
        OllamaChatChunk {
            message: Some(OllamaMessageWire {
                content: content.to_string(),
                thinking: thinking.to_string(),
            }),
            done: Some(false),
            prompt_eval_count: None,
            eval_count: None,
        }
    }

    // ─────────────────── token_from_chunk (pure) ───────────────────

    #[test]
    fn token_from_chunk_prefers_content() {
        let c = chunk("hello", "ignored");
        assert_eq!(token_from_chunk(&c, true), Some("hello"));
    }

    #[test]
    fn token_from_chunk_falls_back_to_thinking_when_enabled() {
        let c = chunk("", "reasoning");
        assert_eq!(token_from_chunk(&c, true), Some("reasoning"));
    }

    #[test]
    fn token_from_chunk_empty_when_thinking_disabled() {
        let c = chunk("", "reasoning");
        // emit_thinking=false → empty string, not the thinking text.
        assert_eq!(token_from_chunk(&c, false), Some(""));
    }

    #[test]
    fn token_from_chunk_empty_when_no_text_at_all() {
        let c = chunk("", "");
        assert_eq!(token_from_chunk(&c, true), Some(""));
    }

    #[test]
    fn token_from_chunk_none_without_message() {
        let c = OllamaChatChunk {
            message: None,
            done: Some(true),
            prompt_eval_count: None,
            eval_count: None,
        };
        assert_eq!(token_from_chunk(&c, true), None);
    }

    // ─────────────────── parse_stream_line (pure) ───────────────────

    #[test]
    fn parse_stream_line_parses_valid_json() {
        let parsed = parse_stream_line(r#"{"message":{"content":"hi"},"done":false}"#).unwrap();
        assert_eq!(parsed.message.unwrap().content, "hi");
    }

    #[test]
    fn parse_stream_line_returns_none_for_garbage() {
        assert!(parse_stream_line("not json").is_none());
    }

    // ─────────────────── parse_model_names (pure) ───────────────────

    #[test]
    fn parse_model_names_filters_empty_dedups_and_sorts() {
        let body = r#"{"models":[
            {"name":"zeta"},
            {"name":"alpha"},
            {"name":"  "},
            {"name":"alpha"}
        ]}"#;
        let names = parse_model_names(body).unwrap();
        // Empty trimmed name dropped, duplicate collapsed, BTreeSet sorts.
        assert_eq!(names, vec!["alpha".to_string(), "zeta".to_string()]);
    }

    #[test]
    fn parse_model_names_errors_on_invalid_json() {
        let err = parse_model_names("{bad").unwrap_err();
        assert!(err.to_string().contains("Failed to parse Ollama model list"));
    }

    // ─────────────────── is_embedding_model (pure) ───────────────────

    #[test]
    fn is_embedding_model_detects_capability_case_insensitively() {
        let yes = OllamaShowResponse { capabilities: vec!["Embedding".into()] };
        assert!(is_embedding_model(&yes));
        let no = OllamaShowResponse { capabilities: vec!["completion".into()] };
        assert!(!is_embedding_model(&no));
    }

    // ─────────────────── ollama_stream_to_channel (mock HTTP) ───────────────────

    /// Spawn a mock `/api/chat` server returning a fixed newline-delimited body.
    async fn spawn_chat_server(body: &'static str) -> String {
        let app = Router::new().route("/api/chat", post(move || async move { body }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}")
    }

    async fn drain(mut rx: mpsc::UnboundedReceiver<Result<String>>) -> Vec<String> {
        let mut out = Vec::new();
        while let Some(item) = rx.recv().await {
            out.push(item.unwrap());
        }
        out
    }

    #[tokio::test]
    async fn stream_to_channel_emits_tokens_until_done() {
        let body = "{\"message\":{\"content\":\"Hello\"},\"done\":false}\n\
                    {\"message\":{\"content\":\" world\"},\"done\":true}\n\
                    {\"message\":{\"content\":\"AFTER-DONE\"},\"done\":false}\n";
        let url = spawn_chat_server(body).await;
        let (tx, rx) = mpsc::unbounded_channel();
        let http = reqwest::Client::new();
        ollama_stream_to_channel(
            &http,
            &url,
            "m",
            vec![ChatMessage { role: "user".into(), content: "hi".into() }],
            ChatOptions::default(),
            tx,
        )
        .await
        .unwrap();
        let tokens = drain(rx).await;
        // Stops at `done:true`; the post-done line is never emitted.
        assert_eq!(tokens, vec!["Hello".to_string(), " world".to_string()]);
    }

    #[tokio::test]
    async fn stream_to_channel_sends_err_on_http_failure() {
        let app = Router::new().route(
            "/api/chat",
            post(|| async { (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "boom") }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let (tx, mut rx) = mpsc::unbounded_channel();
        let http = reqwest::Client::new();
        ollama_stream_to_channel(
            &http,
            &format!("http://{addr}"),
            "m",
            vec![],
            ChatOptions::default(),
            tx,
        )
        .await
        .unwrap();
        let first = rx.recv().await.unwrap();
        assert!(first.unwrap_err().to_string().contains("HTTP 500"));
    }

    #[tokio::test]
    async fn stream_to_channel_sends_err_on_unreachable() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let http = reqwest::Client::new();
        ollama_stream_to_channel(
            &http,
            "http://127.0.0.1:1",
            "m",
            vec![],
            ChatOptions::default(),
            tx,
        )
        .await
        .unwrap();
        let first = rx.recv().await.unwrap();
        assert!(first.unwrap_err().to_string().contains("Failed to reach Ollama"));
    }

    // ─────────────────── list_categorized_models_with (mock HTTP) ───────────────────

    /// Spawn a server exposing both `/api/tags` and `/api/show`. `show_body`
    /// drives the embedding-vs-inference classification.
    async fn spawn_tags_show_server(tags_body: &'static str, show_body: &'static str) -> String {
        let app = Router::new()
            .route("/api/tags", get(move || async move { tags_body }))
            .route("/api/show", post(move || async move { show_body }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn list_categorized_routes_embedding_models() {
        let url = spawn_tags_show_server(
            r#"{"models":[{"name":"embed-1"}]}"#,
            r#"{"capabilities":["embedding"]}"#,
        )
        .await;
        let http = reqwest::Client::new();
        let cats = list_categorized_models_with(&http, &url).await.unwrap();
        assert_eq!(cats.embedding, vec!["embed-1".to_string()]);
        assert!(cats.inference.is_empty());
    }

    #[tokio::test]
    async fn list_categorized_defaults_to_inference_when_show_fails() {
        // /api/show returns 500 → per-model Err → conservative inference bucket.
        let app = Router::new()
            .route("/api/tags", get(|| async { r#"{"models":[{"name":"chat-1"}]}"# }))
            .route(
                "/api/show",
                post(|| async { (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "no") }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let http = reqwest::Client::new();
        let cats = list_categorized_models_with(&http, &format!("http://{addr}"))
            .await
            .unwrap();
        assert_eq!(cats.inference, vec!["chat-1".to_string()]);
        assert!(cats.embedding.is_empty());
    }

    #[tokio::test]
    async fn list_categorized_errors_when_tags_unreachable() {
        let http = reqwest::Client::new();
        let err = list_categorized_models_with(&http, "http://127.0.0.1:1")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Failed to reach Ollama"));
    }
}
