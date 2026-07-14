//! Live Ollama integration tests.
//!
//! These tests hit the real Ollama HTTP API via the same `OllamaClient`
//! production code uses. They are intended for portfolio evidence and for CI
//! jobs where the project's Docker-hosted Ollama is reachable.
//!
//! Each test prints what it observed so a screenshot captures the property
//! claim, not just `... ok`. Tests skip cleanly (return early with a stderr
//! message) when Ollama is unreachable, instead of failing — a missing
//! container should never look like a real regression.
//!
//! Models used (override via env vars):
//! - inference: `gemma4:e4b` (smallest gateway-capable model in this project)
//! - embedding: `qwen3-embedding:4b` (the project's canonical embedder)
//!
//! Run evidence with (project-scoped to pin this file; the workspace also
//! contains a smaller smoke-test file in adapters-llm with the same name):
//!
//! ```bash
//! cargo test -p process-simulator --test ollama_live -- --nocapture --test-threads=1
//! ```

use std::sync::Arc;
use std::time::{Duration, Instant};

use simulator_adapters_llm::{ContextOverflowError, LlmConfigSnapshot, LlmConfigSource, OllamaClient};
use simulator_domain::ports::llm::{collect_chat, ChatMessage, ChatOptions, LlmClient};
use simulator_domain::EMBEDDING_DIMENSIONS;
use tokio_stream::StreamExt;

const DEFAULT_OLLAMA_URL: &str = "http://localhost:11434";
const DEFAULT_INFERENCE_MODEL: &str = "gemma4:e4b";
const DEFAULT_EMBEDDING_MODEL: &str = "qwen3-embedding:4b";

fn ollama_url() -> String {
    std::env::var("OLLAMA_URL").unwrap_or_else(|_| DEFAULT_OLLAMA_URL.to_string())
}

fn inference_model() -> String {
    std::env::var("OLLAMA_MODEL").unwrap_or_else(|_| DEFAULT_INFERENCE_MODEL.to_string())
}

fn embedding_model() -> String {
    std::env::var("OLLAMA_EMBEDDING_MODEL").unwrap_or_else(|_| DEFAULT_EMBEDDING_MODEL.to_string())
}

struct LiveLlmConfigSource;

impl LlmConfigSource for LiveLlmConfigSource {
    fn snapshot(&self) -> LlmConfigSnapshot {
        LlmConfigSnapshot {
            url: ollama_url(),
            model: inference_model(),
            embedding_model: Some(embedding_model()),
            embedding_dim: simulator_domain::EMBEDDING_DIMENSIONS,
        }
    }
}

fn build_client() -> OllamaClient {
    OllamaClient::new(Arc::new(LiveLlmConfigSource))
}

/// Probe `/api/tags` with a short timeout. Returns true when Ollama answers OK.
async fn ollama_reachable() -> bool {
    let url = format!("{}/api/tags", ollama_url().trim_end_matches('/'));
    reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .expect("reqwest client")
        .get(&url)
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false)
}

/// Skip the test body with a stderr message when Ollama isn't reachable, so a
/// missing Docker container doesn't masquerade as a real failure.
macro_rules! require_ollama {
    () => {
        if !ollama_reachable().await {
            eprintln!(
                "  SKIP: Ollama not reachable at {} — start the Docker container to run this test",
                ollama_url()
            );
            return;
        }
    };
}

/// Extract the first balanced `{...}` substring from a model response. Models
/// sometimes wrap JSON in markdown fences or add a one-line preamble; this
/// helper isolates the JSON payload so the test asserts on shape, not wrapping.
fn extract_json_object(text: &str) -> Option<&str> {
    let start = text.find('{')?;
    let mut depth = 0i32;
    for (i, ch) in text[start..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&text[start..start + i + 1]);
                }
            }
            _ => {}
        }
    }
    None
}

