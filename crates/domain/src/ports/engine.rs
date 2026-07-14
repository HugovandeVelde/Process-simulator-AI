//! SimulationEngine port — interface implemented by DES, ABS, and any future
//! engine implementations.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use crate::engine_kind::SimulationEngineKind;
use crate::model::ProcessModel;
use crate::sim_io::{SimulationInput, SimulationOutput};

/// Callback invoked by an engine after a Monte Carlo run completes. The
/// argument is the total number of completed runs so far (1-indexed). Engines
/// are expected to throttle invocations so that very large `n_runs` does not
/// flood a downstream channel — the typical cap is ~100 callbacks per run.
pub type ProgressCallback = Arc<dyn Fn(usize) + Send + Sync>;

/// Shared "please stop" flag for a running simulation. `true` means "stop after
/// the current run completes". Engines check it between Monte Carlo runs (never
/// mid-run), so a run already in progress always finishes; the loop then breaks
/// and the engine returns the aggregate over the runs completed so far. The
/// HTTP layer owns one of these per in-flight simulation and flips it from the
/// cancel endpoint. `None` (the common case for tests and batch callers) means
/// "never cancel".
pub type CancelToken = Arc<AtomicBool>;

/// Returns `true` when the supplied token is present and set — i.e. the engine
/// loop should stop before starting the next run.
pub fn is_cancelled(cancel: &Option<CancelToken>) -> bool {
    cancel
        .as_ref()
        .is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
}

/// Common interface for all simulation engines.
///
/// Implementors must be `Send + Sync` so they can be boxed and dispatched
/// inside `tokio::spawn`.
pub trait SimulationEngine: Send + Sync {
    /// Convenience entry point that runs without progress reporting.
    /// Existing callers (tests, batch scripts) keep working unchanged.
    fn run(&self, model: &ProcessModel, input: &SimulationInput, n_runs: usize) -> SimulationOutput {
        self.run_with_progress(model, input, n_runs, None, None)
    }

    /// Run the Monte Carlo simulation, optionally reporting progress via the
    /// supplied callback. Implementors decide how often the callback fires,
    /// but must invoke it at least once after the final run completes so the
    /// consumer can move the UI to 100%.
    ///
    /// `cancel` is an optional cooperative-cancellation flag. When present and
    /// set, the engine stops before starting the next run, then returns the
    /// aggregate over the runs completed so far with `was_cancelled = true` on
    /// the output. `None` means the run cannot be cancelled (tests, batch).
    fn run_with_progress(
        &self,
        model: &ProcessModel,
        input: &SimulationInput,
        n_runs: usize,
        progress: Option<ProgressCallback>,
        cancel: Option<CancelToken>,
    ) -> SimulationOutput;

    /// Returns the engine variant for logging and compare-mode metadata.
    /// Reserved for compare-mode dispatch (v2); currently unused in hot paths.
    #[allow(dead_code)]
    fn kind(&self) -> SimulationEngineKind;
}
