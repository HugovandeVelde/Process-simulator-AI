import {
  SIM_ENGINE_STORAGE_KEY, readStoredSimEngine, state,
  AGENTIC_GATEWAY_MODE_STORAGE_KEY, readStoredAgenticGatewayMode,
  AGENTIC_REFUSAL_ENABLED_STORAGE_KEY, readStoredAgenticRefusalEnabled,
  AGENTIC_PACE_ENABLED_STORAGE_KEY, readStoredAgenticPaceEnabled,
  AGENTIC_NARRATION_ENABLED_STORAGE_KEY, readStoredAgenticNarrationEnabled,
  AGENTIC_CACHE_ENABLED_STORAGE_KEY, readStoredAgenticCacheEnabled,
  AGENTIC_NUM_CTX_STORAGE_KEY, AGENTIC_THINK_BUDGET_STORAGE_KEY, VRAM_GB_STORAGE_KEY,
  AGENTIC_REALISM_STRENGTH_STORAGE_KEY, readStoredAgenticRealismStrength,
} from './state.js?v=token-usage-1';
import { initModelPicker, applyModelSelection, refreshModelList } from './model-picker.js?v=token-usage-1';
import { toast } from './utils.js?v=token-usage-1';
import { initHealthPills } from './health-pill.js?v=token-usage-1';

// Initialise the header inference model picker (shared with index.html)
initModelPicker();
initHealthPills();

// ─────────────────────────────────────────────────────
// Simulation engine selection — persisted to localStorage
// ─────────────────────────────────────────────────────
function persistSimEngine(engine) {
  try {
    globalThis.localStorage?.setItem(SIM_ENGINE_STORAGE_KEY, engine);
  } catch {
    // Ignore storage restrictions.
  }
}

function loadSimEngineSelection() {
  const engine = readStoredSimEngine();
  state.simEngine = engine;
  const radio = document.querySelector(`input[name="sim-engine"][value="${engine}"]`);
  if (radio) radio.checked = true;
}

function applyAgenticGatewayModeVisibility() {
  const row = document.getElementById('agentic-gateway-mode-row');
  if (!row) return;
  const agenticSelected = document.getElementById('sim-engine-agentic')?.checked === true;
  row.style.display = agenticSelected ? '' : 'none';
}

function initAgenticGatewayModeCheckbox() {
  const checkbox = document.getElementById('agentic-gateway-mode-thinking');
  if (!checkbox) return;
  // Initial state from localStorage
  checkbox.checked = readStoredAgenticGatewayMode() === 'think_on';
  state.agenticGatewayMode = readStoredAgenticGatewayMode();
  // Persist on change
  checkbox.addEventListener('change', () => {
    const mode = checkbox.checked ? 'think_on' : 'think_off';
    state.agenticGatewayMode = mode;
    try { localStorage.setItem(AGENTIC_GATEWAY_MODE_STORAGE_KEY, mode); } catch {}
  });
}

function initSimEngineRadios() {
  document.querySelectorAll('input[name="sim-engine"]').forEach(radio => {
    radio.addEventListener('change', (e) => {
      if (!e.target.checked) return;
      const engine = e.target.value === 'agentic' ? 'agentic' : 'des';
      state.simEngine = engine;
      persistSimEngine(engine);
      applyAgenticGatewayModeVisibility();
      applyAgenticPhase3Visibility();
    });
  });
  loadSimEngineSelection();
}

function initAgenticBooleanCheckbox(checkboxId, storageKey, readFn, stateKey, visibilityRowId = null) {
  const checkbox = document.getElementById(checkboxId);
  if (!checkbox) return;
  checkbox.checked = readFn();
  state[stateKey] = readFn();
  checkbox.addEventListener('change', () => {
    state[stateKey] = checkbox.checked;
    try { localStorage.setItem(storageKey, String(checkbox.checked)); } catch {}
  });
}

