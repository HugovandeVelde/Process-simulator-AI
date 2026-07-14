import { describe, it, expect, beforeEach, vi } from 'vitest';
import { state } from '../state.js';
import { slugify } from '../utils.js';
import { stopSimulation } from '../simulation.js';

// We need to set up DOM before importing simulation.js since it uses requestOverviewRender
beforeEach(() => {
  state.model = null;
  state.taskCfg = {};
  state.resources = [];
  state.timetables = [];
  state.lastResultsText = '';
  state.aiChosenKeys.clear();
  state.userOverriddenKeys.clear();
  state.aiValues = {};
  state.currentModel = 'test-model';

  document.body.innerHTML = `
    <div id="overview-card" class="hidden"><div id="overview-body"></div></div>
    <input id="gen-throughput" value="5">
    <input id="gen-runs" value="10">
    <table><tbody id="res-tbody"></tbody></table>
    <div id="resources-body"></div>
    <button id="res-toggle-btn"></button>
    <span id="resources-summary"></span>
    <div id="process-objects-section" class="task-list"></div>
    <button id="ai-btn">AI</button>
    <button id="sim-btn">Sim</button>
    <div id="actions-hint"></div>
    <pre id="reasoning-pre"></pre>
    <div id="reasoning-diagnostics" class="hidden"></div>
    <div id="reasoning-card" class="hidden"></div>
    <div id="generator-status" class="agent-status-chip is-idle"><span id="generator-status-value">Idle</span></div>
    <div id="validator-status" class="agent-status-chip is-idle"><span id="validator-status-value">Idle</span></div>
    <span id="ai-dot" style="display:none"></span>
    <span id="sim-dot" style="display:none"></span>
    <div id="results-card" class="hidden"><div id="results-body"></div></div>
    <div id="results-actions" class="hidden"></div>
    <div id="toast" class="hidden"></div>
  `;

  vi.restoreAllMocks();
});

// Import after DOM setup
const { saveThroughput, copyResults, doSimulate, doAiDecide, exportRuns, consumeAgentStatus, consumeAgentOutput, prepareReasoningUi, resetSimulationPanel, streamSSEv2, renderValidationGaps, buildPhaseBHeadlineText, renderPhaseBHeadline, injectPhaseBHeadlineIfPending } = await import('../simulation.js');

function seedSimModel(taskName = 'Step 1') {
  state.model = { title: 'Test Process', tasks: [{ name: taskName }] };
  state.taskCfg = {
    [slugify(taskName)]: {
      resource: '(none)', dist: 'Fixed', mean: 10, timeUnit: 'Minutes',
      costDist: 'Fixed', costMean: 0, costStddev: 0, costMin: 0, costMax: 0, costMode: 0,
      deps: [], branchDeps: [], conditions: [], issues: [],
      limitation: { kind: 'None', label: '', value: 1, unit: '', reason: '' },
      ignoreDuration: false,
    },
  };
}

// ─── saveThroughput ──────────────────────────────────
describe('saveThroughput', () => {
  it('does not throw', () => {
    expect(() => saveThroughput('10')).not.toThrow();
  });
});

// ─── copyResults ─────────────────────────────────────
describe('copyResults', () => {
  it('copies lastResultsText to clipboard', () => {
    state.lastResultsText = 'Test results';
    copyResults();
    expect(navigator.clipboard.writeText).toHaveBeenCalledWith('Test results');
  });
});

describe('streamSSEv2', () => {
  it('flushes TextDecoder state at end of stream', async () => {
    const bytes = new TextEncoder().encode('data: price €');
    const chunks = [bytes.slice(0, bytes.length - 1)];
    let chunkIdx = 0;
    const response = {
      body: {
        getReader: () => ({
          read: vi.fn().mockImplementation(() => {
            if (chunkIdx < chunks.length) {
              return Promise.resolve({ done: false, value: chunks[chunkIdx++] });
            }
            return Promise.resolve({ done: true });
          }),
        }),
      },
    };
    const tokens = [];

    await streamSSEv2(response, { onToken: token => tokens.push(token) });

    expect(tokens).toEqual(['price �']);
  });

  it('dispatches every named event type and final trailing token', async () => {
    const encoder = new TextEncoder();
    const chunks = [encoder.encode([
      'event: agent_output', 'data: out', '',
      'event: analysis_result', 'data: analysis', '',
      'event: params_json', 'data: params', '',
      'event: diagnostics', 'data: diag', '',
      'event: agent_status', 'data: status', '',
      'data: token', '',
      'data: trailing',
    ].join('\n'))];
    let chunkIdx = 0;
    const response = {
      body: { getReader: () => ({ read: vi.fn().mockImplementation(() => (
        chunkIdx < chunks.length
          ? Promise.resolve({ done: false, value: chunks[chunkIdx++] })
          : Promise.resolve({ done: true })
      )) }) },
    };
    const seen = { tokens: [] };

    await streamSSEv2(response, {
      onToken: value => seen.tokens.push(value),
      onAgentOutput: value => { seen.agentOutput = value; },
      onAnalysisResult: value => { seen.analysis = value; },
      onParamsJson: value => { seen.params = value; },
      onDiagnostics: value => { seen.diagnostics = value; },
      onAgentStatus: value => { seen.status = value; },
    });

    expect(seen).toMatchObject({
      agentOutput: 'out',
      analysis: 'analysis',
      params: 'params',
      diagnostics: 'diag',
      status: 'status',
    });
    expect(seen.tokens).toEqual(['token', 'trailing']);
  });
});

