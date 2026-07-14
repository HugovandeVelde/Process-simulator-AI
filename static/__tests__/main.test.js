import { describe, it, expect, beforeEach, vi, afterEach } from 'vitest';

beforeEach(() => {
  document.body.innerHTML = `
    <div id="dz-source"><input id="inp-source" type="file"><span id="source-name" class="hidden"></span></div>
    <button id="upload-btn" disabled></button>
    <div id="upload-card" class="card">
      <button type="button" class="card-hd" aria-expanded="true" aria-controls="upload-card-content" title="Collapse">
        <span class="step">1</span>
        <span class="card-title">Upload Process Files</span>
        <span class="card-collapse-btn" aria-hidden="true">▾</span>
      </button>
      <div id="upload-card-content"></div>
    </div>
    <div id="analysis-card" class="card hidden">
      <button type="button" class="card-hd" aria-expanded="true" aria-controls="analysis-card-content" title="Collapse">
        <span class="step">2</span>
        <span class="card-title">Analysis</span>
        <span class="card-collapse-btn" aria-hidden="true">▾</span>
      </button>
      <div id="analysis-card-content">
        <div id="analysis-body"></div>
        <div id="analysis-actions" class="hidden"></div>
      </div>
    </div>
    <div id="bpmn-card" class="card hidden">
      <button type="button" class="card-hd" aria-expanded="true" aria-controls="bpmn-card-content" title="Collapse">
        <span class="step">3</span>
        <span class="card-title">BPMN Diagram</span>
        <span class="card-collapse-btn" aria-hidden="true">▾</span>
      </button>
      <div id="bpmn-card-content">
        <div id="bpmn-canvas"></div>
        <span id="bpmn-status"></span>
      </div>
    </div>
    <select id="model-picker-select"></select>
    <span id="model-picker-status" class="hidden"></span>
    <div id="overview-card" class="card hidden">
      <button type="button" class="card-hd" aria-expanded="true" aria-controls="overview-card-content" title="Collapse">
        <span class="step">4</span>
        <span class="card-title">Live Overview</span>
        <span class="card-collapse-btn" aria-hidden="true">▾</span>
      </button>
      <div id="overview-card-content"><div id="overview-body"></div></div>
    </div>
    <input id="gen-throughput" value="5">
    <table><tbody id="tt-tbody"></tbody></table>
    <table><tbody id="res-tbody"></tbody></table>
    <div id="process-objects-section" class="task-list"></div>
    <div id="toast" class="hidden"></div>
    <div id="resources-body"></div>
    <button id="res-toggle-btn"></button>
    <span id="resources-summary"></span>
    <button id="ai-btn"></button>
    <button id="sim-btn"></button>
    <div id="actions-hint"></div>
    <div id="reasoning-card" class="card hidden">
      <button type="button" class="stream-label" aria-expanded="true" aria-controls="reasoning-card-content" title="Collapse">
        <span class="dot" id="ai-dot" style="display:none"></span>
        <span>AI Reasoning</span>
        <span class="card-collapse-btn" aria-hidden="true">▾</span>
      </button>
      <div id="reasoning-card-content">
        <div id="agent-statuses"></div>
        <div id="transcript-tabs" class="hidden"></div>
        <pre id="reasoning-pre"></pre>
        <div class="reasoning-diagnostics hidden" id="reasoning-diagnostics"></div>
      </div>
    </div>
    <div id="results-card" class="card hidden">
      <button type="button" class="stream-label" aria-expanded="true" aria-controls="results-card-content" title="Collapse">
        <span class="dot" id="sim-dot" style="display:none"></span>
        <span>Simulation Results</span>
        <span class="card-collapse-btn" aria-hidden="true">▾</span>
      </button>
      <div id="results-card-content">
        <div id="results-body"></div>
        <div id="results-actions" class="hidden"></div>
      </div>
    </div>
    <div id="params-card" class="card hidden">
      <button type="button" class="card-hd" aria-expanded="true" aria-controls="params-card-content" title="Collapse">
        <span class="step">4</span>
        <span class="card-title">Simulation Parameters</span>
        <span class="card-collapse-btn" aria-hidden="true">▾</span>
      </button>
      <div id="params-card-content"></div>
    </div>
    <div id="actions-card" class="hidden"></div>
  `;

  globalThis.BpmnJS = undefined;
  globalThis.fetch = vi.fn().mockResolvedValue({
    ok: true,
    json: () => Promise.resolve({}),
    text: () => Promise.resolve('{}'),
  });
});

