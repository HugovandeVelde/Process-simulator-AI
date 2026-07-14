import { describe, it, expect, beforeEach } from 'vitest';
import { renderAgenticDecisionsPanel } from '../simulation.js';

const BASE_DOM = '<div id="results-card-content"><div id="results-body"></div></div>';

function makePayload(overrides = {}) {
  return {
    llm_decision_count: 3,
    llm_latency_ms_total: 1234,
    mode_b_count: 3,
    mode_a_count: 0,
    model_used: 'gemma4:e4b',
    resolved_agentic_mode: 'think_on',
    fallback_to_static_gateway_probs: false,
    decision_traces_truncated: false,
    decision_traces_dropped: 0,
    decision_traces: [
      { kind_label: 'gateway_route', kind_target: 'G1', model_used: 'gemma4:e4b', mode: 'think_on', latency_ms: 400, decision: 'Yes', reason: 'good', state_snapshot: {}, fallback_used: false, fallback_reason: null },
      { kind_label: 'gateway_route', kind_target: 'G2', model_used: 'gemma4:e4b', mode: 'think_on', latency_ms: 500, decision: 'No', reason: 'bad', state_snapshot: {}, fallback_used: true, fallback_reason: 'llm_unavailable' },
      { kind_label: 'gateway_route', kind_target: 'G3', model_used: 'gemma4:e4b', mode: 'think_on', latency_ms: 334, decision: 'Yes', reason: 'ok', state_snapshot: {}, fallback_used: false, fallback_reason: null },
    ],
    ...overrides,
  };
}

