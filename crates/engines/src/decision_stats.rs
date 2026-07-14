//! `DecisionStats` — per-simulation accumulator for decision telemetry.
//!
//! Lives at the engine level (constructed once per simulation), passed
//! `&mut` into each run's `execute_run_with_decision_policy` call.
//! Tracks aggregate counters *independently* of the bounded trace vec
//! so the `PS_AGENTIC_TRACE_LIMIT` cap can drop trace storage without
//! losing aggregate totals.
//!
//! See `docs/superpowers/specs/2026-05-13-agentic-simulation-engine-design.md`
//! §4.7 for the rationale.

use std::sync::{Arc, Mutex};

use simulator_domain::ports::{DecisionMode, DecisionTrace};
use crate::trace_export::TraceExporter;

#[derive(Default)]
pub struct DecisionStats {
    // Bounded storage — append-only, capped at `trace_limit`.
    pub traces: Vec<DecisionTrace>,
    pub trace_limit: usize,
    pub traces_truncated: bool,
    pub traces_dropped: u32,

    // Aggregate counters — incremented on EVERY call regardless of cap.
    pub llm_decision_count: u32,
    pub llm_latency_ms_total: u64,
    pub mode_b_count: u32,
    /// Always 0 in Phase 1; present for Phase 2 (Mode A on task assignment).
    pub mode_a_count: u32,
    pub fallback_count: u32,

    // Decision-cache counters (Phase 2B) — always 0 when cache layer absent.
    pub cache_hit_count: u32,
    pub cache_miss_count: u32,
    /// Sum of `cache_original_latency_ms` across all cache hits.
    pub cache_total_latency_saved_ms: u64,

    // Agentic emergent-variable counters (Phase 2 QualityOutcome wiring).
    // Always 0 until Phase 2 wires them; no behavioral change in DES runs.
    pub quality_outcome_count: u32,
    pub quality_outcome_rework_count: u32,
    pub quality_outcome_fallbacks: u32,

    // Phase 3 DurationModulator wiring. `duration_modulator_avg` (in
    // AgenticDecisions) is derived as `sum / count` at flush; tracked as
    // sum+count here so merge across runs stays exact. Always 0 in DES runs.
    pub duration_modulator_sum: f64,
    pub duration_modulator_count: u32,
    pub duration_modulator_fallbacks: u32,

    // Token-counting (cost estimation). `projected_*` are the running sums of
    // each decision's *projected* token cost — the trace's `input_tokens` /
    // `output_tokens`, which the caching layer fills on hits too, so the totals
    // reflect "every decision counted as a fresh call" (cache ignored).
    pub projected_input_tokens: u64,
    pub projected_output_tokens: u64,
    /// One `(input, output)` total per merged Monte Carlo run. Populated at
    /// `merge()` from each local run's `projected_*` scalars; the source for
    /// the per-run median. Excludes the one-off end-of-sim narration call
    /// (recorded directly on global stats after merge).
    pub per_run_tokens: Vec<(u64, u64)>,

    /// Phase 5: optional trace exporter. When set, every call to `record()`
    /// streams the trace to disk BEFORE the cap is applied so the export
    /// captures every decision regardless of `PS_AGENTIC_TRACE_LIMIT`.
    ///
    /// Shared via `Arc` — the exporter is NOT merged between local and global
    /// stats during `merge()`; both local and global stats share the same Arc
    /// and write directly, so no merge coordination is needed.
    pub exporter: Option<Arc<Mutex<TraceExporter>>>,
}

impl DecisionStats {
    pub fn new(trace_limit: usize) -> Self {
        Self { trace_limit, ..Default::default() }
    }

    /// Phase 5: attach a trace exporter. Calls to `record()` will stream to
    /// disk BEFORE the in-memory cap is applied.
    pub fn with_exporter(mut self, exporter: Arc<Mutex<TraceExporter>>) -> Self {
        self.exporter = Some(exporter);
        self
    }

