import { describe, it, expect, beforeEach } from 'vitest';
import {
  fmtDuration,
  computeProgressState,
  updateRunProgressUI,
  clearRunProgressUI,
  showIndeterminateProgressUI,
} from '../run-progress.js';

// ── fmtDuration ─────────────────────────────────────────
describe('fmtDuration', () => {
  it('formats sub-minute durations in seconds', () => {
    expect(fmtDuration(0)).toBe('0s');
    expect(fmtDuration(500)).toBe('1s');
    expect(fmtDuration(45_000)).toBe('45s');
    expect(fmtDuration(59_400)).toBe('59s');
  });

  it('formats sub-hour durations in minutes and seconds', () => {
    expect(fmtDuration(60_000)).toBe('1m');
    expect(fmtDuration(72_000)).toBe('1m 12s');
    expect(fmtDuration(599_999)).toBe('10m');
    expect(fmtDuration(3_540_000)).toBe('59m');
  });

  it('formats multi-hour durations in hours and minutes', () => {
    expect(fmtDuration(3_600_000)).toBe('1h');
    expect(fmtDuration(3_660_000)).toBe('1h 1m');
    expect(fmtDuration(7_350_000)).toBe('2h 2m');
  });

  it('handles invalid input defensively', () => {
    expect(fmtDuration(NaN)).toBe('0s');
    expect(fmtDuration(-1)).toBe('0s');
    expect(fmtDuration(Infinity)).toBe('0s');
  });
});

// ── computeProgressState ─────────────────────────────────
describe('computeProgressState', () => {
  const T0 = 1000;

  it('parses well-formed payloads', () => {
    const s = computeProgressState('5/10', T0, T0 + 2000);
    expect(s).toMatchObject({ done: 5, total: 10, elapsed_ms: 2000 });
  });

  it('suppresses ETA before 3 runs complete', () => {
    expect(computeProgressState('1/10', T0, T0 + 5000).eta_ms).toBeNull();
    expect(computeProgressState('2/10', T0, T0 + 5000).eta_ms).toBeNull();
  });

  it('computes ETA from run 3 onward', () => {
    // 3 done in 6s → 2s/run avg → 7 remaining → 14s eta
    const s = computeProgressState('3/10', T0, T0 + 6000);
    expect(s.eta_ms).toBeCloseTo(14_000, -1);
  });

  it('ETA becomes null on the final run', () => {
    // done == total → nothing remaining
    expect(computeProgressState('10/10', T0, T0 + 30_000).eta_ms).toBeNull();
  });

  it('returns null for malformed payloads', () => {
    expect(computeProgressState('garbage', T0, T0 + 1)).toBeNull();
    expect(computeProgressState('', T0, T0 + 1)).toBeNull();
    expect(computeProgressState(null, T0, T0 + 1)).toBeNull();
    expect(computeProgressState('5/', T0, T0 + 1)).toBeNull();
    expect(computeProgressState('5/0', T0, T0 + 1)).toBeNull();
  });

  it('clamps negative elapsed to zero (defensive against clock skew)', () => {
    const s = computeProgressState('1/10', T0, T0 - 500);
    expect(s.elapsed_ms).toBe(0);
  });
});

// ── updateRunProgressUI / clearRunProgressUI ─────────────
describe('updateRunProgressUI', () => {
  beforeEach(() => {
    document.body.innerHTML =
      '<div class="actions"><span id="actions-hint">idle</span></div>';
  });

  it('writes counter+elapsed text to actions-hint when ETA is not yet visible', () => {
    updateRunProgressUI('2/10', 0, { now: 4000 });
    expect(document.getElementById('actions-hint').textContent).toBe('Run 2/10 • 4s');
  });

  it('writes counter+elapsed+ETA once 3 runs have completed', () => {
    updateRunProgressUI('3/10', 0, { now: 6000 });
    expect(document.getElementById('actions-hint').textContent).toBe(
      'Run 3/10 • 6s • ETA ~14s',
    );
  });

  it('injects the progress bar on first call and reuses it after', () => {
    updateRunProgressUI('1/10', 0, { now: 1000 });
    const first = document.getElementById('sim-progress-bar');
    expect(first).not.toBeNull();
    updateRunProgressUI('5/10', 0, { now: 5000 });
    const second = document.getElementById('sim-progress-bar');
    expect(second).toBe(first); // same element, not re-injected
  });

  it('sets the fill width proportional to done/total', () => {
    updateRunProgressUI('3/10', 0, { now: 3000 });
    const fill = document.querySelector('.sim-progress-bar__fill');
    expect(fill.style.width).toBe('30%');
    updateRunProgressUI('9/10', 0, { now: 9000 });
    expect(fill.style.width).toBe('90%');
  });

  it('is a no-op on malformed payload', () => {
    const before = document.body.innerHTML;
    const result = updateRunProgressUI('not-a-payload', 0, { now: 1000 });
    expect(result).toBeNull();
    expect(document.body.innerHTML).toBe(before);
  });
});

describe('showIndeterminateProgressUI', () => {
  beforeEach(() => {
    document.body.innerHTML =
      '<div class="actions"><span id="actions-hint">idle</span></div>';
  });

  it('injects a bar carrying the indeterminate class', () => {
    const bar = showIndeterminateProgressUI();
    expect(bar).not.toBeNull();
    expect(bar.classList.contains('sim-progress-bar--indeterminate')).toBe(true);
  });

  it('reuses the same element on repeated heartbeats', () => {
    const first = showIndeterminateProgressUI();
    const second = showIndeterminateProgressUI();
    expect(second).toBe(first);
  });

  it('a determinate run_progress update strips the indeterminate class', () => {
    showIndeterminateProgressUI();
    updateRunProgressUI('3/10', 0, { now: 3000 });
    const bar = document.getElementById('sim-progress-bar');
    expect(bar.classList.contains('sim-progress-bar--indeterminate')).toBe(false);
    expect(document.querySelector('.sim-progress-bar__fill').style.width).toBe('30%');
  });

  it('returns null when the actions-hint anchor is absent', () => {
    document.body.innerHTML = '';
    expect(showIndeterminateProgressUI()).toBeNull();
  });
});

describe('clearRunProgressUI', () => {
  beforeEach(() => {
    document.body.innerHTML =
      '<div class="actions"><span id="actions-hint">idle</span></div>';
  });

  it('removes the injected bar element', () => {
    updateRunProgressUI('1/10', 0, { now: 1000 });
    expect(document.getElementById('sim-progress-bar')).not.toBeNull();
    clearRunProgressUI();
    expect(document.getElementById('sim-progress-bar')).toBeNull();
  });

  it('is safe to call when no bar exists', () => {
    expect(() => clearRunProgressUI()).not.toThrow();
  });
});
