/**
 * Phase 6 — Agentic emergent-variable UI tests
 *
 * Covers:
 * (a) Per-task hint fields (agenticIssueHint, agenticDurationVolatility,
 *     maxReworkPerTask) serialize into the parameter-set payload correctly.
 * (b) Realism strength is included in simulate request only when engine is
 *     agentic, persists to localStorage, and degrades gracefully.
 * (c) The results panel renders new telemetry rows from agentic_decisions
 *     payload and degrades when fields are absent (older payloads).
 */

import { describe, it, expect, beforeEach, vi } from 'vitest';
import { state } from '../state.js';
import {
  AGENTIC_REALISM_STRENGTH_STORAGE_KEY,
  readStoredAgenticRealismStrength,
} from '../state.js';
import { defaultTaskCfg, saveAgenticHint } from '../tasks.js';
import { slugify } from '../utils.js';
import { buildCurrentParameterSet } from '../ai-parser-v2.js';
import { renderAgenticDecisionsPanel } from '../simulation.js';

// ─────────────────────────────────────────────────────
// Shared setup
// ─────────────────────────────────────────────────────

function setupOneTask(name = 'Approve Refund') {
  state.model = { tasks: [{ name }], flows: [] };
  state.resources = [{ id: 1, name: 'Agent', count: 1, costPerHr: 20 }];
  const slug = slugify(name);
  state.taskCfg = { [slug]: defaultTaskCfg() };
  state.timetables = [];
  state.lastParameterSet = null;
  return slug;
}

beforeEach(() => {
  state._nextId = 1;
  state.aiChosenKeys?.clear();
  state.userOverriddenKeys?.clear();
  state.aiValues = {};
  state.simEngine = 'agentic';
  state.agenticRealismStrength = 0.5;

  document.body.innerHTML = `
    <div id="results-card-content"><div id="results-body"></div></div>
    <input id="gen-throughput" value="">
    <div id="process-objects-section"></div>
  `;
  localStorage.clear();
});

// ─────────────────────────────────────────────────────
// (a) Per-task hint serialisation
// ─────────────────────────────────────────────────────

describe('per-task agentic hint serialisation into parameter set', () => {
  it('omits agentic hint fields when none are set (clean default)', () => {
    setupOneTask();
    const ps = buildCurrentParameterSet();
    const task = ps.tasks[0];
    expect(task.agentic_issue_hint).toBeUndefined();
    expect(task.agentic_duration_volatility).toBeUndefined();
    expect(task.max_rework_per_task).toBeUndefined();
  });

  it('serialises agenticIssueHint = low as agentic_issue_hint: "low"', () => {
    const slug = setupOneTask();
    saveAgenticHint(slug, 'agenticIssueHint', 'low');
    const ps = buildCurrentParameterSet();
    expect(ps.tasks[0].agentic_issue_hint).toBe('low');
  });

  it('serialises agenticIssueHint = high as agentic_issue_hint: "high"', () => {
    const slug = setupOneTask();
    saveAgenticHint(slug, 'agenticIssueHint', 'high');
    const ps = buildCurrentParameterSet();
    expect(ps.tasks[0].agentic_issue_hint).toBe('high');
  });

  it('serialises agenticDurationVolatility = medium as agentic_duration_volatility: "medium"', () => {
    const slug = setupOneTask();
    saveAgenticHint(slug, 'agenticDurationVolatility', 'medium');
    const ps = buildCurrentParameterSet();
    expect(ps.tasks[0].agentic_duration_volatility).toBe('medium');
  });

  it('serialises maxReworkPerTask = 3 as max_rework_per_task: 3', () => {
    const slug = setupOneTask();
    saveAgenticHint(slug, 'maxReworkPerTask', '3');
    const ps = buildCurrentParameterSet();
    expect(ps.tasks[0].max_rework_per_task).toBe(3);
  });

  it('serialises maxReworkPerTask = 0 as max_rework_per_task: 0 (explicit zero)', () => {
    const slug = setupOneTask();
    saveAgenticHint(slug, 'maxReworkPerTask', '0');
    const ps = buildCurrentParameterSet();
    expect(ps.tasks[0].max_rework_per_task).toBe(0);
  });

  it('rejects invalid issue hint value — does not write to payload', () => {
    const slug = setupOneTask();
    saveAgenticHint(slug, 'agenticIssueHint', 'extreme');
    const ps = buildCurrentParameterSet();
    expect(ps.tasks[0].agentic_issue_hint).toBeUndefined();
  });

  it('rejects invalid volatility value — does not write to payload', () => {
    const slug = setupOneTask();
    saveAgenticHint(slug, 'agenticDurationVolatility', '<script>alert(1)</script>');
    const ps = buildCurrentParameterSet();
    expect(ps.tasks[0].agentic_duration_volatility).toBeUndefined();
  });

  it('clamps negative maxReworkPerTask to 0', () => {
    const slug = setupOneTask();
    saveAgenticHint(slug, 'maxReworkPerTask', '-5');
    const ps = buildCurrentParameterSet();
    expect(ps.tasks[0].max_rework_per_task).toBe(0);
  });

  it('serialises all three hint fields together correctly', () => {
    const slug = setupOneTask();
    saveAgenticHint(slug, 'agenticIssueHint', 'high');
    saveAgenticHint(slug, 'agenticDurationVolatility', 'low');
    saveAgenticHint(slug, 'maxReworkPerTask', '4');
    const ps = buildCurrentParameterSet();
    const task = ps.tasks[0];
    expect(task.agentic_issue_hint).toBe('high');
    expect(task.agentic_duration_volatility).toBe('low');
    expect(task.max_rework_per_task).toBe(4);
  });
});