    /// Merge another DecisionStats into self. Aggregate counters sum
    /// directly from `other.*` fields (no `self.record()` call — that would
    /// double-count, since the LOCAL stats already counted every decision
    /// it saw, including ones it had to drop locally). Trace vec is
    /// transferred under the global cap; dropped-trace counts from both
    /// sources accumulate.
    ///
    /// F2A-pass2.merge from codex pass-2: pass-1's design called
    /// self.record(trace) on every transferred trace and patched
    /// llm_decision_count separately for the dropped ones — which left
    /// latency_ms_total, mode_b_count, mode_a_count, and fallback_count
    /// missing the dropped-traces' contributions. This corrected shape
    /// sums counters once from other.* (which were correctly updated by
    /// the local record() calls) and moves traces directly without going
    /// through record() at all.
    pub fn merge(&mut self, other: DecisionStats) {
        // Phase 5: the exporter is shared via Arc<Mutex<TraceExporter>>. Local
        // stats and global stats both hold a clone of the same Arc. Each call
        // to record() writes directly to the shared exporter — so merging
        // exporters is unnecessary. `self.exporter` is preserved as-is.
        // `other.exporter` is simply dropped (the Arc is just decremented).

        // Sum aggregate counters — local stats already counted EVERY decision
        // it saw (record() updates these unconditionally, regardless of cap).
        self.llm_decision_count += other.llm_decision_count;
        self.llm_latency_ms_total += other.llm_latency_ms_total;
        self.mode_b_count += other.mode_b_count;
        self.mode_a_count += other.mode_a_count;
        self.fallback_count += other.fallback_count;
        self.cache_hit_count += other.cache_hit_count;
        self.cache_miss_count += other.cache_miss_count;
        self.cache_total_latency_saved_ms += other.cache_total_latency_saved_ms;
        self.quality_outcome_count += other.quality_outcome_count;
        self.quality_outcome_rework_count += other.quality_outcome_rework_count;
        self.quality_outcome_fallbacks += other.quality_outcome_fallbacks;
        self.duration_modulator_sum += other.duration_modulator_sum;
        self.duration_modulator_count += other.duration_modulator_count;
        self.duration_modulator_fallbacks += other.duration_modulator_fallbacks;

        // Token-counting: sum the grand totals, and record `other`'s totals as
        // one per-run sample (the source for the per-run median). `other` is a
        // single run's local stats here, so its `projected_*` IS that run's
        // total and its own `per_run_tokens` is empty. The `else` branch keeps
        // nested merges correct (carry already-collected per-run samples
        // instead of collapsing them into one).
        self.projected_input_tokens += other.projected_input_tokens;
        self.projected_output_tokens += other.projected_output_tokens;
        if other.per_run_tokens.is_empty() {
            self.per_run_tokens
                .push((other.projected_input_tokens, other.projected_output_tokens));
        } else {
            self.per_run_tokens.extend(other.per_run_tokens);
        }

        // Move traces, respecting the GLOBAL cap. Don't go through record() —
        // that would double-count the aggregate counters we just summed.
        for trace in other.traces {
            if self.traces.len() < self.trace_limit {
                self.traces.push(trace);
            } else {
                self.traces_truncated = true;
                self.traces_dropped += 1;
            }
        }
        // Also account for traces that were dropped at the LOCAL cap before
        // merge could see them (their counter contributions are already in
        // the aggregate sums above; we just need to forward the dropped count).
        self.traces_dropped += other.traces_dropped;
        if other.traces_truncated || other.traces_dropped > 0 {
            self.traces_truncated = true;
        }
    }

    /// Records a decision: always updates counters, appends trace only under cap.
    ///
    /// Phase 5: streams the trace to disk via the exporter BEFORE applying the
    /// cap (F5.1 from pass-1 codex review). The export sees every decision;
    /// the cap only affects the in-memory `traces` vec and the SSE payload.
    pub fn record(&mut self, trace: DecisionTrace) {
        // Phase 5: stream to disk first — before cap, before counter updates.
        // Errors are silently ignored: a disk write failure must not crash the simulation.
        if let Some(exp) = &self.exporter {
            let _ = exp.lock().expect("exporter mutex").record_trace(&trace);
        }

        self.llm_decision_count += 1;
        self.llm_latency_ms_total += trace.latency_ms;
        match trace.mode {
            DecisionMode::ThinkOn => self.mode_b_count += 1,
            DecisionMode::ThinkOff => self.mode_a_count += 1,
        }
        if trace.fallback_used {
            self.fallback_count += 1;
        }
        match trace.cache_hit {
            Some(true) => {
                self.cache_hit_count += 1;
                self.cache_total_latency_saved_ms +=
                    trace.cache_original_latency_ms.unwrap_or(0);
            }
            Some(false) => {
                self.cache_miss_count += 1;
            }
            None => {} // cache disabled or pre-Phase-2B trace
        }

        // Token-counting: accumulate the projected per-decision cost. `None`
        // (fallback traces — no LLM hit) contributes 0.
        self.projected_input_tokens += trace.input_tokens.unwrap_or(0) as u64;
        self.projected_output_tokens += trace.output_tokens.unwrap_or(0) as u64;

        if self.traces.len() < self.trace_limit {
            self.traces.push(trace);
        } else {
            self.traces_truncated = true;
            self.traces_dropped += 1;
        }
    }