// ─── exportRuns ──────────────────────────────────────
describe('exportRuns', () => {
  it('shows toast when no data', async () => {
    globalThis.fetch = vi.fn().mockResolvedValue({ ok: false });
    await exportRuns();
    const toast = document.getElementById('toast');
    expect(toast.textContent).toContain('No simulation data');
  });

  it('triggers download when data available', async () => {
    const mockBlob = new Blob(['test'], { type: 'text/plain' });
    globalThis.fetch = vi.fn().mockResolvedValue({
      ok: true,
      blob: () => Promise.resolve(mockBlob),
    });

    // Mock createElement to capture download
    const mockAnchor = { href: '', download: '', click: vi.fn() };
    const origCreate = document.createElement.bind(document);
    vi.spyOn(document, 'createElement').mockImplementation((tag) => {
      if (tag === 'a') return mockAnchor;
      return origCreate(tag);
    });

    await exportRuns();
    expect(mockAnchor.click).toHaveBeenCalled();
    expect(mockAnchor.download).toBe('simulation-runs.txt');
  });
});

// ─── doSimulate ──────────────────────────────────────
describe('doSimulate', () => {
  it('returns early when no model', async () => {
    state.model = null;
    await doSimulate();
    // No fetch call should have been made
    expect(globalThis.fetch).not.toHaveBeenCalled();
  });

  it('handles stream response', async () => {
    state.model = {
      title: 'Test Process',
      tasks: [{ name: 'Step 1' }],
    };
    state.taskCfg = {
      [slugify('Step 1')]: {
        resource: '(none)', dist: 'Fixed', mean: 10, timeUnit: 'Minutes',
        costDist: 'Fixed', costMean: 0, costStddev: 0, costMin: 0, costMax: 0, costMode: 0,
        deps: [], conditions: [], issues: [],
        limitation: { kind: 'None', label: '', value: 1, unit: '', reason: '' },
        ignoreDuration: false,
      },
    };

    // Mock SSE stream
    const encoder = new TextEncoder();
    const chunks = [
      encoder.encode('data: # Results\n\n'),
      encoder.encode('data: Done\n\n'),
    ];
    let chunkIdx = 0;
    const mockReader = {
      read: vi.fn().mockImplementation(() => {
        if (chunkIdx < chunks.length) {
          return Promise.resolve({ done: false, value: chunks[chunkIdx++] });
        }
        return Promise.resolve({ done: true });
      }),
    };

    const streamResponse = {
      ok: true,
      body: { getReader: () => mockReader },
    };

    // flushCorrections may make multiple fetch calls; the simulate stream is the last one
    globalThis.fetch = vi.fn().mockImplementation((url) => {
      if (url === '/api/stream/simulate/v2') return Promise.resolve(streamResponse);
      return Promise.resolve({ ok: true, json: () => Promise.resolve({}) });
    });

    await doSimulate();

    expect(state.lastResultsText).toContain('Results');
  });

  it('includes selected engine in the simulate POST body', async () => {
    state.model = {
      title: 'Test Process',
      tasks: [{ name: 'Step 1' }],
    };
    state.taskCfg = {
      [slugify('Step 1')]: {
        resource: '(none)', dist: 'Fixed', mean: 10, timeUnit: 'Minutes',
        costDist: 'Fixed', costMean: 0, costStddev: 0, costMin: 0, costMax: 0, costMode: 0,
        deps: [], conditions: [], issues: [],
        limitation: { kind: 'None', label: '', value: 1, unit: '', reason: '' },
        ignoreDuration: false,
      },
    };
    state.simEngine = 'agentic';

    const encoder = new TextEncoder();
    let chunkIdx = 0;
    const chunks = [encoder.encode('data: # ABS Results\n\n')];
    const mockReader = {
      read: vi.fn().mockImplementation(() => {
        if (chunkIdx < chunks.length) {
          return Promise.resolve({ done: false, value: chunks[chunkIdx++] });
        }
        return Promise.resolve({ done: true });
      }),
    };
    const streamResponse = {
      ok: true,
      body: { getReader: () => mockReader },
    };

    globalThis.fetch = vi.fn().mockImplementation((url) => {
      if (url === '/api/stream/simulate/v2') return Promise.resolve(streamResponse);
      return Promise.resolve({ ok: true, json: () => Promise.resolve({}) });
    });

    await doSimulate();

    const simulateCall = globalThis.fetch.mock.calls.find(([url]) => url === '/api/stream/simulate/v2');
    expect(simulateCall).toBeDefined();
    const body = JSON.parse(simulateCall[1].body);
    expect(body.engine).toBe('agentic');
  });

  it('renders precompute_progress events as actions-hint status updates', async () => {
    state.model = {
      title: 'Test Process',
      tasks: [{ name: 'Step 1' }],
    };
    state.taskCfg = {
      [slugify('Step 1')]: {
        resource: '(none)', dist: 'Fixed', mean: 10, timeUnit: 'Minutes',
        costDist: 'Fixed', costMean: 0, costStddev: 0, costMin: 0, costMax: 0, costMode: 0,
        deps: [], conditions: [], issues: [],
        limitation: { kind: 'None', label: '', value: 1, unit: '', reason: '' },
        ignoreDuration: false,
      },
    };
    state.simEngine = 'agentic';

    const encoder = new TextEncoder();
    const chunks = [
      encoder.encode('event: precompute_progress\ndata: 10/500\n\n'),
      encoder.encode('event: precompute_progress\ndata: 50/500\n\n'),
      encoder.encode('data: # Results\n\n'),
    ];
    let chunkIdx = 0;
    const mockReader = {
      read: vi.fn().mockImplementation(() => {
        if (chunkIdx < chunks.length) {
          return Promise.resolve({ done: false, value: chunks[chunkIdx++] });
        }
        return Promise.resolve({ done: true });
      }),
    };
    const streamResponse = {
      ok: true,
      body: { getReader: () => mockReader },
    };

    globalThis.fetch = vi.fn().mockImplementation((url) => {
      if (url === '/api/stream/simulate/v2') return Promise.resolve(streamResponse);
      return Promise.resolve({ ok: true, json: () => Promise.resolve({}) });
    });

    await doSimulate();

    // precompute_progress events should not contaminate the markdown output
    expect(state.lastResultsText).not.toContain('10/500');
    expect(state.lastResultsText).toContain('Results');
  });

  it('handles fetch error gracefully', async () => {
    state.model = {
      title: 'Test',
      tasks: [{ name: 'A' }],
    };
    state.taskCfg = {
      [slugify('A')]: {
        resource: '(none)', dist: 'Fixed', mean: 5, timeUnit: 'Minutes',
        costDist: 'Fixed', costMean: 0, costStddev: 0, costMin: 0, costMax: 0, costMode: 0,
        deps: [], conditions: [], issues: [],
        limitation: { kind: 'None', label: '', value: 1, unit: '', reason: '' },
        ignoreDuration: false,
      },
    };

    globalThis.fetch = vi.fn().mockImplementation((url) => {
      if (url === '/api/stream/simulate/v2') return Promise.reject(new Error('Network error'));
      return Promise.resolve({ ok: true, json: () => Promise.resolve({}) });
    });

    await doSimulate();

    const body = document.getElementById('results-body');
    expect(body.innerHTML).toContain('Network error');
  });

  it('clamps run count and sends full agentic options when configured', async () => {
    seedSimModel('Step 1');
    document.getElementById('gen-runs').value = '2000001';
    state.simEngine = 'agentic';
    state.agenticGatewayMode = 'think_off';
    state.agenticRefusalEnabled = true;
    state.agenticPaceEnabled = true;
    state.agenticNarrationEnabled = true;
    state.agenticRealismStrength = 0.8;
    state.agenticNumCtx = 8192;
    state.agenticThinkBudget = 4096;

    const encoder = new TextEncoder();
    let read = false;
    const streamResponse = {
      ok: true,
      status: 200,
      body: { getReader: () => ({ read: vi.fn().mockImplementation(() => {
        if (!read) { read = true; return Promise.resolve({ done: false, value: encoder.encode('data: # Done\n\n') }); }
        return Promise.resolve({ done: true });
      }) }) },
    };
    globalThis.fetch = vi.fn().mockImplementation((url) => {
      if (url === '/api/stream/simulate/v2') return Promise.resolve(streamResponse);
      return Promise.resolve({ ok: true, json: () => Promise.resolve({}) });
    });

    await doSimulate();

    const [, options] = globalThis.fetch.mock.calls.find(([url]) => url === '/api/stream/simulate/v2');
    const body = JSON.parse(options.body);
    expect(body.runs).toBe(1000000);
    expect(document.getElementById('gen-runs').value).toBe('1000000');
    expect(body).toMatchObject({
      agentic_gateway_mode: 'think_off',
      agentic_refusal_enabled: true,
      agentic_pace_enabled: true,
      agentic_narration_enabled: true,
      agentic_realism_strength: 0.8,
      agentic_num_ctx: 8192,
      agentic_think_budget: 4096,
    });
  });

  it('handles heartbeat, progress, summary, and invalid agentic decisions events without polluting markdown', async () => {
    seedSimModel('Step 1');
    state.simEngine = 'des';
    const encoder = new TextEncoder();
    const chunks = [
      encoder.encode('event: run_heartbeat\ndata: warming up\n\n'),
      encoder.encode('event: run_progress\ndata: {"current":1,"total":2}\n\n'),
      encoder.encode('event: run_heartbeat\ndata: should not overwrite determinate\n\n'),
      encoder.encode('event: agentic_decisions\ndata: not json\n\n'),
      encoder.encode('event: simulation_summary\ndata: not json\n\n'),
      encoder.encode('event: simulation_summary\ndata: {"total_cases_completed_across_runs":1,"avg_case_cycle_time_min":2.5}\n\n'),
      encoder.encode('data: # Results\ndata: Wait, I should remove this\ndata: Actual result line with enough length to keep cleaned output and pass the filter.\n\n'),
    ];
    let chunkIdx = 0;
    const streamResponse = { ok: true, status: 200, body: { getReader: () => ({ read: vi.fn().mockImplementation(() => (
      chunkIdx < chunks.length ? Promise.resolve({ done: false, value: chunks[chunkIdx++] }) : Promise.resolve({ done: true })
    )) }) } };
    globalThis.fetch = vi.fn().mockImplementation((url) => {
      if (url === '/api/stream/simulate/v2') return Promise.resolve(streamResponse);
      return Promise.resolve({ ok: true, json: () => Promise.resolve({}) });
    });

    await doSimulate();

    expect(state.lastResultsText).toContain('Actual result line');
    expect(state.lastResultsText).not.toContain('Wait, I should');
    expect(document.getElementById('results-body').textContent).toContain('Actual result line');
  });
});