function applyAgenticPhase3Visibility() {
  const agenticSelected = document.getElementById('sim-engine-agentic')?.checked === true;
  const rows = [
    'agentic-refusal-row', 'agentic-pace-row', 'agentic-narration-row',
    'agentic-cache-row', 'agentic-budget-row', 'agentic-realism-row',
  ];
  for (const rowId of rows) {
    const row = document.getElementById(rowId);
    if (row) row.style.display = agenticSelected ? '' : 'none';
  }
}

// ─────────────────────────────────────────────────────
// Emergent variables — realism strength slider
// ─────────────────────────────────────────────────────

/**
 * Initialise the realism strength range slider.
 * Reads the initial value from localStorage (default 0.5) and persists
 * changes back. Mirrors the same read/write pattern as the gateway-mode
 * checkbox initialisation above.
 */
function initAgenticRealismSlider() {
  const slider = document.getElementById('agentic-realism-strength');
  const display = document.getElementById('agentic-realism-value');
  if (!slider) return;

  const initial = readStoredAgenticRealismStrength();
  slider.value = String(initial);
  state.agenticRealismStrength = initial;
  if (display) display.textContent = initial.toFixed(2);

  slider.addEventListener('input', () => {
    const n = Number.parseFloat(slider.value);
    if (!Number.isFinite(n)) return;
    const clamped = Math.min(1, Math.max(0, n));
    state.agenticRealismStrength = clamped;
    if (display) display.textContent = clamped.toFixed(2);
    try { localStorage.setItem(AGENTIC_REALISM_STRENGTH_STORAGE_KEY, String(clamped)); } catch {}
  });
}

// ─────────────────────────────────────────────────────
// Phase 6 — Per-request num_ctx / num_predict overrides
// ─────────────────────────────────────────────────────

/**
 * Build the init helper for a numeric budget input (num_ctx OR num_predict).
 * Handles four cases:
 *   - Page load with a valid stored value → prefill input + state
 *   - Page load with no stored value → input stays blank, state unset
 *   - User clears input → drop both state and localStorage so the server
 *     falls back to its env-var default
 *   - User enters invalid (NaN, negative, fractional) → revert to last good
 *
 * Uses `Number.isInteger` rather than `Number.isFinite` because the Rust
 * `u32` deserializer rejects JSON floats — accepting fractional values
 * client-side would just produce a 4xx at the server boundary.
 */
function initAgenticBudgetInput(inputId, storageKey, stateKey) {
  const input = document.getElementById(inputId);
  if (!input) return;
  const stored = (() => {
    try { return localStorage.getItem(storageKey); } catch { return null; }
  })();
  if (stored !== null && stored !== '') {
    const n = Number(stored);
    if (Number.isInteger(n) && n > 0) {
      input.value = String(n);
      state[stateKey] = n;
    }
  }
  input.addEventListener('change', () => {
    const raw = input.value.trim();
    if (raw === '') {
      delete state[stateKey];
      try { localStorage.removeItem(storageKey); } catch {}
      return;
    }
    const n = Number(raw);
    if (Number.isInteger(n) && n > 0) {
      state[stateKey] = n;
      try { localStorage.setItem(storageKey, String(n)); } catch {}
    } else {
      // Reject; revert visible value to last good (or blank).
      input.value = state[stateKey] == null ? '' : String(state[stateKey]);
    }
  });
}

/**
 * VRAM-keyed recommendation table. Numbers assume gemma4:e4b with the
 * embedding model co-resident. The 16 GB row stays at 4096 — raising
 * num_ctx there OOMs the CUDA driver (see commit e7d3020 post-mortem).
 */
function recommendForVram(vramGb) {
  if (!Number.isFinite(vramGb) || vramGb < 4) return null;
  if (vramGb < 12)  return { numCtx: 4096,  numPredict: 2048, note: 'embedder must be unloaded' };
  if (vramGb < 20)  return { numCtx: 4096,  numPredict: 4096, note: 'embedder co-resident OK' };
  if (vramGb < 28)  return { numCtx: 8192,  numPredict: 4096, note: 'safe with embedder' };
  if (vramGb < 40)  return { numCtx: 16384, numPredict: 8192, note: 'dual-instance viable' };
  return                  { numCtx: 32768, numPredict: 8192, note: 'comfortable headroom' };
}