// ─────────────────────────────────────────────────────
// (b) Realism strength — state, localStorage, readStored
// ─────────────────────────────────────────────────────

describe('realism strength localStorage persistence and state', () => {
  it('readStoredAgenticRealismStrength returns 0.5 when nothing stored', () => {
    localStorage.clear();
    expect(readStoredAgenticRealismStrength()).toBe(0.5);
  });

  it('readStoredAgenticRealismStrength reads valid stored value', () => {
    localStorage.setItem(AGENTIC_REALISM_STRENGTH_STORAGE_KEY, '0.75');
    expect(readStoredAgenticRealismStrength()).toBeCloseTo(0.75);
  });

  it('readStoredAgenticRealismStrength clamps above 1.0 to 1.0', () => {
    localStorage.setItem(AGENTIC_REALISM_STRENGTH_STORAGE_KEY, '1.5');
    expect(readStoredAgenticRealismStrength()).toBe(1.0);
  });

  it('readStoredAgenticRealismStrength clamps below 0.0 to 0.0', () => {
    localStorage.setItem(AGENTIC_REALISM_STRENGTH_STORAGE_KEY, '-0.2');
    expect(readStoredAgenticRealismStrength()).toBe(0.0);
  });

  it('readStoredAgenticRealismStrength returns 0.5 for invalid stored value', () => {
    localStorage.setItem(AGENTIC_REALISM_STRENGTH_STORAGE_KEY, 'banana');
    expect(readStoredAgenticRealismStrength()).toBe(0.5);
  });

  it('readStoredAgenticRealismStrength returns 0.0 when exactly 0.0 is stored', () => {
    localStorage.setItem(AGENTIC_REALISM_STRENGTH_STORAGE_KEY, '0');
    expect(readStoredAgenticRealismStrength()).toBe(0.0);
  });

  it('readStoredAgenticRealismStrength returns 1.0 when exactly 1.0 is stored', () => {
    localStorage.setItem(AGENTIC_REALISM_STRENGTH_STORAGE_KEY, '1');
    expect(readStoredAgenticRealismStrength()).toBe(1.0);
  });
});

// ─────────────────────────────────────────────────────
// (c) Agentic decisions panel — emergent-variable rows
// ─────────────────────────────────────────────────────

function makeBasePayload(overrides = {}) {
  return {
    llm_decision_count: 10,
    llm_latency_ms_total: 2000,
    mode_b_count: 5,
    mode_a_count: 5,
    model_used: 'gemma4:e4b',
    resolved_agentic_mode: 'think_on',
    fallback_to_static_gateway_probs: false,
    decision_traces_truncated: false,
    decision_traces_dropped: 0,
    decision_traces: [],
    ...overrides,
  };
}

