export const SIM_ENGINE_STORAGE_KEY = 'ps_simEngine';
export const AGENTIC_GATEWAY_MODE_STORAGE_KEY = 'ps_agenticGatewayMode';
export const AGENTIC_REFUSAL_ENABLED_STORAGE_KEY = 'ps_agenticRefusalEnabled';
export const AGENTIC_PACE_ENABLED_STORAGE_KEY = 'ps_agenticPaceEnabled';
export const AGENTIC_NARRATION_ENABLED_STORAGE_KEY = 'ps_agenticNarrationEnabled';
export const AGENTIC_CACHE_ENABLED_STORAGE_KEY = 'ps_agenticCacheEnabled';
// Phase 6: per-request LLM budget overrides + VRAM hint for recommendations.
export const AGENTIC_NUM_CTX_STORAGE_KEY = 'ps_agenticNumCtx';
export const AGENTIC_THINK_BUDGET_STORAGE_KEY = 'ps_agenticThinkBudget';
export const VRAM_GB_STORAGE_KEY = 'ps_vramGb';
// Emergent variables: realism strength dial (0.0–1.0, default 0.5).
export const AGENTIC_REALISM_STRENGTH_STORAGE_KEY = 'ps_agenticRealismStrength';

/**
 * Read the persisted agentic gateway mode from localStorage.
 * Returns 'think_on' (default — preserves Phase 1 behavior) or 'think_off'.
 * Unknown stored values are silently normalised to 'think_on'.
 * @returns {'think_on'|'think_off'}
 */
export function readStoredAgenticGatewayMode() {
  try {
    const stored = globalThis.localStorage?.getItem(AGENTIC_GATEWAY_MODE_STORAGE_KEY);
    return stored === 'think_off' ? 'think_off' : 'think_on';
  } catch {
    return 'think_on';
  }
}

/**
 * Read the persisted agentic refusal enabled flag from localStorage.
 * Returns true when the user has opted in; defaults to false (off).
 * @returns {boolean}
 */
export function readStoredAgenticRefusalEnabled() {
  try {
    return globalThis.localStorage?.getItem(AGENTIC_REFUSAL_ENABLED_STORAGE_KEY) === 'true';
  } catch {
    return false;
  }
}

/**
 * Read the persisted agentic pace enabled flag from localStorage.
 * Returns true when the user has opted in; defaults to false (off).
 * @returns {boolean}
 */
export function readStoredAgenticPaceEnabled() {
  try {
    return globalThis.localStorage?.getItem(AGENTIC_PACE_ENABLED_STORAGE_KEY) === 'true';
  } catch {
    return false;
  }
}

/**
 * Read the persisted agentic narration enabled flag from localStorage.
 * Returns true when the user has opted in; defaults to false (off).
 * @returns {boolean}
 */
export function readStoredAgenticNarrationEnabled() {
  try {
    return globalThis.localStorage?.getItem(AGENTIC_NARRATION_ENABLED_STORAGE_KEY) === 'true';
  } catch {
    return false;
  }
}

/**
 * Read the persisted agentic decision-cache flag from localStorage.
 * Unlike the other agentic toggles this defaults to TRUE (cache ON) — it is
 * an opt-OUT, mirroring the server default. Only a stored 'false' disables it.
 * Disabling makes every agentic decision a real LLM call (slow but exercises
 * genuine per-call behavior instead of replaying cached answers).
 * @returns {boolean}
 */
export function readStoredAgenticCacheEnabled() {
  try {
    return globalThis.localStorage?.getItem(AGENTIC_CACHE_ENABLED_STORAGE_KEY) !== 'false';
  } catch {
    return true;
  }
}

/**
 * Read the persisted agentic realism strength from localStorage.
 * Returns a float in [0.0, 1.0]. Default is 0.5 (conservative v1 default).
 * Out-of-range or invalid stored values are clamped/defaulted.
 * @returns {number}
 */