function initAgenticVramRecommendation() {
  const vramInput   = document.getElementById('agentic-vram-gb');
  const ctxInput    = document.getElementById('agentic-num-ctx');
  const predInput   = document.getElementById('agentic-think-budget');
  const recDiv      = document.getElementById('agentic-recommendation');
  if (!vramInput || !recDiv) return;

  // Prefill VRAM input from localStorage.
  const storedVram = (() => {
    try { return localStorage.getItem(VRAM_GB_STORAGE_KEY); } catch { return null; }
  })();
  if (storedVram !== null && storedVram !== '') {
    const n = Number(storedVram);
    if (Number.isInteger(n) && n > 0) {
      vramInput.value = String(n);
      state.vramGb = n;
    }
  }

  const applyFor = (vramGb) => {
    const rec = recommendForVram(vramGb);
    if (!rec) { recDiv.textContent = ''; return; }
    recDiv.textContent =
      `Recommended: num_ctx=${rec.numCtx}, num_predict=${rec.numPredict} — ${rec.note}`;
    // Prefill blank inputs AND update state/localStorage so the visible
    // value reaches the simulate payload (DOM alone isn't read by the
    // payload builder — it reads `state.agenticNumCtx`).
    if (ctxInput?.value.trim() === '') {
      ctxInput.value = String(rec.numCtx);
      state.agenticNumCtx = rec.numCtx;
      try { localStorage.setItem(AGENTIC_NUM_CTX_STORAGE_KEY, String(rec.numCtx)); } catch {}
    }
    if (predInput?.value.trim() === '') {
      predInput.value = String(rec.numPredict);
      state.agenticThinkBudget = rec.numPredict;
      try { localStorage.setItem(AGENTIC_THINK_BUDGET_STORAGE_KEY, String(rec.numPredict)); } catch {}
    }
  };

  // Initial render with the prefilled value (if any).
  if (Number.isInteger(state.vramGb) && state.vramGb > 0) {
    applyFor(state.vramGb);
  }

  vramInput.addEventListener('change', () => {
    const raw = vramInput.value.trim();
    if (raw === '') {
      delete state.vramGb;
      try { localStorage.removeItem(VRAM_GB_STORAGE_KEY); } catch {}
      recDiv.textContent = '';
      return;
    }
    const n = Number(raw);
    if (Number.isInteger(n) && n > 0) {
      state.vramGb = n;
      try { localStorage.setItem(VRAM_GB_STORAGE_KEY, String(n)); } catch {}
      applyFor(n);
    } else {
      vramInput.value = state.vramGb == null ? '' : String(state.vramGb);
    }
  });
}

initSimEngineRadios();
initAgenticGatewayModeCheckbox();
initAgenticBooleanCheckbox('agentic-refusal-enabled', AGENTIC_REFUSAL_ENABLED_STORAGE_KEY, readStoredAgenticRefusalEnabled, 'agenticRefusalEnabled');
initAgenticBooleanCheckbox('agentic-pace-enabled', AGENTIC_PACE_ENABLED_STORAGE_KEY, readStoredAgenticPaceEnabled, 'agenticPaceEnabled');
initAgenticBooleanCheckbox('agentic-narration-enabled', AGENTIC_NARRATION_ENABLED_STORAGE_KEY, readStoredAgenticNarrationEnabled, 'agenticNarrationEnabled');
initAgenticBooleanCheckbox('agentic-cache-enabled', AGENTIC_CACHE_ENABLED_STORAGE_KEY, readStoredAgenticCacheEnabled, 'agenticCacheEnabled');
initAgenticBudgetInput('agentic-num-ctx', AGENTIC_NUM_CTX_STORAGE_KEY, 'agenticNumCtx');
initAgenticBudgetInput('agentic-think-budget', AGENTIC_THINK_BUDGET_STORAGE_KEY, 'agenticThinkBudget');
initAgenticVramRecommendation();
initAgenticRealismSlider();
applyAgenticGatewayModeVisibility();
applyAgenticPhase3Visibility();