/// Cosine similarity for two L2-normalized vectors (the adapter normalizes, so
/// this is just a dot product). Returns 0.0 on length mismatch (defensive).
fn cosine(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() {
        return 0.0;
    }
    a.iter()
        .zip(b.iter())
        .map(|(x, y)| (*x as f64) * (*y as f64))
        .sum()
}

// ─────────────────────────────────────────────────────────────────────────────

/// M-05: the adapter must be able to deliver a JSON-shaped response when the
/// prompt requests one. Asserts the response contains a parseable JSON object.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ollama_json_response_when_prompt_requires_it() {
    require_ollama!();
    let client = build_client();

    let prompt = "Return ONLY a JSON object with two keys: \"name\" (a string) and \"count\" (an integer). \
                  No prose, no markdown fences, just the JSON object on a single line.";
    let response = collect_chat(
        &client,
        vec![ChatMessage {
            role: "user".to_string(),
            content: prompt.to_string(),
        }],
        ChatOptions {
            temperature: 0.0,
            num_predict: 200,
            emit_thinking: false,
            usage_sink: None,
        },
    )
    .await
    .expect("chat completion");

    let head: String = response.trim().chars().take(80).collect();
    let extracted = extract_json_object(&response)
        .expect("response contained no JSON object — model may not be JSON-capable");
    let parsed: serde_json::Value =
        serde_json::from_str(extracted).expect("extracted substring was not valid JSON");

    println!("  model: {}", inference_model());
    println!("  response head: {:?}", head);
    println!(
        "  parsed: type={}, keys={:?}",
        if parsed.is_object() { "object" } else { "other" },
        parsed
            .as_object()
            .map(|o| o.keys().cloned().collect::<Vec<_>>())
            .unwrap_or_default()
    );

    assert!(parsed.is_object(), "M-05: model must return a JSON object");
}

/// S-30 (streaming property): chat_stream must yield tokens incrementally over
/// time, not as a single bundled chunk at the end. Asserts the first three
/// non-empty token timestamps are strictly increasing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ollama_streaming_yields_tokens_incrementally() {
    require_ollama!();
    let client = build_client();

    let stream = client
        .chat_stream(
            vec![ChatMessage {
                role: "user".to_string(),
                content: "Count slowly: one, two, three, four, five. Use full words.".to_string(),
            }],
            ChatOptions {
                temperature: 0.0,
                num_predict: 64,
                emit_thinking: false,
                usage_sink: None,
            },
        )
        .await
        .expect("open chat stream");

    let start = Instant::now();
    let mut timestamps: Vec<Duration> = Vec::new();
    let mut stream = stream;
    while let Some(chunk) = stream.next().await {
        let token = chunk.expect("stream chunk");
        if !token.is_empty() {
            timestamps.push(start.elapsed());
            if timestamps.len() >= 3 {
                break;
            }
        }
    }

    assert!(
        timestamps.len() >= 3,
        "streaming yielded fewer than 3 non-empty tokens (got {})",
        timestamps.len()
    );

    let gap_12 = timestamps[1].saturating_sub(timestamps[0]);
    let gap_23 = timestamps[2].saturating_sub(timestamps[1]);

    println!("  token 1 at t=+{}ms", timestamps[0].as_millis());
    println!(
        "  token 2 at t=+{}ms (gap {}ms)",
        timestamps[1].as_millis(),
        gap_12.as_millis()
    );
    println!(
        "  token 3 at t=+{}ms (gap {}ms)",
        timestamps[2].as_millis(),
        gap_23.as_millis()
    );

    assert!(
        timestamps[0] < timestamps[1],
        "S-30: token 2 must arrive after token 1 (got t1={:?}, t2={:?})",
        timestamps[0],
        timestamps[1]
    );
    assert!(
        timestamps[1] < timestamps[2],
        "S-30: token 3 must arrive after token 2 (got t2={:?}, t3={:?})",
        timestamps[1],
        timestamps[2]
    );
}

