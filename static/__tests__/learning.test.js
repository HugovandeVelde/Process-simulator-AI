import { describe, it, expect, beforeEach, vi, afterEach } from 'vitest';

let learning;
let state;

beforeEach(async () => {
  vi.resetModules();
  localStorage.clear();
  // Set migration flag so restoreQueue doesn't wipe everything
  localStorage.setItem('ps_queue_v2', '1');

  document.body.innerHTML = `
    <div id="actions-card">
      <span id="actions-hint"></span>
    </div>
    <div id="toast" class="hidden"></div>
    <input id="gen-throughput" value="5">
  `;

  vi.restoreAllMocks();
  globalThis.fetch = vi.fn().mockResolvedValue({
    ok: true,
    json: () => Promise.resolve({}),
  });

  // Import fresh instances so state and learning share the same module
  const stateMod = await import('../state.js');
  state = stateMod.state;

  state.aiChosenKeys.clear();
  state.userOverriddenKeys.clear();
  state.aiValues = {};
  state.resources = [];
  state.taskCfg = {};
  state.model = null;
  state.currentModel = 'test-model';

  learning = await import('../learning.js');
});

afterEach(() => {
  learning.destroyLearning();
});

// ─── initLearning ────────────────────────────────────
describe('initLearning', () => {
  it('initializes without crashing', () => {
    expect(() => learning.initLearning('Test Process')).not.toThrow();
  });

  it('creates sync status element', () => {
    learning.initLearning('Test Process');
    const el = document.getElementById('learning-sync-status');
    expect(el).not.toBeNull();
    expect(el.textContent).toBe('All synced');
  });
});

// ─── storeAiValue ────────────────────────────────────
describe('storeAiValue', () => {
  it('stores value in state.aiValues', () => {
    learning.storeAiValue('task:a:dist', 'Normal');
    expect(state.aiValues['task:a:dist']).toBe('Normal');
  });

  it('does nothing for null key', () => {
    learning.storeAiValue(null, 'val');
    expect(Object.keys(state.aiValues)).toHaveLength(0);
  });

  it('converts non-string to string', () => {
    learning.storeAiValue('task:a:mean', 10);
    expect(state.aiValues['task:a:mean']).toBe('10');
  });
});

// ─── captureCorrection ───────────────────────────────
describe('captureCorrection', () => {
  beforeEach(() => {
    learning.initLearning('Test Process');
    // AI suggested Normal(10,2); user has since changed form to Fixed(10).
    state.taskCfg.a = { dist: 'Fixed', mean: 10, stddev: 0, min: 0, max: 0, mode: 0, timeUnit: 'Minutes' };
    learning.storeAiBundleSnapshot('task:a:durationBundle', 'Normal(mean=10,stddev=2); unit=Minutes');
  });

  it('captures a valid correction', () => {
    // task:a:dist resolves to bundle key task:a:durationBundle
    // AI spec != current spec → captured
    const result = learning.captureCorrection(
      'task:a:dist', 'Distribution type', 'Normal', 'Fixed',
    );
    expect(result).toBe(true);
    expect(learning.queueSize()).toBe(1);
    // Entry uses the bundle key, not the member field key
    const snapshot = learning.learningQueueSnapshot();
    expect(snapshot.entries[0].fieldKey).toBe('task:a:durationBundle');
  });

  it('skips when ai value is unknown (?)', () => {
    // Non-distribution field (no bundle key) with unknown AI value
    state.aiValues['general:throughput'] = '?';
    const result = learning.captureCorrection(
      'general:throughput', 'Throughput', '?', '10',
    );
    expect(result).toBe(false);
  });

  it('skips when values are equivalent', () => {
    // Non-distribution field — classic field-level path
    state.aiValues['general:throughput'] = '10';
    const result = learning.captureCorrection(
      'general:throughput', 'Throughput', '10', '10',
    );
    expect(result).toBe(false);
  });

  it('skips when values are numerically equivalent', () => {
    state.aiValues['general:throughput'] = '10.0';
    const result = learning.captureCorrection(
      'general:throughput', 'Throughput', '10.0', '10',
    );
    expect(result).toBe(false);
  });

  it('skips without process title', async () => {
    vi.resetModules();
    localStorage.setItem('ps_queue_v2', '1');
    const fresh = await import('../learning.js');
    // Don't call initLearning, so no process title
    const result = fresh.captureCorrection(
      'task:a:dist', 'Distribution', 'Normal', 'Fixed',
    );
    expect(result).toBe(false);
    fresh.destroyLearning();
  });

  it('deduplicates same correction', () => {
    // Same form state both calls → same signature → second call is a no-op
    learning.captureCorrection('task:a:dist', 'Dist', 'Normal', 'Fixed');
    learning.captureCorrection('task:a:dist', 'Dist', 'Normal', 'Fixed');
    expect(learning.queueSize()).toBe(1);
  });

  it('last-write-wins per field key', () => {
    learning.captureCorrection('task:a:dist', 'Dist', 'Normal', 'Fixed');
    // Change form state to a different distribution
    state.taskCfg.a = { dist: 'Uniform', min: 3, max: 7, mean: 0, stddev: 0, mode: 0, timeUnit: 'Minutes' };
    learning.captureCorrection('task:a:dist', 'Dist', 'Normal', 'Uniform');
    expect(learning.queueSize()).toBe(1);
    const snapshot = learning.learningQueueSnapshot();
    expect(snapshot.entries[0].userValue).toBe('Uniform(min=3,max=7); unit=Minutes');
  });

  it('removes correction when user reverts to AI value', () => {
    learning.captureCorrection('task:a:dist', 'Dist', 'Normal', 'Fixed');
    expect(learning.queueSize()).toBe(1);
    // Revert form state to match AI snapshot exactly
    state.taskCfg.a = { dist: 'Normal', mean: 10, stddev: 2, min: 0, max: 0, mode: 0, timeUnit: 'Minutes' };
    learning.captureCorrection('task:a:dist', 'Dist', 'Normal', 'Normal');
    expect(learning.queueSize()).toBe(0);
  });
});

