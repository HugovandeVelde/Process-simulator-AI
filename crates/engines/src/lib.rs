//! simulator-engines: DES, Agentic, and graph-executor implementations of the
//! SimulationEngine port. Depends only on simulator-domain — no transport
//! or persistence concerns.

pub(crate) mod arrival;
pub(crate) mod shifts;
pub mod agentic_engine;
pub mod caching_decision;
pub mod decision_stats;
pub mod fallback_decision;
pub mod graph_executor;
pub mod quality_outcome;
pub mod replay_decision;
pub mod sim_engine;
pub mod trace_export;

// Re-export the engine types at the crate root for convenient construction.
pub use agentic_engine::AgenticEngine;
pub use caching_decision::CachingDecisionPolicy;
pub use decision_stats::DecisionStats;
pub use fallback_decision::FallbackDecisionPolicy;
pub use replay_decision::ReplayDecisionPolicy;
pub use sim_engine::{run_monte_carlo, run_single_with_seed, summarize_runs_pub, DesEngine};
pub use trace_export::{SimulationMetadata, TraceExporter};

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
