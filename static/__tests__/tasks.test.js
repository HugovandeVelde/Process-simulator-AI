import { describe, it, expect, beforeEach } from 'vitest';
import { state } from '../state.js';
import { slugify, cardIdFor } from '../utils.js';
import {
  defaultTaskCfg, normalizeLimitation, serializeTaskDependencies,
  serializeTaskDependenciesForPayload,
  saveTask, addTaskDep, removeTaskDep, removeTaskBranchDep,
  addTaskCondition, removeTaskCondition, saveTaskCondition,
  toggleTaskCollapse, collapseAllTasks, expandAllTasks,
  saveTaskLimitation, addIssue, removeIssue, saveIssue,
  renderTaskCardElement, deleteTask, saveAgenticHint,
} from '../tasks.js';
import { deleteGateway } from '../gateways.js';
import { renderDiagramObjects } from '../diagram-objects.js';

beforeEach(() => {
  state._nextId = 1;
  state.resources = [{ id: 1, name: 'Chef', count: 1, costPerHr: 25 }];
  state.model = {
    tasks: [
      { name: 'Order Pizza' },
      { name: 'Bake Pizza' },
      { name: 'Deliver Pizza' },
    ],
    flows: [],
  };
  state.taskCfg = {};
  state.timetables = [{ id: 100, name: 'Standard' }];
  state.lastParameterSet = null;
  state.gatewayUiState = {};
  state.aiChosenKeys.clear();
  state.userOverriddenKeys.clear();
  state.aiValues = {};

  document.body.innerHTML = `
    <div id="process-objects-section" class="task-list"></div>
    <div id="overview-card" class="hidden"><div id="overview-body"></div></div>
    <input id="gen-throughput" value="5">
    <table><tbody id="res-tbody"></tbody></table>
    <div id="resources-body"></div>
    <button id="res-toggle-btn"></button>
    <span id="resources-summary"></span>
  `;
});

// ─── defaultTaskCfg ──────────────────────────────────
describe('defaultTaskCfg', () => {
  it('returns expected defaults', () => {
    const cfg = defaultTaskCfg();
    expect(cfg.resource).toBe('Chef');
    expect(cfg.dist).toBe('Fixed');
    expect(cfg.mean).toBe(10);
    expect(cfg.timeUnit).toBe('Minutes');
    expect(cfg.costDist).toBe('Fixed');
    expect(cfg.costMean).toBe(0);
    expect(cfg.ignoreDuration).toBe(false);
    expect(cfg.limitation.kind).toBe('None');
    expect(cfg.issues).toEqual([]);
    expect(cfg.deps).toBeUndefined();
    expect(cfg.conditions).toEqual([]);
    expect(cfg.collapsed).toBe(false);
  });

  it('falls back to (none) when no resources', () => {
    state.resources = [];
    const cfg = defaultTaskCfg();
    expect(cfg.resource).toBe('(none)');
  });

  it('includes empty branchDeps array', () => {
    const cfg = defaultTaskCfg();
    expect(Array.isArray(cfg.branchDeps)).toBe(true);
    expect(cfg.branchDeps).toEqual([]);
  });

  it('preserves deps: undefined for auto-detect', () => {
    // CRITICAL: do NOT change deps default. undefined triggers auto-detect
    // from flows in renderTaskCardHtml at tasks.js:866.
    const cfg = defaultTaskCfg();
    expect(cfg.deps).toBeUndefined();
  });
});

// ─── normalizeLimitation ─────────────────────────────
describe('normalizeLimitation', () => {
  it('returns defaults for null input', () => {
    const lim = normalizeLimitation(null);
    expect(lim.kind).toBe('None');
    expect(lim.value).toBe(1);
  });

  it('normalizes valid kind', () => {
    const lim = normalizeLimitation({ kind: 'BatchSize', value: 50, unit: 'items' });
    expect(lim.kind).toBe('BatchSize');
    expect(lim.value).toBe(50);
    expect(lim.unit).toBe('items');
  });

  it('rejects invalid kind', () => {
    const lim = normalizeLimitation({ kind: 'InvalidKind' });
    expect(lim.kind).toBe('None');
  });

  it('clamps negative value to 0', () => {
    const lim = normalizeLimitation({ kind: 'BatchSize', value: -5 });
    expect(lim.value).toBe(0);
  });
});

// ─── serializeTaskDependencies ───────────────────────
describe('serializeTaskDependencies', () => {
  it('joins with pipe separator', () => {
    expect(serializeTaskDependencies(['A', 'B'])).toBe('A | B');
  });
  it('returns "none" for empty', () => {
    expect(serializeTaskDependencies([])).toBe('none');
  });
  it('filters blank entries', () => {
    expect(serializeTaskDependencies(['A', '', 'B'])).toBe('A | B');
  });
  it('handles non-array', () => {
    expect(serializeTaskDependencies(null)).toBe('none');
  });
});