function seedBundleCorrection() {
  state.taskCfg.a = { dist: 'Fixed', mean: 10, stddev: 0, min: 0, max: 0, mode: 0, timeUnit: 'Minutes' };
  learning.storeAiBundleSnapshot('task:a:durationBundle', 'Normal(mean=10,stddev=2); unit=Minutes');
  learning.captureCorrection('task:a:dist', 'Dist', 'Normal', 'Fixed');
}

// ─── bundle snapshots ───────────────────────────────
describe('bundle snapshots', () => {
  beforeEach(() => {
    learning.initLearning('Bundle Process');
    state.model = { tasks: [{ name: 'Cut Dough' }] };
    state.taskCfg.cut_dough = {
      dist: 'Fixed', mean: 10, stddev: 0, min: 0, max: 0, mode: 0, exponent: 2, timeUnit: 'Minutes',
      costDist: 'Uniform', costMean: 0, costStddev: 0, costMin: 2, costMax: 5, costMode: 0, costExponent: 2,
    };
    state.resources = [{
      id: 7,
      name: 'Lane: Baker (under Kitchen)',
      countDistCfg: { dist: 'Normal', mean: 2, stddev: 1, min: 0, max: 0, mode: 0, exponent: 2 },
      costDistCfg: { dist: 'Exponential', mean: 0, stddev: 0, min: 20, max: 60, mode: 0, exponent: 3 },
    }];
  });

  it('captures task cost bundle corrections from current state', () => {
    learning.captureAIBundleFromState('task:cut_dough:taskCostBundle');
    state.taskCfg.cut_dough.costMin = 3;

    expect(learning.captureCorrection('task:cut_dough:costMin', 'Cost min', '2', '3')).toBe(true);
    const entry = learning.learningQueueSnapshot().entries[0];
    expect(entry.fieldKey).toBe('task:cut_dough:taskCostBundle');
    expect(entry.userValue).toBe('Uniform(min=3,max=5)');
    expect(learning.semanticMetaFromKey(entry.fieldKey)).toMatchObject({ entityType: 'task', entityName: 'Cut Dough', fieldKind: 'task_cost_distribution' });
  });

  it('captures resource count and cost bundle corrections with normalized entity names', () => {
    learning.captureAIBundleFromState('resource:7:countDist:bundle');
    state.resources[0].countDistCfg.mean = 4;
    expect(learning.captureCorrection('resource:7:countDist:mean', 'Count mean', '2', '4')).toBe(true);

    learning.captureAIBundleFromState('resource:7:costDist:bundle');
    state.resources[0].costDistCfg.max = 90;
    expect(learning.captureCorrection('resource:7:costDist:max', 'Cost max', '60', '90')).toBe(true);

    const entries = learning.learningQueueSnapshot().entries.sort((a, b) => a.fieldKey.localeCompare(b.fieldKey));
    expect(entries.map(e => e.fieldKey)).toEqual(['resource:7:costDist:bundle', 'resource:7:countDist:bundle']);
    expect(learning.fieldLabelFromKey(entries[0].fieldKey)).toContain("resource 'Lane: Baker (under Kitchen)'");
    expect(learning.semanticMetaFromKey(entries[0].fieldKey)).toMatchObject({ entityName: 'Baker', fieldKind: 'resource_cost_distribution' });
    expect(learning.semanticMetaFromKey(entries[1].fieldKey).fieldKind).toBe('resource_count_distribution');
  });

  it('skips bundle capture when no snapshot or current state is available', () => {
    expect(learning.captureCorrection('task:missing:mean', 'Mean', '1', '2')).toBe(false);
    learning.storeAiBundleSnapshot('task:missing:durationBundle', 'Fixed(value=1); unit=Minutes');
    expect(learning.captureCorrection('task:missing:mean', 'Mean', '1', '2')).toBe(false);
    expect(learning.queueSize()).toBe(0);
  });

  it('clears bundle snapshots so later distribution edits are ignored', () => {
    learning.captureAIBundleFromState('task:cut_dough:durationBundle');
    learning.clearAiBundleSnapshots();
    state.taskCfg.cut_dough.mean = 12;
    expect(learning.captureCorrection('task:cut_dough:mean', 'Mean', '10', '12')).toBe(false);
  });
});

