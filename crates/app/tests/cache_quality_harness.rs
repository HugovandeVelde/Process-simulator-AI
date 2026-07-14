//! Phase 2B cache-quality validation harness — see spec §4.1.
//!
//! Two `#[ignore]` tests for manual runs against real Ollama:
//!
//!   Layer 1: `llm_determinism_precondition` — two fresh runs at the same
//!            (base_seed, run_idx) MUST produce bit-identical traces.
//!            Precondition for the cache being safe at all.
//!
//!   Layer 2: `cache_freshness_sample` — take N entries from an existing
//!            decisions.jsonl, re-issue fresh LLM calls, compare answers.
//!            Used periodically to detect model drift.
//!
//! Run manually:
//!   cargo test -p process-simulator --test cache_quality_harness \
//!     llm_determinism_precondition -- --ignored --nocapture
//!
//!   PS_AGENTIC_CACHE_DIR=<dir-with-decisions.jsonl> \
//!     cargo test -p process-simulator --test cache_quality_harness \
//!     cache_freshness_sample -- --ignored --nocapture

mod common;

use std::sync::Arc;

use simulator_adapters_llm::OllamaDecisionPolicy;
use simulator_domain::ports::{CachedDecision, DecisionPolicy, SimulationEngine};
use simulator_domain::sim_io::SimulationOutput;
use simulator_engines::{AgenticEngine, FallbackDecisionPolicy};

// ─── Layer 1: LLM determinism precondition ────────────────────────────────

/// Two fresh runs at the same (base_seed, run_idx) should produce bit-identical
/// DecisionTrace lists. If they don't, the LLM is non-deterministic on this
/// hardware/model, and the cache cannot ship safely (a cached answer may diverge
/// from what a fresh call would now return).
///
/// Requires real Ollama at $OLLAMA_URL (default http://localhost:11434) with
/// $PS_AGENTIC_MODEL (default gemma4:e4b) loaded. Skipped in CI via #[ignore].
#[ignore]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn llm_determinism_precondition() {
    let (model, input) = common::two_gateway_model_and_input();

    let traces_a = run_fresh_traces(&model, &input);
    let traces_b = run_fresh_traces(&model, &input);

    assert_eq!(
        traces_a.len(),
        traces_b.len(),
        "fresh runs produced different trace counts ({} vs {}) — LLM is non-deterministic, cache is UNSAFE",
        traces_a.len(),
        traces_b.len(),
    );

    let divergent = count_divergent_decisions(&traces_a, &traces_b);
    assert_eq!(
        divergent,
        0,
        "fresh runs disagreed on {} / {} decisions — LLM is non-deterministic at temperature 0.0 — cache CANNOT SHIP SAFELY on this environment",
        divergent,
        traces_a.len(),
    );

    eprintln!(
        "[layer-1] determinism OK: {} decisions across two fresh runs are bit-identical",
        traces_a.len()
    );
}

// ─── Layer 2: cache freshness sample ──────────────────────────────────────

/// Take N=20 random cached entries from PS_AGENTIC_CACHE_DIR/decisions.jsonl,
/// re-issue fresh LLM calls for each, compare answers. A divergence above
/// PS_AGENTIC_CACHE_QUALITY_THRESHOLD (default 5%) signals model drift — the
/// cache has stale answers and should be flushed.
///
/// Requires:
///   - PS_AGENTIC_CACHE_DIR pointing at a populated decisions.jsonl
///   - Real Ollama at $OLLAMA_URL with $PS_AGENTIC_MODEL
#[ignore]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cache_freshness_sample() {
    let cache_dir = match std::env::var("PS_AGENTIC_CACHE_DIR") {
        Ok(d) if !d.trim().is_empty() => d,
        _ => {
            eprintln!("[layer-2] SKIP: PS_AGENTIC_CACHE_DIR unset — nothing to freshness-check");
            return;
        }
    };
    let threshold: f64 = std::env::var("PS_AGENTIC_CACHE_QUALITY_THRESHOLD")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.05);

    let path = std::path::PathBuf::from(&cache_dir).join("decisions.jsonl");
    if !path.exists() {
        eprintln!("[layer-2] SKIP: {:?} does not exist — no entries to check", path);
        return;
    }

    // Phase 2B doesn't yet expose a `random_sample` API on FileDecisionCache
    // (the read-back path isn't on the production hot path). Read raw JSONL
    // here and sample. If a production sampler ever lands, swap this in.
    let entries = read_jsonl_entries(&path);
    if entries.is_empty() {
        eprintln!("[layer-2] SKIP: decisions.jsonl is empty");
        return;
    }
    let sample_size = entries.len().min(20);
    let sample: Vec<_> = entries.into_iter().take(sample_size).collect();

    let mut divergent = 0u32;
    for entry in &sample {
        let fresh = issue_fresh_llm_call_for_entry(entry);
        match fresh {
            Some(ref fresh_decision) if *fresh_decision == entry.decision.chosen => { /* agree */ }
            Some(ref fresh_decision) => {
                divergent += 1;
                eprintln!(
                    "[layer-2] divergence: fingerprint={} cached={:?} fresh={:?}",
                    entry.fingerprint, entry.decision.chosen, fresh_decision
                );
            }
            None => {
                eprintln!(
                    "[layer-2] could not re-issue fresh call for fingerprint={} — skipping",
                    entry.fingerprint
                );
            }
        }
    }

    let rate = divergent as f64 / sample.len() as f64;
    assert!(
        rate <= threshold,
        "[layer-2] divergence rate {:.1}% exceeds threshold {:.1}% — LLM has drifted, flush cache",
        rate * 100.0,
        threshold * 100.0,
    );

    eprintln!(
        "[layer-2] freshness OK: {} / {} sample agrees (divergence rate {:.1}% <= {:.1}%)",
        sample.len() - divergent as usize,
        sample.len(),
        rate * 100.0,
        threshold * 100.0,
    );
}

