import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import {
  state, uid, DAYS, TIME_UNITS, DISTS, HOURS_24, MINUTES_60,
  TASK_AI_FIELDS, RESOURCE_AI_FIELDS,
  resourceFieldKey, resourceDistFieldKey, taskFieldKey,
  aiClass, markAiChosen, unmarkAiChosen, clearAllAiChosen, isAiChosen,
  STATE_STORAGE_KEY, STATE_SCHEMA_VERSION,
  savePersistedState, loadPersistedState, clearPersistedState,
  markStateDirty, getLastQuotaStatus,
} from '../state.js';

beforeEach(() => {
  state.aiChosenKeys.clear();
  state.userOverriddenKeys.clear();
  state.aiValues = {};
  state._nextId = 1;
  // Ensure each persistence test starts from a clean sessionStorage so
  // tests can't leak the previous test's envelope into setItem fakes.
  globalThis.sessionStorage?.clear();
});

// ─── uid ─────────────────────────────────────────────
describe('uid', () => {
  it('returns incrementing unique IDs', () => {
    expect(uid()).toBe(1);
    expect(uid()).toBe(2);
    expect(uid()).toBe(3);
  });
});

// ─── Constants ───────────────────────────────────────
describe('constants', () => {
  it('DAYS has 7 entries starting with Monday', () => {
    expect(DAYS).toHaveLength(7);
    expect(DAYS[0]).toBe('Monday');
    expect(DAYS[6]).toBe('Sunday');
  });

  it('TIME_UNITS has expected entries', () => {
    expect(TIME_UNITS).toEqual(['Seconds', 'Minutes', 'Hours', 'Days']);
  });

  it('DISTS has 4 distribution types', () => {
    expect(DISTS).toHaveLength(4);
    expect(DISTS).toContain('Fixed');
    expect(DISTS).toEqual(['Fixed', 'Normal', 'Exponential', 'Uniform']);
  });

  it('HOURS_24 has 24 zero-padded hours', () => {
    expect(HOURS_24).toHaveLength(24);
    expect(HOURS_24[0]).toBe('00');
    expect(HOURS_24[23]).toBe('23');
  });

  it('MINUTES_60 has 60 zero-padded minutes', () => {
    expect(MINUTES_60).toHaveLength(60);
    expect(MINUTES_60[0]).toBe('00');
    expect(MINUTES_60[59]).toBe('59');
  });

  it('TASK_AI_FIELDS contains expected fields', () => {
    expect(TASK_AI_FIELDS.has('resource')).toBe(true);
    expect(TASK_AI_FIELDS.has('dependencies')).toBe(true);
    expect(TASK_AI_FIELDS.has('dist')).toBe(true);
    expect(TASK_AI_FIELDS.has('limitationKind')).toBe(true);
  });

  it('RESOURCE_AI_FIELDS contains expected fields', () => {
    expect(RESOURCE_AI_FIELDS.has('count')).toBe(true);
    expect(RESOURCE_AI_FIELDS.has('costPerHr')).toBe(true);
    expect(RESOURCE_AI_FIELDS.has('dist')).toBe(true);
  });
});

// ─── Field key helpers ───────────────────────────────
describe('resourceFieldKey', () => {
  it('returns key for count field', () => {
    expect(resourceFieldKey(1, 'count')).toBe('resource:1:count');
  });
  it('returns key for costPerHr field', () => {
    expect(resourceFieldKey(1, 'costPerHr')).toBe('resource:1:costPerHr');
  });
  it('returns null for unknown field', () => {
    expect(resourceFieldKey(1, 'name')).toBeNull();
  });
});

describe('resourceDistFieldKey', () => {
  it('returns key for valid resource AI field', () => {
    expect(resourceDistFieldKey(1, 'countDist', 'mean')).toBe('resource:1:countDist:mean');
  });
  it('returns null for non-AI field', () => {
    expect(resourceDistFieldKey(1, 'countDist', 'bogus')).toBeNull();
  });
});

