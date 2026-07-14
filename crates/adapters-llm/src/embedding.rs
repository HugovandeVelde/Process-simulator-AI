//! Embedding HTTP calls to Ollama.
//!
//! Qwen3 embedding models are trained with Matryoshka Representation Learning,
//! so native high-dimensional embeddings can be truncated to a smaller target
//! dimension and L2-renormalized. The target dimension is supplied by the
//! caller (sourced from `Config.embedding_dim`, default
//! `simulator_domain::EMBEDDING_DIMENSIONS` = 1024) so it can be changed at
//! runtime to match a smaller embedding model; it must equal the dimension of
//! the ChromaDB collection the vectors are stored in.

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize)]
struct EmbedRequest<'a> {
    model: &'a str,
    input: &'a str,
}

#[derive(Debug, Deserialize)]
struct EmbedResponse {
    #[serde(default)]
    embeddings: Vec<Vec<f32>>,
}

/// Truncate a native embedding to the target dimension and re-normalize to
/// unit L2 length. Returns `None` if the native vector is shorter than the
/// target.
fn truncate_and_normalize(vec: Vec<f32>, target_dim: usize) -> Option<Vec<f32>> {
    if vec.len() < target_dim {
        return None;
    }
    let mut truncated: Vec<f32> = vec.into_iter().take(target_dim).collect();
    let norm_sq: f32 = truncated.iter().map(|v| v * v).sum();
    let norm = norm_sq.sqrt();
    if norm > f32::EPSILON {
        for v in &mut truncated {
            *v /= norm;
        }
    }
    Some(truncated)
}

/// Embed a single text via Ollama and return the embedding vector, truncated
/// and L2-renormalized to `target_dim`.
///
/// `embedding_model` is the named model (e.g., "qwen3-embedding:4b"). When
/// `None`, returns an error — the caller must have a model configured.
/// `target_dim` is the dimension to truncate to; the model's native output
/// must be at least this long or the call errors.
pub(crate) async fn embed_with(
    http: &reqwest::Client,
    url: &str,
    embedding_model: Option<&str>,
    text: &str,
    target_dim: usize,
) -> Result<Vec<f32>> {
    let model = embedding_model
        .ok_or_else(|| anyhow!("no embedding model configured"))?;

    let native = fetch_native_embedding(http, url, model, text).await?;

    let native_dim = native.len();
    truncate_and_normalize(native, target_dim).ok_or_else(|| {
        anyhow!(
            "embedding model produced {native_dim}-dim vector, need at least {target_dim} dims"
        )
    })
}

/// Call Ollama `/api/embed` and return the model's raw (untruncated) vector.
/// Shared by `embed_with` (which truncates afterwards) and `probe_native_dim`
/// (which only needs the length).
async fn fetch_native_embedding(
    http: &reqwest::Client,
    url: &str,
    model: &str,
    text: &str,
) -> Result<Vec<f32>> {
    let endpoint = format!("{}/api/embed", url.trim_end_matches('/'));
    let body = EmbedRequest { model, input: text };

    let response = http
        .post(&endpoint)
        .json(&body)
        .send()
        .await
        .map_err(|e| anyhow!("Failed to reach Ollama at {endpoint}: {e}"))?;

    if !response.status().is_success() {
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        return Err(anyhow!("Ollama /api/embed returned HTTP {status}: {text}"));
    }

    let parsed: EmbedResponse = response
        .json()
        .await
        .map_err(|e| anyhow!("Failed to parse Ollama /api/embed response: {e}"))?;

    let native = parsed
        .embeddings
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("Ollama returned no embedding vectors"))?;

    if native.is_empty() {
        return Err(anyhow!("Ollama returned an empty embedding vector"));
    }

    Ok(native)
}