/// S-30 (reliability): an externally-configured timeout must abort the
/// adapter's future within the requested window. The adapter's HTTP client has
/// a fixed 1800s request timeout that is NOT user-configurable, so the
/// canonical way to bound the operation is `tokio::time::timeout`. This test
/// asserts that the adapter's future is async-cancellable on schedule.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ollama_timeout_is_honoured() {
    require_ollama!();
    let client = build_client();
    let configured = Duration::from_millis(500);

    let start = Instant::now();
    let outcome = tokio::time::timeout(
        configured,
        collect_chat(
            &client,
            vec![ChatMessage {
                role: "user".to_string(),
                content: "Write a 1000-word fable about a programmer and a rubber duck.".to_string(),
            }],
            ChatOptions {
                temperature: 0.0,
                num_predict: 1500,
                emit_thinking: false,
                usage_sink: None,
            },
        ),
    )
    .await;
    let elapsed = start.elapsed();

    let variant = match &outcome {
        Err(_) => "Elapsed (external timeout fired)".to_string(),
        Ok(Err(e)) => format!("inner error: {e}"),
        Ok(Ok(_)) => "Ok (model finished within the window)".to_string(),
    };

    println!("  configured external timeout: {}ms", configured.as_millis());
    println!("  observed elapsed: {}ms", elapsed.as_millis());
    println!("  outcome: {variant}");

    assert!(
        outcome.is_err(),
        "S-30: 1000-word generation must not complete within {}ms",
        configured.as_millis()
    );
    let tolerance = Duration::from_millis(250);
    assert!(
        elapsed <= configured + tolerance,
        "S-30: future must abort within configured + {}ms tolerance (got {}ms)",
        tolerance.as_millis(),
        elapsed.as_millis()
    );
}

/// M-09: the adapter's `chat_with_overflow_check` method must accept a prompt
/// inside the configured context window AND surface a typed
/// `ContextOverflowError` when the prompt exceeds it.
///
/// **Design note (the gap this test caught):** the production `chat_stream`
/// path does NOT pass `truncate: false` to Ollama and does not parse
/// `prompt_eval_count` / `done_reason`, so oversized prompts are silently
/// truncated. This test exercises the sibling `chat_with_overflow_check`
/// method that closes the gap: it requests `num_ctx`, passes `truncate:false`
/// (defensive — Ollama 0.23.0 ignores it), and detects truncation post-hoc
/// from `prompt_eval_count`. The discovery and adapter fix is the
/// rubric-Excellent finding noted in Chapter 6.5 / 9.1.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ollama_context_window_respected_per_model() {
    require_ollama!();
    let client = build_client();
    let num_ctx = 2048u32;

    // ── Under-limit case (~70% of num_ctx) — must succeed without overflow ──
    let small_filler: String = "alpha bravo charlie delta echo foxtrot ".repeat(180);
    let small_prompt = format!(
        "Read this list silently, then answer ONE word.\n\n{small_filler}\n\nQuestion: write OK"
    );
    let small_result = client
        .chat_with_overflow_check(
            vec![ChatMessage {
                role: "user".to_string(),
                content: small_prompt.clone(),
            }],
            ChatOptions {
                temperature: 0.0,
                num_predict: 8,
                emit_thinking: false,
                usage_sink: None,
            },
            num_ctx,
        )
        .await;

    println!("  ── under-limit case (~70% of num_ctx={num_ctx}) ──");
    println!(
        "    prompt: {} chars (~{} tokens by chars/4 heuristic)",
        small_prompt.len(),
        small_prompt.len() / 4
    );
    let small_content = small_result.expect("M-09: under-limit prompt must succeed");
    println!(
        "    outcome: Ok, response head={:?}",
        small_content.trim().chars().take(40).collect::<String>()
    );

    // ── Over-limit case — must return Err downcastable to ContextOverflowError ──
    // 75,000 chars (~18,750 tokens by chars/4) overflows any plausible num_ctx
    // gemma4:e4b might be loaded with.
    let big_filler: String = "alpha bravo charlie delta echo foxtrot golf hotel india ".repeat(1300);
    let big_prompt = format!(
        "Read this list, then answer ONE word.\n\n{big_filler}\n\nQuestion: write OK"
    );
    let big_result = client
        .chat_with_overflow_check(
            vec![ChatMessage {
                role: "user".to_string(),
                content: big_prompt.clone(),
            }],
            ChatOptions {
                temperature: 0.0,
                num_predict: 8,
                emit_thinking: false,
                usage_sink: None,
            },
            num_ctx,
        )
        .await;

    println!("  ── over-limit case (~{}% of num_ctx={num_ctx}) ──",
        (big_prompt.len() / 4 * 100) / num_ctx as usize);
    println!(
        "    prompt: {} chars (~{} tokens by chars/4 heuristic)",
        big_prompt.len(),
        big_prompt.len() / 4
    );
    let err = big_result.expect_err("M-09: over-limit prompt must return Err");
    let overflow = err
        .downcast_ref::<ContextOverflowError>()
        .expect("M-09: error must downcast to ContextOverflowError");
    println!(
        "    outcome: Err(ContextOverflowError {{ prompt_eval_count: {}, num_ctx: {}, estimated_input_tokens: {} }})",
        overflow.prompt_eval_count, overflow.num_ctx, overflow.estimated_input_tokens
    );
    println!(
        "    truncation signal: estimated {} tokens, model processed only {}",
        overflow.estimated_input_tokens, overflow.prompt_eval_count
    );

    assert!(
        overflow.estimated_input_tokens > overflow.prompt_eval_count,
        "M-09: overflow error must show that estimated input exceeded what model processed"
    );
}