export function readStoredAgenticRealismStrength() {
  try {
    const stored = globalThis.localStorage?.getItem(AGENTIC_REALISM_STRENGTH_STORAGE_KEY);
    if (stored === null || stored === undefined) return 0.5;
    const n = Number.parseFloat(stored);
    if (!Number.isFinite(n)) return 0.5;
    return Math.min(1, Math.max(0, n));
  } catch {
    return 0.5;
  }
}

/**
 * Read the persisted sim engine from localStorage.
 *
 * Transitional alias: if localStorage still holds the old value `'abs'`
 * (written before the rename), it is silently rewritten to `'agentic'` so
 * saved preferences upgrade automatically on next load.
 *
 * @returns {'agentic'|'des'}
 */
export function readStoredSimEngine() {
  try {
    const stored = globalThis.localStorage?.getItem(SIM_ENGINE_STORAGE_KEY);
    if (stored === 'abs') {
      globalThis.localStorage?.setItem(SIM_ENGINE_STORAGE_KEY, 'agentic');
      return 'agentic';
    }
    return stored === 'agentic' ? 'agentic' : 'des';
  } catch {
    return 'des';
  }
}

// ─────────────────────────────────────────────────────
// Global State (exported as object to maintain references)
// ─────────────────────────────────────────────────────
export const state = {
  sourceFile: null,
  model: null,
  lastAnalysisText: '',
  lastAnalysisFilename: '',
  lastResultsText: '',
  // Token-counting (cloud-API cost estimation). Each phase fills its slot as
  // its SSE stream completes; the results page reads all three. `null` = the
  // phase has not run this session. Shapes:
  //   analysis/params: { inputTokens, outputTokens }
  //   simulator:       { inputTokens, outputTokens, inputMedianPerRun, outputMedianPerRun }
  tokenUsage: { analysis: null, params: null, simulator: null },
  bpmnViewer: null,
  currentBpmnXml: null,
  bpmnFitTimer: null,
  bpmnPointerId: null,
  bpmnPointerLastX: 0,
  bpmnPointerLastY: 0,
  timetables: [],
  resources: [],
  taskCfg: {},
  aiChosenKeys: new Set(),
  userOverriddenKeys: new Set(),
  /** Stores the value the AI suggested for each field key, cleared on each AI run. */
  aiValues: {},
  currentModel: null,
  availableModels: [],
  currentEmbeddingModel: null,
  availableEmbeddingModels: [],
  modelPickerOpen: false,
  modelPickerLoading: false,
  modelPickerError: '',
  resourcesCollapsed: false,
  /** Stores the last ParameterSet JSON from v2 flow */
  lastParameterSet: null,
  /** Per-gateway UI state (collapsed flag, etc.). Keyed by gateway_id.
      Lives outside lastParameterSet so collapse toggles don't dirty the
      ParameterSet sent to the simulate request. */
  gatewayUiState: {},
  /** Stores the last JSON-mode diagnostics payload from the backend */
  lastParameterDiagnostics: null,
  /** Simulation engine: 'des' (default) or 'agentic'. Persisted to localStorage as ps_simEngine. */
  simEngine: readStoredSimEngine(),
  /** Agentic gateway mode: 'think_on' (default) or 'think_off'. Persisted to localStorage as ps_agenticGatewayMode. */
  agenticGatewayMode: readStoredAgenticGatewayMode(),
  /** Phase 3 opt-in: allow actors to refuse tasks under high queue/fatigue. Defaults to false. */
  agenticRefusalEnabled: readStoredAgenticRefusalEnabled(),
  /** Phase 3 opt-in: allow actors to choose pace at fatigue/shift thresholds. Defaults to false. */
  agenticPaceEnabled: readStoredAgenticPaceEnabled(),
  /** Phase 3 opt-in: generate an LLM summary of the run. Defaults to false. */
  agenticNarrationEnabled: readStoredAgenticNarrationEnabled(),
  /** Decision cache: opt-OUT, defaults to true (ON). Off = every decision is a real LLM call. */
  agenticCacheEnabled: readStoredAgenticCacheEnabled(),
  /** Emergent variables: realism strength dial [0.0, 1.0]. Default 0.5. Persisted as ps_agenticRealismStrength. */
  agenticRealismStrength: readStoredAgenticRealismStrength(),
  _nextId: 1
};

