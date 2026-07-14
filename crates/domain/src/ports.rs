pub mod decision;
pub mod decision_cache;
pub mod engine;
pub mod learning;
pub mod llm;

pub use decision::{
    Decision, DecisionContext, DecisionError, DecisionKind, DecisionMode, DecisionPolicy,
    DecisionRng, DecisionTrace, PaceAction,
};
pub use decision_cache::{CachedDecision, DecisionCache};
pub use engine::{is_cancelled, CancelToken, ProgressCallback, SimulationEngine};
pub use learning::LearningStore;
pub use llm::{
    ChatMessage, ChatOptions, ChatStream, EmbeddingVector, LlmClient, TokenUsage, UsageSink,
};
// Re-export SimulationEngineKind here too for convenience — callers reaching
// the trait often also need the enum, so they can `use simulator_domain::ports::*`
// and get both.
pub use crate::engine_kind::SimulationEngineKind;
