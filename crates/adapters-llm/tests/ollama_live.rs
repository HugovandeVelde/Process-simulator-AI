//! Live-Ollama integration tests.
//!
//! Talks to a real Ollama server at `http://localhost:11434` and exercises
//! both halves of the public `LlmClient` port — model discovery
//! (`list_models`) and vector retrieval (`embed`).
//!
//! Gated behind `OLLAMA_INTEGRATION_TESTS=1` so default `cargo test`
//! invocations don't fail on machines without Ollama.
//!
//! Run with:
//!
//! ```bash
//! OLLAMA_INTEGRATION_TESTS=1 cargo test --test ollama_live -- --nocapture
//! ```

use std::sync::Arc;

use simulator_adapters_llm::{LlmConfigSnapshot, LlmConfigSource, OllamaClient};
use simulator_domain::ports::llm::LlmClient;

const OLLAMA_URL: &str = "http://localhost:11434";
const INFERENCE_MODEL: &str = "gemma4:e4b";
const EMBEDDING_MODEL: &str = "qwen3-embedding:4b";

struct LiveConfigSource;

impl LlmConfigSource for LiveConfigSource {
    fn snapshot(&self) -> LlmConfigSnapshot {
        LlmConfigSnapshot {
            url: OLLAMA_URL.to_string(),
            model: INFERENCE_MODEL.to_string(),
            embedding_model: Some(EMBEDDING_MODEL.to_string()),
            embedding_dim: simulator_domain::EMBEDDING_DIMENSIONS,
        }
    }
}

fn integration_enabled() -> bool {
    std::env::var("OLLAMA_INTEGRATION_TESTS").is_ok()
}

fn client() -> OllamaClient {
    OllamaClient::new(Arc::new(LiveConfigSource))
}

/// `list_models()` against a real Ollama returns at least one inference
/// model and at least one embedding model. Proves the adapter can parse
/// `/api/tags` and categorize the results.
#[tokio::test]
async fn list_models_returns_real_inference_and_embedding_models() {
    if !integration_enabled() {
        return;
    }

    let models = client().list_models().await.expect("list_models");
    assert!(
        !models.inference.is_empty(),
        "expected at least one inference model on the running Ollama; got {:?}",
        models.inference,
    );
    assert!(
        !models.embedding.is_empty(),
        "expected at least one embedding model on the running Ollama; got {:?}",
        models.embedding,
    );
}

/// `embed(text)` against a real Ollama returns a non-empty vector of f32s.
/// Proves the embedding HTTP path is wired against the real `/api/embed`
/// endpoint and that the configured embedding model actually responds.
#[tokio::test]
async fn embed_returns_non_empty_vector_from_real_ollama() {
    if !integration_enabled() {
        return;
    }

    let vec = client()
        .embed("hello from integration test")
        .await
        .expect("embed should succeed");
    assert!(
        !vec.is_empty(),
        "expected a non-empty embedding vector, got len {}",
        vec.len(),
    );
}