export const uid = () => state._nextId++;

// ─────────────────────────────────────────────────────
// Constants
// ─────────────────────────────────────────────────────
export const DAYS       = ['Monday','Tuesday','Wednesday','Thursday','Friday','Saturday','Sunday'];
export const TIME_UNITS = ['Seconds','Minutes','Hours','Days'];
export const DISTS      = ['Fixed','Normal','Exponential','Uniform'];
export const HOURS_24   = Array.from({ length: 24 }, (_, i) => String(i).padStart(2, '0'));
export const MINUTES_60 = Array.from({ length: 60 }, (_, i) => String(i).padStart(2, '0'));
export const TASK_AI_FIELDS = new Set([
  'resource',
  'dependencies',
  'conditions',
  'dist',
  'mean',
  'stddev',
  'min',
  'max',
  'mode',
  'exponent',
  'costDist',
  'costMean',
  'costStddev',
  'costMin',
  'costMax',
  'costMode',
  'costExponent',
  'limitationKind',
  'limitationLabel',
  'limitationValue',
  'limitationUnit',
  'limitationReason',
  'limitation',
  'issues',
  'timeUnit',
]);
export const RESOURCE_AI_FIELDS = new Set(['count','costPerHr','countDist','costDist','dist','mean','stddev','min','max','mode','exponent']);

// ─────────────────────────────────────────────────────
// AI choice highlighting
// ─────────────────────────────────────────────────────
export function resourceFieldKey(id, field) {
  return (field === 'count' || field === 'costPerHr') ? `resource:${id}:${field}` : null;
}

export function resourceDistFieldKey(id, distGroup, field) {
  if (!RESOURCE_AI_FIELDS.has(field)) return null;
  return `resource:${id}:${distGroup}:${field}`;
}

export function taskFieldKey(slug, field) {
  return TASK_AI_FIELDS.has(field) ? `task:${slug}:${field}` : null;
}

const ISSUE_AI_FIELDS = new Set(['description', 'chance', 'solution', 'impactType', 'delayMinutes', 'restartFromTask']);
export function taskIssueFieldKey(slug, idx, field) {
  return ISSUE_AI_FIELDS.has(field) ? `task:${slug}:issue:${idx}:${field}` : null;
}

export function aiClass(key) {
  if (!key) return '';
  if (state.aiChosenKeys.has(key)) return 'ai-chosen';
  if (state.userOverriddenKeys.has(key)) return 'user-overridden';
  return '';
}

export function markAiChosen(key, el = null) {
  if (!key) return;
  state.aiChosenKeys.add(key);
  if (el) el.classList.add('ai-chosen');
}

export function unmarkAiChosen(key, el = null, explicitUserValue = null) {
  if (!key) return;
  const wasAiChosen = state.aiChosenKeys.has(key);
  const hasKnownAiValue = Object.hasOwn(state.aiValues, key)
    && state.aiValues[key] !== '?';
  state.aiChosenKeys.delete(key);
  if (el) el.classList.remove('ai-chosen');
  if (wasAiChosen) {
    state.userOverriddenKeys.add(key);
    if (el) el.classList.add('user-overridden');
  } else if ((state.userOverriddenKeys.has(key) || hasKnownAiValue) && el) {
    // If AI metadata exists but highlight was not set, still mark this as an override.
    state.userOverriddenKeys.add(key);
    el.classList.add('user-overridden');
  }

  if (wasAiChosen || state.userOverriddenKeys.has(key) || hasKnownAiValue) {
    if (!state.userOverriddenKeys.has(key)) {
      state.userOverriddenKeys.add(key);
    }

    // Record the correction for self-learning (lazy import avoids circular dep)
    const aiValue = state.aiValues[key] ?? '?';
    const userValue = explicitUserValue ?? (el ? String(el.value ?? el.textContent ?? '').trim() : '?');
    import('./learning.js?v=token-usage-1').then(({ captureCorrection, fieldLabelFromKey }) => {
      captureCorrection(key, fieldLabelFromKey(key), aiValue, userValue);
    });
  }
}