function renderSelect(selectId, models, current, allowNone = false) {
  const select = document.getElementById(selectId);
  if (!select) return;
  select.innerHTML = '';

  if (allowNone) {
    const opt = document.createElement('option');
    opt.value = '';
    opt.textContent = 'None';
    opt.selected = !current;
    select.appendChild(opt);
  }

  if (!models || models.length === 0) {
    const opt = document.createElement('option');
    opt.textContent = allowNone ? '' : 'No models found';
    opt.disabled = !allowNone;
    if (!allowNone) {
      opt.selected = true;
      select.appendChild(opt);
    }
    return;
  }

  for (const model of models) {
    const opt = document.createElement('option');
    opt.value = model;
    opt.textContent = model;
    opt.selected = model === current;
    select.appendChild(opt);
  }
}

document.getElementById('settings-inference-select')
  ?.addEventListener('change', async (e) => {
    await applyModelSelection(e.target.value);
  });

document.getElementById('settings-embedding-select')
  ?.addEventListener('change', async (e) => {
    const model = e.target.value;
    const statusEl = document.getElementById('settings-embedding-status');
    if (statusEl) statusEl.textContent = 'Saving…';
    try {
      const resp = await fetch('/api/config/embedding-model', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ model }),
      });
      if (!resp.ok) {
        const payload = await resp.json().catch(() => ({}));
        throw new Error(payload?.message || `HTTP ${resp.status}`);
      }
      state.currentEmbeddingModel = model || null;
      toast(model ? `Embedding model: ${model}` : 'Embedding model cleared');
      if (statusEl) statusEl.textContent = '';
      // Native dimension is model-specific — refresh the dim input's bound.
      refreshEmbeddingDimInfo();
    } catch (err) {
      console.warn('Failed to update embedding model:', err);
      if (statusEl) statusEl.textContent = err.message || 'Failed to save';
    }
  });

// ── Embedding dimension ──────────────────────────────────────────────────────
// Server-side runtime config: changing it drops & recreates the ChromaDB
// collection (all stored learnings lost), so we confirm first. A dropdown keeps
// the common case one click: standard presets plus a "Max (N)" shortcut bound to
// the active model's native dimension (probed from the server). Picking below
// native is allowed but warned about (only valid for Matryoshka models); the
// server rejects above-native. The server is the source of truth.
const EMBEDDING_DIM_DEFAULT = 1024;
const EMBEDDING_DIM_PRESETS = [128, 256, 384, 512, 768, 1024, 1536, 2048, 3072, 4096];

// Rebuild the dropdown options: presets ∪ current value ∪ a "Max (native)"
// shortcut, sorted ascending. Options above native are shown but disabled so the
// standard presets always remain visible without letting the user pick an
// invalid (server-rejected) value. `current` is selected.
function rebuildEmbeddingDimOptions(select, current, native) {
  const values = new Set(EMBEDDING_DIM_PRESETS);
  values.add(current); // always show the active value, even if non-standard
  if (Number.isFinite(native)) values.add(native); // the Max shortcut
  const sorted = [...values].sort((a, b) => a - b);

  select.innerHTML = '';
  for (const v of sorted) {
    const opt = document.createElement('option');
    opt.value = String(v);
    let label = String(v);
    if (Number.isFinite(native) && v === native) label = `Max (${native})`;
    // Disable EVERY value above the model's native dimension — including a stale
    // current value left over from a larger model. The model physically cannot
    // produce vectors bigger than native, so none of these are selectable.
    if (Number.isFinite(native) && v > native) {
      label = `${v} (> max)`;
      opt.disabled = true;
    }
    opt.textContent = label;
    if (v === current) opt.selected = true;
    select.appendChild(opt);
  }
  select.dataset.native = Number.isFinite(native) ? String(native) : '';
  select.dataset.previous = String(current);
}

