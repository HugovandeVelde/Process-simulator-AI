//! `DecisionCache` port — abstracts the persistent cache backing the
//! `CachingDecisionPolicy` wrapper. Async by design (the production backend
//! is file IO via spawn_blocking; future backends may be HTTP-backed).
//!
//! Concrete implementations live in `crates/adapters-learning/`.

use serde::{Deserialize, Serialize};

#[async_trait::async_trait]
pub trait DecisionCache: Send + Sync {
    async fn lookup(&self, fingerprint: &str) -> Option<CachedDecision>;
    async fn store(&self, fingerprint: String, decision: CachedDecision);
}

/// One cached decision. `chosen` is the edge label (for GatewayRoute) OR the
/// actor name (for TaskAssignment) — same field carries both because the
/// caller knows the DecisionKind context.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedDecision {
    pub chosen: String,
    pub reason: String,
    /// Wall-clock cost of the original LLM call this entry replaced.
    /// Used by DecisionStats.cache_total_latency_saved_ms.
    pub original_latency_ms: u64,
    /// Unix timestamp of when the entry was stored. Reserved for future TTL.
    pub cached_at: u64,
    /// Cache key shape version that produced this entry. Bumped when the
    /// fingerprint canonical-subset changes; on bump, all prior entries
    /// become unreachable (the new fingerprint won't match the old hash).
    pub schema_version: u32,
    /// Token-counting: input/output token counts of the original LLM call this
    /// entry replaced. Lets a cache hit replay the decision's *cost* so the
    /// "projected, ignore cache" token total stays correct even when the
    /// on-disk cache is warm from a prior session. `None` for entries written
    /// by binaries predating token counting (additive — no schema_version bump).
    #[serde(default)]
    pub input_tokens: Option<u32>,
    #[serde(default)]
    pub output_tokens: Option<u32>,
}