// ─── doAiDecide ──────────────────────────────────────
describe('doAiDecide', () => {
  it('returns early when no model', async () => {
    state.model = null;
    globalThis.fetch = vi.fn();
    await doAiDecide();
    expect(globalThis.fetch).not.toHaveBeenCalled();
  });

  it('handles fetch error gracefully', async () => {
    state.model = { title: 'Test', tasks: [{ name: 'A' }] };
    state.resources = [{ id: 1, name: 'R', count: 1, costPerHr: 25 }];

    globalThis.fetch = vi.fn().mockRejectedValue(new Error('Connection refused'));
    await doAiDecide();

    const pre = document.getElementById('reasoning-pre');
    expect(pre.textContent).toContain('Connection refused');
  });

  it('handles v2 diagnostics and params_json events', async () => {
    state.model = { title: 'Test', tasks: [{ name: 'A' }] };
    state.resources = [{
      id: 1,
      name: 'R',
      count: 1,
      costPerHr: 25,
      timetableId: 1,
      countDistCfg: { dist: 'Fixed', mean: 1, stddev: 0, min: 1, max: 1, mode: 1 },
      costDistCfg: { dist: 'Fixed', mean: 25, stddev: 0, min: 25, max: 25, mode: 25 },
    }];
    state.taskCfg = {
      [slugify('A')]: {
        resource: '(none)', dist: 'Fixed', mean: 5, stddev: 0, min: 5, max: 5, mode: 5, timeUnit: 'Minutes',
        costDist: 'Fixed', costMean: 0, costStddev: 0, costMin: 0, costMax: 0, costMode: 0,
        deps: [], conditions: [], issues: [],
        limitation: { kind: 'None', label: '', value: 1, unit: '', reason: '' },
        ignoreDuration: false,
      },
    };

    const encoder = new TextEncoder();
    const chunks = [
      encoder.encode('event: agent_status\ndata: {"agent":"generator","phase":"generator_initial","status":"working","cycle":1,"message":"Generator is drafting the initial parameter set."}\n\n'),
      encoder.encode('data: thinking token\n\n'),
      encoder.encode('event: agent_status\ndata: {"agent":"generator","phase":"generator_initial","status":"done","cycle":1,"message":"Generator finished the initial draft."}\n\n'),
      encoder.encode('event: agent_status\ndata: {"agent":"validator","phase":"validator","status":"working","cycle":1,"message":"Validator is checking coverage and repairing gaps."}\n\n'),
      encoder.encode('event: params_json\ndata: {"actors":[{"name":"R","count_distribution":{"type":"fixed","value":1},"cost_distribution":{"type":"fixed","value":25}}],"tasks":[{"task_name":"A","duration":{"type":"fixed","value":5},"unit":"minutes","resource":"R","ignore_duration":false,"cost_distribution":{"type":"fixed","value":0},"dependencies":[],"limitation":null,"conditions":[],"issues":[{"chance_pct":5,"description":"Delay","solution":"Retry","impact":{"type":"delay_minutes","value":3}}]}],"throughput_per_hour":9}\n\n'),
      encoder.encode('event: agent_status\ndata: {"agent":"validator","phase":"validator","status":"done","cycle":1,"message":"Validator finished reviewing the current parameter set."}\n\n'),
      encoder.encode('event: diagnostics\ndata: {"cycles":2,"complete":true,"missing_tasks":[],"missing_actors":[],"tasks_missing_issues":[],"warnings":[],"history":[{"phase":"generator_initial","cycle":1,"complete":false,"gap_count":2,"gap_summary":"x"},{"phase":"validator","cycle":1,"complete":true,"gap_count":0,"gap_summary":""}],"repaired_fields":["task:A:issues"],"fallback_fields":[],"fallback_applied":false}\n\n'),
    ];
    let chunkIdx = 0;
    const mockReader = {
      read: vi.fn().mockImplementation(() => {
        if (chunkIdx < chunks.length) {
          return Promise.resolve({ done: false, value: chunks[chunkIdx++] });
        }
        return Promise.resolve({ done: true });
      }),
    };

    globalThis.fetch = vi.fn().mockResolvedValue({
      ok: true,
      body: { getReader: () => mockReader },
    });

    await doAiDecide();

    expect(state.lastParameterSet?.throughput_per_hour).toBe(9);
    expect(state.lastParameterDiagnostics?.cycles).toBe(2);
    expect(document.getElementById('reasoning-diagnostics').textContent).toContain('Repaired fields');
    expect(document.getElementById('generator-status-value').textContent).toContain('Done');
    expect(document.getElementById('validator-status-value').textContent).toContain('Done');
  });

  it('renders rich diagnostics sections from the SSE payload', async () => {
    state.model = { title: 'Test', tasks: [{ name: 'A' }] };
    state.resources = [{
      id: 1,
      name: 'R',
      count: 1,
      costPerHr: 25,
      timetableId: 1,
      countDistCfg: { dist: 'Fixed', mean: 1, stddev: 0, min: 1, max: 1, mode: 1 },
      costDistCfg: { dist: 'Fixed', mean: 25, stddev: 0, min: 25, max: 25, mode: 25 },
    }];
    state.taskCfg = {
      [slugify('A')]: {
        resource: '(none)', dist: 'Fixed', mean: 5, stddev: 0, min: 5, max: 5, mode: 5, timeUnit: 'Minutes',
        costDist: 'Fixed', costMean: 0, costStddev: 0, costMin: 0, costMax: 0, costMode: 0,
        deps: [], conditions: [], issues: [],
        limitation: { kind: 'None', label: '', value: 1, unit: '', reason: '' },
        ignoreDuration: false,
      },
    };

    const encoder = new TextEncoder();
    const chunks = [
      encoder.encode('event: diagnostics\ndata: {"cycles":3,"complete":false,"fallback_applied":true,"final_gaps":[{"path":"task:A:issues","message":"Task A needs issues","kind":"missing_field"}],"history":[{"phase":"generator_initial","cycle":1,"gaps":[{"path":"task:A:issues","message":"Task A needs issues","kind":"missing_field"}],"approved_removals":[],"escalated_to_generator":[]},{"phase":"generator_retry","cycle":2,"gaps":[{"path":"actor:R:cost_distribution","message":"Actor R cost missing","kind":"missing_field"}],"approved_removals":[],"escalated_to_generator":[]},{"phase":"validator","cycle":2,"gaps":[{"path":"actor:R:cost_distribution","message":"Actor R cost missing","kind":"missing_field"}],"approved_removals":["Customer"],"escalated_to_generator":["actor:R:cost_distribution"]}],"repaired_fields":["task:A:resource"],"fallback_fields":["actor:R:cost_distribution"],"suppressed_entities":["Customer"],"actor_audits":[{"name":"R","count_source":"default_filled","cost_source":"placeholder_suspected","warnings":["Count warning"]}],"task_audits":[{"task_name":"A","cost_source":"placeholder_suspected","warnings":["Task warning"]}]}\n\n'),
    ];
    let chunkIdx = 0;
    const mockReader = {
      read: vi.fn().mockImplementation(() => {
        if (chunkIdx < chunks.length) {
          return Promise.resolve({ done: false, value: chunks[chunkIdx++] });
        }
        return Promise.resolve({ done: true });
      }),
    };

    globalThis.fetch = vi.fn().mockResolvedValue({
      ok: true,
      body: { getReader: () => mockReader },
    });

    await doAiDecide();

    const diagnostics = document.getElementById('reasoning-diagnostics').textContent;
    expect(diagnostics).toContain('Incomplete');
    expect(diagnostics).toContain('Current gaps');
    expect(diagnostics).toContain('Generator passes');
    expect(diagnostics).toContain('Validator passes');
    expect(diagnostics).toContain('Suppressed entities');
    expect(diagnostics).toContain('Customer');
    expect(diagnostics).toContain('Actor quality');
    expect(diagnostics).toContain('Task quality');
    expect(diagnostics).toContain('Approved removals');
    expect(diagnostics).toContain('Escalated to generator');
  });

  it('handles sparse diagnostics payloads without throwing', async () => {
    state.model = { title: 'Test', tasks: [{ name: 'A' }] };
    const encoder = new TextEncoder();
    const chunks = [
      encoder.encode('event: diagnostics\ndata: {"cycles":1,"complete":true}\n\n'),
    ];
    let chunkIdx = 0;
    const mockReader = {
      read: vi.fn().mockImplementation(() => {
        if (chunkIdx < chunks.length) {
          return Promise.resolve({ done: false, value: chunks[chunkIdx++] });
        }
        return Promise.resolve({ done: true });
      }),
    };

    globalThis.fetch = vi.fn().mockResolvedValue({
      ok: true,
      body: { getReader: () => mockReader },
    });

    await expect(doAiDecide()).resolves.toBeUndefined();
    expect(document.getElementById('reasoning-diagnostics').textContent).toContain('Complete');
    expect(document.getElementById('reasoning-diagnostics').textContent).toContain('No actionable gaps');
  });

  it('sends engine field in POST body', async () => {
    // Phase A: doAiDecide must include state.simEngine in the POST body so the
    // backend can gate issues/limitation generation appropriately.
    state.model = { title: 'Test', tasks: [{ name: 'A' }] };
    state.simEngine = 'agentic';

    let capturedBody = null;
    globalThis.fetch = vi.fn().mockImplementation((url, opts) => {
      capturedBody = JSON.parse(opts.body);
      return Promise.reject(new Error('test-sentinel'));
    });

    await doAiDecide();

    expect(globalThis.fetch).toHaveBeenCalled();
    expect(capturedBody).not.toBeNull();
    expect(capturedBody.engine).toBe('agentic');
    expect(capturedBody.model).toBeDefined();
  });

  it('sends des engine when simEngine is des', async () => {
    state.model = { title: 'Test', tasks: [{ name: 'A' }] };
    state.simEngine = 'des';

    let capturedBody = null;
    globalThis.fetch = vi.fn().mockImplementation((url, opts) => {
      capturedBody = JSON.parse(opts.body);
      return Promise.reject(new Error('test-sentinel'));
    });

    await doAiDecide();

    expect(capturedBody.engine).toBe('des');
  });

  it('renders every diagnostics gap kind and tolerates malformed side-channel events before valid params', async () => {
    state.model = { title: 'Test', tasks: [{ name: 'A' }] };
    state.resources = [{ id: 1, name: 'R', count: 1, costPerHr: 25 }];
    state.taskCfg = {
      [slugify('A')]: {
        resource: '(none)', dist: 'Fixed', mean: 5, stddev: 0, min: 5, max: 5, mode: 5, timeUnit: 'Minutes',
        costDist: 'Fixed', costMean: 0, costStddev: 0, costMin: 0, costMax: 0, costMode: 0,
        deps: [], conditions: [], issues: [],
        limitation: { kind: 'None', label: '', value: 1, unit: '', reason: '' },
        ignoreDuration: false,
      },
    };
    const diagnostics = {
      cycles: 1,
      complete: false,
      fallback_applied: true,
      final_gaps: [
        { kind: 'missing_entity', message: 'Missing actor' },
        { kind: 'missing_field', path: 'task:A:resource' },
        { kind: 'invalid_value', message: 'Invalid cost' },
        { kind: 'placeholder_value', message: 'Placeholder' },
        { kind: 'name_mismatch', message: 'Name mismatch' },
        { kind: 'dependency_cycle', message: 'Cycle' },
        { kind: 'custom_kind', message: 'Custom' },
      ],
      history: [
        { phase: 'fallback', cycle: 1, gaps: [], approved_removals: ['Old'], escalated_to_generator: ['x'] },
        { phase: 'future_phase', cycle: 2, gaps: [{ kind: 'missing_field', message: 'Future gap' }] },
      ],
      actor_audits: [{ name: 'R', count_source: 'manual', cost_source: 'manual', warnings: [] }],
      task_audits: [{ task_name: 'A', cost_source: 'manual', warnings: [] }],
    };
    const validParams = { actors: [], tasks: [], throughput_per_hour: null };
    const encoder = new TextEncoder();
    const chunks = [
      encoder.encode('event: agent_output\ndata: not-json\n\n'),
      encoder.encode('event: agent_status\ndata: not-json\n\n'),
      encoder.encode('event: params_json\ndata: not-json\n\n'),
      encoder.encode(`event: diagnostics\ndata: ${JSON.stringify(diagnostics)}\n\n`),
      encoder.encode(`event: params_json\ndata: ${JSON.stringify(validParams)}\n\n`),
    ];
    let chunkIdx = 0;
    globalThis.fetch = vi.fn().mockResolvedValue({
      ok: true,
      status: 200,
      body: { getReader: () => ({ read: vi.fn().mockImplementation(() => (
        chunkIdx < chunks.length ? Promise.resolve({ done: false, value: chunks[chunkIdx++] }) : Promise.resolve({ done: true })
      )) }) },
    });

    await doAiDecide();

    const diagnosticsText = document.getElementById('reasoning-diagnostics').textContent;
    expect(diagnosticsText).toContain('Missing actor');
    expect(diagnosticsText).toContain('dependency_cycle');
    expect(diagnosticsText).toContain('Fallback');
    expect(diagnosticsText).toContain('future_phase');
    expect(state.lastParameterSet).toEqual(validParams);
  });
});