describe('taskFieldKey', () => {
  it('returns key for valid task AI field', () => {
    expect(taskFieldKey('order_pizza', 'dist')).toBe('task:order_pizza:dist');
  });
  it('returns null for non-AI field', () => {
    expect(taskFieldKey('order_pizza', 'collapsed')).toBeNull();
  });
});

// ─── AI highlighting ─────────────────────────────────
describe('aiClass / markAiChosen / isAiChosen', () => {
  it('returns empty string for null key', () => {
    expect(aiClass(null)).toBe('');
  });
  it('returns empty for unmarked key', () => {
    expect(aiClass('task:a:dist')).toBe('');
  });
  it('marks and returns ai-chosen', () => {
    markAiChosen('task:a:dist');
    expect(aiClass('task:a:dist')).toBe('ai-chosen');
    expect(isAiChosen('task:a:dist')).toBe(true);
  });
  it('markAiChosen adds class to element', () => {
    const el = document.createElement('input');
    markAiChosen('task:a:dist', el);
    expect(el.classList.contains('ai-chosen')).toBe(true);
  });
});

describe('unmarkAiChosen', () => {
  it('transitions from ai-chosen to user-overridden', () => {
    const el = document.createElement('input');
    markAiChosen('task:a:dist', el);
    unmarkAiChosen('task:a:dist', el);
    expect(el.classList.contains('ai-chosen')).toBe(false);
    expect(el.classList.contains('user-overridden')).toBe(true);
    expect(aiClass('task:a:dist')).toBe('user-overridden');
  });

  it('does nothing for null key', () => {
    expect(() => unmarkAiChosen(null)).not.toThrow();
  });
});

describe('clearAllAiChosen', () => {
  it('clears all keys and removes DOM classes', () => {
    const el = document.createElement('input');
    el.classList.add('ai-chosen');
    document.body.appendChild(el);

    markAiChosen('task:a:dist');
    state.aiValues['task:a:dist'] = '10';

    clearAllAiChosen();

    expect(state.aiChosenKeys.size).toBe(0);
    expect(state.userOverriddenKeys.size).toBe(0);
    expect(state.aiValues).toEqual({});
    expect(el.classList.contains('ai-chosen')).toBe(false);
  });
});