describe('main.js bootstrap', () => {
  it('registers global functions', async () => {
    vi.resetModules();
    await import('../main.js');

    expect(typeof globalThis.doUpload).toBe('function');
    expect(typeof globalThis.doAiDecide).toBe('function');
    expect(typeof globalThis.doSimulate).toBe('function');
    expect(typeof globalThis.copyAnalysis).toBe('function');
    expect(typeof globalThis.downloadAnalysis).toBe('function');
    expect(typeof globalThis.copyResults).toBe('function');
    expect(typeof globalThis.resetSimulatorApp).toBe('function');

    // Functions from side-effect imports
    expect(typeof globalThis.addTimetable).toBe('function');
    expect(typeof globalThis.addResource).toBe('function');
    expect(typeof globalThis.saveTask).toBe('function');
  });

  it('toggles a section card and syncs chevron, title, aria-expanded, and content visibility', async () => {
    vi.resetModules();
    await import('../main.js');

    const card = document.getElementById('upload-card');
    const toggle = card.querySelector('.card-hd');
    const chevron = card.querySelector('.card-collapse-btn');
    const content = document.getElementById('upload-card-content');

    expect(toggle.getAttribute('aria-controls')).toBe('upload-card-content');
    expect(toggle.getAttribute('aria-expanded')).toBe('true');
    expect(toggle.title).toBe('Collapse');
    expect(chevron.textContent).toBe('▾');
    expect(content.hidden).toBe(false);

    globalThis.toggleCard('upload-card');

    expect(card.classList.contains('collapsed')).toBe(true);
    expect(toggle.getAttribute('aria-expanded')).toBe('false');
    expect(toggle.title).toBe('Expand');
    // Chevron always stays ▾; CSS rotation handles the visual when collapsed
    expect(chevron.textContent).toBe('▾');
    expect(content.hidden).toBe(true);

    globalThis.toggleCard('upload-card');

    expect(card.classList.contains('collapsed')).toBe(false);
    expect(toggle.getAttribute('aria-expanded')).toBe('true');
    expect(toggle.title).toBe('Collapse');
    expect(chevron.textContent).toBe('▾');
    expect(content.hidden).toBe(false);
  });

  it('toggles a stream card and keeps the controlled content wrapper in sync', async () => {
    vi.resetModules();
    await import('../main.js');

    const card = document.getElementById('reasoning-card');
    const toggle = card.querySelector('.stream-label');
    const content = document.getElementById('reasoning-card-content');

    expect(toggle.getAttribute('aria-controls')).toBe('reasoning-card-content');
    expect(content.hidden).toBe(false);

    globalThis.toggleCard('reasoning-card');

    expect(card.classList.contains('collapsed')).toBe(true);
    expect(toggle.getAttribute('aria-expanded')).toBe('false');
    expect(content.hidden).toBe(true);
  });
});