// ─── Dual-render of agent statuses (rail + drawer header) ───────────────
// Pins the contract that consumeAgentStatus mirrors chips into BOTH the rail
// (`#agent-statuses`) and the drawer-panel header strip (`#agent-statuses-header`)
// so the user can see "what's working" regardless of drawer state.
describe('agent status dual-render', () => {
  beforeEach(() => {
    document.body.innerHTML = `
      <div id="actions-hint"></div>
      <div id="reasoning-pre"></div>
      <div id="agent-statuses"></div>
      <div id="agent-statuses-header"></div>
    `;
    resetSimulationPanel();
  });

  it('mirrors a working status into both the rail and the drawer header strip', () => {
    consumeAgentStatus(JSON.stringify({
      agent: 'generator',
      label: 'Parameter Generator',
      status: 'working',
      phase: 'generator_initial',
      cycle: 1,
    }));

    const railChip = document.getElementById('generator-status');
    const headerChip = document.getElementById('generator-status-header');
    expect(railChip).not.toBeNull();
    expect(headerChip).not.toBeNull();
    // Both chips reflect the same status state.
    expect(railChip.classList.contains('is-working')).toBe(true);
    expect(headerChip.classList.contains('is-working')).toBe(true);
    // And the same value text — pinned by ID lookup so a future regression
    // that updates only one container fails this assertion.
    expect(document.getElementById('generator-status-value').textContent).toContain('Working');
    expect(document.getElementById('generator-status-header-value').textContent).toContain('Working');
  });

  it('clears chips in both containers on resetSimulationPanel', () => {
    consumeAgentStatus(JSON.stringify({
      agent: 'validator', label: 'Validator', status: 'done', phase: 'validator', cycle: 1,
    }));
    expect(document.getElementById('agent-statuses').children.length).toBe(1);
    expect(document.getElementById('agent-statuses-header').children.length).toBe(1);

    resetSimulationPanel();
    expect(document.getElementById('agent-statuses').children.length).toBe(0);
    expect(document.getElementById('agent-statuses-header').children.length).toBe(0);
  });

  it('refreshes existing chip name/title/data-letter when a later event carries an updated label', () => {
    // First event creates the chip with one label.
    consumeAgentStatus(JSON.stringify({
      agent: 'generator', label: 'Generator', status: 'working', phase: 'generator_initial', cycle: 1,
    }));
    const railChip = document.getElementById('generator-status');
    const headerChip = document.getElementById('generator-status-header');
    expect(railChip.title).toBe('Generator');
    expect(headerChip.querySelector('.agent-status-name').textContent).toBe('Generator');
    expect(headerChip.dataset.letter).toBe('G');

    // A later event arrives with a different label — the chip must reflect it
    // in BOTH containers (regression guard for the "stale label" bug).
    consumeAgentStatus(JSON.stringify({
      agent: 'generator', label: 'Parameter Generator', status: 'working', phase: 'generator_retry', cycle: 2,
    }));
    expect(railChip.title).toBe('Parameter Generator');
    expect(headerChip.querySelector('.agent-status-name').textContent).toBe('Parameter Generator');
    expect(headerChip.dataset.letter).toBe('P');
  });

  it('does not blank a previously-set label when a later event omits the label field', () => {
    // First event sets a real label.
    consumeAgentStatus(JSON.stringify({
      agent: 'generator', label: 'Generator', status: 'working', phase: 'generator_initial', cycle: 1,
    }));
    const railChip = document.getElementById('generator-status');
    expect(railChip.title).toBe('Generator');

    // A later event has no label (server-side could omit it). The chip must
    // KEEP the existing label rather than collapse it to empty string —
    // _applyChipLabel guards against this with `if (!label) return`.
    consumeAgentStatus(JSON.stringify({
      agent: 'generator', status: 'done', phase: 'generator_initial', cycle: 1,
    }));
    expect(railChip.title).toBe('Generator');
    expect(railChip.dataset.letter).toBe('G');
  });
});