// Refresh options + current selection from the server. Called on load and after
// the embedding model changes (native dim is model-specific).
//
// The dropdown is populated with the standard presets FIRST, unconditionally, so
// the control always works even if the server call fails or is slow (e.g. an old
// server binary without this endpoint, or Ollama unreachable). The server call
// then refines it with the actual current value and the model's native max.
async function refreshEmbeddingDimInfo() {
  const select = document.getElementById('settings-embedding-dim-select');
  const nativeEl = document.getElementById('settings-embedding-dim-native');
  if (!select) return;

  // Seed from whatever we already know (or the default) so the dropdown is never
  // empty/broken while we wait for — or fail — the server call.
  let current = Number.parseInt(select.dataset.previous || '', 10);
  if (!Number.isFinite(current)) current = EMBEDDING_DIM_DEFAULT;
  let native = Number.parseInt(select.dataset.native || '', 10);
  if (!Number.isFinite(native)) native = null;
  rebuildEmbeddingDimOptions(select, current, native);
  updateEmbeddingDimWarning();
  updateEmbeddingDimApplyState();

  try {
    const resp = await fetch('/api/config/embedding-dim');
    if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
    const info = await resp.json();
    current = info?.embedding_dim ?? current;
    native = info?.native_dim ?? null;
    rebuildEmbeddingDimOptions(select, current, native);
    if (nativeEl) {
      let nativeText;
      if (native != null) {
        nativeText = `Model native (max) dimension: ${native}.`;
      } else if (info?.embedding_model) {
        nativeText = 'Model native dimension unknown (Ollama unreachable) — “Max” unavailable.';
      } else {
        nativeText = 'No embedding model configured.';
      }
      nativeEl.textContent = nativeText;
    }
    updateEmbeddingDimWarning();
    updateEmbeddingDimApplyState();
  } catch (err) {
    // Dropdown already has presets and is usable; just note we couldn't reach
    // the server (likely an outdated server binary — restart it).
    console.warn('Failed to load embedding-dim info:', err);
    if (nativeEl) {
      nativeEl.textContent =
        'Could not reach the server for dimension info (is the server up to date? ' +
        'restart it). Standard presets are available; changes are validated on Apply.';
    }
  }
}

// Inline warning when the selected value sits outside the model's usable range:
// above native (impossible — the model can't produce vectors that large) or
// below native (truncation, only safe for Matryoshka models).
function updateEmbeddingDimWarning() {
  const select = document.getElementById('settings-embedding-dim-select');
  const warnEl = document.getElementById('settings-embedding-dim-warning');
  if (!select || !warnEl) return;
  const native = Number.parseInt(select.dataset.native || '', 10);
  const value = Number.parseInt(select.value, 10);
  if (Number.isFinite(native) && Number.isFinite(value) && value > native) {
    // Reachable when a larger model's committed value is now stale after
    // switching to a smaller model. The option is disabled, so this just
    // explains why Apply won't engage until they pick a valid value.
    warnEl.style.display = '';
    warnEl.textContent =
      `⚠ ${value} exceeds this model's native ${native} dimensions — the model ` +
      `cannot produce vectors that large. Select ${native} (Max) or lower, then Apply.`;
  } else if (Number.isFinite(native) && Number.isFinite(value) && value < native) {
    warnEl.style.display = '';
    warnEl.textContent =
      `⚠ ${value} is below the model's native ${native} dimensions. ` +
      'Truncation only preserves meaning for Matryoshka-trained models ' +
      '(e.g. qwen3-embedding, nomic-embed-text). For other models this ' +
      'silently degrades retrieval quality.';
  } else {
    warnEl.style.display = 'none';
    warnEl.textContent = '';
  }
}

// Enable Apply only when the staged selection differs from the committed value,
// so the button reads as "you have an unsaved change to apply".
function updateEmbeddingDimApplyState() {
  const select = document.getElementById('settings-embedding-dim-select');
  const applyBtn = document.getElementById('settings-embedding-dim-apply');
  if (!select || !applyBtn) return;
  const committed = select.dataset.previous || '';
  applyBtn.disabled = select.value === committed;
}

