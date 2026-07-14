//! Simulation engine kind enumeration.
//!
//! Defines the `SimulationEngineKind` enum and its string-parsing and display impls.
//! The trait `SimulationEngine` lives next door at `crates/domain/src/ports/engine.rs`;
//! the enum is split out so request DTOs can carry it without depending on the trait.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SimulationEngineKind {
    #[default]
    Des,
    Agentic,
    // Compare,  // reserved — implemented in v2
}

impl SimulationEngineKind {
    /// Parse a string into a `SimulationEngineKind`. Unknown values fall back
    /// to `Des` (mirrors the `SchedulingMode` pattern in `config.rs`).
    ///
    /// This parser is pure: no logging, no side effects. Startup callers that
    /// want a deprecation warning when they see `"abs"` should compare the raw
    /// input themselves (see `config.rs::Config::from_env`) — keeping the
    /// warning at the caller makes the once-per-startup invariant structural
    /// rather than documented.
    ///
    /// **Asymmetric strictness vs `api_types.rs::deserialize_optional_engine_kind`:**
    /// env-vars and config silently coerce `"abs"` to `"agentic"` (operators
    /// see the startup warning emitted by `config.rs`); the API parser in
    /// `api_types.rs` rejects `"abs"` loudly with HTTP 400 (clients ignore
    /// logs). This asymmetry is intentional — do not consolidate the two parsers.
    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "agentic" | "abs" => Self::Agentic,
            _ => Self::Des,
        }
    }
}

impl std::fmt::Display for SimulationEngineKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SimulationEngineKind::Des => write!(f, "des"),
            SimulationEngineKind::Agentic => write!(f, "agentic"),
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_kind_from_str_agentic() {
        assert_eq!(SimulationEngineKind::from_str("agentic"), SimulationEngineKind::Agentic);
        assert_eq!(SimulationEngineKind::from_str("AGENTIC"), SimulationEngineKind::Agentic);
    }

    #[test]
    fn engine_kind_from_str_abs_deprecated_coerces_to_agentic() {
        // "abs" is the old name; it must silently coerce to Agentic (with a
        // stderr deprecation warning) rather than falling back to Des.
        assert_eq!(SimulationEngineKind::from_str("abs"), SimulationEngineKind::Agentic);
        assert_eq!(SimulationEngineKind::from_str("ABS"), SimulationEngineKind::Agentic);
    }

    #[test]
    fn engine_kind_from_str_falls_back_to_des() {
        assert_eq!(SimulationEngineKind::from_str("des"), SimulationEngineKind::Des);
        assert_eq!(SimulationEngineKind::from_str("garbage"), SimulationEngineKind::Des);
        assert_eq!(SimulationEngineKind::from_str(""), SimulationEngineKind::Des);
    }

    #[test]
    fn engine_kind_default_is_des() {
        assert_eq!(SimulationEngineKind::default(), SimulationEngineKind::Des);
    }
}
