import { describe, it, expect, beforeEach, vi } from 'vitest';

const SETTINGS_HTML = `
  <select id="model-picker-select"></select>
  <span id="model-picker-status" class="hidden"></span>
  <select id="settings-inference-select"></select>
  <span id="settings-inference-status"></span>
  <select id="settings-embedding-select"></select>
  <span id="settings-embedding-status"></span>
  <input type="checkbox" id="settings-analyser-parallel">
  <input type="text" id="settings-actor-agent-name">
  <textarea id="settings-actor-agent-instructions"></textarea>
  <input type="text" id="settings-structure-agent-name">
  <textarea id="settings-structure-agent-instructions"></textarea>
  <input type="text" id="settings-flow-agent-name">
  <textarea id="settings-flow-agent-instructions"></textarea>
  <input type="text" id="settings-data-agent-name">
  <textarea id="settings-data-agent-instructions"></textarea>
  <input type="text" id="settings-reporter-agent-name">
  <textarea id="settings-reporter-agent-instructions"></textarea>
  <textarea id="settings-analyser-template"></textarea>
  <button id="settings-analyser-save" type="button">Save analyser settings</button>
  <button id="settings-analyser-reset" type="button">Reset analyser settings</button>
  <div id="settings-analyser-status"></div>
  <div id="toast" class="hidden"></div>
  <input type="radio" name="sim-engine" id="sim-engine-des" value="des">
  <input type="radio" name="sim-engine" id="sim-engine-agentic" value="agentic">
  <div id="agentic-gateway-mode-row" class="setting-row" style="margin-left:1.5rem">
    <label>
      <input type="checkbox" id="agentic-gateway-mode-thinking" checked>
      Use chain-of-thought reasoning for gateway decisions
    </label>
  </div>
  <div id="agentic-refusal-row">
    <input type="checkbox" id="agentic-refusal-enabled">
  </div>
  <div id="agentic-pace-row">
    <input type="checkbox" id="agentic-pace-enabled">
  </div>
  <div id="agentic-narration-row">
    <input type="checkbox" id="agentic-narration-enabled">
  </div>
  <div id="agentic-budget-row">
    <input type="number" id="agentic-vram-gb">
    <span id="agentic-recommendation"></span>
    <input type="number" id="agentic-num-ctx">
    <input type="number" id="agentic-think-budget">
  </div>
  <div id="agentic-realism-row">
    <input type="range" id="agentic-realism-strength" min="0" max="1" step="0.05">
    <span id="agentic-realism-value"></span>
  </div>
`;

const settingsResponse = {
  parallel_execution: true,
  actor_agent: {
    name: 'Actors',
    instructions: 'Actor instructions',
  },
  structure_agent: {
    name: 'Structure',
    instructions: 'Structure instructions',
  },
  flow_agent: {
    name: 'Flow',
    instructions: 'Flow instructions',
  },
  data_agent: {
    name: 'Data',
    instructions: 'Data instructions',
  },
  reporter_agent: {
    name: 'Reporter',
    instructions: 'Reporter instructions',
  },
  template_markdown: '# Template',
};