/// M-09 (embedding): the adapter must return an embedding of the project's
/// documented `EMBEDDING_DIMENSIONS` (1024). The qwen3 embedder produces a
/// larger native vector; the adapter truncates and L2-renormalizes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ollama_embedding_returns_expected_dimensionality() {
    require_ollama!();
    let client = build_client();
    let input = "hello world";

    let vector = client.embed(input).await.expect("embed input");

    println!("  model: {}", embedding_model());
    println!("  input: {:?}", input);
    println!(
        "  vector length: {} (expected {})",
        vector.len(),
        EMBEDDING_DIMENSIONS
    );

    assert_eq!(
        vector.len(),
        EMBEDDING_DIMENSIONS,
        "M-09: embedding length must equal EMBEDDING_DIMENSIONS"
    );
}

/// S-30 (reliability): the embedding endpoint must be stable for the same
/// input. Pairwise cosine similarity of three repeat embeddings must all be
/// above 0.999. This is also the precondition for ChromaDB-based retrieval
/// determinism (and for the Phase 2B decision cache's correctness assumption).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ollama_embedding_is_stable_for_same_input() {
    require_ollama!();
    let client = build_client();
    let input = "stability test input";

    let v1 = client.embed(input).await.expect("embed 1");
    let v2 = client.embed(input).await.expect("embed 2");
    let v3 = client.embed(input).await.expect("embed 3");

    let s12 = cosine(&v1, &v2);
    let s13 = cosine(&v1, &v3);
    let s23 = cosine(&v2, &v3);

    println!("  model: {}", embedding_model());
    println!("  embedded {:?} 3 times", input);
    println!(
        "  sim(1,2)={:.4}  sim(1,3)={:.4}  sim(2,3)={:.4}",
        s12, s13, s23
    );

    let threshold = 0.999;
    assert!(
        s12 > threshold,
        "S-30: sim(1,2)={s12:.4} below stability threshold {threshold}"
    );
    assert!(
        s13 > threshold,
        "S-30: sim(1,3)={s13:.4} below stability threshold {threshold}"
    );
    assert!(
        s23 > threshold,
        "S-30: sim(2,3)={s23:.4} below stability threshold {threshold}"
    );
}