// ─── flushCorrections ────────────────────────────────
describe('flushCorrections', () => {
  it('sends queued corrections', async () => {
    learning.initLearning('Test Process');
    seedBundleCorrection();

    await learning.flushCorrections();

    expect(globalThis.fetch).toHaveBeenCalledWith(
      '/api/corrections',
      expect.objectContaining({ method: 'POST' }),
    );
    // Correction should be acknowledged and removed
    expect(learning.queueSize()).toBe(0);
  });

  it('keeps corrections on server error', async () => {
    learning.initLearning('Test Process');
    seedBundleCorrection();

    globalThis.fetch = vi.fn().mockResolvedValue({
      ok: false,
      status: 500,
    });

    await learning.flushCorrections();

    // Should still be in queue
    expect(learning.queueSize()).toBe(1);
  });

  it('handles network error', async () => {
    learning.initLearning('Test Process');
    seedBundleCorrection();

    globalThis.fetch = vi.fn().mockRejectedValue(new Error('Offline'));

    await learning.flushCorrections();
    expect(learning.queueSize()).toBe(1);
  });
});

// ─── learningQueueSnapshot ───────────────────────────
describe('learningQueueSnapshot', () => {
  it('returns snapshot with all fields', () => {
    learning.initLearning('Test Process');
    const snapshot = learning.learningQueueSnapshot();
    expect(snapshot).toHaveProperty('processTitle', 'Test Process');
    expect(snapshot).toHaveProperty('queued', 0);
    expect(snapshot).toHaveProperty('inflight', 0);
    expect(snapshot).toHaveProperty('status');
    expect(snapshot).toHaveProperty('entries');
  });
});

// ─── fieldLabelFromKey ───────────────────────────────
describe('fieldLabelFromKey', () => {
  it('returns label for general throughput', () => {
    expect(learning.fieldLabelFromKey('general:throughput')).toBe('Throughput (units/hr)');
  });

  it('returns label for task field', () => {
    state.model = { tasks: [{ name: 'Order Pizza' }] };
    const label = learning.fieldLabelFromKey('task:order_pizza:dist');
    expect(label).toContain('Distribution type');
    expect(label).toContain('Order Pizza');
  });

  it('returns label for resource field', () => {
    state.resources = [{ id: 1, name: 'Chef' }];
    const label = learning.fieldLabelFromKey('resource:1:count');
    expect(label).toContain('Worker count');
    expect(label).toContain('Chef');
  });

  it('returns label for resource dist field', () => {
    state.resources = [{ id: 1, name: 'Chef' }];
    const label = learning.fieldLabelFromKey('resource:1:countDist:mean');
    expect(label).toContain('count distribution');
    expect(label).toContain('Chef');
  });

  it('returns raw key for unknown format', () => {
    expect(learning.fieldLabelFromKey('unknown:key')).toBe('unknown:key');
  });

  it('returns max-iterations label for gateway:GW1:max_iterations', () => {
    expect(learning.fieldLabelFromKey('gateway:GW1:max_iterations'))
      .toBe('Gateway GW1 → Max iterations');
  });

  it('returns branch probability label for gateway:GW1:branch:e_yes', () => {
    expect(learning.fieldLabelFromKey('gateway:GW1:branch:e_yes'))
      .toBe('Gateway GW1 → Branch e_yes probability');
  });
});