describe('settings page', () => {
  beforeEach(() => {
    vi.resetModules();
    vi.restoreAllMocks();
    localStorage.clear();
    document.body.innerHTML = SETTINGS_HTML;
    globalThis.fetch = vi.fn((url, options) => {
      if (url === '/api/config') {
        return Promise.resolve({
          ok: true,
          json: () => Promise.resolve({ model: 'llama3', embedding_model: 'nomic-embed-text' }),
        });
      }
      if (url === '/api/ollama/models') {
        return Promise.resolve({
          ok: true,
          text: () =>
            Promise.resolve(
              JSON.stringify({
                inference_models: ['llama3'],
                embedding_models: ['nomic-embed-text'],
                current_model: 'llama3',
                current_embedding_model: 'nomic-embed-text',
              })
            ),
        });
      }
      if (url === '/api/analyser/settings') {
        if (options?.method === 'POST') {
          return Promise.resolve({
            ok: true,
            json: () => Promise.resolve(JSON.parse(options.body)),
          });
        }
        return Promise.resolve({
          ok: true,
          json: () => Promise.resolve(settingsResponse),
        });
      }
      if (url === '/api/analyser/settings/reset') {
        return Promise.resolve({
          ok: true,
          json: () => Promise.resolve(settingsResponse),
        });
      }
      if (url === '/api/config/embedding-model') {
        return Promise.resolve({
          ok: true,
          json: () => Promise.resolve({ model: 'nomic-embed-text' }),
        });
      }
      if (url === '/api/config/model' && options?.method === 'POST') {
        return Promise.resolve({
          ok: true,
          text: () => Promise.resolve(JSON.stringify({ model: 'llama3' })),
        });
      }
      throw new Error(`Unexpected fetch: ${url}`);
    });
  });

  it('loads actor and data agent settings into the form', async () => {
    await import('../settings.js');

    await vi.waitFor(() => {
      const field = document.getElementById('settings-actor-agent-name');
      if (field.value !== 'Actors') throw new Error('actor settings not loaded');
    });

    expect(document.getElementById('settings-actor-agent-instructions').value).toBe('Actor instructions');
    expect(document.getElementById('settings-structure-agent-name').value).toBe('Structure');
    expect(document.getElementById('settings-data-agent-name').value).toBe('Data');
  });

  it('submits actor and data agent settings when saving', async () => {
    await import('../settings.js');

    await vi.waitFor(() => {
      const field = document.getElementById('settings-actor-agent-name');
      if (!field.value) throw new Error('actor settings not loaded');
    });

    document.getElementById('settings-actor-agent-name').value = 'Custom Actors';
    document.getElementById('settings-actor-agent-instructions').value = 'Custom actor instructions';
    document.getElementById('settings-data-agent-name').value = 'Custom Data';
    document.getElementById('settings-data-agent-instructions').value = 'Custom data instructions';
    document.getElementById('settings-analyser-save').click();

    await vi.waitFor(() => {
      const saveCall = globalThis.fetch.mock.calls.find(([url, opts]) => url === '/api/analyser/settings' && opts?.method === 'POST');
      if (!saveCall) throw new Error('save not called');
    });

    const [, options] = globalThis.fetch.mock.calls.find(([url, opts]) => url === '/api/analyser/settings' && opts?.method === 'POST');
    const payload = JSON.parse(options.body);
    expect(payload.actor_agent).toEqual({
      name: 'Custom Actors',
      instructions: 'Custom actor instructions',
    });
    expect(payload.data_agent).toEqual({
      name: 'Custom Data',
      instructions: 'Custom data instructions',
    });
    expect(payload.reporter_agent.name).toBe('Reporter');
  });

  // ───────────────────────────────────────────────────────────────
  // renderSelect — empty-list / "None" / no-models branches
  // ───────────────────────────────────────────────────────────────
  it('falls back to "No models found" when refreshModelList yields no inference models', async () => {
    globalThis.fetch = vi.fn((url, options) => {
      if (url === '/api/config') {
        return Promise.resolve({
          ok: true,
          json: () => Promise.resolve({ model: null, embedding_model: null }),
        });
      }
      if (url === '/api/ollama/models') {
        return Promise.resolve({
          ok: true,
          text: () => Promise.resolve(JSON.stringify({
            inference_models: [],
            embedding_models: [],
            current_model: null,
            current_embedding_model: null,
          })),
        });
      }
      if (url === '/api/analyser/settings' && !options?.method) {
        return Promise.resolve({ ok: true, json: () => Promise.resolve(settingsResponse) });
      }
      throw new Error(`Unexpected fetch: ${url}`);
    });

    await import('../settings.js');

    await vi.waitFor(() => {
      const select = document.getElementById('settings-inference-select');
      if (!select.firstChild) throw new Error('inference select not yet rendered');
    });

    const inferenceSelect = document.getElementById('settings-inference-select');
    expect(inferenceSelect.children.length).toBe(1);
    expect(inferenceSelect.firstChild.textContent).toBe('No models found');
    expect(inferenceSelect.firstChild.disabled).toBe(true);

    // Embedding select uses allowNone=true — should still have the "None" option
    // even when the embedding-model list is empty.
    const embeddingSelect = document.getElementById('settings-embedding-select');
    const optionTexts = [...embeddingSelect.children].map((o) => o.textContent);
    expect(optionTexts).toContain('None');
  });

  // ───────────────────────────────────────────────────────────────
  // Inference + embedding change handlers
  // ───────────────────────────────────────────────────────────────
  it('POSTs the inference model when the inference select changes', async () => {
    await import('../settings.js');

    await vi.waitFor(() => {
      const select = document.getElementById('settings-inference-select');
      if (select.children.length === 0) throw new Error('inference options not loaded');
    });

    const select = document.getElementById('settings-inference-select');
    // Force a different value so applyModelSelection is not short-circuited
    // by the equality check against the already-loaded current model.
    const opt = document.createElement('option');
    opt.value = 'mistral';
    opt.textContent = 'mistral';
    select.appendChild(opt);
    select.value = 'mistral';
    select.dispatchEvent(new Event('change'));

    await vi.waitFor(() => {
      const call = globalThis.fetch.mock.calls.find(
        ([url, opts]) => url === '/api/config/model' && opts?.method === 'POST',
      );
      if (!call) throw new Error('inference POST not yet seen');
    });
    const [, options] = globalThis.fetch.mock.calls.find(
      ([url, opts]) => url === '/api/config/model' && opts?.method === 'POST',
    );
    expect(JSON.parse(options.body)).toEqual({ model: 'mistral' });
  });

  it('POSTs and clears status when the embedding select changes successfully', async () => {
    await import('../settings.js');

    await vi.waitFor(() => {
      const select = document.getElementById('settings-embedding-select');
      if (select.children.length === 0) throw new Error('embedding options not loaded');
    });

    const select = document.getElementById('settings-embedding-select');
    const opt = document.createElement('option');
    opt.value = 'qwen3-embedding:4b';
    opt.textContent = 'qwen3-embedding:4b';
    select.appendChild(opt);
    select.value = 'qwen3-embedding:4b';
    select.dispatchEvent(new Event('change'));

    await vi.waitFor(() => {
      const call = globalThis.fetch.mock.calls.find(
        ([url, opts]) => url === '/api/config/embedding-model' && opts?.method === 'POST',
      );
      if (!call) throw new Error('embedding POST not yet seen');
    });

    const [, options] = globalThis.fetch.mock.calls.find(
      ([url, opts]) => url === '/api/config/embedding-model' && opts?.method === 'POST',
    );
    expect(JSON.parse(options.body)).toEqual({ model: 'qwen3-embedding:4b' });

    await vi.waitFor(() => {
      const status = document.getElementById('settings-embedding-status');
      if (status.textContent !== '') throw new Error('status not yet cleared');
    });
  });

  it('writes a failure message into the embedding status when the POST fails', async () => {
    const originalFetch = globalThis.fetch;
    globalThis.fetch = vi.fn((url, options) => {
      if (url === '/api/config/embedding-model' && options?.method === 'POST') {
        return Promise.resolve({
          ok: false,
          status: 500,
          json: () => Promise.resolve({ message: 'embed offline' }),
        });
      }
      return originalFetch(url, options);
    });

    await import('../settings.js');

    await vi.waitFor(() => {
      const select = document.getElementById('settings-embedding-select');
      if (select.children.length === 0) throw new Error('embedding options not loaded');
    });

    const select = document.getElementById('settings-embedding-select');
    select.value = '';  // "None" — non-empty change against current 'nomic-embed-text'
    select.dispatchEvent(new Event('change'));

    await vi.waitFor(() => {
      const status = document.getElementById('settings-embedding-status');
      if (!status.textContent || status.textContent === 'Saving…') {
        throw new Error('error status not yet displayed');
      }
    });
    expect(document.getElementById('settings-embedding-status').textContent).toBe('embed offline');
  });

  // ───────────────────────────────────────────────────────────────
  // Save / reset error paths
  // ───────────────────────────────────────────────────────────────
  it('shows a failure message when saving analyser settings POST fails', async () => {
    const originalFetch = globalThis.fetch;
    globalThis.fetch = vi.fn((url, options) => {
      if (url === '/api/analyser/settings' && options?.method === 'POST') {
        return Promise.resolve({
          ok: false,
          status: 503,
          json: () => Promise.resolve({ message: 'server busy' }),
        });
      }
      return originalFetch(url, options);
    });

    await import('../settings.js');

    await vi.waitFor(() => {
      if (!document.getElementById('settings-actor-agent-name').value) {
        throw new Error('initial settings not loaded yet');
      }
    });

    document.getElementById('settings-analyser-save').click();

    await vi.waitFor(() => {
      const text = document.getElementById('settings-analyser-status').textContent;
      if (!text || text === 'Saving…') throw new Error('error status not yet displayed');
    });
    expect(document.getElementById('settings-analyser-status').textContent).toBe('server busy');
  });

  it('repopulates the form when resetting analyser settings', async () => {
    const resetResponse = {
      ...settingsResponse,
      actor_agent: { name: 'Default Actor', instructions: 'Default actor instructions' },
      template_markdown: '# Default template',
    };
    const originalFetch = globalThis.fetch;
    globalThis.fetch = vi.fn((url, options) => {
      if (url === '/api/analyser/settings/reset') {
        return Promise.resolve({ ok: true, json: () => Promise.resolve(resetResponse) });
      }
      return originalFetch(url, options);
    });

    await import('../settings.js');

    await vi.waitFor(() => {
      if (!document.getElementById('settings-actor-agent-name').value) {
        throw new Error('initial settings not loaded yet');
      }
    });

    document.getElementById('settings-analyser-reset').click();

    await vi.waitFor(() => {
      if (document.getElementById('settings-actor-agent-name').value !== 'Default Actor') {
        throw new Error('reset has not yet repopulated the form');
      }
    });
    expect(document.getElementById('settings-analyser-template').value).toBe('# Default template');
  });

  it('shows a failure message when resetting analyser settings fails', async () => {
    const originalFetch = globalThis.fetch;
    globalThis.fetch = vi.fn((url, options) => {
      if (url === '/api/analyser/settings/reset') {
        return Promise.resolve({
          ok: false,
          status: 500,
          json: () => Promise.resolve({ message: 'reset failed' }),
        });
      }
      return originalFetch(url, options);
    });

    await import('../settings.js');

    await vi.waitFor(() => {
      if (!document.getElementById('settings-actor-agent-name').value) {
        throw new Error('initial settings not loaded yet');
      }
    });

    document.getElementById('settings-analyser-reset').click();

    await vi.waitFor(() => {
      const text = document.getElementById('settings-analyser-status').textContent;
      if (!text || text === 'Resetting…') throw new Error('error status not yet displayed');
    });
    expect(document.getElementById('settings-analyser-status').textContent).toBe('reset failed');
  });

  // ───────────────────────────────────────────────────────────────
  // Engine selector — localStorage persistence and default
  // ───────────────────────────────────────────────────────────────
  it('persists agentic selection to localStorage when agentic radio is clicked', async () => {
    localStorage.removeItem('ps_simEngine');
    await import('../settings.js');

    const agenticRadio = document.getElementById('sim-engine-agentic');
    agenticRadio.checked = true;
    agenticRadio.dispatchEvent(new Event('change', { bubbles: true }));

    expect(localStorage.getItem('ps_simEngine')).toBe('agentic');
  });

  it('defaults to DES and sets state.simEngine to des when localStorage is empty', async () => {
    localStorage.removeItem('ps_simEngine');
    const { state } = await import('../state.js');

    await import('../settings.js');

    const desRadio = document.getElementById('sim-engine-des');
    expect(desRadio.checked).toBe(true);
    expect(state.simEngine).toBe('des');
  });

  it('restores agentic selection from localStorage on init', async () => {
    localStorage.setItem('ps_simEngine', 'agentic');
    const { state } = await import('../state.js');

    await import('../settings.js');

    const agenticRadio = document.getElementById('sim-engine-agentic');
    expect(agenticRadio.checked).toBe(true);
    expect(state.simEngine).toBe('agentic');
  });

  it('defaults to DES when localStorage reads throw', async () => {
    vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => {
      throw new DOMException('storage unavailable', 'SecurityError');
    });

    const { state } = await import('../state.js');
    await import('../settings.js');

    const desRadio = document.getElementById('sim-engine-des');
    expect(desRadio.checked).toBe(true);
    expect(state.simEngine).toBe('des');
  });

  it('updates state when localStorage writes throw', async () => {
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new DOMException('storage unavailable', 'SecurityError');
    });

    const { state } = await import('../state.js');
    await import('../settings.js');

    const agenticRadio = document.getElementById('sim-engine-agentic');
    agenticRadio.checked = true;
    agenticRadio.dispatchEvent(new Event('change', { bubbles: true }));

    expect(state.simEngine).toBe('agentic');
  });

  // ───────────────────────────────────────────────────────────────
  // Agentic phase controls
  // ───────────────────────────────────────────────────────────────
  it('initializes agentic phase controls from storage and shows rows for the agentic engine', async () => {
    localStorage.setItem('ps_simEngine', 'agentic');
    localStorage.setItem('ps_agenticRefusalEnabled', 'true');
    localStorage.setItem('ps_agenticPaceEnabled', 'true');
    localStorage.setItem('ps_agenticNarrationEnabled', 'true');
    localStorage.setItem('ps_agenticNumCtx', '8192');
    localStorage.setItem('ps_agenticThinkBudget', '2048');
    localStorage.setItem('ps_agenticRealismStrength', '0.75');

    const { state } = await import('../state.js');
    await import('../settings.js');

    expect(document.getElementById('agentic-refusal-enabled').checked).toBe(true);
    expect(document.getElementById('agentic-pace-enabled').checked).toBe(true);
    expect(document.getElementById('agentic-narration-enabled').checked).toBe(true);
    expect(document.getElementById('agentic-num-ctx').value).toBe('8192');
    expect(document.getElementById('agentic-think-budget').value).toBe('2048');
    expect(document.getElementById('agentic-realism-strength').value).toBe('0.75');
    expect(document.getElementById('agentic-realism-value').textContent).toBe('0.75');
    expect(document.getElementById('agentic-budget-row').style.display).toBe('');
    expect(document.getElementById('agentic-realism-row').style.display).toBe('');
    expect(state.agenticRefusalEnabled).toBe(true);
    expect(state.agenticPaceEnabled).toBe(true);
    expect(state.agenticNarrationEnabled).toBe(true);
    expect(state.agenticNumCtx).toBe(8192);
    expect(state.agenticThinkBudget).toBe(2048);
    expect(state.agenticRealismStrength).toBe(0.75);
  });

  it('persists agentic checkboxes, budget inputs, and realism slider changes', async () => {
    const { state } = await import('../state.js');
    await import('../settings.js');

    const refusal = document.getElementById('agentic-refusal-enabled');
    refusal.checked = true;
    refusal.dispatchEvent(new Event('change'));
    expect(localStorage.getItem('ps_agenticRefusalEnabled')).toBe('true');
    expect(state.agenticRefusalEnabled).toBe(true);

    const pace = document.getElementById('agentic-pace-enabled');
    pace.checked = true;
    pace.dispatchEvent(new Event('change'));
    expect(localStorage.getItem('ps_agenticPaceEnabled')).toBe('true');

    const narration = document.getElementById('agentic-narration-enabled');
    narration.checked = true;
    narration.dispatchEvent(new Event('change'));
    expect(localStorage.getItem('ps_agenticNarrationEnabled')).toBe('true');

    const ctx = document.getElementById('agentic-num-ctx');
    ctx.value = '4096';
    ctx.dispatchEvent(new Event('change'));
    expect(state.agenticNumCtx).toBe(4096);
    expect(localStorage.getItem('ps_agenticNumCtx')).toBe('4096');

    ctx.value = '-1';
    ctx.dispatchEvent(new Event('change'));
    expect(ctx.value).toBe('4096');

    ctx.value = '';
    ctx.dispatchEvent(new Event('change'));
    expect(state.agenticNumCtx).toBeUndefined();
    expect(localStorage.getItem('ps_agenticNumCtx')).toBeNull();

    const slider = document.getElementById('agentic-realism-strength');
    slider.value = '0.95';
    slider.dispatchEvent(new Event('input'));
    expect(state.agenticRealismStrength).toBe(0.95);
    expect(document.getElementById('agentic-realism-value').textContent).toBe('0.95');
    expect(localStorage.getItem('ps_agenticRealismStrength')).toBe('0.95');
  });

  it('prefills blank budgets from VRAM recommendations and clears invalid VRAM input', async () => {
    const { state } = await import('../state.js');
    await import('../settings.js');

    const vram = document.getElementById('agentic-vram-gb');
    const ctx = document.getElementById('agentic-num-ctx');
    const pred = document.getElementById('agentic-think-budget');
    const rec = document.getElementById('agentic-recommendation');

    vram.value = '8';
    vram.dispatchEvent(new Event('change'));
    expect(rec.textContent).toContain('num_ctx=4096');
    expect(ctx.value).toBe('4096');
    expect(pred.value).toBe('2048');
    expect(state.vramGb).toBe(8);

    vram.value = '7.5';
    vram.dispatchEvent(new Event('change'));
    expect(vram.value).toBe('8');

    vram.value = '';
    vram.dispatchEvent(new Event('change'));
    expect(state.vramGb).toBeUndefined();
    expect(rec.textContent).toBe('');
    expect(localStorage.getItem('ps_vramGb')).toBeNull();
  });

  it('covers recommendation ranges and storage failures for agentic controls', async () => {
    const { state } = await import('../state.js');
    await import('../settings.js');

    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new DOMException('storage unavailable', 'SecurityError');
    });
    vi.spyOn(Storage.prototype, 'removeItem').mockImplementation(() => {
      throw new DOMException('storage unavailable', 'SecurityError');
    });

    const refusal = document.getElementById('agentic-refusal-enabled');
    refusal.checked = true;
    refusal.dispatchEvent(new Event('change'));
    expect(state.agenticRefusalEnabled).toBe(true);

    const ctx = document.getElementById('agentic-num-ctx');
    ctx.value = '1024';
    ctx.dispatchEvent(new Event('change'));
    expect(state.agenticNumCtx).toBe(1024);
    ctx.value = '';
    ctx.dispatchEvent(new Event('change'));
    expect(state.agenticNumCtx).toBeUndefined();

    const slider = document.getElementById('agentic-realism-strength');
    slider.type = 'text';
    slider.value = 'abc';
    slider.dispatchEvent(new Event('input'));
    expect(state.agenticRealismStrength).toBe(0.5);
    slider.value = '2';
    slider.dispatchEvent(new Event('input'));
    expect(state.agenticRealismStrength).toBe(1);

    const vram = document.getElementById('agentic-vram-gb');
    const ctxInput = document.getElementById('agentic-num-ctx');
    const predInput = document.getElementById('agentic-think-budget');
    const rec = document.getElementById('agentic-recommendation');
    for (const [gb, ctxValue, predValue] of [
      ['3', '', ''],
      ['16', '4096', '4096'],
      ['24', '8192', '4096'],
      ['32', '16384', '8192'],
      ['48', '32768', '8192'],
    ]) {
      ctxInput.value = '';
      predInput.value = '';
      vram.value = gb;
      vram.dispatchEvent(new Event('change'));
      expect(ctxInput.value).toBe(ctxValue);
      expect(predInput.value).toBe(predValue);
    }
    expect(rec.textContent).toContain('comfortable headroom');
  });

  it('loads sparse analyser settings and saves an empty fallback payload when form fields are absent', async () => {
    let savePayload = null;
    globalThis.fetch = vi.fn((url, options) => {
      if (url === '/api/config') {
        return Promise.resolve({ ok: true, json: () => Promise.resolve({ model: null, embedding_model: null }) });
      }
      if (url === '/api/ollama/models') {
        return Promise.resolve({ ok: true, text: () => Promise.resolve(JSON.stringify({ inference_models: [], embedding_models: [] })) });
      }
      if (url === '/api/analyser/settings' && options?.method === 'POST') {
        savePayload = JSON.parse(options.body);
        return Promise.resolve({ ok: true, json: () => Promise.resolve(savePayload) });
      }
      if (url === '/api/analyser/settings') {
        return Promise.resolve({ ok: true, json: () => Promise.resolve({ parallel_execution: false }) });
      }
      throw new Error(`Unexpected fetch: ${url}`);
    });

    await import('../settings.js');
    await vi.waitFor(() => {
      if (document.getElementById('settings-analyser-status').textContent !== '') {
        throw new Error('settings not loaded');
      }
    });

    for (const id of [
      'settings-analyser-parallel',
      'settings-actor-agent-name', 'settings-actor-agent-instructions',
      'settings-structure-agent-name', 'settings-structure-agent-instructions',
      'settings-flow-agent-name', 'settings-flow-agent-instructions',
      'settings-data-agent-name', 'settings-data-agent-instructions',
      'settings-reporter-agent-name', 'settings-reporter-agent-instructions',
      'settings-analyser-template',
    ]) {
      document.getElementById(id)?.remove();
    }

    document.getElementById('settings-analyser-save').click();
    await vi.waitFor(() => {
      if (!savePayload) throw new Error('save payload not captured');
    });

    expect(savePayload.parallel_execution).toBe(false);
    expect(savePayload.actor_agent).toEqual({ name: '', instructions: '' });
    expect(savePayload.reporter_agent).toEqual({ name: '', instructions: '' });
    expect(savePayload.template_markdown).toBe('');
  });

  // ───────────────────────────────────────────────────────────────
  // Initial load failure
  // ───────────────────────────────────────────────────────────────
  it('marks all status fields as failed when initial loadAnalyserSettings rejects', async () => {
    globalThis.fetch = vi.fn((url) => {
      if (url === '/api/config') {
        return Promise.resolve({
          ok: true,
          json: () => Promise.resolve({ model: 'llama3', embedding_model: 'nomic-embed-text' }),
        });
      }
      if (url === '/api/ollama/models') {
        return Promise.resolve({
          ok: true,
          text: () => Promise.resolve(JSON.stringify({
            inference_models: ['llama3'],
            embedding_models: ['nomic-embed-text'],
            current_model: 'llama3',
            current_embedding_model: 'nomic-embed-text',
          })),
        });
      }
      if (url === '/api/analyser/settings') {
        return Promise.resolve({
          ok: false,
          status: 500,
          json: () => Promise.resolve({ message: 'analyser offline' }),
        });
      }
      throw new Error(`Unexpected fetch: ${url}`);
    });

    await import('../settings.js');

    await vi.waitFor(() => {
      const text = document.getElementById('settings-analyser-status').textContent;
      if (text !== 'Failed to load analyser settings') {
        throw new Error('analyser status not yet set to failure');
      }
    });
    expect(document.getElementById('settings-inference-status').textContent).toBe('Failed to load models');
    expect(document.getElementById('settings-embedding-status').textContent).toBe('Failed to load models');
  });
});