/**
 * Remove every AI highlight / correction key under `prefix` from all three
 * persisted stores (aiChosenKeys, userOverriddenKeys, aiValues). Used when an
 * entity is deleted (e.g. `task:${slug}:` or `gateway:${gatewayId}:`) so stale
 * highlights don't reappear if the same slug/id is re-added and persisted state
 * doesn't accumulate orphaned keys. The trailing colon in the prefix prevents
 * matching sibling ids that share a leading substring (e.g. "GW1" vs "GW10").
 */
export function pruneAiKeysByPrefix(prefix) {
  if (!prefix) return;
  for (const key of state.aiChosenKeys) {
    if (key.startsWith(prefix)) state.aiChosenKeys.delete(key);
  }
  for (const key of state.userOverriddenKeys) {
    if (key.startsWith(prefix)) state.userOverriddenKeys.delete(key);
  }
  for (const key of Object.keys(state.aiValues)) {
    if (key.startsWith(prefix)) delete state.aiValues[key];
  }
}

export function clearAllAiChosen() {
  state.aiChosenKeys.clear();
  state.userOverriddenKeys.clear();
  state.aiValues = {};
  document.querySelectorAll('.ai-chosen').forEach(el => el.classList.remove('ai-chosen'));
  document.querySelectorAll('.user-overridden').forEach(el => el.classList.remove('user-overridden'));
  import('./learning.js?v=token-usage-1').then(({ clearAiBundleSnapshots }) => {
    clearAiBundleSnapshots();
  });
}

export function isAiChosen(key) {
  return !!(key && state.aiChosenKeys.has(key));
}

export function syncGeneralAiHighlights() {
  const throughputEl = document.getElementById('gen-throughput');
  if (!throughputEl) return;
  const key = 'general:throughput';
  throughputEl.classList.toggle('ai-chosen', isAiChosen(key));
  throughputEl.classList.toggle('user-overridden', !isAiChosen(key) && state.userOverriddenKeys.has(key));
}

// ─────────────────────────────────────────────────────
// Session-state persistence (sessionStorage)
// ─────────────────────────────────────────────────────
// Stores a slice of `state` in sessionStorage under a single atomic key so the
// uploaded model + analysis + parameters survive same-tab page navigation
// (e.g. Settings round-trip). sessionStorage (not localStorage) is the right
// scope because the data is workflow state for the current tab; auto-clearing
// on tab close avoids stale models reappearing across browser sessions.

export const STATE_STORAGE_KEY = 'ps_appState';
export const STATE_SCHEMA_VERSION = 1;

// Explicit whitelist. Anything not listed here stays runtime-only. The
// excluded fields are either non-serializable (`sourceFile` File object,
// `bpmnViewer` instance, ResizeObserver/timer handles), have their own
// existing localStorage (`simEngine` etc.), or are picker UI state.
const PERSISTED_FIELDS = [
  'model',
  'lastAnalysisText',
  'lastAnalysisFilename',
  'lastResultsText',
  'currentBpmnXml',
  'timetables',
  'resources',
  'taskCfg',
  'gatewayUiState',
  'lastParameterSet',
  'lastParameterDiagnostics',
  'resourcesCollapsed',
  'aiChosenKeys',
  'userOverriddenKeys',
  'aiValues',
  // Token-counting: persist per-phase token usage so the Analysis row survives
  // a page reload (it's captured on page 1; without persistence a reload before
  // viewing the results page drops it while params/simulator repopulate).
  'tokenUsage',
];

const SET_FIELDS = new Set(['aiChosenKeys', 'userOverriddenKeys']);
const SAVE_DEBOUNCE_MS = 400;