// ─── transcript rendering ────────────────────────────
describe('agent transcript rendering', () => {
  beforeEach(() => {
    document.body.innerHTML = `
      <div id="actions-hint"></div>
      <div id="agent-statuses"></div>
      <div id="agent-statuses-header"></div>
      <div id="transcript-tabs" class="hidden"></div>
      <div id="reasoning-card" class="hidden"></div>
      <div id="reasoning-diagnostics" class="hidden"></div>
      <pre id="reasoning-pre"></pre>
      <span id="ai-dot" style="display:none"></span>
    `;
    resetSimulationPanel();
  });

  it('auto-switches while unpinned and pins after tab click', () => {
    prepareReasoningUi({ initialAgents: [{ agent: 'generator', label: 'Generator' }] });
    consumeAgentOutput(JSON.stringify({ agent: 'generator', label: 'Generator', phase: 'generator_initial', cycle: 1, chunk: 'draft' }));
    expect(document.getElementById('reasoning-pre').textContent).toContain('draft');

    consumeAgentStatus(JSON.stringify({ agent: 'validator', label: 'Validator', status: 'working', phase: 'validator', cycle: 1 }));
    consumeAgentOutput(JSON.stringify({ agent: 'validator', label: 'Validator', phase: 'validator', cycle: 1, chunk: 'review' }));
    expect(document.getElementById('reasoning-pre').textContent).toContain('review');

    document.querySelector('.transcript-tab[data-agent="generator"]').click();
    expect(document.getElementById('reasoning-pre').textContent).toContain('draft');

    consumeAgentStatus(JSON.stringify({ agent: 'validator', label: 'Validator', status: 'working', phase: 'validator', cycle: 2 }));
    expect(document.getElementById('reasoning-pre').textContent).toContain('draft');
  });
});