describe('agentic decisions panel', () => {
  beforeEach(() => {
    document.body.innerHTML = BASE_DOM;
    localStorage.clear();
  });

  it('renders header with totals and one row per trace', () => {
    renderAgenticDecisionsPanel(makePayload());
    const panel = document.getElementById('agentic-decisions-panel');
    expect(panel).not.toBeNull();
    expect(panel.textContent).toContain('3 calls');
    expect(panel.textContent).toContain('1234 ms');
    expect(panel.textContent).toContain('gemma4:e4b');
    expect(panel.querySelectorAll('tbody tr').length).toBe(3);
  });

  it('shows truncation notice when decision_traces_truncated', () => {
    const traces = Array.from({ length: 5 }, (_, i) => ({
      kind_label: 'gateway_route', kind_target: `G${i}`, model_used: 'gemma4:e4b',
      mode: 'think_on', latency_ms: 100, decision: 'Yes', reason: 'x', state_snapshot: {},
      fallback_used: false, fallback_reason: null,
    }));
    const payload = makePayload({
      llm_decision_count: 200,
      llm_latency_ms_total: 30000,
      mode_b_count: 200,
      decision_traces_truncated: true,
      decision_traces_dropped: 195,
      decision_traces: traces,
    });
    renderAgenticDecisionsPanel(payload);
    const panel = document.getElementById('agentic-decisions-panel');
    expect(panel.textContent).toContain('showing first 5 of 200');
    expect(panel.textContent).toMatch(/PS_AGENTIC_TRACE_LIMIT/);
  });

  it('is collapsed by default; clicking the header expands it (state not persisted)', () => {
    renderAgenticDecisionsPanel(makePayload());
    const panel = document.getElementById('agentic-decisions-panel');
    const tableWrap = panel.querySelector('.agentic-table-wrap');
    expect(tableWrap.style.display).toBe('none');

    panel.querySelector('header').click();
    expect(tableWrap.style.display).not.toBe('none');
    // Open state is intentionally NOT persisted — the diagnostic table must
    // never re-open itself on the next render.
    expect(localStorage.getItem('ps_agenticTraceExpanded')).toBeNull();
  });

  it('stays collapsed on re-render even after a prior expand', () => {
    renderAgenticDecisionsPanel(makePayload());
    let panel = document.getElementById('agentic-decisions-panel');
    panel.querySelector('header').click();
    expect(panel.querySelector('.agentic-table-wrap').style.display).not.toBe('none');

    // Simulate the next simulation run re-rendering the panel.
    renderAgenticDecisionsPanel(makePayload());
    panel = document.getElementById('agentic-decisions-panel');
    expect(panel.querySelector('.agentic-table-wrap').style.display).toBe('none');
  });

  it('removes a prior panel before rendering a new one', () => {
    renderAgenticDecisionsPanel(makePayload());
    renderAgenticDecisionsPanel(makePayload());
    expect(document.querySelectorAll('#agentic-decisions-panel').length).toBe(1);
  });

  it('header shows mode indicator from resolved_agentic_mode', () => {
    const payload = makePayload({
      llm_decision_count: 1,
      llm_latency_ms_total: 100,
      mode_b_count: 1,
      mode_a_count: 0,
      model_used: 'gemma4:e4b',
      resolved_agentic_mode: 'think_off',
      fallback_to_static_gateway_probs: false,
      decision_traces_truncated: false,
      decision_traces_dropped: 0,
      decision_traces: [{
        kind_label: 'gateway_route', kind_target: 'G1', model_used: 'gemma4:e4b',
        mode: 'think_off', latency_ms: 100, decision: 'Yes', reason: '',
        state_snapshot: {}, fallback_used: false, fallback_reason: null,
      }],
    });
    renderAgenticDecisionsPanel(payload);
    const panel = document.getElementById('agentic-decisions-panel');
    expect(panel.textContent).toContain('snap');
  });

  it('omits cache segment when cache_hit_count and cache_miss_count are both 0', () => {
    const payload = makePayload({
      cache_hit_count: 0,
      cache_miss_count: 0,
      cache_total_latency_saved_ms: 0,
    });
    renderAgenticDecisionsPanel(payload);
    const panel = document.getElementById('agentic-decisions-panel');
    expect(panel.textContent).not.toContain('cache:');
  });

  it('omits cache segment when cache fields are absent entirely (Phase 1 / 2A payloads)', () => {
    // No cache_hit_count, no cache_miss_count, no cache_total_latency_saved_ms.
    // Phase 1/2A backwards-compat — the panel must render identically.
    renderAgenticDecisionsPanel(makePayload());
    const panel = document.getElementById('agentic-decisions-panel');
    expect(panel.textContent).not.toContain('cache:');
  });

  it('shows cache hit rate and saved seconds when cache wrapper was active', () => {
    // 6 hits + 4 misses = 60% hit rate; 12000 ms = 12.0s saved.
    const payload = makePayload({
      cache_hit_count: 6,
      cache_miss_count: 4,
      cache_total_latency_saved_ms: 12000,
    });
    renderAgenticDecisionsPanel(payload);
    const panel = document.getElementById('agentic-decisions-panel');
    expect(panel.textContent).toContain('cache: 60% hits');
    expect(panel.textContent).toContain('saved 12.0s');
  });

  it('shows cache saved time in ms when below 1 second', () => {
    const payload = makePayload({
      cache_hit_count: 1,
      cache_miss_count: 3,
      cache_total_latency_saved_ms: 780,
    });
    renderAgenticDecisionsPanel(payload);
    const panel = document.getElementById('agentic-decisions-panel');
    expect(panel.textContent).toContain('cache: 25% hits');
    expect(panel.textContent).toContain('saved 780 ms');
  });

  it('renders Kind column with Gateway/Assign labels for mixed-kind traces', () => {
    const payload = makePayload({
      llm_decision_count: 2,
      decision_traces: [
        {
          kind_label: 'gateway_route', kind_target: 'G1', model_used: 'gemma4:e4b',
          mode: 'think_on', latency_ms: 400, decision: 'Yes', reason: 'good',
          state_snapshot: {}, fallback_used: false, fallback_reason: null,
        },
        {
          kind_label: 'task_assignment', kind_target: 'T1', model_used: 'gemma4:e4b',
          mode: 'think_off', latency_ms: 280, decision: 'Alice', reason: 'lightest queue',
          state_snapshot: {}, fallback_used: false, fallback_reason: null,
        },
      ],
    });
    renderAgenticDecisionsPanel(payload);
    const panel = document.getElementById('agentic-decisions-panel');
    // Header includes the new Kind column
    const headers = Array.from(panel.querySelectorAll('thead th')).map(th => th.textContent);
    expect(headers).toEqual(['Kind', 'Target', 'Decision', 'Latency (ms)', 'Fallback', 'Reason']);
    // Two rows — one Gateway, one Assign
    const rows = Array.from(panel.querySelectorAll('tbody tr'));
    expect(rows).toHaveLength(2);
    // First column ("Kind") of each row carries the short label
    expect(rows[0].querySelector('td').textContent).toBe('Gateway');
    expect(rows[1].querySelector('td').textContent).toBe('Assign');
  });

  it('renders unknown kind_label as raw string fallback', () => {
    // Defensive — if a future kind shows up in saved sessions, render it raw rather than blank.
    const payload = makePayload({
      decision_traces: [
        {
          kind_label: 'something_new', kind_target: 'X', model_used: 'm',
          mode: 'think_on', latency_ms: 100, decision: 'A', reason: '',
          state_snapshot: {}, fallback_used: false, fallback_reason: null,
        },
      ],
    });
    renderAgenticDecisionsPanel(payload);
    const row = document.querySelector('#agentic-decisions-panel tbody tr');
    expect(row.querySelector('td').textContent).toBe('something_new');
  });

  it('renders empty kind cell when kind_label is missing entirely', () => {
    // Pre-Phase-1 payloads or hand-crafted traces with no kind_label.
    const payload = makePayload({
      decision_traces: [
        {
          kind_target: 'X', model_used: 'm', mode: 'think_on', latency_ms: 100,
          decision: 'A', reason: '', state_snapshot: {},
          fallback_used: false, fallback_reason: null,
        },
      ],
    });
    renderAgenticDecisionsPanel(payload);
    const row = document.querySelector('#agentic-decisions-panel tbody tr');
    expect(row.querySelector('td').textContent).toBe('');
  });

  it('renders all 5 kind labels in the table', () => {
    const payload = makePayload({
      decision_traces: [
        { kind_label: 'gateway_route', kind_target: 'G1', model_used: 'm', mode: 'think_on',
          latency_ms: 100, decision: 'Yes', reason: '', state_snapshot: {},
          fallback_used: false, fallback_reason: null },
        { kind_label: 'task_assignment', kind_target: 'T1', model_used: 'm', mode: 'think_off',
          latency_ms: 200, decision: 'Alice', reason: '', state_snapshot: {},
          fallback_used: false, fallback_reason: null },
        { kind_label: 'task_refusal', kind_target: 'T2', model_used: 'm', mode: 'think_off',
          latency_ms: 150, decision: 'refused', reason: 'queue too high', state_snapshot: {},
          fallback_used: false, fallback_reason: null },
        { kind_label: 'pace_decision', kind_target: 'Bob', model_used: 'm', mode: 'think_off',
          latency_ms: 180, decision: 'slow_down', reason: 'fatigued', state_snapshot: {},
          fallback_used: false, fallback_reason: null },
        { kind_label: 'trace_narration', kind_target: 'run_summary', model_used: 'm', mode: 'think_off',
          latency_ms: 500, decision: 'The simulation completed...', reason: '', state_snapshot: {},
          fallback_used: false, fallback_reason: null },
      ],
    });
    renderAgenticDecisionsPanel(payload);
    const rows = Array.from(document.querySelectorAll('#agentic-decisions-panel tbody tr'));
    const firstCells = rows.map(tr => tr.querySelector('td').textContent);
    expect(firstCells).toEqual(['Gateway', 'Assign', 'Refuse', 'Pace', 'Narrate']);
  });
});