describe('field labels and semantic metadata edge cases', () => {
  beforeEach(() => {
    learning.initLearning('Pool: Intake (under Root)');
    state.model = { tasks: [{ name: 'Review Form' }] };
    state.resources = [{ id: 3, name: 'Role: Clerk' }];
  });

  it('falls back for malformed gateway labels and unknown task/resource names', () => {
    expect(learning.fieldLabelFromKey('gateway:GW1')).toBe('gateway:GW1');
    expect(learning.fieldLabelFromKey('gateway:GW1:other')).toBe('gateway:GW1:other');
    expect(learning.fieldLabelFromKey('task:missing_slug:unknownField')).toBe("unknownField for task 'missing_slug'");
    expect(learning.fieldLabelFromKey('resource:99:count')).toBe("Worker count for resource 'resource 99'");
    expect(learning.fieldLabelFromKey('resource:99:countDist:bundle')).toBe("Count distribution for resource 'resource 99'");
  });

  it('normalizes entity names and gateway semantic kinds', () => {
    expect(learning.semanticMetaFromKey('general:other').entityName).toBe('Intake');
    expect(learning.semanticMetaFromKey('task:review_form:durationBundle')).toMatchObject({
      entityType: 'task', entityName: 'Review Form', fieldKind: 'task_duration_distribution',
    });
    expect(learning.semanticMetaFromKey('resource:3:costDist:bundle')).toMatchObject({
      entityType: 'resource', entityName: 'Clerk', fieldKind: 'resource_cost_distribution',
    });
    expect(learning.semanticMetaFromKey('gateway:GW1:max_iterations')).toMatchObject({
      entityType: 'gateway', entityName: 'GW1', fieldKind: 'max_iterations',
    });
    expect(learning.semanticMetaFromKey('gateway:GW1')).toMatchObject({
      entityType: 'gateway', entityName: '', fieldKind: 'unknown',
    });
  });

  it('covers remaining task/resource field kind categories', () => {
    expect(learning.taskFieldKind('durationBundle')).toBe('task_duration_distribution');
    expect(learning.taskFieldKind('taskCostBundle')).toBe('task_cost_distribution');
    expect(learning.taskFieldKind('max')).toBe('duration');
    expect(learning.taskFieldKind('costMax')).toBe('task_cost');
    expect(learning.resourceFieldKind('countDist', 'bundle')).toBe('resource_count_distribution');
    expect(learning.resourceFieldKind('costDist', 'bundle')).toBe('resource_cost_distribution');
    expect(learning.resourceFieldKind('', '')).toBe('resource_setting');
  });
});

// ─── queueSize ───────────────────────────────────────
describe('queueSize', () => {
  it('returns 0 initially', () => {
    learning.initLearning('Test');
    expect(learning.queueSize()).toBe(0);
  });
});

// ─── Queue persistence ───────────────────────────────
describe('queue persistence', () => {
  it('persists queue to localStorage', () => {
    learning.initLearning('Test Process');
    seedBundleCorrection();

    const stored = JSON.parse(localStorage.getItem('ps_correction_queue'));
    expect(Object.keys(stored).length).toBe(1);
  });

  it('restores queue on new init', async () => {
    learning.initLearning('Test Process');
    seedBundleCorrection();
    learning.destroyLearning();

    // Re-import fresh
    vi.resetModules();
    const fresh = await import('../learning.js');
    fresh.initLearning('Test Process');
    expect(fresh.queueSize()).toBe(1);
    fresh.destroyLearning();
  });
});

// ─── destroyLearning ─────────────────────────────────
describe('destroyLearning', () => {
  it('clears intervals without crashing', () => {
    learning.initLearning('Test');
    expect(() => learning.destroyLearning()).not.toThrow();
  });
});