// ─── renderValidationGaps ────────────────────────────
describe('renderValidationGaps', () => {
  beforeEach(() => {
    document.body.innerHTML = '<div id="results-body"></div>';
  });

  it('writes gap messages into #results-body', () => {
    renderValidationGaps([
      {
        kind: 'BranchDepGatewayMissing',
        path: 'tasks["T1"]...',
        message: "Task 'T1' has branch_dependency referencing gateway 'NoSuchGw' which does not exist.",
      },
    ]);
    const body = document.getElementById('results-body');
    expect(body.textContent).toContain('NoSuchGw');
    expect(body.textContent).toContain('validation failed');
  });

  it('handles an empty gaps array gracefully', () => {
    renderValidationGaps([]);
    const body = document.getElementById('results-body');
    expect(body.textContent).toContain('validation failed');
    expect(body.querySelector('ul').children.length).toBe(0);
  });

  it('handles null/undefined gaps gracefully', () => {
    expect(() => renderValidationGaps(null)).not.toThrow();
    expect(() => renderValidationGaps(undefined)).not.toThrow();
  });

  it('renders multiple gaps as separate list items', () => {
    renderValidationGaps([
      { message: 'First gap message' },
      { message: 'Second gap message' },
    ]);
    const items = document.getElementById('results-body').querySelectorAll('li');
    expect(items.length).toBe(2);
    expect(items[0].textContent).toContain('First gap message');
    expect(items[1].textContent).toContain('Second gap message');
  });
});