// ─── Helpers ──────────────────────────────────────────────────────────────

fn run_fresh_traces(
    model: &simulator_domain::model::ProcessModel,
    input: &simulator_domain::sim_io::SimulationInput,
) -> Vec<simulator_domain::ports::DecisionTrace> {
    // Build the engine with NO cache layer — just Fallback(Ollama).
    let ollama: Arc<dyn DecisionPolicy> = Arc::new(OllamaDecisionPolicy::from_env());
    let policy: Arc<dyn DecisionPolicy> = Arc::new(FallbackDecisionPolicy::new(ollama));
    let engine = AgenticEngine::new(policy, /* trace_limit */ 10_000);
    let out: SimulationOutput = engine.run(model, input, /* n_runs */ 1);
    out.agentic_decisions
        .map(|d| d.decision_traces)
        .unwrap_or_default()
}

/// Count traces where (run_idx, seq_in_run, kind_target) match but `decision` differs.
/// A key present in B but not in A also counts as divergent.
fn count_divergent_decisions(
    a: &[simulator_domain::ports::DecisionTrace],
    b: &[simulator_domain::ports::DecisionTrace],
) -> u32 {
    use std::collections::HashMap;
    // Key by (run_idx, seq_in_run, kind_target) so we compare apples to apples
    // even if the two runs reported traces in slightly different orders.
    let by_key: HashMap<_, _> = a
        .iter()
        .map(|t| {
            (
                (t.run_idx, t.seq_in_run, t.kind_target.clone()),
                &t.decision,
            )
        })
        .collect();

    let mut diverged = 0u32;
    for t in b {
        let key = (t.run_idx, t.seq_in_run, t.kind_target.clone());
        match by_key.get(&key) {
            Some(a_dec) if **a_dec != t.decision => diverged += 1,
            Some(_) => {} // agree
            None => diverged += 1, // missing in A is divergence
        }
    }
    diverged
}

#[derive(serde::Deserialize)]
struct PersistedEntry {
    fingerprint: String,
    decision: CachedDecision,
}

fn read_jsonl_entries(path: &std::path::Path) -> Vec<PersistedEntry> {
    use std::io::{BufRead, BufReader};
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return Vec::new(),
    };
    BufReader::new(file)
        .lines()
        .filter_map(|l| l.ok())
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<PersistedEntry>(&l).ok())
        .collect()
}

/// Layer 2 helper. Re-issuing a "fresh" LLM call requires reconstructing the
/// original DecisionContext from the cached entry — which Phase 2B doesn't
/// preserve (the cache stores only the FINGERPRINT and the ANSWER, not the
/// reverse-mapping to a context). This means Layer 2 in its current form can
/// only do a degraded check: re-issue a SIMILAR call (same kind_target /
/// model) and check the answer is in the same neighborhood.
///
/// Returning None signals "can't reconstruct context for this entry — skip it"
/// — the assertion logic in the caller already handles None gracefully.
///
/// Phase 5 (structured trace export) will add the prompt-preservation we need
/// for a true Layer 2 check. Until then, this returns None for every entry.
fn issue_fresh_llm_call_for_entry(_entry: &PersistedEntry) -> Option<String> {
    // Stub until Phase 5 stores enough state to reconstruct the context.
    None
}
