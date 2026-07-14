//! Ollama adapter for the LlmClient port.
//!
//! The OllamaClient struct holds the runtime configuration (URL, inference
//! model, embedding model) via an injected LlmConfigSource so that
//! POST /api/config/model and POST /api/config/embedding-model take effect
//! on subsequent LLM calls without a server restart.
//!
//! Modules are intentionally private: the only public surface is
//! OllamaClient itself (constructor + LlmClient impl) plus the
//! LlmConfigSource trait that callers must provide an impl for.

mod client;         // OllamaClient + LlmConfigSource trait + LlmConfigSnapshot
mod embedding;      // embedding HTTP impl (populated in Task 3.2)
mod ollama;         // chat-stream HTTP impl + model discovery (populated in Task 3.2)
mod ollama_decision; // OllamaDecisionPolicy — direct HTTP impl of DecisionPolicy port
mod ollama_health;  // /api/version probe surfacing reachability of all configured Ollama URLs

pub use client::{ContextOverflowError, LlmConfigSnapshot, LlmConfigSource, OllamaClient};
pub use embedding::probe_native_dim;
pub use ollama_decision::{ollama_bridge_call_count, OllamaDecisionPolicy};
pub use ollama_health::{
    probe_ollama_health, resolve_ollama_urls, OllamaHealthReport, OllamaUrlStatus,
};
