import { describe, it, expect, beforeEach, vi } from 'vitest';
import { state, uid } from '../state.js';
import {
  defaultCountDistCfg, defaultCostDistCfg, makeResource,
  addResource, removeResource, saveResource, saveResourceDist, commitResourceDist,
  renderResourcesTable, toggleResourcesSection,
} from '../resources.js';

beforeEach(() => {
  state._nextId = 1;
  state.timetables = [{ id: 100, name: 'Standard' }];
  state.resources = [];
  state.model = null;
  state.taskCfg = {};
  state.resourcesCollapsed = false;
  state.aiChosenKeys.clear();
  state.userOverriddenKeys.clear();
  state.aiValues = {};

  document.body.innerHTML = `
    <table><tbody id="res-tbody"></tbody></table>
    <div id="overview-card" class="hidden"><div id="overview-body"></div></div>
    <div id="resources-body"></div>
    <button id="res-toggle-btn"></button>
    <span id="resources-summary"></span>
  `;
});

// ─── defaultCountDistCfg ─────────────────────────────
describe('defaultCountDistCfg', () => {
  it('returns Fixed dist with clamped count', () => {
    const cfg = defaultCountDistCfg(3);
    expect(cfg.dist).toBe('Fixed');
    expect(cfg.mean).toBe(3);
    expect(cfg.min).toBe(2);
    expect(cfg.max).toBe(4);
  });

  it('clamps count to min 1', () => {
    expect(defaultCountDistCfg(0).mean).toBe(1);
  });

  it('clamps count to max 5', () => {
    expect(defaultCountDistCfg(10).mean).toBe(5);
  });

  it('defaults to 1 for non-numeric input', () => {
    expect(defaultCountDistCfg(undefined).mean).toBe(1);
  });
});

// ─── defaultCostDistCfg ──────────────────────────────
describe('defaultCostDistCfg', () => {
  it('returns Fixed dist with cost-based bounds', () => {
    const cfg = defaultCostDistCfg(100);
    expect(cfg.dist).toBe('Fixed');
    expect(cfg.mean).toBe(100);
    expect(cfg.min).toBeCloseTo(70);
    expect(cfg.max).toBeCloseTo(130);
  });

  it('clamps negative cost to 0', () => {
    expect(defaultCostDistCfg(-5).mean).toBe(0);
  });
});

// ─── makeResource ────────────────────────────────────
describe('makeResource', () => {
  it('creates a resource with all fields', () => {
    const r = makeResource('Chef', 2, 30, 100);
    expect(r.name).toBe('Chef');
    expect(r.count).toBe(2);
    expect(r.costPerHr).toBe(30);
    expect(r.timetableId).toBe(100);
    expect(r.countDistCfg.dist).toBe('Fixed');
    expect(r.costDistCfg.dist).toBe('Fixed');
    expect(r.id).toBeGreaterThan(0);
  });
});

// ─── addResource / removeResource ────────────────────
describe('addResource / removeResource', () => {
  it('adds a resource with defaults', () => {
    addResource();
    expect(state.resources).toHaveLength(1);
    expect(state.resources[0].name).toBe('New Resource');
  });

  it('does not remove the last resource', () => {
    addResource();
    const id = state.resources[0].id;
    removeResource(id);
    expect(state.resources).toHaveLength(1);
  });

  it('removes a resource when multiple exist', () => {
    addResource();
    addResource();
    const id = state.resources[1].id;
    removeResource(id);
    expect(state.resources).toHaveLength(1);
  });
});

// ─── saveResource ────────────────────────────────────
describe('saveResource', () => {
  it('updates name', () => {
    addResource();
    const id = state.resources[0].id;
    saveResource(id, 'name', 'Cook');
    expect(state.resources[0].name).toBe('Cook');
  });

  it('updates count as number and clamps to 1-5', () => {
    addResource();
    const id = state.resources[0].id;
    saveResource(id, 'count', '10');
    expect(state.resources[0].count).toBe(5);
  });

  it('updates costPerHr as number, non-negative', () => {
    addResource();
    const id = state.resources[0].id;
    saveResource(id, 'costPerHr', '-5');
    expect(state.resources[0].costPerHr).toBe(0);
  });

  it('resets count dist to Fixed when count changes', () => {
    addResource();
    const id = state.resources[0].id;
    state.resources[0].countDistCfg.dist = 'Normal';
    saveResource(id, 'count', '3');
    expect(state.resources[0].countDistCfg.dist).toBe('Fixed');
  });

  it('does nothing for unknown id', () => {
    addResource();
    saveResource(999, 'name', 'Nope');
    expect(state.resources[0].name).toBe('New Resource');
  });
});

