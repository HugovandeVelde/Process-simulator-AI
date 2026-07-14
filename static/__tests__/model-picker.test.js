import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { state } from '../state.js';
import { initModelPicker, applyModelSelection } from '../model-picker.js';

beforeEach(() => {
  state.currentModel = null;
  state.availableModels = [];
  state.modelPickerLoading = false;
  state.modelPickerError = '';

  document.body.innerHTML = `
    <select id="model-picker-select"></select>
    <span id="model-picker-status" class="hidden"></span>
    <div id="toast" class="hidden"></div>
  `;

  vi.restoreAllMocks();
});

describe('initModelPicker', () => {
  it('renders loading state initially and fires API calls', () => {
    // Mock fetch for both API calls
    globalThis.fetch = vi.fn()
      .mockResolvedValueOnce({
        ok: true,
        json: () => Promise.resolve({ model: 'llama3' }),
      })
      .mockResolvedValueOnce({
        ok: true,
        text: () => Promise.resolve(JSON.stringify({
          inference_models: ['llama3', 'mistral'],
          embedding_models: [],
          current_model: 'llama3',
        })),
      });

    initModelPicker();

    // Should have fired the API calls
    expect(globalThis.fetch).toHaveBeenCalled();
  });

  it('does nothing when select element is missing', () => {
    document.body.innerHTML = '';
    expect(() => initModelPicker()).not.toThrow();
  });
});

describe('model picker rendering', () => {
  it('shows loading state', () => {
    state.modelPickerLoading = true;
    // Import the module to trigger render
    globalThis.fetch = vi.fn().mockResolvedValue({
      ok: true,
      json: () => Promise.resolve({}),
      text: () => Promise.resolve('{}'),
    });

    initModelPicker();
    // The select should be disabled during loading
    const select = document.getElementById('model-picker-select');
    expect(select.disabled).toBe(true);
  });

  it('shows error state when API fails', async () => {
    globalThis.fetch = vi.fn()
      .mockResolvedValueOnce({
        ok: false,
        status: 500,
        json: () => Promise.reject(new Error('fail')),
        text: () => Promise.resolve('Internal Error'),
      })
      .mockResolvedValueOnce({
        ok: false,
        status: 500,
        text: () => Promise.resolve('Internal Error'),
      });

    initModelPicker();

    // Wait for async error rendering
    await vi.waitFor(() => {
      const status = document.getElementById('model-picker-status');
      if (!status.textContent) throw new Error('not ready');
    }, { timeout: 1000 }).catch(() => {});

    const status = document.getElementById('model-picker-status');
    expect(status.textContent).toBeTruthy();
  });

  it('renders available models after successful load', async () => {
    globalThis.fetch = vi.fn()
      .mockResolvedValueOnce({
        ok: true,
        json: () => Promise.resolve({ model: 'llama3' }),
      })
      .mockResolvedValueOnce({
        ok: true,
        text: () => Promise.resolve(JSON.stringify({
          inference_models: ['llama3', 'mistral'],
          embedding_models: [],
          current_model: 'llama3',
        })),
      });

    initModelPicker();

    await vi.waitFor(() => {
      const select = document.getElementById('model-picker-select');
      if (select.options.length < 2) throw new Error('not ready');
    }, { timeout: 1000 });

    const select = document.getElementById('model-picker-select');
    expect(select.options.length).toBeGreaterThanOrEqual(2);
  });
});

// ─── onSelectChange (via select event) ────────────────
describe('onSelectChange', () => {
  beforeEach(() => {
    state.currentModel = 'llama3';
    state.availableModels = ['llama3', 'mistral'];
    state.modelPickerLoading = false;
    state.modelPickerError = '';
  });

  it('no-ops when same model selected', async () => {
    globalThis.fetch = vi.fn();
    initModelPicker();

    const select = document.getElementById('model-picker-select');
    select.value = 'llama3';
    select.dispatchEvent(new Event('change'));

    // fetch should not have been called for model change
    // (only the init fetch calls are expected, not a PATCH/POST)
    const postCalls = (globalThis.fetch.mock?.calls || []).filter(
      ([, opts]) => opts?.method === 'POST'
    );
    expect(postCalls.length).toBe(0);
  });

  it('updates model and shows toast on successful change', async () => {
    globalThis.fetch = vi.fn().mockResolvedValueOnce({
      ok: true,
      text: () => Promise.resolve(JSON.stringify({ model: 'mistral' })),
    });

    await applyModelSelection('mistral');

    expect(globalThis.fetch).toHaveBeenCalledWith('/api/config/model', expect.objectContaining({
      method: 'POST',
    }));
    expect(state.currentModel).toBe('mistral');
    expect(state.modelPickerError).toBe('');
  });

  it('sets error on failed model change', async () => {
    globalThis.fetch = vi.fn().mockResolvedValueOnce({
      ok: false,
      status: 500,
      text: () => Promise.resolve(JSON.stringify({ error: 'Model not found' })),
    });

    await applyModelSelection('mistral');

    expect(state.modelPickerError).toContain('Model not found');
  });

  it('still updates via DOM change event wiring', async () => {
    globalThis.fetch = vi.fn()
      .mockResolvedValueOnce({ ok: true, json: () => Promise.resolve({ model: 'llama3' }) })
      .mockResolvedValueOnce({
        ok: true,
        text: () => Promise.resolve(JSON.stringify({ inference_models: ['llama3', 'mistral'], embedding_models: [], current_model: 'llama3' })),
      })
      .mockResolvedValueOnce({
        ok: true,
        text: () => Promise.resolve(JSON.stringify({ model: 'mistral' })),
      });

    initModelPicker();

    await vi.waitFor(() => {
      const select = document.getElementById('model-picker-select');
      if (select.options.length < 2) throw new Error('not ready');
    }, { timeout: 1000 });

    const select = document.getElementById('model-picker-select');
    select.value = 'mistral';
    select.dispatchEvent(new Event('change'));

    await vi.waitFor(() => {
      if (state.currentModel !== 'mistral') throw new Error('not updated');
    }, { timeout: 1000 });

    expect(state.currentModel).toBe('mistral');
  });
});
