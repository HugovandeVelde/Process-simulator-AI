// Library entry-point for integration tests and external consumers.
// The binary (src/main.rs) owns the async runtime and CLI parsing; this crate
// exposes the simulation internals so that `tests/` integration tests can
// reach `execute_run`, `ProcessModel`, `SimulationInput`, etc. without
// duplicating the module tree.
//
// Dead-code analysis runs per-target. The lib's public surface only re-exports
// what integration tests need; the rest of the codebase is `pub(crate)` and
// reachable from `main.rs`'s entry points but not from this lib's pub API.
// Suppress the lib-target dead-code warnings here — the binary target's
// dead-code analysis still runs and catches genuinely unused code.
#![allow(dead_code)]

// Re-export engine items used by integration tests.
pub mod graph_executor {
    pub use simulator_engines::graph_executor::*;
}
pub mod sim_engine {
    pub use simulator_engines::sim_engine::*;
}

// Composition root: builds the dependency graph for integration tests and main.rs.
pub mod composition;

// Modules required by the above but not directly imported by tests.
pub(crate) mod analyser;
pub mod api_types;
pub mod config;
pub mod param_agents;
pub(crate) mod parser;
pub mod web;