let _debounceTimer = null;
// 'ok' | 'degraded' (XML dropped) | 'failed' (in-memory only). Sticky once
// degraded: stays degraded until clearPersistedState (reset / new upload).
// Drives the tier-1 short-circuit below. Exposed via getLastQuotaStatus for
// state.test.js behavioral assertions; main.js's restore-path banner uses the
// envelope's `degraded` flag (returned by loadPersistedState) instead.
let _lastQuotaStatus = 'ok';

function isQuotaError(err) {
  if (!err) return false;
  // Chrome/Safari: name === 'QuotaExceededError', code 22.
  // Older Firefox: name === 'NS_ERROR_DOM_QUOTA_REACHED', code 1014.
  return err.name === 'QuotaExceededError'
    || err.name === 'NS_ERROR_DOM_QUOTA_REACHED'
    || err.code === 22
    || err.code === 1014;
}

function buildSnapshot(skipXml) {
  const data = {};
  for (const field of PERSISTED_FIELDS) {
    const value = state[field];
    if (SET_FIELDS.has(field)) {
      data[field] = value instanceof Set ? Array.from(value) : [];
    } else if (field === 'model' && skipXml && value && typeof value === 'object') {
      const rest = { ...value };
      delete rest.raw_xml;
      data[field] = rest;
    } else if (field === 'currentBpmnXml' && skipXml) {
      data[field] = null;
    } else {
      data[field] = value;
    }
  }
  return data;
}

/**
 * Persist the whitelisted state slice to sessionStorage. Idempotent; safe to
 * call from debounced save triggers or directly after upload completion.
 *
 * Three-tier degradation when sessionStorage quota is exceeded:
 *   1. Full snapshot — happy path. Skipped entirely once the session is
 *      sticky-degraded (avoids a wasted JSON.stringify of raw_xml + thrown
 *      QuotaExceededError on every debounced save).
 *   2. Snapshot without `raw_xml` / `currentBpmnXml` — preserves params and
 *      analysis; BPMN diagram won't paint on restore. Always writes
 *      `degraded: true` on the envelope.
 *   3. In-memory only — `_lastQuotaStatus = 'failed'`; persistence is broken
 *      until the next reset / new upload.
 *
 * Swallows all errors after surfacing through console.warn — callers must
 * never crash the upload flow because persistence failed.
 */
export function savePersistedState() {
  // The `sessionStorage` property access itself can throw `SecurityError` in
  // privacy-restricted contexts (blocked storage, some private browsing modes).
  // Treat that as a hard failure and surface it via the quota-status banner.
  let storage;
  try {
    storage = globalThis.sessionStorage;
  } catch {
    _lastQuotaStatus = 'failed';
    return;
  }
  if (!storage) return;

  // Tier-1 short-circuit: once a session is sticky-degraded, we already know
  // a full snapshot won't fit. Skipping the tier-1 attempt avoids serializing
  // raw_xml (potentially megabytes) and the thrown QuotaExceededError on every
  // debounced save. Stickiness clears on clearPersistedState (reset / new upload),
  // which fires whenever a fresh quota probe is appropriate.
  if (_lastQuotaStatus !== 'degraded') {
    try {
      const data = buildSnapshot(false);
      storage.setItem(STATE_STORAGE_KEY, JSON.stringify({ v: STATE_SCHEMA_VERSION, data }));
      _lastQuotaStatus = 'ok';
      return;
    } catch (err) {
      if (!isQuotaError(err)) {
        // SecurityError on setItem (storage disabled mid-session) or any other
        // transient browser failure: persistence is broken, surface via status.
        _lastQuotaStatus = 'failed';
        console.warn('[persist] save failed (non-quota):', err);
        return;
      }
      // QuotaExceededError → fall through to tier-2.
    }
  }

  try {
    const data = buildSnapshot(true);
    storage.setItem(
      STATE_STORAGE_KEY,
      JSON.stringify({ v: STATE_SCHEMA_VERSION, data, degraded: true })
    );
    _lastQuotaStatus = 'degraded';
    return;
  } catch (err) {
    if (!isQuotaError(err)) {
      _lastQuotaStatus = 'failed';
      console.warn('[persist] degraded save failed (non-quota):', err);
      return;
    }
  }

  try { storage.removeItem(STATE_STORAGE_KEY); } catch { /* ignore */ }
  _lastQuotaStatus = 'failed';
  console.warn('[persist] sessionStorage quota exceeded; session state will not survive page navigation');
}

