// Frontend helpers for the Monte Carlo simulation progress indicator.
//
// The backend emits `run_progress` SSE events with payload "done/total" on a
// throttled cadence (~100 events per simulation regardless of total run
// count). This module turns each event into a counter + fill bar + elapsed +
// ETA update on the active actions-hint area.
//
// All functions are pure (or DOM-update-only) so they unit-test cleanly under
// vitest+jsdom.

/// Format a millisecond duration as a compact human string.
/// < 60s → "Xs", < 60min → "Xm Ys" (omit Ys when 0), else → "Xh Ym".
export function fmtDuration(ms) {
  if (!Number.isFinite(ms) || ms < 0) return '0s';
  const totalSec = Math.round(ms / 1000);
  if (totalSec < 60) return `${totalSec}s`;
  const totalMin = Math.floor(totalSec / 60);
  const secRem = totalSec % 60;
  if (totalMin < 60) {
    return secRem ? `${totalMin}m ${secRem}s` : `${totalMin}m`;
  }
  const hours = Math.floor(totalMin / 60);
  const minRem = totalMin % 60;
  return minRem ? `${hours}h ${minRem}m` : `${hours}h`;
}

/// Parse a "done/total" SSE payload and compute derived state. Returns null
/// when the payload is malformed so callers can no-op without throwing.
/// ETA is suppressed until 3 runs have completed — under the agentic engine
/// per-run latency is highly variable and an ETA from 1-2 samples misleads
/// more than it helps.
export function computeProgressState(dataStr, tStart, now) {
  const match = /^(\d+)\/(\d+)$/.exec((dataStr || '').trim());
  if (!match) return null;
  const done = Number.parseInt(match[1], 10);
  const total = Number.parseInt(match[2], 10);
  if (!Number.isFinite(done) || !Number.isFinite(total) || total <= 0) return null;
  const elapsed_ms = Math.max(0, now - tStart);
  const eta_ms = (done >= 3 && done < total)
    ? (elapsed_ms / done) * (total - done)
    : null;
  return { done, total, elapsed_ms, eta_ms };
}

/// Inject the `#sim-progress-bar` element (idempotent) and return it, or null
/// when the `actions-hint` anchor isn't in the DOM yet. Shared by the
/// determinate (`updateRunProgressUI`) and indeterminate
/// (`showIndeterminateProgressUI`) code paths so both reuse the same element.
function ensureProgressBar(doc) {
  let bar = doc.getElementById('sim-progress-bar');
  if (bar) return bar;
  const hint = doc.getElementById('actions-hint');
  if (!hint?.parentNode) return null;
  bar = doc.createElement('div');
  bar.id = 'sim-progress-bar';
  bar.className = 'sim-progress-bar';
  const fill = doc.createElement('div');
  fill.className = 'sim-progress-bar__fill';
  bar.appendChild(fill);
  hint.parentNode.insertBefore(bar, hint.nextSibling);
  return bar;
}

/// Show an *indeterminate* progress bar — an animated stripe with no fixed
/// fill — for the phase where we're working but can't compute a percentage
/// (a single agentic run whose total decision count is unknown up front). The
/// heartbeat drives this; once `run_progress` arrives, `updateRunProgressUI`
/// strips the indeterminate class and switches the same element to a real
/// fill. Returns the bar element, or null when the anchor isn't ready.
export function showIndeterminateProgressUI(opts = {}) {
  const doc = opts.document ?? document;
  const bar = ensureProgressBar(doc);
  if (!bar) return null;
  bar.classList.add('sim-progress-bar--indeterminate');
  // Clear any inline fill width so the CSS animation owns the fill geometry.
  const fill = bar.querySelector('.sim-progress-bar__fill');
  if (fill) fill.style.width = '';
  return bar;
}

/// Apply a run_progress payload to the DOM. Idempotent: the progress bar is
/// injected on first call and reused afterwards.
/// `opts.now` / `opts.document` are seams for testing.
export function updateRunProgressUI(dataStr, tStart, opts = {}) {
  const now = opts.now ?? performance.now();
  const doc = opts.document ?? document;
  const state = computeProgressState(dataStr, tStart, now);
  if (!state) return null;

  const hint = doc.getElementById('actions-hint');
  if (hint) {
    const parts = [`Run ${state.done}/${state.total}`, fmtDuration(state.elapsed_ms)];
    if (state.eta_ms !== null) parts.push(`ETA ~${fmtDuration(state.eta_ms)}`);
    hint.textContent = parts.join(' • ');
  }

  const bar = ensureProgressBar(doc);
  if (bar) {
    // A determinate update supersedes any indeterminate animation.
    bar.classList.remove('sim-progress-bar--indeterminate');
    const pct = Math.min(100, (state.done / state.total) * 100);
    const fill = bar.querySelector('.sim-progress-bar__fill');
    if (fill) fill.style.width = `${pct}%`;
  }
  return state;
}

/// Remove the injected progress bar element. Safe to call when no bar exists.
export function clearRunProgressUI(opts = {}) {
  const doc = opts.document ?? document;
  const bar = doc.getElementById('sim-progress-bar');
  if (bar) bar.remove();
}