// Selecting a value only *stages* it — Apply commits. No network call here.
document.getElementById('settings-embedding-dim-select')
  ?.addEventListener('change', () => {
    updateEmbeddingDimWarning();
    updateEmbeddingDimApplyState();
  });

document.getElementById('settings-embedding-dim-apply')
  ?.addEventListener('click', async () => {
    const select = document.getElementById('settings-embedding-dim-select');
    const statusEl = document.getElementById('settings-embedding-dim-status');
    if (!select) return;
    const dim = Number.parseInt(select.value, 10);
    const previous = select.dataset.previous || String(EMBEDDING_DIM_DEFAULT);
    if (!Number.isFinite(dim) || String(dim) === previous) return;

    const ok = globalThis.confirm(
      `Change the embedding dimension to ${dim}?\n\n` +
        'This deletes all stored learnings and recreates the ChromaDB ' +
        'collection at the new dimension. This cannot be undone.'
    );
    if (!ok) {
      select.value = previous; // revert the staged selection
      updateEmbeddingDimWarning();
      updateEmbeddingDimApplyState();
      return;
    }

    if (statusEl) statusEl.textContent = 'Rebuilding…';
    try {
      const resp = await fetch('/api/config/embedding-dim', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ dim }),
      });
      if (!resp.ok) {
        const payload = await resp.json().catch(() => ({}));
        // Server returns a plain-text body for 4xx (e.g. over-native rejection).
        const msg = payload?.message || (await resp.text().catch(() => '')) || `HTTP ${resp.status}`;
        throw new Error(msg);
      }
      const result = await resp.json().catch(() => ({}));
      const effective = result?.embedding_dim ?? dim;
      // Re-sync options to the effective (server-clamped) value; this resets
      // `dataset.previous`, so Apply disables again.
      rebuildEmbeddingDimOptions(
        select,
        effective,
        Number.parseInt(select.dataset.native || '', 10) || (result?.native_dim ?? null)
      );
      updateEmbeddingDimWarning();
      updateEmbeddingDimApplyState();
      let msg = result?.learning_store_rebuilt
        ? `Embedding dimension: ${effective} — learnings cleared`
        : `Embedding dimension: ${effective}`;
      if (result?.truncating) msg += ' (truncating below native)';
      toast(msg);
      if (statusEl) statusEl.textContent = '';
    } catch (err) {
      console.warn('Failed to update embedding dimension:', err);
      select.value = previous; // revert on failure — server state unchanged
      updateEmbeddingDimWarning();
      updateEmbeddingDimApplyState();
      if (statusEl) statusEl.textContent = err.message || 'Failed to save';
    }
  });

// Initial load (top-level await — this file is loaded as an ES module).
await refreshEmbeddingDimInfo();

const inferenceStatus = document.getElementById('settings-inference-status');
const embeddingStatus = document.getElementById('settings-embedding-status');
const analyserStatus = document.getElementById('settings-analyser-status');

if (inferenceStatus) inferenceStatus.textContent = 'Loading…';
if (embeddingStatus) embeddingStatus.textContent = 'Loading…';
if (analyserStatus) analyserStatus.textContent = 'Loading…';

function analyserPayloadFromForm() {
  return {
    parallel_execution: !!document.getElementById('settings-analyser-parallel')?.checked,
    actor_agent: {
      name: document.getElementById('settings-actor-agent-name')?.value || '',
      instructions: document.getElementById('settings-actor-agent-instructions')?.value || '',
    },
    structure_agent: {
      name: document.getElementById('settings-structure-agent-name')?.value || '',
      instructions: document.getElementById('settings-structure-agent-instructions')?.value || '',
    },
    flow_agent: {
      name: document.getElementById('settings-flow-agent-name')?.value || '',
      instructions: document.getElementById('settings-flow-agent-instructions')?.value || '',
    },
    data_agent: {
      name: document.getElementById('settings-data-agent-name')?.value || '',
      instructions: document.getElementById('settings-data-agent-instructions')?.value || '',
    },
    reporter_agent: {
      name: document.getElementById('settings-reporter-agent-name')?.value || '',
      instructions: document.getElementById('settings-reporter-agent-instructions')?.value || '',
    },
    template_markdown: document.getElementById('settings-analyser-template')?.value || '',
  };
}