// ─── doSimulate SSE validation_failed event ──────────
describe('doSimulate SSE validation_failed event', () => {
  it('renders validation gaps into #results-body when validation_failed event received', async () => {
    state.model = {
      title: 'Test Process',
      tasks: [{ name: 'Step 1' }],
    };
    state.taskCfg = {
      [slugify('Step 1')]: {
        resource: '(none)', dist: 'Fixed', mean: 10, timeUnit: 'Minutes',
        costDist: 'Fixed', costMean: 0, costStddev: 0, costMin: 0, costMax: 0, costMode: 0,
        deps: [], branchDeps: [], conditions: [], issues: [],
        limitation: { kind: 'None', label: '', value: 1, unit: '', reason: '' },
        ignoreDuration: false,
      },
    };

    const encoder = new TextEncoder();
    const gapPayload = JSON.stringify({
      type: 'validation_failed',
      gaps: [{ kind: 'BranchDepGatewayMissing', path: 'tasks["Step 1"]', message: "Gateway 'G99' does not exist." }],
    });
    const chunks = [
      encoder.encode(`event: validation_failed\ndata: ${gapPayload}\n\n`),
    ];
    let chunkIdx = 0;
    const mockReader = {
      read: vi.fn().mockImplementation(() => {
        if (chunkIdx < chunks.length) {
          return Promise.resolve({ done: false, value: chunks[chunkIdx++] });
        }
        return Promise.resolve({ done: true });
      }),
    };
    const streamResponse = {
      ok: true,
      body: { getReader: () => mockReader },
    };

    globalThis.fetch = vi.fn().mockImplementation((url) => {
      if (url === '/api/stream/simulate/v2') return Promise.resolve(streamResponse);
      return Promise.resolve({ ok: true, json: () => Promise.resolve({}) });
    });

    await doSimulate();

    const body = document.getElementById('results-body');
    expect(body.textContent).toContain("Gateway 'G99' does not exist.");
    expect(body.textContent).toContain('validation failed');
    // Results-actions should remain hidden — no successful simulation happened.
    expect(document.getElementById('results-actions').classList.contains('hidden')).toBe(true);
  });
});

// ─── Phase B: arrival-stream headline ────────────────────────────────────────