// ─── saveTask ────────────────────────────────────────
describe('saveTask', () => {
  it('updates a numeric field', () => {
    const slug = slugify('Order Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    saveTask(slug, 'mean', '20');
    expect(state.taskCfg[slug].mean).toBe(20);
  });

  it('updates a string field', () => {
    const slug = slugify('Order Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    saveTask(slug, 'resource', '(none)');
    expect(state.taskCfg[slug].resource).toBe('(none)');
  });

  it('does nothing for unknown slug', () => {
    expect(() => saveTask('nope', 'mean', '5')).not.toThrow();
  });
});

// ─── Dependencies ────────────────────────────────────
describe('addTaskDep / removeTaskDep', () => {
  it('adds a dependency', () => {
    const slug = slugify('Bake Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    state.taskCfg[slug].deps = [];
    addTaskDep(slug, 'Order Pizza');
    expect(state.taskCfg[slug].deps).toContain('Order Pizza');
  });

  it('does not add duplicate', () => {
    const slug = slugify('Bake Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    state.taskCfg[slug].deps = ['Order Pizza'];
    addTaskDep(slug, 'Order Pizza');
    expect(state.taskCfg[slug].deps).toHaveLength(1);
  });

  it('initializes deps from undefined', () => {
    const slug = slugify('Bake Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    // deps is undefined by default
    addTaskDep(slug, 'Order Pizza');
    expect(state.taskCfg[slug].deps).toEqual(['Order Pizza']);
  });

  it('removes a dependency by index', () => {
    const slug = slugify('Deliver Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    state.taskCfg[slug].deps = ['Order Pizza', 'Bake Pizza'];
    removeTaskDep(slug, 0);
    expect(state.taskCfg[slug].deps).toEqual(['Bake Pizza']);
  });
});

// ─── Conditions ──────────────────────────────────────
describe('addTaskCondition / removeTaskCondition / saveTaskCondition', () => {
  it('adds a condition', () => {
    const slug = slugify('Deliver Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    addTaskCondition(slug, 'Bake Pizza');
    expect(state.taskCfg[slug].conditions).toHaveLength(1);
    expect(state.taskCfg[slug].conditions[0].refTask).toBe('Bake Pizza');
    expect(state.taskCfg[slug].conditions[0].event).toBe('completed');
  });

  it('removes a condition by index', () => {
    const slug = slugify('Deliver Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    addTaskCondition(slug, 'Bake Pizza');
    addTaskCondition(slug, 'Order Pizza');
    removeTaskCondition(slug, 0);
    expect(state.taskCfg[slug].conditions).toHaveLength(1);
    expect(state.taskCfg[slug].conditions[0].refTask).toBe('Order Pizza');
  });

  it('saves condition fields', () => {
    const slug = slugify('Deliver Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    addTaskCondition(slug, 'Bake Pizza');
    saveTaskCondition(slug, 0, 'value', '60');
    expect(state.taskCfg[slug].conditions[0].value).toBe(60);
    saveTaskCondition(slug, 0, 'event', 'started');
    expect(state.taskCfg[slug].conditions[0].event).toBe('started');
  });

  it('clamps negative condition value to 0', () => {
    const slug = slugify('Deliver Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    addTaskCondition(slug, 'Bake Pizza');
    saveTaskCondition(slug, 0, 'value', '-10');
    expect(state.taskCfg[slug].conditions[0].value).toBe(0);
  });
});

// ─── Collapse ────────────────────────────────────────
describe('toggleTaskCollapse / collapseAllTasks / expandAllTasks', () => {
  it('toggles collapsed state', () => {
    const slug = slugify('Order Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    expect(state.taskCfg[slug].collapsed).toBe(false);
    toggleTaskCollapse(slug);
    expect(state.taskCfg[slug].collapsed).toBe(true);
    toggleTaskCollapse(slug);
    expect(state.taskCfg[slug].collapsed).toBe(false);
  });

  it('collapseAllTasks collapses all', () => {
    for (const t of state.model.tasks) {
      state.taskCfg[slugify(t.name)] = defaultTaskCfg();
    }
    collapseAllTasks();
    for (const slug of Object.keys(state.taskCfg)) {
      expect(state.taskCfg[slug].collapsed).toBe(true);
    }
  });

  it('expandAllTasks expands all', () => {
    for (const t of state.model.tasks) {
      const cfg = defaultTaskCfg();
      cfg.collapsed = true;
      state.taskCfg[slugify(t.name)] = cfg;
    }
    expandAllTasks();
    for (const slug of Object.keys(state.taskCfg)) {
      expect(state.taskCfg[slug].collapsed).toBe(false);
    }
  });
});

// ─── deleteTask / deleteGateway ──────────────────────
describe('deleteTask', () => {
  beforeEach(() => {
    // Set up a tasks set where Deliver depends on Bake which depends on Order.
    state.model.tasks = [
      { name: 'Order Pizza', graph_node_id: 'n1' },
      { name: 'Bake Pizza', graph_node_id: 'n2' },
      { name: 'Deliver Pizza', graph_node_id: 'n3' },
    ];
    for (const t of state.model.tasks) {
      state.taskCfg[slugify(t.name)] = defaultTaskCfg();
    }
    state.taskCfg[slugify('Bake Pizza')].deps = ['Order Pizza'];
    state.taskCfg[slugify('Deliver Pizza')].deps = ['Bake Pizza'];
    state.lastParameterSet = {
      gateways: [
        {
          gateway_id: 'GW1',
          gateway_name: 'choice',
          kind: 'exclusive',
          branches: [
            { branch_id: 'b1', target_node_id: 'n2', probability: 0.5 },
            { branch_id: 'b2', target_node_id: 'n3', probability: 0.5 },
          ],
          task_dependencies: ['Bake Pizza'],
        },
      ],
    };
    globalThis.confirm = () => true;
  });

  it('removes the task from state.model.tasks and state.taskCfg', () => {
    deleteTask(slugify('Bake Pizza'));
    expect(state.model.tasks.map(t => t.name)).toEqual(['Order Pizza', 'Deliver Pizza']);
    expect(state.taskCfg[slugify('Bake Pizza')]).toBeUndefined();
  });

  it('cleans dependency references on other tasks', () => {
    deleteTask(slugify('Bake Pizza'));
    expect(state.taskCfg[slugify('Deliver Pizza')].deps).toEqual([]);
  });

  it('cleans gateway branches targeting the deleted task', () => {
    deleteTask(slugify('Bake Pizza'));
    const gw = state.lastParameterSet.gateways[0];
    expect(gw.branches.map(b => b.target_node_id)).toEqual(['n3']);
  });

  it('cleans gateway task_dependencies referencing the deleted task', () => {
    deleteTask(slugify('Bake Pizza'));
    expect(state.lastParameterSet.gateways[0].task_dependencies).toEqual([]);
  });

  it('is a no-op when the user cancels the confirm', () => {
    globalThis.confirm = () => false;
    deleteTask(slugify('Bake Pizza'));
    expect(state.model.tasks.map(t => t.name)).toEqual(['Order Pizza', 'Bake Pizza', 'Deliver Pizza']);
    expect(state.taskCfg[slugify('Bake Pizza')]).toBeDefined();
  });

  it('prunes persisted AI highlight/correction keys for the deleted task only', () => {
    const bake = slugify('Bake Pizza');
    const order = slugify('Order Pizza');
    state.aiChosenKeys = new Set([`task:${bake}:dist`, `task:${bake}:issue:0:chance`, `task:${order}:dist`]);
    state.userOverriddenKeys = new Set([`task:${bake}:unit`, `task:${order}:unit`]);
    state.aiValues = { [`task:${bake}:dist`]: 'normal', [`task:${order}:dist`]: 'fixed' };

    deleteTask(bake);

    // Deleted task's keys are gone from all three stores...
    expect([...state.aiChosenKeys].some(k => k.startsWith(`task:${bake}:`))).toBe(false);
    expect([...state.userOverriddenKeys].some(k => k.startsWith(`task:${bake}:`))).toBe(false);
    expect(Object.keys(state.aiValues).some(k => k.startsWith(`task:${bake}:`))).toBe(false);
    // ...but a sibling task's keys are untouched.
    expect(state.aiChosenKeys.has(`task:${order}:dist`)).toBe(true);
    expect(state.userOverriddenKeys.has(`task:${order}:unit`)).toBe(true);
    expect(state.aiValues[`task:${order}:dist`]).toBe('fixed');
  });
});

describe('deleteGateway', () => {
  beforeEach(() => {
    state.model.tasks = [{ name: 'Bake Pizza', graph_node_id: 'n2' }];
    state.taskCfg = { [slugify('Bake Pizza')]: defaultTaskCfg() };
    state.taskCfg[slugify('Bake Pizza')].branchDeps = [
      { gateway_id: 'GW1', branch_id: 'b1' },
      { gateway_id: 'GW2', branch_id: 'b3' },
    ];
    state.lastParameterSet = {
      gateways: [
        {
          gateway_id: 'GW1',
          gateway_name: 'choice',
          kind: 'exclusive',
          branches: [],
          branch_dependencies: [],
        },
        {
          gateway_id: 'GW2',
          gateway_name: 'second',
          kind: 'exclusive',
          branches: [],
          branch_dependencies: [{ gateway_id: 'GW1', branch_id: 'b1' }],
        },
      ],
    };
    state.gatewayUiState = { GW1: { collapsed: false } };
    globalThis.confirm = () => true;
  });

  it('removes the gateway from state.lastParameterSet.gateways', () => {
    deleteGateway('GW1');
    expect(state.lastParameterSet.gateways.map(g => g.gateway_id)).toEqual(['GW2']);
  });

  it('cleans branchDeps on tasks referencing the deleted gateway', () => {
    deleteGateway('GW1');
    const deps = state.taskCfg[slugify('Bake Pizza')].branchDeps;
    expect(deps).toHaveLength(1);
    expect(deps[0].gateway_id).toBe('GW2');
  });

  it('cleans branch_dependencies on other gateways referencing the deleted one', () => {
    deleteGateway('GW1');
    expect(state.lastParameterSet.gateways[0].branch_dependencies).toEqual([]);
  });

  it('drops associated gatewayUiState', () => {
    deleteGateway('GW1');
    expect(state.gatewayUiState.GW1).toBeUndefined();
  });

  it('is a no-op when the user cancels the confirm', () => {
    globalThis.confirm = () => false;
    deleteGateway('GW1');
    expect(state.lastParameterSet.gateways.map(g => g.gateway_id)).toEqual(['GW1', 'GW2']);
  });

  it('prunes persisted AI keys for the deleted gateway only (and not GW10)', () => {
    state.aiChosenKeys = new Set([
      'gateway:GW1:max_iterations',
      'gateway:GW1:branch:b1',
      'gateway:GW10:max_iterations', // sibling with a shared prefix — must survive
    ]);
    state.userOverriddenKeys = new Set(['gateway:GW1:branch:b2']);
    state.aiValues = { 'gateway:GW1:branch:b1': '0.5', 'gateway:GW10:branch:b1': '0.3' };

    deleteGateway('GW1');

    expect([...state.aiChosenKeys].some(k => k.startsWith('gateway:GW1:'))).toBe(false);
    expect(state.userOverriddenKeys.has('gateway:GW1:branch:b2')).toBe(false);
    expect(state.aiValues['gateway:GW1:branch:b1']).toBeUndefined();
    // The trailing colon protects GW10 from the GW1 prefix match.
    expect(state.aiChosenKeys.has('gateway:GW10:max_iterations')).toBe(true);
    expect(state.aiValues['gateway:GW10:branch:b1']).toBe('0.3');
  });
});

// ─── Limitations ─────────────────────────────────────
describe('saveTaskLimitation', () => {
  it('updates limitation kind', () => {
    const slug = slugify('Order Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    saveTaskLimitation(slug, 'kind', 'BatchSize');
    expect(state.taskCfg[slug].limitation.kind).toBe('BatchSize');
  });

  it('rejects invalid kind', () => {
    const slug = slugify('Order Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    saveTaskLimitation(slug, 'kind', 'Bogus');
    expect(state.taskCfg[slug].limitation.kind).toBe('None');
  });

  it('updates value as number', () => {
    const slug = slugify('Order Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    saveTaskLimitation(slug, 'value', '50');
    expect(state.taskCfg[slug].limitation.value).toBe(50);
  });

  it('clamps negative value to 0', () => {
    const slug = slugify('Order Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    saveTaskLimitation(slug, 'value', '-5');
    expect(state.taskCfg[slug].limitation.value).toBe(0);
  });

  it('updates string fields', () => {
    const slug = slugify('Order Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    saveTaskLimitation(slug, 'label', 'Oven capacity');
    expect(state.taskCfg[slug].limitation.label).toBe('Oven capacity');
  });
});

// ─── Issues ──────────────────────────────────────────
describe('addIssue / removeIssue / saveIssue', () => {
  it('adds an issue with defaults including restartFromTask', () => {
    const slug = slugify('Order Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    addIssue(slug);
    expect(state.taskCfg[slug].issues).toHaveLength(1);
    expect(state.taskCfg[slug].issues[0].chance).toBe(5);
    expect(state.taskCfg[slug].issues[0].impactType).toBe('delay');
    expect(state.taskCfg[slug].issues[0].restartFromTask).toBe('');
  });

  it('removes an issue', () => {
    const slug = slugify('Order Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    addIssue(slug);
    addIssue(slug);
    removeIssue(slug, 0);
    expect(state.taskCfg[slug].issues).toHaveLength(1);
  });

  it('saves issue description', () => {
    const slug = slugify('Order Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    addIssue(slug);
    saveIssue(slug, 0, 'description', 'Paper jam');
    expect(state.taskCfg[slug].issues[0].description).toBe('Paper jam');
  });

  it('clamps chance to 0-100', () => {
    const slug = slugify('Order Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    addIssue(slug);
    saveIssue(slug, 0, 'chance', '150');
    expect(state.taskCfg[slug].issues[0].chance).toBe(100);
    saveIssue(slug, 0, 'chance', '-5');
    expect(state.taskCfg[slug].issues[0].chance).toBe(0);
  });

  it('saves impact type as restart', () => {
    const slug = slugify('Order Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    addIssue(slug);
    saveIssue(slug, 0, 'impactType', 'restart');
    expect(state.taskCfg[slug].issues[0].impactType).toBe('restart');
  });

  it('clamps negative delay to 0', () => {
    const slug = slugify('Order Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    addIssue(slug);
    saveIssue(slug, 0, 'delayMinutes', '-10');
    expect(state.taskCfg[slug].issues[0].delayMinutes).toBe(0);
  });

  it('saves impact type as restart_from_task', () => {
    const slug = slugify('Order Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    addIssue(slug);
    saveIssue(slug, 0, 'impactType', 'restart_from_task');
    expect(state.taskCfg[slug].issues[0].impactType).toBe('restart_from_task');
    expect(state.taskCfg[slug].issues[0].restartFromTask).toBe('');
  });

  it('saves restartFromTask field', () => {
    const slug = slugify('Order Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    addIssue(slug);
    saveIssue(slug, 0, 'impactType', 'restart_from_task');
    saveIssue(slug, 0, 'restartFromTask', 'Bake Pizza');
    expect(state.taskCfg[slug].issues[0].restartFromTask).toBe('Bake Pizza');
  });

  it('defaults unknown impact types to delay', () => {
    const slug = slugify('Order Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    addIssue(slug);
    saveIssue(slug, 0, 'impactType', 'bogus_type');
    expect(state.taskCfg[slug].issues[0].impactType).toBe('delay');
  });
});

// ─── renderDiagramObjects (task-card rendering) ──────
describe('renderDiagramObjects task rendering', () => {
  function graphPoints(pathEl) {
    const d = pathEl.getAttribute('d');
    return d
      .split(/[ML]\s+/)
      .map(chunk => chunk.trim())
      .filter(Boolean)
      .map(chunk => chunk.split(',').map(Number));
  }

  it('renders task cards', () => {
    for (const t of state.model.tasks) {
      state.taskCfg[slugify(t.name)] = defaultTaskCfg();
    }
    renderDiagramObjects();
    const cards = document.querySelectorAll('.task-card');
    expect(cards.length).toBe(3);
  });

  it('does nothing when process-objects-section is missing', () => {
    document.body.innerHTML = '';
    expect(() => renderDiagramObjects()).not.toThrow();
  });

  it('does nothing when no model', () => {
    state.model = null;
    expect(() => renderDiagramObjects()).not.toThrow();
  });

  it('renders collapsed state', () => {
    const slug = slugify('Order Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    state.taskCfg[slug].collapsed = true;
    for (const t of state.model.tasks) {
      if (!state.taskCfg[slugify(t.name)]) {
        state.taskCfg[slugify(t.name)] = defaultTaskCfg();
      }
    }
    renderDiagramObjects();
    const cards = document.querySelectorAll('.task-card.collapsed');
    expect(cards.length).toBeGreaterThanOrEqual(1);
  });

  it('renders issue rows', () => {
    const slug = slugify('Order Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    state.taskCfg[slug].issues = [
      { description: 'Bug', chance: 10, solution: '', impactType: 'delay', delayMinutes: 5 },
    ];
    for (const t of state.model.tasks) {
      if (!state.taskCfg[slugify(t.name)]) {
        state.taskCfg[slugify(t.name)] = defaultTaskCfg();
      }
    }
    renderDiagramObjects();
    const issueRows = document.querySelectorAll('.issue-row');
    expect(issueRows.length).toBeGreaterThanOrEqual(1);
  });

  it('renders limitation fields for non-None kind', () => {
    const slug = slugify('Order Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    state.taskCfg[slug].limitation = {
      kind: 'BatchSize', label: 'Printer', value: 50, unit: 'pages', reason: 'test',
    };
    for (const t of state.model.tasks) {
      if (!state.taskCfg[slugify(t.name)]) {
        state.taskCfg[slugify(t.name)] = defaultTaskCfg();
      }
    }
    renderDiagramObjects();
    const grids = document.querySelectorAll('.limitation-grid');
    expect(grids.length).toBeGreaterThanOrEqual(1);
  });

  it('renders "Go back to previous task" option in impact select', () => {
    for (const t of state.model.tasks) {
      state.taskCfg[slugify(t.name)] = defaultTaskCfg();
    }
    const slug = slugify('Order Pizza');
    state.taskCfg[slug].issues = [
      { description: 'Bug', chance: 10, solution: '', impactType: 'delay', delayMinutes: 5, restartFromTask: '' },
    ];
    renderDiagramObjects();
    const options = document.querySelectorAll('.issue-impact option');
    const goBackOption = [...options].find(o => o.value === 'restart_from_task');
    expect(goBackOption).toBeTruthy();
    expect(goBackOption.textContent).toBe('Go back to previous task');
  });

  it('renders predecessor selector when impact is restart_from_task', () => {
    // Set up flows so Bake Pizza has Order Pizza as a predecessor
    state.model.flows = ['Order Pizza → Bake Pizza'];
    for (const t of state.model.tasks) {
      state.taskCfg[slugify(t.name)] = defaultTaskCfg();
    }
    const slug = slugify('Bake Pizza');
    state.taskCfg[slug].issues = [
      { description: 'Burned', chance: 5, solution: '', impactType: 'restart_from_task', delayMinutes: 0, restartFromTask: 'Order Pizza' },
    ];
    renderDiagramObjects();
    const gobackSelects = document.querySelectorAll('.issue-goback-task');
    expect(gobackSelects.length).toBeGreaterThanOrEqual(1);
    const options = gobackSelects[0].querySelectorAll('option');
    const predOption = [...options].find(o => o.value === 'Order Pizza');
    expect(predOption).toBeTruthy();
  });

  it('normalizeIssue preserves restart_from_task impact and restartFromTask during render', () => {
    state.model.flows = ['Order Pizza → Bake Pizza'];
    for (const t of state.model.tasks) {
      state.taskCfg[slugify(t.name)] = defaultTaskCfg();
    }
    const slug = slugify('Bake Pizza');
    state.taskCfg[slug].issues = [
      { description: 'Burned', chance: 15, solution: 'Rebake', impactType: 'restart_from_task', delayMinutes: 0, restartFromTask: 'Order Pizza' },
    ];
    renderDiagramObjects();
    // After render, normalizeIssue was applied — verify the config is preserved
    expect(state.taskCfg[slug].issues[0].impactType).toBe('restart_from_task');
    expect(state.taskCfg[slug].issues[0].restartFromTask).toBe('Order Pizza');
  });

  it('renders all distribution types in graph', () => {
    const dists = ['Fixed', 'Normal', 'Uniform', 'Exponential'];
    for (const [i, t] of state.model.tasks.entries()) {
      const cfg = defaultTaskCfg();
      cfg.dist = dists[i % dists.length];
      state.taskCfg[slugify(t.name)] = cfg;
    }
    renderDiagramObjects();
    const graphs = document.querySelectorAll('.task-dist-graph svg');
    expect(graphs.length).toBeGreaterThanOrEqual(3);
  });

  it('renders an exponential graph that rises toward max and steepens with higher exponent', () => {
    const lowSlug = slugify('Order Pizza');
    const highSlug = slugify('Bake Pizza');
    const thirdSlug = slugify('Deliver Pizza');

    state.taskCfg[lowSlug] = {
      ...defaultTaskCfg(),
      dist: 'Exponential',
      min: 2,
      max: 20,
      exponent: 0,
    };
    state.taskCfg[highSlug] = {
      ...defaultTaskCfg(),
      dist: 'Exponential',
      min: 2,
      max: 20,
      exponent: 4,
    };
    state.taskCfg[thirdSlug] = defaultTaskCfg();

    renderDiagramObjects();

    const paths = [...document.querySelectorAll('.task-dur-col .task-dist-graph svg path')];
    const lowPoints = graphPoints(paths[0]);
    const highPoints = graphPoints(paths[1]);
    const lowStartY = lowPoints[0][1];
    const lowEndY = lowPoints.at(-1)[1];
    const highMidY = highPoints[Math.floor(highPoints.length / 2)][1];
    const lowMidY = lowPoints[Math.floor(lowPoints.length / 2)][1];

    expect(lowEndY).toBeLessThan(lowStartY);
    expect(highMidY).toBeGreaterThan(lowMidY);
  });
});

describe('task card rendering', () => {
  it('task cards carry data-card-id="task:<slug>"', () => {
    state.model = { tasks: [{ name: 'Submit Form' }] };
    state.taskCfg = { submit_form: defaultTaskCfg() };
    state.resources = [];
    document.body.innerHTML = '<div id="process-objects-section" class="task-list"></div>';
    renderDiagramObjects();
    const card = document.querySelector('.task-card');
    expect(card).toBeTruthy();
    expect(card.dataset.cardId).toBe(cardIdFor('task', 'submit_form'));
  });
});

describe('renderTaskCardElement', () => {
  it('returns a single DOM Element with data-card-id', () => {
    state.model = { tasks: [{ name: 'Submit Form' }] };
    state.taskCfg = { submit_form: defaultTaskCfg() };
    state.resources = [];
    // Now request a single Element directly:
    const el = renderTaskCardElement('submit_form');
    expect(el).toBeInstanceOf(HTMLElement);
    expect(el.classList.contains('task-card')).toBe(true);
    expect(el.dataset.cardId).toBe('task:submit_form');
  });

  it('returns null for unknown slug', () => {
    state.model = { tasks: [] };
    state.taskCfg = {};
    expect(renderTaskCardElement('does_not_exist')).toBeNull();
  });

  it('normalizes cfg.issues and cfg.limitation before rendering', () => {
    // Set up state.taskCfg with un-normalized values that would break the render
    // if normalization didn't happen. Skip the renderDiagramObjects() side-effect
    // path entirely.
    state.model = { tasks: [{ name: 'Direct Path' }] };
    state.taskCfg = {
      direct_path: {
        // Unnormalized — limitation is undefined, issues is missing
        // (not even an empty array). Without normalization, the render
        // path would crash or produce wrong output.
      },
    };
    state.resources = [];
    const el = renderTaskCardElement('direct_path');
    // Should NOT crash. Should produce a real .task-card element.
    expect(el).toBeInstanceOf(HTMLElement);
    expect(el.classList.contains('task-card')).toBe(true);
    // After rendering, cfg fields should now be normalized:
    expect(Array.isArray(state.taskCfg.direct_path.issues)).toBe(true);
    expect(state.taskCfg.direct_path.limitation).toBeTruthy();
    expect(state.taskCfg.direct_path.limitation.kind).toBeDefined();
  });
});

// ─── formatBranchDepLabel ────────────────────────────
import { formatBranchDepLabel } from '../tasks.js';

describe('formatBranchDepLabel', () => {
  const dep = { gateway_id: 'G1', branch_id: 'E_yes' };

  it('uses BranchParam.branch_label when available (priority 1)', () => {
    const ps = {
      gateways: [{
        gateway_id: 'G1',
        gateway_name: 'Review',
        branches: [{ branch_id: 'E_yes', branch_label: 'Yes' }],
      }],
    };
    expect(formatBranchDepLabel(dep, ps, null)).toBe('Review [Yes]');
  });

  it('falls back to graph edge name (priority 2)', () => {
    const ps = {
      gateways: [{ gateway_id: 'G1', gateway_name: 'Review', branches: [] }],
    };
    const graph = {
      edges: [{ id: 'E_yes', name: 'YesPath', source_id: 'G1' }],
    };
    expect(formatBranchDepLabel(dep, ps, graph)).toBe('Review [YesPath]');
  });

  it('falls back to raw branch_id (priority 3)', () => {
    const ps = {
      gateways: [{ gateway_id: 'G1', gateway_name: 'Review', branches: [] }],
    };
    expect(formatBranchDepLabel(dep, ps, null)).toBe('Review [E_yes]');
  });

  it('uses gateway_id when gateway_name is absent', () => {
    const ps = { gateways: [{ gateway_id: 'G1', branches: [] }] };
    expect(formatBranchDepLabel(dep, ps, null)).toBe('G1 [E_yes]');
  });

  it('handles null parameterSet gracefully', () => {
    expect(formatBranchDepLabel(dep, null, null)).toBe('G1 [E_yes]');
  });

  it('handles null graph gracefully', () => {
    const ps = {
      gateways: [{ gateway_id: 'G1', gateway_name: 'Review', branches: [] }],
    };
    expect(formatBranchDepLabel(dep, ps, null)).toBe('Review [E_yes]');
  });
});

// ─── dependency dropdown with gateway branches ────────
describe('dependency dropdown with gateway branches', () => {
  beforeEach(() => {
    state.model = {
      tasks: [{ name: 'TaskA' }, { name: 'TaskB' }],
      graph: { nodes: [], edges: [] },
    };
    state.lastParameterSet = {
      gateways: [{
        gateway_id: 'G1',
        gateway_name: 'Review',
        branches: [
          { branch_id: 'E_yes', branch_label: 'Yes' },
          { branch_id: 'E_no',  branch_label: 'No' },
        ],
      }],
    };
    state.taskCfg = { taska: defaultTaskCfg(), taskb: defaultTaskCfg() };
    state.resources = [];
  });

  it('dropdown lists gateway branches under "Gateway branches" optgroup', () => {
    document.body.innerHTML = '<div id="process-objects-section"></div>';
    renderDiagramObjects();
    const dropdown = document.querySelector('select.dep-add-select');
    expect(dropdown).toBeTruthy();
    const branchOptgroup = dropdown.querySelector('optgroup[label="Gateway branches"]');
    expect(branchOptgroup).toBeTruthy();
    const opts = [...branchOptgroup.querySelectorAll('option')];
    expect(opts.length).toBe(2);
    expect(opts[0].value).toBe('branch:G1|E_yes');
    expect(opts[0].textContent).toBe('Review [Yes]');
    expect(opts[1].value).toBe('branch:G1|E_no');
  });

  it('addTaskDep with task: prefix pushes string into cfg.deps', () => {
    addTaskDep('taska', 'task:TaskB');
    expect(state.taskCfg.taska.deps).toEqual(['TaskB']);
    expect(state.taskCfg.taska.branchDeps).toEqual([]);
  });

  it('addTaskDep with branch: prefix pushes object into cfg.branchDeps', () => {
    addTaskDep('taska', 'branch:G1|E_yes');
    expect(state.taskCfg.taska.branchDeps).toEqual([
      { gateway_id: 'G1', branch_id: 'E_yes' }
    ]);
    // deps stays untouched (undefined or whatever it was)
  });

  it('addTaskDep with bare task name (no prefix) still works as legacy path', () => {
    // Backward compat: existing call sites pass bare task names without prefix.
    addTaskDep('taska', 'TaskB');
    expect(state.taskCfg.taska.deps).toEqual(['TaskB']);
  });

  it('removeTaskDep removes from cfg.deps only', () => {
    state.taskCfg.taska.deps = ['TaskB'];
    state.taskCfg.taska.branchDeps = [{ gateway_id: 'G1', branch_id: 'E_yes' }];
    removeTaskDep('taska', 0);
    expect(state.taskCfg.taska.deps).toEqual([]);
    expect(state.taskCfg.taska.branchDeps).toHaveLength(1);  // untouched
  });

  it('removeTaskBranchDep removes from cfg.branchDeps only', () => {
    state.taskCfg.taska.deps = ['TaskB'];
    state.taskCfg.taska.branchDeps = [{ gateway_id: 'G1', branch_id: 'E_yes' }];
    removeTaskBranchDep('taska', 0);
    expect(state.taskCfg.taska.deps).toEqual(['TaskB']);  // untouched
    expect(state.taskCfg.taska.branchDeps).toEqual([]);
  });

  it('removeTaskBranchDep handles missing slug gracefully', () => {
    expect(() => removeTaskBranchDep('does-not-exist', 0)).not.toThrow();
  });
});

// ─── branch dep pills + summary ──────────────────────
describe('branch dep pills + summary', () => {
  beforeEach(() => {
    state.model = {
      tasks: [{ name: 'A' }],
      graph: { edges: [], nodes: [] },
    };
    state.lastParameterSet = {
      gateways: [{
        gateway_id: 'G1',
        gateway_name: 'Review',
        branches: [{ branch_id: 'E_yes', branch_label: 'Yes' }],
      }],
    };
    state.taskCfg = { a: defaultTaskCfg() };
    state.taskCfg.a.branchDeps = [{ gateway_id: 'G1', branch_id: 'E_yes' }];
    state.resources = [];
  });

  it('renders a branch pill with the ◆ glyph and dep-pill-branch class', () => {
    document.body.innerHTML = '<div id="process-objects-section"></div>';
    renderDiagramObjects();
    const branchPill = document.querySelector('.dep-pill-branch');
    expect(branchPill).toBeTruthy();
    expect(branchPill.textContent).toContain('Review [Yes]');
    expect(branchPill.textContent).toContain('◆');
  });

  it('branch pill remove button calls removeTaskBranchDep', () => {
    document.body.innerHTML = '<div id="process-objects-section"></div>';
    renderDiagramObjects();
    const branchPill = document.querySelector('.dep-pill-branch');
    const removeBtn = branchPill.querySelector('.dep-remove');
    expect(removeBtn).toBeTruthy();
    expect(removeBtn.getAttribute('onclick')).toContain('removeTaskBranchDep');
  });

  it('summary line shows branch dep label, not [object Object]', () => {
    state.taskCfg.a.deps = ['Other'];
    state.taskCfg.a.branchDeps = [{ gateway_id: 'G1', branch_id: 'E_yes' }];
    document.body.innerHTML = '<div id="process-objects-section"></div>';
    renderDiagramObjects();
    const summary = document.querySelector('.task-summary')?.textContent || '';
    expect(summary).toContain('Other');
    expect(summary).toContain('Review [Yes]');
    expect(summary).not.toContain('[object Object]');
  });

  it('task pill remove button still calls removeTaskDep (unchanged)', () => {
    state.taskCfg.a.deps = ['Other'];
    state.taskCfg.a.branchDeps = [];
    document.body.innerHTML = '<div id="process-objects-section"></div>';
    renderDiagramObjects();
    const taskPill = document.querySelector('.dep-pill:not(.dep-pill-branch)');
    expect(taskPill).toBeTruthy();
    const removeBtn = taskPill.querySelector('.dep-remove');
    expect(removeBtn.getAttribute('onclick')).toContain('removeTaskDep');
    expect(removeBtn.getAttribute('onclick')).not.toContain('removeTaskBranchDep');
  });
});

// ─── serializeTaskDependenciesForPayload (payload helper) ──────────────
describe('serializeTaskDependenciesForPayload (payload helper)', () => {
  it('returns object with both arrays', () => {
    const cfg = {
      deps: ['TaskA', 'TaskB'],
      branchDeps: [{ gateway_id: 'G1', branch_id: 'E_yes' }],
    };
    const out = serializeTaskDependenciesForPayload(cfg);
    expect(out.dependencies).toEqual(['TaskA', 'TaskB']);
    expect(out.branch_dependencies).toEqual([{ gateway_id: 'G1', branch_id: 'E_yes' }]);
  });

  it('handles undefined deps + missing branchDeps', () => {
    const out = serializeTaskDependenciesForPayload({ deps: undefined });
    expect(out.dependencies).toEqual([]);
    expect(out.branch_dependencies).toEqual([]);
  });

  it('handles null cfg gracefully', () => {
    const out = serializeTaskDependenciesForPayload(null);
    expect(out.dependencies).toEqual([]);
    expect(out.branch_dependencies).toEqual([]);
  });

  it('emits join_mode = "and" by default', () => {
    const out = serializeTaskDependenciesForPayload({ deps: ['A'] });
    expect(out.join_mode).toBe('and');
  });

  it('emits join_mode = "and" when cfg is null', () => {
    const out = serializeTaskDependenciesForPayload(null);
    expect(out.join_mode).toBe('and');
  });

  it('emits join_mode = "or" when cfg.joinMode is set to "or"', () => {
    const out = serializeTaskDependenciesForPayload({ deps: ['A', 'B'], joinMode: 'or' });
    expect(out.join_mode).toBe('or');
  });

  it('defends against unknown joinMode values by defaulting to "and"', () => {
    const out = serializeTaskDependenciesForPayload({ joinMode: 'xor' });
    expect(out.join_mode).toBe('and');
  });
});

describe('serializeTaskDependencies (display helper) is unchanged', () => {
  it('still returns the legacy string format from a deps array', () => {
    // Pin existing display contract — must NOT change shape.
    const out = serializeTaskDependencies(['A', 'B']);
    expect(typeof out).toBe('string');
  });
});


describe('task branch edge cases', () => {
  it('no-ops for missing configs and malformed dependency values', () => {
    expect(() => addTaskDep('', 'TaskB')).not.toThrow();
    expect(() => addTaskDep('missing', 'TaskB')).not.toThrow();
    const slug = slugify('Order Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    addTaskDep(slug, '');
    addTaskDep(slug, 'branch:malformed');
    expect(state.taskCfg[slug].deps).toBeUndefined();
    expect(state.taskCfg[slug].branchDeps).toEqual([]);

    state.taskCfg[slug].branchDeps = [{ gateway_id: 'G1', branch_id: 'b1' }];
    addTaskDep(slug, 'branch:G1|b1');
    expect(state.taskCfg[slug].branchDeps).toHaveLength(1);
    removeTaskBranchDep(slug, 99);
    expect(state.taskCfg[slug].branchDeps).toHaveLength(1);
  });

  it('no-ops for missing conditions, issues, limitations, and collapsed state', () => {
    expect(() => addTaskCondition('missing', 'A')).not.toThrow();
    expect(() => addTaskCondition(slugify('Order Pizza'), '')).not.toThrow();
    expect(() => removeTaskCondition('missing', 0)).not.toThrow();
    expect(() => saveTaskCondition('missing', 0, 'value', '1')).not.toThrow();
    expect(() => toggleTaskCollapse('missing')).not.toThrow();
    expect(() => saveTaskLimitation('missing', 'kind', 'BatchSize')).not.toThrow();
    expect(() => addIssue('missing')).not.toThrow();
    expect(() => removeIssue('missing', 0)).not.toThrow();
    expect(() => saveIssue('missing', 0, 'chance', '1')).not.toThrow();
  });

  it('clears per-issue AI tracking keys when removing an issue', () => {
    const slug = slugify('Order Pizza');
    state.taskCfg[slug] = defaultTaskCfg();
    addIssue(slug);
    state.aiChosenKeys.add(`task:${slug}:issue:0:description`);
    state.userOverriddenKeys.add(`task:${slug}:issue:0:chance`);
    state.aiValues[`task:${slug}:issue:0:solution`] = 'AI';

    removeIssue(slug, 0);

    expect([...state.aiChosenKeys].some(key => key.includes(':issue:'))).toBe(false);
    expect([...state.userOverriddenKeys].some(key => key.includes(':issue:'))).toBe(false);
    expect(Object.keys(state.aiValues).some(key => key.includes(':issue:'))).toBe(false);
  });

  it('handles deleteTask early returns and id fallback reference cleanup', () => {
    state.model = null;
    expect(() => deleteTask('anything')).not.toThrow();

    state.model = { tasks: [{ id: 'legacy_id', name: 'Legacy Task' }, { name: 'Follower' }] };
    state.taskCfg = {
      legacy_task: defaultTaskCfg(),
      follower: { ...defaultTaskCfg(), deps: ['Legacy Task'] },
    };
    state.lastParameterSet = {
      gateways: [{ gateway_id: 'G', branches: [{ branch_id: 'b', target_node_id: 'legacy_id' }], task_dependencies: ['Legacy Task'] }],
    };
    let message = '';
    globalThis.confirm = (text) => { message = text; return true; };

    deleteTask('missing');
    expect(state.model.tasks).toHaveLength(2);
    deleteTask('legacy_task');

    expect(message).toContain('3 references');
    expect(state.model.tasks.map(t => t.name)).toEqual(['Follower']);
    expect(state.taskCfg.follower.deps).toEqual([]);
    expect(state.lastParameterSet.gateways[0].branches).toEqual([]);
    expect(state.lastParameterSet.gateways[0].task_dependencies).toEqual([]);
  });

  it('renders agentic hints and persists hint fields defensively', () => {
    state.simEngine = 'agentic';
    state.model = { tasks: [{ name: 'Agentic Task' }] };
    state.taskCfg = { agentic_task: { ...defaultTaskCfg(), maxReworkPerTask: undefined } };
    const el = renderTaskCardElement('agentic_task');
    expect(el.querySelector('.task-agentic-hints')).toBeTruthy();

    saveAgenticHint('agentic_task', 'agenticIssueHint', 'high');
    saveAgenticHint('agentic_task', 'agenticDurationVolatility', 'medium');
    saveAgenticHint('agentic_task', 'maxReworkPerTask', '3.9');
    expect(state.taskCfg.agentic_task.agenticIssueHint).toBe('high');
    expect(state.taskCfg.agentic_task.agenticDurationVolatility).toBe('medium');
    expect(state.taskCfg.agentic_task.maxReworkPerTask).toBe(3);

    saveAgenticHint('agentic_task', 'agenticIssueHint', 'bogus');
    saveAgenticHint('agentic_task', 'agenticDurationVolatility', 'bogus');
    saveAgenticHint('agentic_task', 'maxReworkPerTask', '-2');
    saveAgenticHint('missing', 'agenticIssueHint', 'low');
    saveAgenticHint('agentic_task', 'unknownField', 'value');
    expect(state.taskCfg.agentic_task.agenticIssueHint).toBeUndefined();
    expect(state.taskCfg.agentic_task.agenticDurationVolatility).toBeUndefined();
    expect(state.taskCfg.agentic_task.maxReworkPerTask).toBe(0);
  });

  it('covers renderTaskCardElement null paths', () => {
    state.model = null;
    expect(renderTaskCardElement('anything')).toBeNull();
    state.model = { tasks: [{ name: 'Missing Cfg' }] };
    state.taskCfg = {};
    expect(renderTaskCardElement('missing_cfg')).toBeNull();
  });
});