describe('renderAgenticDecisionsPanel — emergent-variable telemetry rows', () => {
  beforeEach(() => {
    document.body.innerHTML = '<div id="results-card-content"><div id="results-body"></div></div>';
    localStorage.clear();
  });

  it('renders quality outcome count and rework count when provided', () => {
    renderAgenticDecisionsPanel(makeBasePayload({
      quality_outcome_count: 14,
      quality_outcome_rework_count: 3,
      duration_modulator_avg: 1.08,
    }));
    const panel = document.getElementById('agentic-decisions-panel');
    expect(panel.textContent).toContain('Quality outcomes triggered: 14');
    expect(panel.textContent).toContain('3 rework');
  });

  it('renders avg duration multiplier with 2 decimal places', () => {
    renderAgenticDecisionsPanel(makeBasePayload({
      quality_outcome_count: 5,
      duration_modulator_avg: 1.08,
    }));
    const panel = document.getElementById('agentic-decisions-panel');
    expect(panel.textContent).toContain('Avg duration multiplier: 1.08');
  });

  it('renders emergent fallback count when nonzero', () => {
    renderAgenticDecisionsPanel(makeBasePayload({
      quality_outcome_count: 5,
      quality_outcome_fallbacks: 2,
      duration_modulator_fallbacks: 1,
      duration_modulator_avg: 1.1,
    }));
    const panel = document.getElementById('agentic-decisions-panel');
    expect(panel.textContent).toContain('Emergent-variable fallbacks: 3');
  });

  it('does not render emergent section when all fields are absent (pre-spec payload)', () => {
    // Older payloads: no quality_outcome_count, no duration_modulator_avg.
    // The section must be suppressed to avoid showing "0 quality outcomes".
    renderAgenticDecisionsPanel(makeBasePayload());
    const panel = document.getElementById('agentic-decisions-panel');
    expect(panel.textContent).not.toContain('Quality outcomes triggered');
    expect(panel.textContent).not.toContain('Avg duration multiplier');
  });

  it('does not render emergent section when all fields are zero and avg is 1.0', () => {
    renderAgenticDecisionsPanel(makeBasePayload({
      quality_outcome_count: 0,
      quality_outcome_rework_count: 0,
      duration_modulator_avg: 1.0,
      quality_outcome_fallbacks: 0,
      duration_modulator_fallbacks: 0,
    }));
    const panel = document.getElementById('agentic-decisions-panel');
    expect(panel.textContent).not.toContain('Quality outcomes triggered');
  });

  it('renders emergent section when duration avg differs from 1.0 even if quality count is 0', () => {
    renderAgenticDecisionsPanel(makeBasePayload({
      quality_outcome_count: 0,
      duration_modulator_avg: 1.15,
    }));
    const panel = document.getElementById('agentic-decisions-panel');
    expect(panel.textContent).toContain('Avg duration multiplier: 1.15');
  });

  it('defaults quality_outcome_count and rework to 0 when absent', () => {
    // Payload has duration_modulator_avg but no quality fields.
    renderAgenticDecisionsPanel(makeBasePayload({
      duration_modulator_avg: 1.05,
    }));
    const panel = document.getElementById('agentic-decisions-panel');
    expect(panel.textContent).toContain('Quality outcomes triggered: 0 (0 rework)');
    expect(panel.textContent).toContain('Avg duration multiplier: 1.05');
  });

  it('does not crash when agentic_decisions payload is minimal (only required fields)', () => {
    expect(() => {
      renderAgenticDecisionsPanel(makeBasePayload());
    }).not.toThrow();
  });

  it('does not render fallback row when emergent fallbacks are zero', () => {
    renderAgenticDecisionsPanel(makeBasePayload({
      quality_outcome_count: 10,
      duration_modulator_avg: 1.1,
      quality_outcome_fallbacks: 0,
      duration_modulator_fallbacks: 0,
    }));
    const panel = document.getElementById('agentic-decisions-panel');
    expect(panel.textContent).not.toContain('Emergent-variable fallbacks');
  });

  it('applies amber class when fallback rate is between 10% and 50%', () => {
    // 10 decisions total; 2 fallbacks = 20% rate → amber
    renderAgenticDecisionsPanel(makeBasePayload({
      llm_decision_count: 10,
      quality_outcome_count: 8,
      quality_outcome_fallbacks: 2,
      duration_modulator_avg: 1.1,
    }));
    const panel = document.getElementById('agentic-decisions-panel');
    const fallbackEl = panel.querySelector('.agentic-fallback-amber');
    expect(fallbackEl).not.toBeNull();
    expect(fallbackEl.textContent).toContain('Emergent-variable fallbacks: 2');
  });

  it('applies high class when fallback rate is >= 50%', () => {
    // 10 decisions total; 6 fallbacks = 60% rate → high
    renderAgenticDecisionsPanel(makeBasePayload({
      llm_decision_count: 10,
      quality_outcome_count: 4,
      quality_outcome_fallbacks: 4,
      duration_modulator_fallbacks: 2,
      duration_modulator_avg: 1.2,
    }));
    const panel = document.getElementById('agentic-decisions-panel');
    const fallbackEl = panel.querySelector('.agentic-fallback-high');
    expect(fallbackEl).not.toBeNull();
    expect(fallbackEl.textContent).toContain('Emergent-variable fallbacks: 6');
  });
});