/// Probe the embedding model's native (untruncated) output dimension.
///
/// Returns the length of the raw vector Ollama produces — the maximum dimension
/// the model supports. The settings UI uses this to bound the selectable
/// dimension and to warn when a requested dimension would truncate below it
/// (only safe for Matryoshka-trained models). Builds a short-lived client
/// because this is a rare, settings-triggered operation, not a hot path.
pub async fn probe_native_dim(ollama_url: &str, embedding_model: &str) -> Result<usize> {
    let http = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(60))
        .build()
        .map_err(|e| anyhow!("failed to build probe client: {e}"))?;
    let native = fetch_native_embedding(&http, ollama_url, embedding_model, "dimension probe").await?;
    Ok(native.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::post, Json, Router};
    use simulator_domain::EMBEDDING_DIMENSIONS;
    use tokio::net::TcpListener;

    fn l2_norm(v: &[f32]) -> f32 {
        v.iter().map(|x| x * x).sum::<f32>().sqrt()
    }

    // ─────────────────── truncate_and_normalize (pure) ───────────────────

    #[test]
    fn truncate_returns_none_when_vector_shorter_than_target() {
        let short = vec![1.0_f32; 3];
        assert!(truncate_and_normalize(short, 4).is_none());
    }

    #[test]
    fn truncate_at_exact_length_renormalizes_to_unit() {
        // [3, 4] has norm 5; after normalize → [0.6, 0.8], unit length.
        let out = truncate_and_normalize(vec![3.0, 4.0], 2).unwrap();
        assert_eq!(out.len(), 2);
        assert!((l2_norm(&out) - 1.0).abs() < 1e-6);
        assert!((out[0] - 0.6).abs() < 1e-6);
        assert!((out[1] - 0.8).abs() < 1e-6);
    }

    #[test]
    fn truncate_longer_vector_drops_tail_then_normalizes() {
        // Keep first 2 of 4; tail [10, 10] discarded before normalization.
        let out = truncate_and_normalize(vec![3.0, 4.0, 10.0, 10.0], 2).unwrap();
        assert_eq!(out.len(), 2);
        assert!((l2_norm(&out) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn truncate_zero_vector_skips_division_and_returns_zeros() {
        // norm <= EPSILON branch: no division, values stay zero.
        let out = truncate_and_normalize(vec![0.0, 0.0, 0.0], 3).unwrap();
        assert_eq!(out, vec![0.0, 0.0, 0.0]);
    }

    // ─────────────────── embed_with: no-model early return ───────────────────

    #[tokio::test]
    async fn embed_with_errors_without_model() {
        let http = reqwest::Client::new();
        let err = embed_with(&http, "http://127.0.0.1:1", None, "hi", EMBEDDING_DIMENSIONS)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no embedding model configured"));
    }

    // ─────────────────── embed_with: HTTP round-trips via mock ───────────────────

    /// Spawn an in-process server whose `/api/embed` returns `body`, and return
    /// its base URL.
    async fn spawn_embed_server(body: serde_json::Value) -> String {
        let app = Router::new().route("/api/embed", post(move || {
            let body = body.clone();
            async move { Json(body) }
        }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn embed_with_success_truncates_and_normalizes() {
        // Native vector longer than the target dimension.
        let native: Vec<f32> = (0..(EMBEDDING_DIMENSIONS + 16)).map(|i| (i % 7) as f32 + 1.0).collect();
        let url = spawn_embed_server(serde_json::json!({ "embeddings": [native] })).await;

        let http = reqwest::Client::new();
        let out = embed_with(&http, &url, Some("qwen3-embedding:4b"), "hello", EMBEDDING_DIMENSIONS)
            .await
            .unwrap();
        assert_eq!(out.len(), EMBEDDING_DIMENSIONS);
        assert!((l2_norm(&out) - 1.0).abs() < 1e-4);
    }

    #[tokio::test]
    async fn embed_with_errors_on_empty_embeddings_array() {
        let url = spawn_embed_server(serde_json::json!({ "embeddings": [] })).await;
        let http = reqwest::Client::new();
        let err = embed_with(&http, &url, Some("m"), "x", EMBEDDING_DIMENSIONS).await.unwrap_err();
        assert!(err.to_string().contains("no embedding vectors"));
    }

    #[tokio::test]
    async fn embed_with_errors_on_empty_vector() {
        let empty: Vec<f32> = Vec::new();
        let url = spawn_embed_server(serde_json::json!({ "embeddings": [empty] })).await;
        let http = reqwest::Client::new();
        let err = embed_with(&http, &url, Some("m"), "x", EMBEDDING_DIMENSIONS).await.unwrap_err();
        assert!(err.to_string().contains("empty embedding vector"));
    }

    #[tokio::test]
    async fn probe_native_dim_returns_untruncated_length() {
        // probe_native_dim must report the model's true output length, NOT a
        // truncated value — it's what bounds the UI's max selectable dimension.
        let native: Vec<f32> = vec![1.0; 2560]; // qwen3-embedding:4b-sized
        let url = spawn_embed_server(serde_json::json!({ "embeddings": [native] })).await;
        let dim = probe_native_dim(&url, "qwen3-embedding:4b").await.unwrap();
        assert_eq!(dim, 2560);
    }

    #[tokio::test]
    async fn embed_with_errors_when_native_dim_below_target() {
        // Non-empty but shorter than EMBEDDING_DIMENSIONS → truncate returns None.
        let native: Vec<f32> = vec![1.0; 8];
        let url = spawn_embed_server(serde_json::json!({ "embeddings": [native] })).await;
        let http = reqwest::Client::new();
        let err = embed_with(&http, &url, Some("m"), "x", EMBEDDING_DIMENSIONS).await.unwrap_err();
        assert!(err.to_string().contains("need at least"));
    }

    #[tokio::test]
    async fn embed_with_errors_on_non_success_status() {
        let app = Router::new().route(
            "/api/embed",
            post(|| async { (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "boom") }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let http = reqwest::Client::new();
        let err = embed_with(&http, &format!("http://{addr}"), Some("m"), "x", EMBEDDING_DIMENSIONS)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("HTTP 500"));
    }

    #[tokio::test]
    async fn embed_with_errors_when_ollama_unreachable() {
        // Port 1 is reserved/unbindable → connection failure path.
        let http = reqwest::Client::new();
        let err = embed_with(&http, "http://127.0.0.1:1", Some("m"), "x", EMBEDDING_DIMENSIONS)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Failed to reach Ollama"));
    }
}