// ─── saveResourceDist ────────────────────────────────
describe('saveResourceDist', () => {
  it('updates distribution type', () => {
    addResource();
    const id = state.resources[0].id;
    saveResourceDist(id, 'countDist', 'dist', 'Normal');
    expect(state.resources[0].countDistCfg.dist).toBe('Normal');
  });

  it('updates numeric field and clamps count mean to 1-5', () => {
    addResource();
    const id = state.resources[0].id;
    saveResourceDist(id, 'countDist', 'mean', '10');
    commitResourceDist(id, 'countDist');
    expect(state.resources[0].countDistCfg.mean).toBe(5);
    expect(state.resources[0].count).toBe(5);
  });

  it('ignores non-finite values', () => {
    addResource();
    const id = state.resources[0].id;
    const before = state.resources[0].countDistCfg.mean;
    saveResourceDist(id, 'countDist', 'mean', 'abc');
    expect(state.resources[0].countDistCfg.mean).toBe(before);
  });

  it('updates cost dist field', () => {
    addResource();
    const id = state.resources[0].id;
    saveResourceDist(id, 'costDist', 'mean', '50');
    commitResourceDist(id, 'costDist');
    expect(state.resources[0].costDistCfg.mean).toBe(50);
    expect(state.resources[0].costPerHr).toBe(50);
  });

  it('does nothing for unknown id', () => {
    addResource();
    const before = state.resources[0].countDistCfg.mean;
    saveResourceDist(999, 'countDist', 'mean', '3');
    expect(state.resources[0].countDistCfg.mean).toBe(before);
  });
});

// ─── renderResourcesTable ────────────────────────────
describe('renderResourcesTable', () => {
  it('renders rows for each resource', () => {
    addResource();
    addResource();
    renderResourcesTable();
    const rows = document.getElementById('res-tbody').querySelectorAll('tr');
    expect(rows).toHaveLength(2);
  });

  it('does nothing when tbody is missing', () => {
    document.body.innerHTML = '';
    expect(() => renderResourcesTable()).not.toThrow();
  });
});

// ─── toggleResourcesSection ──────────────────────────
describe('toggleResourcesSection', () => {
  it('toggles collapsed state', () => {
    addResource();
    expect(state.resourcesCollapsed).toBe(false);
    toggleResourcesSection();
    expect(state.resourcesCollapsed).toBe(true);
    toggleResourcesSection();
    expect(state.resourcesCollapsed).toBe(false);
  });
});


describe('resource branch edge cases', () => {
  it('normalizes zero, non-numeric, and missing values when saving scalar fields', () => {
    addResource();
    const id = state.resources[0].id;

    saveResource(id, 'count', '0');
    expect(state.resources[0].count).toBe(1);
    expect(state.resources[0].countDistCfg.mean).toBe(1);

    saveResource(id, 'costPerHr', 'abc');
    expect(state.resources[0].costPerHr).toBe(0);
    expect(state.resources[0].costDistCfg.mean).toBe(0);
  });

  it('ignores missing distribution configs and normalizes fallback means on commit', () => {
    expect(() => commitResourceDist(999, 'countDist')).not.toThrow();
    addResource();
    const id = state.resources[0].id;

    delete state.resources[0].countDistCfg;
    expect(() => saveResourceDist(id, 'countDist', 'mean', '3')).not.toThrow();
    expect(() => commitResourceDist(id, 'countDist')).not.toThrow();

    state.resources[0].countDistCfg = { dist: 'Normal', mean: 0, stddev: 0, min: 0, max: 0, mode: 0, exponent: 'bad' };
    state.resources[0].count = 4;
    commitResourceDist(id, 'countDist');
    expect(state.resources[0].countDistCfg).toMatchObject({ mean: 1, stddev: 1, min: 1, max: 1, mode: 1, exponent: 0 });
    expect(state.resources[0].count).toBe(1);

    state.resources[0].costDistCfg = { dist: 'Uniform', mean: 0, stddev: -2, min: -5, max: 10, mode: 0, exponent: 'bad' };
    state.resources[0].costPerHr = 33;
    commitResourceDist(id, 'costDist');
    expect(state.resources[0].costDistCfg).toMatchObject({ mean: 0, stddev: 0, min: 0, max: 10, mode: 0, exponent: 0 });
    expect(state.resources[0].costPerHr).toBe(33);
  });

  it('renders missing configs, selected timetables, and collapsed summaries', () => {
    state.resourcesCollapsed = true;
    state.resources = [
      { id: 1, name: 'Solo', count: 2, costPerHr: 40, timetableId: 100 },
    ];

    renderResourcesTable();

    const row = document.querySelector('#res-tbody tr');
    expect(row).toBeTruthy();
    expect(state.resources[0].countDistCfg.dist).toBe('Fixed');
    expect(state.resources[0].costDistCfg.dist).toBe('Fixed');
    expect(row.querySelector('td:nth-child(4) select').value).toBe('100');
    expect(row.querySelector('.tbl-btn-remove').disabled).toBe(true);
    expect(document.getElementById('resources-body').classList.contains('hidden')).toBe(true);
    expect(document.getElementById('resources-summary').textContent).toBe('1 resource');
  });

  it('coalesces queued rerenders from rapid resource changes', () => {
    const originalRaf = globalThis.requestAnimationFrame;
    const callbacks = [];
    globalThis.requestAnimationFrame = vi.fn(cb => {
      callbacks.push(cb);
      return callbacks.length;
    });

    addResource();
    addResource();
    expect(callbacks.length).toBe(2);
    callbacks.forEach(cb => cb(performance.now()));

    globalThis.requestAnimationFrame = originalRaf;
  });
});