// ─── restoreFromPersistedState ───────────────────────
describe('restoreFromPersistedState', () => {
  beforeEach(() => {
    // The shared top-level beforeEach already provides #results-body and the
    // post-upload cards; only add the elements unique to the restore path.
    document.body.innerHTML += `
      <div id="results-placeholder"></div>
      <div id="session-storage-warning" class="session-storage-warning hidden">
        <span class="session-storage-warning__msg"></span>
        <button type="button" class="session-storage-warning__close">×</button>
      </div>
    `;
    sessionStorage.clear();
  });

  afterEach(() => {
    sessionStorage.clear();
    vi.restoreAllMocks();
  });

  it('rehydrates state and unhides params/results cards from a seeded envelope', async () => {
    const envelope = {
      v: 1,
      data: {
        // Minimum-realistic model shape: `buildTaskPredecessors` reads
        // `state.model.tasks`, so a real persisted model always has it.
        model: { title: 'Restored', raw_xml: '', tasks: [], flows: [] },
        lastAnalysisText: '# kept',
        lastResultsText: '# results',
        timetables: [{ id: 1, name: 'Default' }],
        resources: [],
        taskCfg: {},
        aiChosenKeys: [],
        userOverriddenKeys: [],
        aiValues: {},
      },
    };
    sessionStorage.setItem('ps_appState', JSON.stringify(envelope));

    vi.resetModules();
    await import('../main.js');
    // Restore is fire-and-forget async; let microtasks settle.
    await new Promise((r) => setTimeout(r, 0));

    const { state } = await import('../state.js');
    expect(state.model).toEqual({ title: 'Restored', raw_xml: '', tasks: [], flows: [] });
    expect(state.lastAnalysisText).toBe('# kept');
    expect(state.lastResultsText).toBe('# results');
    expect(document.getElementById('params-card').classList.contains('hidden')).toBe(false);
    expect(document.getElementById('results-card').classList.contains('hidden')).toBe(false);
    expect(document.getElementById('results-body').innerHTML.length).toBeGreaterThan(0);
    expect(document.getElementById('results-placeholder').classList.contains('hidden')).toBe(true);
  });

  it('reveals the quota banner on a degraded envelope', async () => {
    sessionStorage.setItem('ps_appState', JSON.stringify({
      v: 1,
      data: {
        model: { title: 'X', tasks: [], flows: [] },
        taskCfg: {},
        aiChosenKeys: [],
        userOverriddenKeys: [],
      },
      degraded: true,
    }));

    vi.resetModules();
    await import('../main.js');
    await new Promise((r) => setTimeout(r, 0));

    expect(document.getElementById('session-storage-warning').classList.contains('hidden')).toBe(false);
  });

  it('restores #gen-throughput value and reapplies its ai-chosen highlight', async () => {
    sessionStorage.setItem('ps_appState', JSON.stringify({
      v: 1,
      data: {
        model: { title: 'M', tasks: [], flows: [] },
        lastParameterSet: { throughput_per_hour: 7 },
        taskCfg: {},
        aiChosenKeys: ['general:throughput'],
        userOverriddenKeys: [],
        aiValues: { 'general:throughput': '7' },
      },
    }));

    vi.resetModules();
    await import('../main.js');
    await new Promise((r) => setTimeout(r, 0));

    const throughputEl = document.getElementById('gen-throughput');
    expect(throughputEl.value).toBe('7');
    expect(throughputEl.classList.contains('ai-chosen')).toBe(true);
  });

  it('is a no-op when no envelope is present', async () => {
    vi.resetModules();
    await import('../main.js');
    await new Promise((r) => setTimeout(r, 0));

    // No envelope → params-card stays hidden (the initial DOM state).
    expect(document.getElementById('params-card').classList.contains('hidden')).toBe(true);
    expect(document.getElementById('session-storage-warning').classList.contains('hidden')).toBe(true);
  });

  it('pagehide flushes the pending debounced save before navigation tears the page down', async () => {
    vi.resetModules();
    await import('../main.js');
    await new Promise((r) => setTimeout(r, 0));

    const { state, markStateDirty } = await import('../state.js');
    state.model = { title: 'mid-edit' };
    markStateDirty(); // pending — debounce hasn't fired yet

    // No save should have landed.
    expect(sessionStorage.getItem('ps_appState')).toBeNull();

    // Simulate the user clicking Settings: browser fires pagehide.
    window.dispatchEvent(new Event('pagehide'));

    // Synchronous flush must have run; the envelope is now in storage.
    const stored = JSON.parse(sessionStorage.getItem('ps_appState'));
    expect(stored.v).toBe(1);
    expect(stored.data.model).toEqual({ title: 'mid-edit' });
  });
});