/**
 * Restore the persisted state slice onto the existing `state` object. Mutates
 * in place via per-field assignment (NEVER replaces the export) so modules
 * that already hold a reference to `state` see the update.
 *
 * Returns `{ restored, degraded }` on success, `null` if nothing was restored
 * (missing key, parse error, schema-version mismatch). Schema-version
 * mismatch also clears the stored blob so the next save starts clean.
 *
 * @returns {{ restored: boolean, degraded: boolean } | null}
 */
export function loadPersistedState() {
  let storage;
  try {
    storage = globalThis.sessionStorage;
  } catch {
    return null;
  }
  if (!storage) return null;
  let envelope;
  try {
    const raw = storage.getItem(STATE_STORAGE_KEY);
    if (!raw) return null;
    envelope = JSON.parse(raw);
  } catch (err) {
    console.warn('[persist] load parse failed:', err);
    return null;
  }
  if (!envelope || typeof envelope !== 'object' || envelope.v !== STATE_SCHEMA_VERSION) {
    clearPersistedState();
    return null;
  }
  const data = envelope.data || {};
  for (const field of PERSISTED_FIELDS) {
    if (!Object.hasOwn(data, field)) continue;
    if (SET_FIELDS.has(field)) {
      const arr = Array.isArray(data[field]) ? data[field] : [];
      state[field] = new Set(arr);
    } else {
      state[field] = data[field];
    }
  }
  _lastQuotaStatus = envelope.degraded ? 'degraded' : 'ok';
  return { restored: true, degraded: !!envelope.degraded };
}

/**
 * Remove the persisted blob from sessionStorage. Used on full reset and at the
 * start of every new upload so old fragments cannot leak into a new session.
 */
export function clearPersistedState() {
  // Cancel any pending debounced save so it cannot repopulate the key right
  // after we clear it (Reset / new-upload races a 400 ms-old markStateDirty).
  if (_debounceTimer !== null) {
    clearTimeout(_debounceTimer);
    _debounceTimer = null;
  }
  try { globalThis.sessionStorage?.removeItem(STATE_STORAGE_KEY); } catch { /* ignore */ }
  _lastQuotaStatus = 'ok';
}

/**
 * Debounced wrapper around savePersistedState. Wired into requestOverviewRender
 * so every parameter-edit code path triggers a save automatically; the 400 ms
 * delay coalesces typing bursts without making the most-recent-state window
 * meaningfully larger than a hand-driven page navigation.
 */
export function markStateDirty() {
  if (_debounceTimer !== null) clearTimeout(_debounceTimer);
  _debounceTimer = setTimeout(() => {
    _debounceTimer = null;
    savePersistedState();
  }, SAVE_DEBOUNCE_MS);
}

/**
 * Last-known persistence health. main.js reads this after restore so the
 * quota-warning banner can reflect a degraded prior save even before the next
 * save attempt runs.
 *
 * @returns {'ok'|'degraded'|'failed'}
 */
export function getLastQuotaStatus() {
  return _lastQuotaStatus;
}

/**
 * Synchronously flush any pending debounced save. Used by main.js as the
 * `pagehide` / `visibilitychange→hidden` handler so a user who clicks the
 * Settings link within the 400 ms debounce window still has their last edit
 * persisted before the browser tears the page down.
 */
export function flushPersistedState() {
  if (_debounceTimer !== null) {
    clearTimeout(_debounceTimer);
    _debounceTimer = null;
  }
  savePersistedState();
}