// ───────────────────────────────────────────────────────────────
// Agentic gateway mode toggle
// ───────────────────────────────────────────────────────────────
describe('agentic gateway mode toggle', () => {
  beforeEach(() => {
    vi.resetModules();
    vi.restoreAllMocks();
    document.body.innerHTML = SETTINGS_HTML;
    localStorage.clear();
    globalThis.fetch = vi.fn((url, options) => {
      if (url === '/api/config') {
        return Promise.resolve({
          ok: true,
          json: () => Promise.resolve({ model: 'llama3', embedding_model: 'nomic-embed-text' }),
        });
      }
      if (url === '/api/ollama/models') {
        return Promise.resolve({
          ok: true,
          text: () => Promise.resolve(JSON.stringify({
            inference_models: ['llama3'],
            embedding_models: ['nomic-embed-text'],
            current_model: 'llama3',
            current_embedding_model: 'nomic-embed-text',
          })),
        });
      }
      if (url === '/api/analyser/settings') {
        return Promise.resolve({ ok: true, json: () => Promise.resolve(settingsResponse) });
      }
      throw new Error(`Unexpected fetch: ${url}`);
    });
  });

  it('defaults to think_on when no localStorage value', async () => {
    const { state } = await import('../state.js');
    await import('../settings.js');

    const checkbox = document.getElementById('agentic-gateway-mode-thinking');
    expect(checkbox.checked).toBe(true);
    expect(state.agenticGatewayMode).toBe('think_on');
  });

  it('persists think_off when checkbox is unchecked', async () => {
    const { state } = await import('../state.js');
    await import('../settings.js');

    const checkbox = document.getElementById('agentic-gateway-mode-thinking');
    checkbox.checked = false;
    checkbox.dispatchEvent(new Event('change'));

    expect(localStorage.getItem('ps_agenticGatewayMode')).toBe('think_off');
    expect(state.agenticGatewayMode).toBe('think_off');
  });

  it('row is hidden when engine = DES, visible when engine = Agentic', async () => {
    localStorage.setItem('ps_simEngine', 'des');
    await import('../settings.js');

    const row = document.getElementById('agentic-gateway-mode-row');
    // DES is selected — row should be hidden
    expect(row.style.display).toBe('none');

    // Switch to agentic
    const agenticRadio = document.getElementById('sim-engine-agentic');
    agenticRadio.checked = true;
    agenticRadio.dispatchEvent(new Event('change', { bubbles: true }));

    expect(row.style.display).toBe('');
  });
});