// ─── resetSimulatorApp ───────────────────────────────
describe('resetSimulatorApp', () => {
  beforeEach(() => {
    // Add elements not in the shared DOM
    document.body.innerHTML += `
      <input id="gen-runs" value="99">
      <div id="generator-status" class="agent-status-chip is-idle"><span id="generator-status-value">Idle</span></div>
      <div id="validator-status" class="agent-status-chip is-idle"><span id="validator-status-value">Idle</span></div>
    `;
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  it('cancel on confirm leaves post-upload cards visible', async () => {
    vi.resetModules();
    await import('../main.js');

    // Make params-card visible
    document.getElementById('params-card').classList.remove('hidden');

    globalThis.confirm = vi.fn(() => false);
    globalThis.resetSimulatorApp();

    expect(document.getElementById('params-card').classList.contains('hidden')).toBe(false);
  });

  it('confirmed reset hides post-upload cards', async () => {
    vi.resetModules();
    await import('../main.js');

    // Make several post-upload cards visible
    document.getElementById('analysis-card').classList.remove('hidden');
    document.getElementById('params-card').classList.remove('hidden');
    document.getElementById('reasoning-card').classList.remove('hidden');
    document.getElementById('results-card').classList.remove('hidden');

    globalThis.confirm = vi.fn(() => true);
    globalThis.resetSimulatorApp();

    expect(document.getElementById('analysis-card').classList.contains('hidden')).toBe(true);
    expect(document.getElementById('params-card').classList.contains('hidden')).toBe(true);
    expect(document.getElementById('reasoning-card').classList.contains('hidden')).toBe(true);
    expect(document.getElementById('results-card').classList.contains('hidden')).toBe(true);
  });

  it('confirmed reset keeps upload-card visible', async () => {
    vi.resetModules();
    await import('../main.js');

    globalThis.confirm = vi.fn(() => true);
    globalThis.resetSimulatorApp();

    expect(document.getElementById('upload-card').classList.contains('hidden')).toBe(false);
  });

  it('confirmed reset disables upload button and clears label', async () => {
    vi.resetModules();
    await import('../main.js');

    const btn = document.getElementById('upload-btn');
    btn.disabled = false;
    btn.textContent = '✓ Parsed';

    globalThis.confirm = vi.fn(() => true);
    globalThis.resetSimulatorApp();

    expect(btn.disabled).toBe(true);
    expect(btn.textContent).toBe('Analyze & Continue →');
  });

  it('confirmed reset restores default gen-runs and gen-throughput values', async () => {
    vi.resetModules();
    await import('../main.js');

    document.getElementById('gen-runs').value = '99';
    document.getElementById('gen-throughput').value = '42';

    globalThis.confirm = vi.fn(() => true);
    globalThis.resetSimulatorApp();

    expect(document.getElementById('gen-runs').value).toBe('10');
    expect(document.getElementById('gen-throughput').value).toBe('5');
  });

  it('confirmed reset restores collapsed cards to expanded state with ▾ chevron', async () => {
    vi.resetModules();
    await import('../main.js');

    // Collapse upload-card via toggleCard
    globalThis.toggleCard('upload-card');
    expect(document.getElementById('upload-card').classList.contains('collapsed')).toBe(true);

    globalThis.confirm = vi.fn(() => true);
    globalThis.resetSimulatorApp();

    const card = document.getElementById('upload-card');
    const chevron = card.querySelector('.card-collapse-btn');
    const toggle = card.querySelector('.card-hd');
    expect(card.classList.contains('collapsed')).toBe(false);
    // CSS rotation removed; chevron always contains ▾
    expect(chevron.textContent).toBe('▾');
    expect(toggle.getAttribute('aria-expanded')).toBe('true');
    expect(toggle.title).toBe('Collapse');
  });

  it('confirmed reset clears source and xml file name hints', async () => {
    vi.resetModules();
    await import('../main.js');

    const sourceName = document.getElementById('source-name');
    sourceName.textContent = '✓ process.md';
    sourceName.classList.remove('hidden');
    document.getElementById('dz-source').classList.add('ok');

    globalThis.confirm = vi.fn(() => true);
    globalThis.resetSimulatorApp();

    expect(sourceName.textContent).toBe('');
    expect(sourceName.classList.contains('hidden')).toBe(true);
    expect(document.getElementById('dz-source').classList.contains('ok')).toBe(false);
  });
});