// ─── Session-state persistence ───────────────────────
describe('persistence helpers', () => {
  // Fields the persistence layer reads from / writes to. We snapshot them
  // before each persistence test and restore after, so mutations don't leak
  // into the AI-highlighting tests that share the same `state` singleton.
  const SNAPSHOT_FIELDS = [
    'model', 'lastAnalysisText', 'lastAnalysisFilename', 'lastResultsText',
    'currentBpmnXml', 'timetables', 'resources', 'taskCfg', 'gatewayUiState',
    'lastParameterSet', 'lastParameterDiagnostics', 'resourcesCollapsed',
    'aiValues',
  ];
  let _snapshot;

  beforeEach(() => {
    _snapshot = {};
    for (const f of SNAPSHOT_FIELDS) _snapshot[f] = state[f];
  });

  afterEach(() => {
    for (const f of SNAPSHOT_FIELDS) state[f] = _snapshot[f];
    state.aiChosenKeys = new Set();
    state.userOverriddenKeys = new Set();
    clearPersistedState();
  });

  it('saves and restores plain fields', () => {
    state.model = { title: 'Pizza', raw_xml: '<bpmn/>' };
    state.lastAnalysisText = '# Report';
    state.lastAnalysisFilename = 'analysis.md';
    state.timetables = [{ id: 1, name: 'Default' }];
    state.resources = [{ id: 2, name: 'Cook' }];
    state.taskCfg = { 'order_pizza': { dist: 'Fixed' } };

    savePersistedState();

    // Clear in-memory state, then restore from sessionStorage.
    state.model = null;
    state.lastAnalysisText = '';
    state.lastAnalysisFilename = '';
    state.timetables = [];
    state.resources = [];
    state.taskCfg = {};

    const result = loadPersistedState();
    expect(result).toEqual({ restored: true, degraded: false });
    expect(state.model).toEqual({ title: 'Pizza', raw_xml: '<bpmn/>' });
    expect(state.lastAnalysisText).toBe('# Report');
    expect(state.timetables).toEqual([{ id: 1, name: 'Default' }]);
    expect(state.taskCfg).toEqual({ 'order_pizza': { dist: 'Fixed' } });
  });

  it('round-trips Set-typed AI highlight fields', () => {
    state.aiChosenKeys.add('task:a:dist');
    state.aiChosenKeys.add('task:b:mean');
    state.userOverriddenKeys.add('task:c:resource');
    state.aiValues = { 'task:a:dist': 'Fixed' };

    savePersistedState();

    // Confirm the on-disk shape stores arrays (Set is not JSON-serializable).
    const raw = JSON.parse(sessionStorage.getItem(STATE_STORAGE_KEY));
    expect(Array.isArray(raw.data.aiChosenKeys)).toBe(true);
    expect(raw.data.aiChosenKeys.sort()).toEqual(['task:a:dist', 'task:b:mean']);
    expect(Array.isArray(raw.data.userOverriddenKeys)).toBe(true);

    state.aiChosenKeys = new Set();
    state.userOverriddenKeys = new Set();
    state.aiValues = {};

    loadPersistedState();
    expect(state.aiChosenKeys).toBeInstanceOf(Set);
    expect(state.aiChosenKeys.has('task:a:dist')).toBe(true);
    expect(state.aiChosenKeys.has('task:b:mean')).toBe(true);
    expect(state.userOverriddenKeys.has('task:c:resource')).toBe(true);
    expect(state.aiValues).toEqual({ 'task:a:dist': 'Fixed' });
  });

  it('returns null when no persisted blob exists', () => {
    expect(loadPersistedState()).toBeNull();
  });

  it('returns null + clears on schema-version mismatch', () => {
    sessionStorage.setItem(
      STATE_STORAGE_KEY,
      JSON.stringify({ v: STATE_SCHEMA_VERSION + 99, data: { model: { title: 'stale' } } })
    );
    expect(loadPersistedState()).toBeNull();
    // Mismatch must drop the stale envelope so the next save starts clean.
    expect(sessionStorage.getItem(STATE_STORAGE_KEY)).toBeNull();
  });

  it('returns null on parse error without crashing', () => {
    sessionStorage.setItem(STATE_STORAGE_KEY, 'not-json{');
    expect(loadPersistedState()).toBeNull();
  });

  it('clearPersistedState removes only ps_appState', () => {
    sessionStorage.setItem(STATE_STORAGE_KEY, JSON.stringify({ v: 1, data: {} }));
    sessionStorage.setItem('ps_simEngine', 'agentic');
    sessionStorage.setItem('ps_debug', '1');

    clearPersistedState();

    expect(sessionStorage.getItem(STATE_STORAGE_KEY)).toBeNull();
    expect(sessionStorage.getItem('ps_simEngine')).toBe('agentic');
    expect(sessionStorage.getItem('ps_debug')).toBe('1');
  });

  it('quota error: first throw falls back to degraded snapshot without raw_xml', () => {
    state.model = { title: 'big', raw_xml: 'X'.repeat(1000), tasks: [{ name: 'T' }] };
    state.currentBpmnXml = 'X'.repeat(1000);
    state.lastAnalysisText = '# small';

    // Stub setItem: first attempt throws a quota error, second succeeds.
    let callCount = 0;
    const realSet = Storage.prototype.setItem;
    const setSpy = vi.spyOn(Storage.prototype, 'setItem').mockImplementation(function (key, value) {
      callCount += 1;
      if (callCount === 1) {
        const err = new Error('quota');
        err.name = 'QuotaExceededError';
        err.code = 22;
        throw err;
      }
      realSet.call(this, key, value);
    });

    try {
      savePersistedState();
    } finally {
      setSpy.mockRestore();
    }

    expect(callCount).toBe(2);
    expect(getLastQuotaStatus()).toBe('degraded');

    // The degraded envelope must preserve model metadata but not raw_xml.
    const raw = JSON.parse(sessionStorage.getItem(STATE_STORAGE_KEY));
    expect(raw.degraded).toBe(true);
    expect(raw.data.model.title).toBe('big');
    expect(raw.data.model.raw_xml).toBeUndefined();
    expect(raw.data.currentBpmnXml).toBeNull();
    expect(raw.data.lastAnalysisText).toBe('# small');
  });

  it('quota error: both throws → in-memory fallback, status = failed', () => {
    state.model = { title: 'x' };

    const setSpy = vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      const err = new Error('quota');
      err.name = 'QuotaExceededError';
      err.code = 22;
      throw err;
    });
    const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => { /* swallow */ });

    // Capture call counts BEFORE mockRestore — vitest's mockRestore clears
    // `mock.calls`, so asserting after the restore would always see zero.
    let warnCallCount = 0;
    let setCallCount = 0;
    try {
      savePersistedState();
      warnCallCount = warnSpy.mock.calls.length;
      setCallCount = setSpy.mock.calls.length;
    } finally {
      setSpy.mockRestore();
      warnSpy.mockRestore();
    }

    expect(setCallCount).toBe(2);
    expect(getLastQuotaStatus()).toBe('failed');
    expect(warnCallCount).toBeGreaterThan(0);
  });

  it('markStateDirty coalesces rapid calls into a single save', () => {
    vi.useFakeTimers();
    try {
      const setSpy = vi.spyOn(Storage.prototype, 'setItem');
      state.model = { title: 'debounced' };

      markStateDirty();
      markStateDirty();
      markStateDirty();
      expect(setSpy).not.toHaveBeenCalled();

      vi.advanceTimersByTime(500);
      // Exactly one save call should land for the burst.
      const setItemCalls = setSpy.mock.calls.filter(([k]) => k === STATE_STORAGE_KEY);
      expect(setItemCalls).toHaveLength(1);
      setSpy.mockRestore();
    } finally {
      vi.useRealTimers();
    }
  });

  it('loadPersistedState surfaces degraded flag from envelope', () => {
    sessionStorage.setItem(
      STATE_STORAGE_KEY,
      JSON.stringify({ v: STATE_SCHEMA_VERSION, data: { lastAnalysisText: 'kept' }, degraded: true })
    );
    const result = loadPersistedState();
    expect(result).toEqual({ restored: true, degraded: true });
    expect(state.lastAnalysisText).toBe('kept');
    expect(getLastQuotaStatus()).toBe('degraded');
  });

  it('clearPersistedState cancels a pending debounced save', () => {
    vi.useFakeTimers();
    try {
      const setSpy = vi.spyOn(Storage.prototype, 'setItem');
      state.model = { title: 'racey' };

      markStateDirty();
      // Mid-debounce, the user resets the session.
      clearPersistedState();
      vi.advanceTimersByTime(500);

      // The debounce timer must not fire after clear; nothing should be written.
      const setItemCalls = setSpy.mock.calls.filter(([k]) => k === STATE_STORAGE_KEY);
      expect(setItemCalls).toHaveLength(0);
      expect(sessionStorage.getItem(STATE_STORAGE_KEY)).toBeNull();
      setSpy.mockRestore();
    } finally {
      vi.useRealTimers();
    }
  });

  it('savePersistedState handles sessionStorage getter throwing SecurityError', () => {
    const realDescriptor = Object.getOwnPropertyDescriptor(globalThis, 'sessionStorage');
    Object.defineProperty(globalThis, 'sessionStorage', {
      configurable: true,
      get() {
        const err = new Error('storage blocked');
        err.name = 'SecurityError';
        throw err;
      },
    });
    try {
      state.model = { title: 'blocked' };
      // Must not throw; status surfaces the failure for the banner.
      expect(() => savePersistedState()).not.toThrow();
      expect(getLastQuotaStatus()).toBe('failed');
    } finally {
      if (realDescriptor) {
        Object.defineProperty(globalThis, 'sessionStorage', realDescriptor);
      } else {
        delete globalThis.sessionStorage;
      }
    }
  });

  it('short-circuits tier-1 once sticky-degraded (no QuotaExceededError on subsequent saves)', () => {
    state.model = { title: 'big', raw_xml: 'X'.repeat(2000) };

    // First save: tier-1 throws quota (1 setItem call), tier-2 writes the
    // degraded envelope (2nd setItem call). _lastQuotaStatus becomes 'degraded'.
    let setItemCallCount = 0;
    const realSet = Storage.prototype.setItem;
    const setSpy = vi.spyOn(Storage.prototype, 'setItem').mockImplementation(function (key, value) {
      setItemCallCount += 1;
      // Only the FIRST tier-1 attempt should throw. If tier-1 fires again on a
      // subsequent save, the short-circuit has regressed.
      if (setItemCallCount === 1) {
        const err = new Error('quota');
        err.name = 'QuotaExceededError';
        err.code = 22;
        throw err;
      }
      realSet.call(this, key, value);
    });

    try {
      savePersistedState();
      expect(setItemCallCount).toBe(2);
      expect(getLastQuotaStatus()).toBe('degraded');

      // Second save: must skip tier-1. Exactly one setItem call (tier-2 only).
      const before = setItemCallCount;
      savePersistedState();
      expect(setItemCallCount - before).toBe(1);

      // Envelope on disk still carries the degraded flag.
      const stored = JSON.parse(sessionStorage.getItem(STATE_STORAGE_KEY));
      expect(stored.degraded).toBe(true);
    } finally {
      setSpy.mockRestore();
    }
  });

  it('preserves degraded flag across post-restore saves (stickiness)', () => {
    // Seed a degraded envelope: state.model has no raw_xml, mirroring what
    // a tier-2 save would have produced on a prior page.
    state.model = { title: 'big-but-stripped' };  // no raw_xml
    state.lastAnalysisText = '# kept';
    sessionStorage.setItem(
      STATE_STORAGE_KEY,
      JSON.stringify({ v: STATE_SCHEMA_VERSION, data: { model: state.model, lastAnalysisText: state.lastAnalysisText }, degraded: true })
    );
    // Loading sets _lastQuotaStatus = 'degraded'.
    expect(loadPersistedState()).toEqual({ restored: true, degraded: true });
    expect(getLastQuotaStatus()).toBe('degraded');

    // The post-restore re-save fits at tier-1 (no raw_xml to strip). Without
    // stickiness, the new envelope would have no `degraded` flag and the
    // banner would silently stop appearing on future restores.
    savePersistedState();
    const reSaved = JSON.parse(sessionStorage.getItem(STATE_STORAGE_KEY));
    expect(reSaved.degraded).toBe(true);
    expect(getLastQuotaStatus()).toBe('degraded');

    // clearPersistedState resets the stickiness — a subsequent save is clean.
    clearPersistedState();
    expect(getLastQuotaStatus()).toBe('ok');
    state.model = { title: 'fresh', raw_xml: '<bpmn/>' };
    savePersistedState();
    const cleanSaved = JSON.parse(sessionStorage.getItem(STATE_STORAGE_KEY));
    expect(cleanSaved.degraded).toBeUndefined();
    expect(getLastQuotaStatus()).toBe('ok');
  });

  it('loadPersistedState returns null when sessionStorage getter throws', () => {
    const realDescriptor = Object.getOwnPropertyDescriptor(globalThis, 'sessionStorage');
    Object.defineProperty(globalThis, 'sessionStorage', {
      configurable: true,
      get() {
        const err = new Error('storage blocked');
        err.name = 'SecurityError';
        throw err;
      },
    });
    try {
      expect(() => loadPersistedState()).not.toThrow();
      expect(loadPersistedState()).toBeNull();
    } finally {
      if (realDescriptor) {
        Object.defineProperty(globalThis, 'sessionStorage', realDescriptor);
      } else {
        delete globalThis.sessionStorage;
      }
    }
  });
});