    /// Median `(input, output)` projected token count across Monte Carlo runs.
    /// Returns `(0, 0)` when no run recorded any LLM decision (e.g. DES, or a
    /// non-graph model). For an even number of runs, takes the lower-middle
    /// element (no interpolation — token counts are integers and the figure is
    /// a cost estimate, not a precise statistic).
    pub fn per_run_token_medians(&self) -> (u64, u64) {
        (
            median_lower(self.per_run_tokens.iter().map(|(i, _)| *i)),
            median_lower(self.per_run_tokens.iter().map(|(_, o)| *o)),
        )
    }
}

/// Lower-median of an iterator of `u64`. Empty → 0.
fn median_lower(values: impl Iterator<Item = u64>) -> u64 {
    let mut v: Vec<u64> = values.collect();
    if v.is_empty() {
        return 0;
    }
    v.sort_unstable();
    v[(v.len() - 1) / 2]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn make_trace(mode: DecisionMode, latency_ms: u64, fallback: bool) -> DecisionTrace {
        make_trace_with_cache(mode, latency_ms, fallback, None, None)
    }

    fn make_trace_with_cache(
        mode: DecisionMode,
        latency_ms: u64,
        fallback: bool,
        cache_hit: Option<bool>,
        cache_original_latency_ms: Option<u64>,
    ) -> DecisionTrace {
        DecisionTrace {
            kind_label: "gateway_route".into(),
            kind_target: "G1".into(),
            model_used: "test".into(),
            mode,
            latency_ms,
            decision: "Yes".into(),
            reason: "test".into(),
            state_snapshot: Value::Null,
            fallback_used: fallback,
            fallback_reason: if fallback { Some("test".into()) } else { None },
            run_idx: None,
            seq_in_run: None,
            cache_hit,
            cache_original_latency_ms,
            instance_url: None,
            available_edges: None,
            input_tokens: None,
            output_tokens: None,
        }
    }

    fn trace_with_tokens(input: u32, output: u32) -> DecisionTrace {
        let mut t = make_trace(DecisionMode::ThinkOn, 100, false);
        t.input_tokens = Some(input);
        t.output_tokens = Some(output);
        t
    }

    #[test]
    fn projected_token_totals_and_per_run_medians_across_runs() {
        let mut global = DecisionStats::new(1000);

        // Run 1: two decisions → input 100, output 30.
        let mut r1 = DecisionStats::new(1000);
        r1.record(trace_with_tokens(40, 10));
        r1.record(trace_with_tokens(60, 20));
        // Run 2: input 500, output 120.
        let mut r2 = DecisionStats::new(1000);
        r2.record(trace_with_tokens(500, 120));
        // Run 3: input 200, output 60.
        let mut r3 = DecisionStats::new(1000);
        r3.record(trace_with_tokens(200, 60));

        global.merge(r1);
        global.merge(r2);
        global.merge(r3);

        // Grand totals.
        assert_eq!(global.projected_input_tokens, 800);
        assert_eq!(global.projected_output_tokens, 210);

        // Per-run input totals [100, 500, 200] → sorted [100, 200, 500] → 200.
        // Per-run output totals [30, 120, 60] → sorted [30, 60, 120] → 60.
        let (mi, mo) = global.per_run_token_medians();
        assert_eq!(mi, 200);
        assert_eq!(mo, 60);
    }

    #[test]
    fn per_run_token_medians_zero_when_no_decisions() {
        let global = DecisionStats::new(1000);
        assert_eq!(global.per_run_token_medians(), (0, 0));
    }

    #[test]
    fn fallback_trace_contributes_zero_tokens() {
        let mut stats = DecisionStats::new(10);
        // Fallback trace has input_tokens/output_tokens == None.
        stats.record(make_trace(DecisionMode::ThinkOff, 5, true));
        assert_eq!(stats.projected_input_tokens, 0);
        assert_eq!(stats.projected_output_tokens, 0);
    }

    #[test]
    fn record_under_cap_appends_trace_and_updates_counters() {
        let mut stats = DecisionStats::new(10);
        stats.record(make_trace(DecisionMode::ThinkOn, 100, false));
        stats.record(make_trace(DecisionMode::ThinkOn, 200, true));

        assert_eq!(stats.traces.len(), 2);
        assert_eq!(stats.llm_decision_count, 2);
        assert_eq!(stats.llm_latency_ms_total, 300);
        assert_eq!(stats.mode_b_count, 2);
        assert_eq!(stats.mode_a_count, 0);
        assert_eq!(stats.fallback_count, 1);
        assert!(!stats.traces_truncated);
        assert_eq!(stats.traces_dropped, 0);
    }

    #[test]
    fn record_over_cap_drops_traces_but_keeps_counters_accurate() {
        let mut stats = DecisionStats::new(2);
        stats.record(make_trace(DecisionMode::ThinkOn, 100, false));
        stats.record(make_trace(DecisionMode::ThinkOn, 200, false));
        stats.record(make_trace(DecisionMode::ThinkOn, 300, true));
        stats.record(make_trace(DecisionMode::ThinkOff, 400, false));

        // Cap kicks in after the 2nd trace
        assert_eq!(stats.traces.len(), 2);
        assert!(stats.traces_truncated);
        assert_eq!(stats.traces_dropped, 2);

        // Counters reflect all 4 calls regardless of cap
        assert_eq!(stats.llm_decision_count, 4);
        assert_eq!(stats.llm_latency_ms_total, 100 + 200 + 300 + 400);
        assert_eq!(stats.mode_b_count, 3);
        assert_eq!(stats.mode_a_count, 1);
        assert_eq!(stats.fallback_count, 1);

        // The invariant from spec §6
        assert_eq!(
            stats.llm_decision_count as usize,
            stats.traces.len() + stats.traces_dropped as usize
        );
    }

    #[test]
    fn zero_cap_drops_everything_but_still_counts() {
        let mut stats = DecisionStats::new(0);
        stats.record(make_trace(DecisionMode::ThinkOn, 100, false));
        assert_eq!(stats.traces.len(), 0);
        assert!(stats.traces_truncated);
        assert_eq!(stats.traces_dropped, 1);
        assert_eq!(stats.llm_decision_count, 1);
    }

    #[test]
    fn merge_preserves_counter_invariant() {
        // Build two stats with disjoint sets of traces; merge; assert that
        // counters of the merged result equal the counters of a fresh stats
        // populated by record()-ing all input traces in sequence.
        let mut a = DecisionStats::new(1000);
        a.record(make_trace(DecisionMode::ThinkOn, 100, false));
        a.record(make_trace(DecisionMode::ThinkOff, 50, false));

        let mut b = DecisionStats::new(1000);
        b.record(make_trace(DecisionMode::ThinkOn, 200, true));

        // Snapshot expected counters via a fresh stats with all 3 traces
        let mut expected = DecisionStats::new(1000);
        expected.record(make_trace(DecisionMode::ThinkOn, 100, false));
        expected.record(make_trace(DecisionMode::ThinkOff, 50, false));
        expected.record(make_trace(DecisionMode::ThinkOn, 200, true));

        a.merge(b);

        assert_eq!(a.llm_decision_count, expected.llm_decision_count);
        assert_eq!(a.llm_latency_ms_total, expected.llm_latency_ms_total);
        assert_eq!(a.mode_b_count, expected.mode_b_count);
        assert_eq!(a.mode_a_count, expected.mode_a_count);
        assert_eq!(a.fallback_count, expected.fallback_count);
        assert_eq!(a.traces.len(), 3);
    }

    #[test]
    fn merge_respects_global_cap() {
        // Two under-cap stats whose combined trace count exceeds the global
        // cap on `self`. After merge, traces.len() == trace_limit, traces_truncated == true,
        // traces_dropped reflects the overflow.
        let mut a = DecisionStats::new(3); // global cap = 3
        a.record(make_trace(DecisionMode::ThinkOn, 100, false));
        a.record(make_trace(DecisionMode::ThinkOn, 100, false));
        // a has 2 traces, cap not yet hit

        let mut b = DecisionStats::new(100); // local stats with no cap pressure
        b.record(make_trace(DecisionMode::ThinkOn, 100, false));
        b.record(make_trace(DecisionMode::ThinkOn, 100, false));
        b.record(make_trace(DecisionMode::ThinkOn, 100, false));
        // b has 3 traces, all stored locally

        a.merge(b);

        // 2 + 3 = 5 attempted; global cap is 3, so 2 dropped
        assert_eq!(a.traces.len(), 3);
        assert!(a.traces_truncated);
        assert_eq!(a.traces_dropped, 2);
        assert_eq!(a.llm_decision_count, 5, "all 5 calls counted in aggregate");
    }

    #[test]
    fn merge_preserves_dropped_trace_counters() {
        // Local stats hits its OWN cap and drops a trace: latency, mode count,
        // fallback count for the dropped trace are still in local.* aggregates
        // (record() updates them unconditionally). After merge, the global
        // stats' counters should reflect ALL calls including the locally-dropped one.
        let mut local = DecisionStats::new(1); // tight local cap
        local.record(make_trace(DecisionMode::ThinkOn, 100, false)); // stored
        local.record(make_trace(DecisionMode::ThinkOff, 50, true)); // dropped locally
        assert_eq!(local.traces.len(), 1);
        assert_eq!(local.traces_dropped, 1);
        // Local counters reflect BOTH calls
        assert_eq!(local.llm_decision_count, 2);
        assert_eq!(local.llm_latency_ms_total, 150);
        assert_eq!(local.mode_b_count, 1);
        assert_eq!(local.mode_a_count, 1);
        assert_eq!(local.fallback_count, 1);

        let mut global = DecisionStats::new(10);
        global.merge(local);

        // Merge transferred the 1 stored trace and forwarded the 1 dropped-counter.
        assert_eq!(global.traces.len(), 1);
        assert_eq!(global.traces_dropped, 1);
        // Critical: global counters include BOTH the stored AND the locally-dropped trace
        assert_eq!(global.llm_decision_count, 2);
        assert_eq!(global.llm_latency_ms_total, 150);
        assert_eq!(global.mode_b_count, 1);
        assert_eq!(global.mode_a_count, 1);
        assert_eq!(global.fallback_count, 1);
    }

    #[test]
    fn record_tracks_cache_hits_and_misses() {
        let mut stats = DecisionStats::new(100);
        // Cache hit with original latency
        stats.record(make_trace_with_cache(DecisionMode::ThinkOn, 100, false, Some(true), Some(3200)));
        // Cache miss
        stats.record(make_trace_with_cache(DecisionMode::ThinkOn, 100, false, Some(false), None));
        // Cache disabled (no cache layer in chain)
        stats.record(make_trace_with_cache(DecisionMode::ThinkOn, 50, false, None, None));

        assert_eq!(stats.cache_hit_count, 1);
        assert_eq!(stats.cache_miss_count, 1);
        assert_eq!(stats.cache_total_latency_saved_ms, 3200);
        // Aggregate counters still count all 3 calls
        assert_eq!(stats.llm_decision_count, 3);
    }

    #[test]
    fn merge_sums_cache_counters() {
        let mut a = DecisionStats::new(100);
        a.record(make_trace_with_cache(DecisionMode::ThinkOn, 100, false, Some(true), Some(3000)));
        let mut b = DecisionStats::new(100);
        b.record(make_trace_with_cache(DecisionMode::ThinkOn, 100, false, Some(true), Some(2000)));
        b.record(make_trace_with_cache(DecisionMode::ThinkOn, 100, false, Some(false), None));
        a.merge(b);
        assert_eq!(a.cache_hit_count, 2);
        assert_eq!(a.cache_miss_count, 1);
        assert_eq!(a.cache_total_latency_saved_ms, 5000);
    }
}