function applyAnalyserSettings(settings) {
  document.getElementById('settings-analyser-parallel').checked = !!settings.parallel_execution;
  document.getElementById('settings-actor-agent-name').value = settings.actor_agent?.name || '';
  document.getElementById('settings-actor-agent-instructions').value = settings.actor_agent?.instructions || '';
  document.getElementById('settings-structure-agent-name').value = settings.structure_agent?.name || '';
  document.getElementById('settings-structure-agent-instructions').value = settings.structure_agent?.instructions || '';
  document.getElementById('settings-flow-agent-name').value = settings.flow_agent?.name || '';
  document.getElementById('settings-flow-agent-instructions').value = settings.flow_agent?.instructions || '';
  document.getElementById('settings-data-agent-name').value = settings.data_agent?.name || '';
  document.getElementById('settings-data-agent-instructions').value = settings.data_agent?.instructions || '';
  document.getElementById('settings-reporter-agent-name').value = settings.reporter_agent?.name || '';
  document.getElementById('settings-reporter-agent-instructions').value = settings.reporter_agent?.instructions || '';
  document.getElementById('settings-analyser-template').value = settings.template_markdown || '';
}

async function loadAnalyserSettings() {
  const resp = await fetch('/api/analyser/settings');
  const payload = await resp.json().catch(() => ({}));
  if (!resp.ok) throw new Error(payload?.message || `HTTP ${resp.status}`);
  applyAnalyserSettings(payload);
}

document.getElementById('settings-analyser-save')
  ?.addEventListener('click', async () => {
    if (analyserStatus) analyserStatus.textContent = 'Saving…';
    try {
      const resp = await fetch('/api/analyser/settings', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(analyserPayloadFromForm()),
      });
      const payload = await resp.json().catch(() => ({}));
      if (!resp.ok) throw new Error(payload?.message || `HTTP ${resp.status}`);
      applyAnalyserSettings(payload);
      if (analyserStatus) analyserStatus.textContent = '';
      toast('Analyser settings saved');
    } catch (err) {
      console.warn('Failed to save analyser settings:', err);
      if (analyserStatus) analyserStatus.textContent = err.message || 'Failed to save';
    }
  });

document.getElementById('settings-analyser-reset')
  ?.addEventListener('click', async () => {
    if (analyserStatus) analyserStatus.textContent = 'Resetting…';
    try {
      const resp = await fetch('/api/analyser/settings/reset', { method: 'POST' });
      const payload = await resp.json().catch(() => ({}));
      if (!resp.ok) throw new Error(payload?.message || `HTTP ${resp.status}`);
      applyAnalyserSettings(payload);
      if (analyserStatus) analyserStatus.textContent = '';
      toast('Analyser settings reset');
    } catch (err) {
      console.warn('Failed to reset analyser settings:', err);
      if (analyserStatus) analyserStatus.textContent = err.message || 'Failed to reset';
    }
  });

try {
  await Promise.all([refreshModelList(), loadAnalyserSettings()]);
  renderSelect('settings-inference-select', state.availableModels, state.currentModel);
  renderSelect('settings-embedding-select', state.availableEmbeddingModels, state.currentEmbeddingModel, true);
  if (inferenceStatus) inferenceStatus.textContent = '';
  if (embeddingStatus) embeddingStatus.textContent = '';
  if (analyserStatus) analyserStatus.textContent = '';
} catch {
  if (inferenceStatus) inferenceStatus.textContent = 'Failed to load models';
  if (embeddingStatus) embeddingStatus.textContent = 'Failed to load models';
  if (analyserStatus) analyserStatus.textContent = 'Failed to load analyser settings';
}