describe('buildPhaseBHeadlineText', () => {
  it('returns null when no Phase B fields present', () => {
    expect(buildPhaseBHeadlineText({})).toBeNull();
    expect(buildPhaseBHeadlineText({ total_cases_completed_across_runs: 0, total_cases_still_in_flight_across_runs: 0 })).toBeNull();
    expect(buildPhaseBHeadlineText(null)).toBeNull();
    expect(buildPhaseBHeadlineText(undefined)).toBeNull();
  });

  it('returns legacy headline null when no Phase B data', () => {
    // Plain summary without Phase B fields → legacy headline (null from this function).
    const summary = { avg_duration_min: 10.5 };
    expect(buildPhaseBHeadlineText(summary)).toBeNull();
  });

  it('includes avg cycle time when Phase B active', () => {
    const summary = {
      total_cases_completed_across_runs: 10,
      total_cases_still_in_flight_across_runs: 2,
      avg_case_cycle_time_min: 5.3,
    };
    const text = buildPhaseBHeadlineText(summary);
    expect(text).not.toBeNull();
    expect(text).toContain('avg cycle time');
    // Verify the rendered text includes avg value.
    expect(text).toContain('5.30');
  });

  it('includes in-flight count when cases are still in-flight', () => {
    const summary = {
      total_cases_completed_across_runs: 10,
      total_cases_still_in_flight_across_runs: 2,
      avg_case_cycle_time_min: 5.3,
    };
    const text = buildPhaseBHeadlineText(summary);
    expect(text).toContain('2');
    expect(text).toContain('still in-flight');
  });

  it('omits in-flight mention when all cases completed', () => {
    const summary = {
      total_cases_completed_across_runs: 8,
      total_cases_still_in_flight_across_runs: 0,
      avg_case_cycle_time_min: 4.0,
    };
    const text = buildPhaseBHeadlineText(summary);
    expect(text).not.toContain('still in-flight');
    expect(text).toContain('8');
  });
});

describe('injectPhaseBHeadlineIfPending', () => {
  it('no-ops when no pending summary', () => {
    renderPhaseBHeadline._pending = null;
    document.getElementById('results-body').innerHTML = '<p>some results</p>';
    injectPhaseBHeadlineIfPending();
    // Should not have prepended anything meaningful.
    expect(document.getElementById('results-body').querySelector('.phase-b-headline')).toBeNull();
  });

  it('injects headline chip when Phase B summary is pending', () => {
    const summary = {
      total_cases_completed_across_runs: 10,
      total_cases_still_in_flight_across_runs: 2,
      avg_case_cycle_time_min: 5.3,
    };
    renderPhaseBHeadline(summary);
    document.getElementById('results-body').innerHTML = '<p>markdown results</p>';
    injectPhaseBHeadlineIfPending();
    const chip = document.getElementById('results-body').querySelector('.phase-b-headline');
    expect(chip).not.toBeNull();
    expect(chip.textContent).toContain('still in-flight');
  });

  it('applies warn class when cases still in-flight', () => {
    const summary = {
      total_cases_completed_across_runs: 5,
      total_cases_still_in_flight_across_runs: 3,
      avg_case_cycle_time_min: 7.0,
    };
    renderPhaseBHeadline(summary);
    document.getElementById('results-body').innerHTML = '';
    injectPhaseBHeadlineIfPending();
    const chip = document.getElementById('results-body').querySelector('.phase-b-headline--warn');
    expect(chip).not.toBeNull();
  });

  it('does not apply warn class when no cases in-flight', () => {
    const summary = {
      total_cases_completed_across_runs: 5,
      total_cases_still_in_flight_across_runs: 0,
      avg_case_cycle_time_min: 3.0,
    };
    renderPhaseBHeadline(summary);
    document.getElementById('results-body').innerHTML = '';
    injectPhaseBHeadlineIfPending();
    const chip = document.getElementById('results-body').querySelector('.phase-b-headline');
    expect(chip).not.toBeNull();
    expect(chip.classList.contains('phase-b-headline--warn')).toBe(false);
  });

  it('re-injects on every render so a mid-stream summary survives later innerHTML overwrites', () => {
    // Regression: flushMarkdownRender() overwrites results-body innerHTML on
    // each streamed token. The summary arrives mid-stream, so the chip must be
    // re-prepended after every overwrite — not cleared on first injection.
    const body = document.getElementById('results-body');
    const summary = {
      total_cases_completed_across_runs: 8,
      total_cases_still_in_flight_across_runs: 0,
      avg_case_cycle_time_min: 4.0,
    };
    renderPhaseBHeadline(summary);

    // First render (mid-stream): chip appears.
    body.innerHTML = '<p>partial markdown</p>';
    injectPhaseBHeadlineIfPending();
    expect(body.querySelector('.phase-b-headline')).not.toBeNull();

    // A later token arrives → innerHTML overwritten, wiping the chip.
    body.innerHTML = '<p>more markdown</p>';
    expect(body.querySelector('.phase-b-headline')).toBeNull();

    // Terminal render must re-inject the chip (the bug left it gone here).
    injectPhaseBHeadlineIfPending();
    const chips = body.querySelectorAll('.phase-b-headline');
    expect(chips.length).toBe(1); // re-injected, and idempotent (exactly one)
  });
});

describe('stopSimulation', () => {
  beforeEach(() => {
    document.body.innerHTML = `
      <button id="sim-stop-btn" hidden></button>
      <div id="actions-hint"></div>
    `;
    state.currentCancelId = null;
  });

  it('does nothing when there is no active cancel id', async () => {
    globalThis.fetch = vi.fn();
    await stopSimulation();
    expect(globalThis.fetch).not.toHaveBeenCalled();
  });

  it('POSTs to the cancel endpoint with the stored id and disables the button', async () => {
    state.currentCancelId = 'sim-abc';
    globalThis.fetch = vi.fn().mockResolvedValue({ ok: true, status: 200 });
    await stopSimulation();
    expect(globalThis.fetch).toHaveBeenCalledWith('/api/cancel/sim-abc', { method: 'POST' });
    expect(document.getElementById('sim-stop-btn').disabled).toBe(true);
  });

  it('treats a 404 (run already finished) as a benign no-op, not an error', async () => {
    state.currentCancelId = 'sim-gone';
    globalThis.fetch = vi.fn().mockResolvedValue({ ok: false, status: 404 });
    // Must not throw.
    await expect(stopSimulation()).resolves.toBeUndefined();
  });
});