// ─── semanticMetaFromKey ──────────────────────────────
describe('semanticMetaFromKey', () => {
  beforeEach(() => {
    learning.initLearning('My Process');
    state.resources = [{ id: 1, name: 'Clerk' }, { id: 2, name: 'Manager' }];
  });

  it('returns general fallback for null key', () => {
    const meta = learning.semanticMetaFromKey(null);
    expect(meta.entityType).toBe('general');
    expect(meta.fieldKind).toBe('general_setting');
  });

  it('returns throughput kind for general:throughput key', () => {
    const meta = learning.semanticMetaFromKey('general:throughput');
    expect(meta.entityType).toBe('general');
    expect(meta.fieldKind).toBe('throughput_per_hour');
  });

  it('returns task entity for task:slug:field key', () => {
    const meta = learning.semanticMetaFromKey('task:order-pizza:dist');
    expect(meta.entityType).toBe('task');
    expect(meta.fieldKind).toBe('duration');
  });

  it('returns resource entity for resource:id:group:field key', () => {
    const meta = learning.semanticMetaFromKey('resource:1:countDist:count');
    expect(meta.entityType).toBe('resource');
    expect(meta.entityName).toBe('Clerk');
    expect(meta.fieldKind).toBe('worker_count');
  });

  it('returns fallback for resource with unknown id', () => {
    const meta = learning.semanticMetaFromKey('resource:999:countDist:count');
    expect(meta.entityType).toBe('general');
    expect(meta.fieldKind).toBe('general_setting');
  });

  it('returns gateway entity with branch_probability for gateway:GW1:branch:e_yes', () => {
    const meta = learning.semanticMetaFromKey('gateway:GW1:branch:e_yes');
    expect(meta.entityType).toBe('gateway');
    expect(meta.entityName).toBe('GW1');
    expect(meta.fieldKind).toBe('branch_probability');
  });
});

// ─── taskFieldKind ────────────────────────────────────
describe('taskFieldKind', () => {
  beforeEach(() => learning.initLearning('Test'));

  it('returns resource_assignment for resource field', () => {
    expect(learning.taskFieldKind('resource')).toBe('resource_assignment');
  });

  it('returns dependencies for dependencies field', () => {
    expect(learning.taskFieldKind('dependencies')).toBe('dependencies');
  });

  it('returns start_conditions for conditions field', () => {
    expect(learning.taskFieldKind('conditions')).toBe('start_conditions');
  });

  it('returns duration for dist/mean/stddev fields', () => {
    expect(learning.taskFieldKind('dist')).toBe('duration');
    expect(learning.taskFieldKind('mean')).toBe('duration');
    expect(learning.taskFieldKind('stddev')).toBe('duration');
  });

  it('returns task_cost for cost fields', () => {
    expect(learning.taskFieldKind('costDist')).toBe('task_cost');
    expect(learning.taskFieldKind('costMean')).toBe('task_cost');
  });

  it('returns limitation for limitation-prefixed fields', () => {
    expect(learning.taskFieldKind('limitationValue')).toBe('limitation');
  });

  it('returns field itself for unknown fields', () => {
    expect(learning.taskFieldKind('someCustomField')).toBe('someCustomField');
  });

  it('returns task_setting for empty field', () => {
    expect(learning.taskFieldKind('')).toBe('task_setting');
  });
});

// ─── resourceFieldKind ───────────────────────────────
describe('resourceFieldKind', () => {
  beforeEach(() => learning.initLearning('Test'));

  it('returns worker_count for countDist group', () => {
    expect(learning.resourceFieldKind('countDist', 'mean')).toBe('worker_count');
  });

  it('returns worker_count for count field', () => {
    expect(learning.resourceFieldKind('other', 'count')).toBe('worker_count');
  });

  it('returns cost_per_hour for costDist group', () => {
    expect(learning.resourceFieldKind('costDist', 'mean')).toBe('cost_per_hour');
  });

  it('returns cost_per_hour for costPerHr field', () => {
    expect(learning.resourceFieldKind('other', 'costPerHr')).toBe('cost_per_hour');
  });

  it('returns field for unknown group/field', () => {
    expect(learning.resourceFieldKind('', 'myField')).toBe('myField');
  });

  it('returns group when field is empty', () => {
    expect(learning.resourceFieldKind('myGroup', '')).toBe('myGroup');
  });
});
