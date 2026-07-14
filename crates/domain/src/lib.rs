//! simulator-domain: pure BPMN simulation types and policy.
//!
//! This crate is the core of the hexagonal architecture. It contains:
//! - Domain types: ProcessModel, ParameterSet, validation gaps, topology
//! - Port traits (added in Stage 2): LlmClient, LearningStore, SimulationEngine
//!
//! It must NOT depend on reqwest, axum, chroma, or any infrastructure crate.
//! Adding such a dependency will fail review.

pub mod engine_kind;
pub mod graph_synthesis;
pub mod learning;
pub mod learning_helpers;
pub mod model;
pub mod parameter_set;
pub mod ports;
pub mod prompts;
pub mod scoring;
pub mod sim_io;
pub mod sim_render;
#[cfg(feature = "test-utils")]
pub mod test_utils;
pub mod topology;

/// System-wide target dimension for embedding vectors. Qwen3 embeddings use
/// Matryoshka Representation Learning, so the adapter truncates and re-L2-
/// normalizes the native vector to this length. The ChromaDB collection
/// schema is pinned to the same value — diverging risks "dimension mismatch
/// on insert" errors at runtime. Single source of truth for the whole
/// workspace; previously duplicated in app/config.rs, adapters-llm/
/// embedding.rs, and adapters-learning/chroma_store.rs.
pub const EMBEDDING_DIMENSIONS: usize = 1024;
