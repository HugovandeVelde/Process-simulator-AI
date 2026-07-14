import { state, taskFieldKey, taskIssueFieldKey, aiClass, unmarkAiChosen, pruneAiKeysByPrefix, TIME_UNITS, DISTS } from './state.js?v=token-usage-1';
import { esc, slugify, cardIdFor } from './utils.js?v=token-usage-1';
import { requestOverviewRender } from './overview.js?v=token-usage-1';
import { renderDistributionFields, formatDistributionSummary } from './distribution-ui.js?v=token-usage-1';

// Lazy dynamic import to avoid a circular dep: diagram-objects.js → tasks.js → diagram-objects.js.
let rerenderQueued = false;
function rerender() {
  if (rerenderQueued) return;
  rerenderQueued = true;
  requestAnimationFrame(() => {
    rerenderQueued = false;
    import('./diagram-objects.js?v=token-usage-1')
      .then(({ renderDiagramObjects }) => renderDiagramObjects())
      .catch(err => console.error('[rerender] Failed to load diagram-objects:', err));
  });
}

const LIMITATION_KINDS = ['None', 'BatchSize', 'ParallelSlots', 'HourlyCapacity'];
const LIMITATION_KIND_LABELS = {
  None: 'None',
  BatchSize: 'Batch size',
  ParallelSlots: 'Parallel slots',
  HourlyCapacity: 'Hourly capacity',
};

// ─────────────────────────────────────────────────────
// Tasks
// ─────────────────────────────────────────────────────
export function defaultTaskCfg() {
  return {
    resource: state.resources[0]?.name || '(none)',
    dist: 'Fixed', mean: 10, stddev: 3, min: 5, max: 15, mode: 10, exponent: 2,
    timeUnit: 'Minutes',
    costDist: 'Fixed', costMean: 0, costStddev: 0, costMin: 0, costMax: 0, costMode: 0, costExponent: 2,
    ignoreDuration: false,
    limitation: defaultLimitation(),
    issues: [],
    deps: undefined, // undefined = auto-detect from flows; [] = manually cleared
    branchDeps: [],  // branch-conditional dependencies (always empty by default)
    joinMode: 'and', // 'and' (default) | 'or' — per-task predecessor join semantics
    conditions: [],  // time-based start conditions
    collapsed: false,
    advancedOpen: null, // null = auto (open iff has data); true/false = user explicitly set
  };
}

function defaultLimitation() {
  return {
    kind: 'None',
    label: '',
    value: 1,
    unit: '',
    reason: '',
  };
}

function makeIssue() {
  return { description: '', chance: 5, solution: '', impactType: 'delay', delayMinutes: 5, restartFromTask: '' };
}

function normalizeIssue(issue) {
  const chance = Math.min(100, Math.max(0, Number(issue?.chance) || 0));
  const VALID_IMPACT_TYPES = { restart: 'restart', restart_from_task: 'restart_from_task' };
  const impactType = VALID_IMPACT_TYPES[issue?.impactType] || 'delay';
  return {
    description: String(issue?.description || ''),
    chance,
    solution: String(issue?.solution || ''),
    impactType,
    delayMinutes: Math.max(0, Number(issue?.delayMinutes) || 0),
    restartFromTask: String(issue?.restartFromTask || ''),
  };
}

export function normalizeLimitation(limitation) {
  const base = defaultLimitation();
  const rawKind = String(limitation?.kind || base.kind);
  const kind = LIMITATION_KINDS.includes(rawKind) ? rawKind : base.kind;
  return {
    kind,
    label: String(limitation?.label || ''),
    value: Math.max(0, Number(limitation?.value) || base.value),
    unit: String(limitation?.unit || ''),
    reason: String(limitation?.reason || ''),
  };
}

function limitationFieldKey(field) {
  const map = {
    kind: 'limitationKind',
    label: 'limitationLabel',
    value: 'limitationValue',
    unit: 'limitationUnit',
    reason: 'limitationReason',
  };
  return map[field] || null;
}

export function serializeTaskDependencies(deps) {
  const values = Array.isArray(deps)
    ? deps.map(dep => String(dep || '').trim()).filter(Boolean)
    : [];
  return values.length ? values.join(' | ') : 'none';
}

/**
 * Builds the JSON wire-format shape sent to /api/stream/simulate/v2 for a single
 * task's dependency fields. Distinct from serializeTaskDependencies (which is a
 * display-format helper consumed by unmarkAiChosen / learning snapshots).
 */
export function serializeTaskDependenciesForPayload(cfg) {
  return {
    dependencies: [...(cfg?.deps || [])],
    branch_dependencies: [...(cfg?.branchDeps || [])],
    join_mode: cfg?.joinMode === 'or' ? 'or' : 'and',
  };
}

/**
 * Resolves a {gateway_id, branch_id} dep into a human-readable label.
 * Priority for the bracket-label part:
 *   1. BranchParam.branch_label (the actual struct field on BranchParam)
 *   2. graph.edges[i].name
 *   3. raw branch_id
 * The gateway part falls back to gateway_id when gateway_name is absent.
 */
export function formatBranchDepLabel(dep, parameterSet, graph) {
  const gw = parameterSet?.gateways?.find(g => g.gateway_id === dep.gateway_id);
  const gwLabel = gw?.gateway_name || dep.gateway_id;

  // Priority 1: BranchParam.branch_label
  const branch = gw?.branches?.find(b => b.branch_id === dep.branch_id);
  if (branch?.branch_label) {
    return `${gwLabel} [${branch.branch_label}]`;
  }

  // Priority 2: graph edge name
  const edge = graph?.edges?.find(e => e.id === dep.branch_id);
  if (edge?.name) {
    return `${gwLabel} [${edge.name}]`;
  }

  // Priority 3: raw branch_id
  return `${gwLabel} [${dep.branch_id}]`;
}

const TASK_NUMERIC_FIELDS = new Set(['mean','stddev','min','max','mode','exponent','costMean','costStddev','costMin','costMax','costMode','costExponent']);

export function saveTask(slug, field, value, el = null) {
  if (!state.taskCfg[slug]) return;
  unmarkAiChosen(taskFieldKey(slug, field), el);
  state.taskCfg[slug][field] = TASK_NUMERIC_FIELDS.has(field) ? Number(value) : value;
  requestOverviewRender();
  // Numeric fields skip full re-render during typing — commitTask handles it on blur
  if (!TASK_NUMERIC_FIELDS.has(field)) {
    rerender();
  }
}

export function commitTask(slug) {
  rerender();
}

export function addTaskDep(slug, value) {
  if (!value) return;
  const cfg = state.taskCfg[slug];
  if (!cfg) return;

  if (value.startsWith('branch:')) {
    const rest = value.slice(7);
    const pipeIdx = rest.indexOf('|');
    if (pipeIdx < 0) return; // malformed; ignore
    const gateway_id = rest.slice(0, pipeIdx);
    const branch_id = rest.slice(pipeIdx + 1);
    cfg.branchDeps = cfg.branchDeps || [];
    if (!cfg.branchDeps.some(d => d.gateway_id === gateway_id && d.branch_id === branch_id)) {
      cfg.branchDeps.push({ gateway_id, branch_id });
    }
    requestOverviewRender();
    rerender();
    return;
  }

  // task: prefix or bare name (backward compat with legacy callers)
  const taskName = value.startsWith('task:') ? value.slice(5) : value;
  cfg.deps = cfg.deps ?? [];
  if (!cfg.deps.includes(taskName)) {
    cfg.deps.push(taskName);
    unmarkAiChosen(taskFieldKey(slug, 'dependencies'), null, serializeTaskDependencies(cfg.deps));
  }
  requestOverviewRender();
  rerender();
}

export function removeTaskDep(slug, idx) {
  const cfg = state.taskCfg[slug];
  if (!cfg?.deps) return;
  cfg.deps.splice(idx, 1);
  unmarkAiChosen(taskFieldKey(slug, 'dependencies'), null, serializeTaskDependencies(cfg.deps));
  requestOverviewRender();
  rerender();
}

export function removeTaskBranchDep(slug, idx) {
  const cfg = state.taskCfg[slug];
  if (!cfg) return;
  cfg.branchDeps = cfg.branchDeps || [];
  if (idx >= 0 && idx < cfg.branchDeps.length) {
    cfg.branchDeps.splice(idx, 1);
  }
  requestOverviewRender();
  rerender();
}

export function addTaskCondition(slug, refTask) {
  const cfg = state.taskCfg[slug];
  if (!cfg || !refTask) return;
  cfg.conditions = cfg.conditions || [];
  cfg.conditions.push({ refTask, event: 'completed', value: 30, unit: 'Minutes', competing: '' });
  requestOverviewRender();
  rerender();
}

export function removeTaskCondition(slug, idx) {
  const cfg = state.taskCfg[slug];
  if (!cfg?.conditions) return;
  cfg.conditions.splice(idx, 1);
  requestOverviewRender();
  rerender();
}

export function saveTaskCondition(slug, idx, field, value) {
  const cond = state.taskCfg[slug]?.conditions?.[idx];
  if (!cond) return;
  if (field === 'value') {
    cond.value = Math.max(0, Number(value) || 0);
  } else {
    cond[field] = value;
  }
  requestOverviewRender();
}

export function toggleTaskCollapse(slug) {
  const cfg = state.taskCfg[slug];
  if (!cfg) return;
  cfg.collapsed = !cfg.collapsed;
  rerender();
}

function buildTaskDeleteRefSuffix(refs) {
  if (refs <= 0) return '';
  const plural = refs === 1 ? '' : 's';
  return ` This also removes ${refs} reference${plural} from other tasks/gateways.`;
}

function countTaskNameDeps(taskCfg, taskName) {
  let count = 0;
  for (const [otherSlug, otherCfg] of Object.entries(taskCfg)) {
    if (!otherCfg || otherSlug === slugify(taskName)) continue;
    if (Array.isArray(otherCfg.deps) && otherCfg.deps.includes(taskName)) count += 1;
  }
  return count;
}

function countGatewayBranchTargets(gateways, nodeId) {
  if (!nodeId) return 0;
  let count = 0;
  for (const gw of gateways) {
    if (!Array.isArray(gw.branches)) continue;
    for (const br of gw.branches) {
      if (br.target_node_id === nodeId) count += 1;
    }
  }
  return count;
}

function countGatewayTaskDependencies(gateways, taskName) {
  let count = 0;
  for (const gw of gateways) {
    if (Array.isArray(gw.task_dependencies) && gw.task_dependencies.includes(taskName)) {
      count += 1;
    }
  }
  return count;
}

/**
 * Count how many other tasks reference `taskName` via cfg.deps, plus how many
 * gateways reference it via branches (target_node_id) or task_dependencies.
 * Used by deleteTask() to give the user an informed confirm dialog.
 */
function countReferencesToTask(taskName, nodeId) {
  const gateways = state.lastParameterSet?.gateways ?? [];
  return countTaskNameDeps(state.taskCfg, taskName)
    + countGatewayBranchTargets(gateways, nodeId)
    + countGatewayTaskDependencies(gateways, taskName);
}

function pruneTaskNameFromDeps(taskName) {
  for (const otherCfg of Object.values(state.taskCfg)) {
    if (!otherCfg || !Array.isArray(otherCfg.deps)) continue;
    otherCfg.deps = otherCfg.deps.filter(d => d !== taskName);
  }
}

function pruneTaskFromGateways(taskName, nodeId) {
  const gateways = state.lastParameterSet?.gateways;
  if (!Array.isArray(gateways)) return;
  for (const gw of gateways) {
    if (nodeId && Array.isArray(gw.branches)) {
      gw.branches = gw.branches.filter(b => b.target_node_id !== nodeId);
    }
    if (Array.isArray(gw.task_dependencies)) {
      gw.task_dependencies = gw.task_dependencies.filter(n => n !== taskName);
    }
  }
}

/**
 * Delete a task from the working model. Removes it from state.model.tasks +
 * state.taskCfg, cleans up references on other tasks (cfg.deps) and on
 * gateways (branches whose target_node_id matches; task_dependencies entries),
 * then re-renders.
 *
 * The BPMN graph (state.model.graph) is intentionally left untouched — the
 * diagram view still shows the original topology, but the deleted task no
 * longer participates in simulation/parameter generation.
 */
export function deleteTask(slug) {
  if (!state.model?.tasks) return;
  const idx = state.model.tasks.findIndex(t => slugify(t.name) === slug);
  if (idx < 0) return;
  const task = state.model.tasks[idx];
  const nodeId = task.graph_node_id || task.id || null;
  const refSuffix = buildTaskDeleteRefSuffix(countReferencesToTask(task.name, nodeId));
  if (!globalThis.confirm(`Delete task "${task.name}"?${refSuffix}`)) return;

  state.model.tasks.splice(idx, 1);
  delete state.taskCfg[slug];
  // Drop persisted AI highlight/correction keys for this task so stale
  // highlights don't resurface if the same slug is re-added.
  pruneAiKeysByPrefix(`task:${slug}:`);
  pruneTaskNameFromDeps(task.name);
  pruneTaskFromGateways(task.name, nodeId);

  rerender();
  requestOverviewRender();
}

export function toggleTaskAdvanced(slug) {
  const cfg = state.taskCfg[slug];
  if (!cfg) return;
  const hasData = cfg.limitation.kind !== 'None' || cfg.issues.length > 0;
  cfg.advancedOpen = !(cfg.advancedOpen ?? hasData);
  rerender();
}

export function collapseAllTasks() {
  for (const slug of Object.keys(state.taskCfg)) state.taskCfg[slug].collapsed = true;
  rerender();
}

export function expandAllTasks() {
  for (const slug of Object.keys(state.taskCfg)) state.taskCfg[slug].collapsed = false;
  rerender();
}

export function saveTaskLimitation(slug, field, value, el = null) {
  const cfg = state.taskCfg[slug];
  if (!cfg) return;
  cfg.limitation = normalizeLimitation(cfg.limitation);
  const key = limitationFieldKey(field);
  unmarkAiChosen(taskFieldKey(slug, key), el);

  if (field === 'kind') {
    cfg.limitation.kind = LIMITATION_KINDS.includes(value) ? value : 'None';
    requestOverviewRender();
    rerender();
    return;
  }
  if (field === 'value') {
    cfg.limitation.value = Math.max(0, Number(value) || 0);
    requestOverviewRender();
    return;
  }
  cfg.limitation[field] = String(value || '');
  requestOverviewRender();
}

export function addIssue(slug) {
  const cfg = state.taskCfg[slug];
  if (!cfg) return;
  cfg.issues = cfg.issues || [];
  cfg.issues.push(makeIssue());
  requestOverviewRender();
  rerender();
}

export function removeIssue(slug, idx) {
  const cfg = state.taskCfg[slug];
  if (!cfg?.issues) return;
  // Clear all per-issue AI keys for this task to prevent index drift
  const prefix = `task:${slug}:issue:`;
  for (const key of state.aiChosenKeys) {
    if (key.startsWith(prefix)) state.aiChosenKeys.delete(key);
  }
  for (const key of state.userOverriddenKeys) {
    if (key.startsWith(prefix)) state.userOverriddenKeys.delete(key);
  }
  for (const key of Object.keys(state.aiValues)) {
    if (key.startsWith(prefix)) delete state.aiValues[key];
  }
  cfg.issues.splice(idx, 1);
  requestOverviewRender();
  rerender();
}

export function saveIssue(slug, idx, field, value, el = null) {
  const issue = state.taskCfg[slug]?.issues?.[idx];
  if (!issue) return;
  unmarkAiChosen(taskIssueFieldKey(slug, idx, field), el);
  if (field === 'chance') {
    issue.chance = Math.min(100, Math.max(0, Number(value) || 0));
    requestOverviewRender();
    return;
  }
  if (field === 'delayMinutes') {
    issue.delayMinutes = Math.max(0, Number(value) || 0);
    requestOverviewRender();
    return;
  }
  if (field === 'impactType') {
    const valid = { restart: 'restart', restart_from_task: 'restart_from_task' };
    issue.impactType = valid[value] || 'delay';
    if (!Number.isFinite(issue.delayMinutes)) issue.delayMinutes = 5;
    if (!issue.restartFromTask) issue.restartFromTask = '';
    requestOverviewRender();
    rerender();
    return;
  }
  if (field === 'restartFromTask') {
    issue.restartFromTask = value || '';
    requestOverviewRender();
    return;
  }
  issue[field] = value;
  requestOverviewRender();
}

// ─────────────────────────────────────────────────────
// Distribution helpers
// ─────────────────────────────────────────────────────
function distFields(slug, dist, cfg) {
  const n = (f, v, w) => {
    const key = taskFieldKey(slug, f);
    return `<input class="${aiClass(key)}" type="number" value="${v}" min="0" style="width:${w||70}px" oninput="saveTask('${slug}','${f}',this.value,this)" onblur="commitTask('${slug}')">`;
  };
  return renderDistributionFields({
    dist,
    values: cfg,
    labelOverrides: { mean: dist === 'Fixed' ? 'Duration' : 'Mean' },
    inputFactory: n,
  });
}

function costDistFields(slug, dist, cfg) {
  const n = (f, v, w) => {
    const key = taskFieldKey(slug, f);
    return `<input class="${aiClass(key)}" type="number" value="${v}" min="0" style="width:${w||70}px" oninput="saveTask('${slug}','${f}',this.value,this)" onblur="commitTask('${slug}')">`;
  };
  return renderDistributionFields({
    dist,
    values: {
      mean: cfg.costMean,
      stddev: cfg.costStddev,
      min: cfg.costMin,
      max: cfg.costMax,
      mode: cfg.costMode,
      exponent: cfg.costExponent,
    },
    fieldNames: {
      mean: 'costMean',
      stddev: 'costStddev',
      min: 'costMin',
      max: 'costMax',
      mode: 'costMode',
      exponent: 'costExponent',
    },
    labelOverrides: { mean: dist === 'Fixed' ? 'Amount (€)' : 'Mean (€)' },
    inputFactory: n,
  });
}

function distributionSummary(dist, cfg, unit) {
  return formatDistributionSummary(dist, cfg, {
    suffix: unit ? ` ${unit.toLowerCase()}` : '',
  });
}

function costDistributionSummary(dist, cfg) {
  return formatDistributionSummary(dist, {
    mean: cfg.costMean,
    stddev: cfg.costStddev,
    min: cfg.costMin,
    max: cfg.costMax,
    mode: cfg.costMode,
    exponent: cfg.costExponent,
  }, { prefix: '€' });
}

const LIMITATION_KIND_DESCRIPTIONS = {
  None: '',
  BatchSize: 'Items are grouped and processed together. The task only starts when a full batch is ready, then runs once for the entire group. Example: a printer that processes 50 forms at a time.',
  ParallelSlots: 'The task can run on multiple items simultaneously, but only up to the slot limit. Extra items wait until a slot opens. Example: a QA station with 3 inspection benches.',
  HourlyCapacity: 'Sets a maximum number of items this task can handle per hour, regardless of how many workers are available. Example: a kiln that can fire at most 20 batches/hr.',
};

function renderLimitationFields(slug, limitation) {
  const kindKey = taskFieldKey(slug, 'limitationKind');
  const labelKey = taskFieldKey(slug, 'limitationLabel');
  const valueKey = taskFieldKey(slug, 'limitationValue');
  const unitKey = taskFieldKey(slug, 'limitationUnit');
  const reasonKey = taskFieldKey(slug, 'limitationReason');

  const kindOpts = LIMITATION_KINDS.map(kind =>
    `<option value="${kind}"${kind === limitation.kind ? ' selected' : ''}>${LIMITATION_KIND_LABELS[kind]}</option>`
  ).join('');
  const kindDesc = LIMITATION_KIND_DESCRIPTIONS[limitation.kind] || '';
  const kindDescHtml = kindDesc ? `<p class="limitation-desc">${kindDesc}</p>` : '';

  const detailFields = limitation.kind === 'None' ? '' : `
    <div class="limitation-grid">
      <div class="param-group">
        <label class="param-lbl">Label</label>
        <input class="${aiClass(labelKey)}" type="text"
            value="${esc(limitation.label)}"
            oninput="saveTaskLimitation('${slug}','label',this.value,this)">
      </div>
      <div class="param-group">
        <label class="param-lbl">Value</label>
        <input class="${aiClass(valueKey)}" type="number" min="0"
            value="${limitation.value}"
            oninput="saveTaskLimitation('${slug}','value',this.value,this)">
      </div>
      <div class="param-group">
        <label class="param-lbl">Unit</label>
        <input class="${aiClass(unitKey)}" type="text"
            value="${esc(limitation.unit)}"
            oninput="saveTaskLimitation('${slug}','unit',this.value,this)">
      </div>
      <div class="param-group limitation-reason">
        <label class="param-lbl">Reason</label>
        <textarea class="${aiClass(reasonKey)}"
            rows="2"
            oninput="saveTaskLimitation('${slug}','reason',this.value,this)">${esc(limitation.reason)}</textarea>
      </div>
    </div>`;

  return `
    <div class="task-limitation">
      <div class="col-lbl">Limitation</div>
      <div class="task-limitation-row">
        <div class="param-group">
          <label class="param-lbl">Kind</label>
          <select class="${aiClass(kindKey)}"
              onchange="saveTaskLimitation('${slug}','kind',this.value,this)">${kindOpts}</select>
        </div>
      </div>
      ${kindDescHtml}
      ${detailFields}
    </div>`;
}

// ─────────────────────────────────────────────────────
// Distribution graph
// ─────────────────────────────────────────────────────
function graphDomainForDist(dist, mean, stddev, minVal, maxVal) {
  let minX = 0, maxX = 1;

  switch (dist) {
    case 'Fixed':
      minX = Math.max(0, mean - 1); maxX = mean + 1; break;
    case 'Uniform':
      minX = Number.isFinite(minVal) ? minVal : 0;
      maxX = Number.isFinite(maxVal) ? maxVal : Math.max(1, minX + 1); break;
    case 'Normal':
      minX = Math.max(0, mean - 2 * stddev); maxX = mean + 2 * stddev; break;
    case 'Exponential':
      minX = Number.isFinite(minVal) ? minVal : 0;
      maxX = Number.isFinite(maxVal) && maxVal > minX ? maxVal : Math.max(minX + 1, minX + Math.max(1, mean || 1));
      break;
    default:
      maxX = Math.max(1, mean || 1); break;
  }

  if (!Number.isFinite(minX)) minX = 0;
  if (!Number.isFinite(maxX)) maxX = minX + 1;
  if (maxX <= minX) maxX = minX + Math.max(1, Math.abs(minX) * 0.25);
  return [minX, maxX];
}

function formatTick(v) {
  if (!Number.isFinite(v)) return '0';
  const r = Math.round(v);
  return Math.abs(v - r) < 0.05 ? String(r) : (Math.round(v * 10) / 10).toFixed(1);
}

function resolveExponentialRange(minVal, maxVal) {
  const min = Number.isFinite(minVal) ? minVal : 0;
  const max = Number.isFinite(maxVal) && maxVal > min ? maxVal : min + 1;
  return { min, max, range: max - min };
}

function normalizedExponentialGrowth(t, exponent) {
  if (!Number.isFinite(exponent) || exponent <= 0) return t;
  return Math.expm1(exponent * t) / Math.expm1(exponent);
}

function buildExponentialGraphPath(toX, axisY, curveTop, minVal, maxVal, exponent) {
  const { min, range } = resolveExponentialRange(minVal, maxVal);
  const steps = 20;
  const topRange = axisY - curveTop - 4;
  const points = [];

  for (let i = 0; i <= steps; i++) {
    const t = i / steps;
    const xPos = toX(min + range * t);
    const growth = normalizedExponentialGrowth(t, exponent);
    const yPos = axisY - growth * topRange;
    points.push(`${xPos.toFixed(1)},${yPos.toFixed(1)}`);
  }

  return `M ${points[0]} ` + points.slice(1).map(point => `L ${point}`).join(' ');
}

function buildDistributionGraphPath(graph) {
  const {
    dist,
    toX,
    leftX,
    rightX,
    axisY,
    curveTop,
    graphHeight,
    mid,
    mean,
    minVal,
    maxVal,
    exponent,
  } = graph;

  switch (dist) {
    case 'Fixed': {
      const x = toX(Number(mean) || mid);
      return `M ${x.toFixed(1)} ${axisY} L ${x.toFixed(1)} ${curveTop}`;
    }
    case 'Uniform': {
      const y = Math.round(graphHeight * 0.38);
      return `M ${leftX} ${axisY} L ${leftX} ${y} L ${rightX} ${y} L ${rightX} ${axisY}`;
    }
    case 'Exponential':
      return buildExponentialGraphPath(toX, axisY, curveTop, minVal, maxVal, exponent);
    case 'Normal': {
      const c = Math.round((leftX + rightX) / 2);
      return `M ${leftX} ${axisY} C ${leftX + 18} ${axisY}, ${c - 14} ${curveTop}, ${c} ${curveTop} C ${c + 14} ${curveTop}, ${rightX - 18} ${axisY}, ${rightX} ${axisY}`;
    }
    default:
      return `M ${leftX} ${axisY} L ${rightX} ${axisY}`;
  }
}

function renderDistGraph(dist, mean, stddev, minVal, maxVal, exponent = 2) {
  const w = 200, h = 56, pad = 8;
  const axisY = h - 14, leftX = pad, rightX = w - pad, curveTop = 5;
  const [dMin, dMax] = graphDomainForDist(dist, mean, stddev, minVal, maxVal);
  const span = Math.max(0.0001, dMax - dMin);
  const mid = (dMin + dMax) / 2;
  const toX = v => {
    const val = Number(v);
    return Number.isFinite(val) ? leftX + ((val - dMin) / span) * (rightX - leftX) : (leftX + rightX) / 2;
  };
  const path = buildDistributionGraphPath({
    dist,
    toX,
    leftX,
    rightX,
    axisY,
    curveTop,
    graphHeight: h,
    mid,
    mean,
    minVal,
    maxVal,
    exponent,
  });

  return `
    <svg viewBox="0 0 ${w} ${h}" aria-hidden="true">
      <line x1="${leftX}" y1="${axisY}" x2="${rightX}" y2="${axisY}" stroke="#3f4450" stroke-width="1"/>
      <line x1="${leftX}"  y1="${axisY}" x2="${leftX}"  y2="${axisY+3}" stroke="#4b5565" stroke-width="1"/>
      <line x1="${(leftX+rightX)/2}" y1="${axisY}" x2="${(leftX+rightX)/2}" y2="${axisY+3}" stroke="#4b5565" stroke-width="1"/>
      <line x1="${rightX}" y1="${axisY}" x2="${rightX}" y2="${axisY+3}" stroke="#4b5565" stroke-width="1"/>
      <path d="${path}" fill="none" stroke="#00c8c8" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>
      <text x="${leftX}" y="${h-2}" text-anchor="start"  font-size="7" fill="#8ea2bd">${formatTick(dMin)}</text>
      <text x="${(leftX+rightX)/2}" y="${h-2}" text-anchor="middle" font-size="7" fill="#8ea2bd">${formatTick(mid)}</text>
      <text x="${rightX}" y="${h-2}" text-anchor="end"   font-size="7" fill="#8ea2bd">${formatTick(dMax)}</text>
    </svg>`;
}

// ─────────────────────────────────────────────────────
// Collapsed card summary
// ─────────────────────────────────────────────────────
function buildTaskSummary(cfg) {
  const parts = [];
  parts.push(distributionSummary(cfg.dist, cfg, cfg.timeUnit));
  if (cfg.resource && cfg.resource !== '(none)') parts.push(cfg.resource);
  const deps = cfg.deps ?? [];
  const branchDeps = cfg.branchDeps ?? [];
  const taskDepsStr = deps.join(', ');
  const branchDepsStr = branchDeps
    .map(d => formatBranchDepLabel(d, state.lastParameterSet, state.model?.graph))
    .join(', ');
  const allDepsStr = [taskDepsStr, branchDepsStr].filter(Boolean).join(', ');
  if (allDepsStr) parts.push(`after: ${allDepsStr}`);
  const condCount = cfg.conditions?.length ?? 0;
  if (condCount > 0) parts.push(`⏱ ${condCount}`);
  const issueCount = cfg.issues?.length ?? 0;
  if (issueCount > 0) parts.push(`${issueCount} issue${issueCount > 1 ? 's' : ''}`);
  return parts.join(' · ');
}

// ─────────────────────────────────────────────────────
// Dependency inference from sequence flows
// ─────────────────────────────────────────────────────
const CARD_COLORS = ['#00c8c8','#818cf8','#38bdf8','#34d399','#fb923c','#f472b6'];

export function buildTaskPredecessors() {
  if (!state.model) return {};
  const tasks = state.model.tasks;
  const flows = state.model.flows || [];

  const norm = s => String(s || '').toLowerCase().replaceAll(/[^a-z0-9]/g, '');
  const taskNorms = tasks.map(t => ({ name: t.name, n: norm(t.name) }));

  const matchTask = segment => {
    const s = norm(segment);
    if (s.length < 2) return null;
    const exact = taskNorms.find(t => t.n === s);
    if (exact) return exact.name;
    // containment: segment contains task name or vice versa (min 4 chars to avoid noise)
    return taskNorms.find(t => t.n.length >= 4 && (s.includes(t.n) || t.n.includes(s)))?.name ?? null;
  };

  const predecessors = Object.fromEntries(tasks.map(t => [t.name, []]));
  for (const flow of flows) {
    const parts = flow.split(/→|->/).map(s => s.trim());
    for (let i = 1; i < parts.length; i++) {
      const src = matchTask(parts[i - 1]);
      const tgt = matchTask(parts[i]);
      if (src && tgt && src !== tgt && !predecessors[tgt]?.includes(src)) {
        predecessors[tgt]?.push(src);
      }
    }
  }
  return predecessors;
}

function renderOptions(options, selected) {
  return options.map(value =>
    `<option${value === selected ? ' selected' : ''}>${esc(value)}</option>`
  ).join('');
}

function getOtherTasks(taskName) {
  return (state.model?.tasks || []).filter(task => task.name !== taskName);
}

function renderIssueRows(slug, issues, taskPreds) {
  const hasPreds = taskPreds.length > 0;
  return issues.map((issue, i) => {
    const predOpts = taskPreds.map(taskName =>
      `<option value="${esc(taskName)}"${taskName === issue.restartFromTask ? ' selected' : ''}>${esc(taskName)}</option>`
    ).join('');
    const delayHtml = issue.impactType === 'delay' ? `
        <span class="issue-delay-wrap">
          <input class="issue-delay ${aiClass(taskIssueFieldKey(slug, i, 'delayMinutes'))}" type="number" min="0"
              value="${issue.delayMinutes}"
              oninput="saveIssue('${slug}',${i},'delayMinutes',this.value,this)">
          <span class="issue-delay-unit">min delay</span>
        </span>` : '';
    const goBackHtml = issue.impactType === 'restart_from_task' && hasPreds ? `
        <select class="issue-goback-task ${aiClass(taskIssueFieldKey(slug, i, 'restartFromTask'))}"
            onchange="saveIssue('${slug}',${i},'restartFromTask',this.value,this)">
          <option value="">Select predecessor…</option>
          ${predOpts}
        </select>` : '';

    return `
      <div class="issue-row">
        <input class="issue-desc ${aiClass(taskIssueFieldKey(slug, i, 'description'))}" type="text" placeholder="What could go wrong…"
            value="${esc(issue.description)}"
            oninput="saveIssue('${slug}',${i},'description',this.value,this)">
        <input class="issue-chance ${aiClass(taskIssueFieldKey(slug, i, 'chance'))}" type="number" min="0" max="100"
            value="${issue.chance}"
            oninput="saveIssue('${slug}',${i},'chance',this.value,this)">
        <span class="issue-pct">%</span>
        <span class="issue-arrow">→</span>
        <input class="issue-sol ${aiClass(taskIssueFieldKey(slug, i, 'solution'))}" type="text" placeholder="Solution…"
            value="${esc(issue.solution)}"
            oninput="saveIssue('${slug}',${i},'solution',this.value,this)">
        <select class="issue-impact ${aiClass(taskIssueFieldKey(slug, i, 'impactType'))}"
            title="Delay: adds time. Restart: redo from scratch. Go back: replay from a predecessor task."
            onchange="saveIssue('${slug}',${i},'impactType',this.value,this)">
          <option value="delay"${issue.impactType === 'delay' ? ' selected' : ''}>Delay (adds time)</option>
          <option value="restart"${issue.impactType === 'restart' ? ' selected' : ''}>Restart this task</option>
          <option value="restart_from_task"${issue.impactType === 'restart_from_task' ? ' selected' : ''}${hasPreds ? '' : ' disabled'}>Go back to previous task</option>
        </select>
        ${delayHtml}
        ${goBackHtml}
        <button class="tbl-btn-remove" onclick="removeIssue('${slug}',${i})" title="Remove">✕</button>
      </div>`;
  }).join('');
}

function renderTaskDependencies(slug, taskName, deps, branchDeps) {
  const depsKey = taskFieldKey(slug, 'dependencies');
  const taskPillsHtml = (deps || []).map((dep, index) =>
    '<span class="dep-pill">' + esc(dep) +
    '<button class="dep-remove" onclick="removeTaskDep(\'' + slug + '\',' + index + ')" title="Remove dependency">×</button>' +
    '</span>'
  ).join('');

  const branchPillsHtml = (branchDeps || []).map((dep, index) => {
    const label = formatBranchDepLabel(dep, state.lastParameterSet, state.model?.graph);
    return '<span class="dep-pill dep-pill-branch">◆ ' + esc(label) +
      '<button class="dep-remove" onclick="removeTaskBranchDep(\'' + slug + '\',' + index + ')" title="Remove branch dependency">×</button>' +
      '</span>';
  }).join('');

  const depPills = taskPillsHtml + branchPillsHtml;
  const availableDeps = getOtherTasks(taskName).filter(task => !deps.includes(task.name));

  const taskOptsHtml = availableDeps.map(task =>
    '<option value="task:' + esc(task.name) + '">' + esc(task.name) + '</option>'
  ).join('');
  const tasksOptgroup = availableDeps.length > 0
    ? '<optgroup label="Tasks">' + taskOptsHtml + '</optgroup>'
    : '';

  const gateways = state.lastParameterSet?.gateways ?? [];
  const branchOptItems = gateways.flatMap(gw =>
    (gw.branches ?? []).map(br => {
      const label = formatBranchDepLabel(
        { gateway_id: gw.gateway_id, branch_id: br.branch_id },
        state.lastParameterSet,
        state.model?.graph ?? null
      );
      return '<option value="branch:' + esc(gw.gateway_id) + '|' + esc(br.branch_id) + '">' + esc(label) + '</option>';
    })
  );
  const branchOptgroup = branchOptItems.length > 0
    ? '<optgroup label="Gateway branches">' + branchOptItems.join('') + '</optgroup>'
    : '';

  const hasDropdownOptions = availableDeps.length > 0 || branchOptItems.length > 0;

  return `
      <div class="task-deps-wrap ${aiClass(depsKey)}">
        <span class="dep-lbl">Runs after:</span>
        ${depPills}
        ${hasDropdownOptions ? `<select class="dep-add-select" onchange="addTaskDep('${slug}',this.value);this.value=''"><option value="">+ add…</option>${tasksOptgroup}${branchOptgroup}</select>` : ''}
        ${(deps || []).length === 0 && (branchDeps || []).length === 0 ? '<span class="dep-none">no dependencies</span>' : ''}
      </div>`;
}

function renderConditionRows(slug, conditions, allTasks) {
  return conditions.map((cond, ci) => {
    const taskOpts = allTasks.map(task =>
      `<option value="${esc(task.name)}"${task.name === cond.refTask ? ' selected' : ''}>${esc(task.name)}</option>`
    ).join('');
    const unitOpts = TIME_UNITS.map(unit =>
      `<option${unit === cond.unit ? ' selected' : ''}>${unit}</option>`
    ).join('');
    const compOpts = [`<option value="">— always —</option>`,
      ...allTasks.map(task =>
        `<option value="${esc(task.name)}"${task.name === (cond.competing || '') ? ' selected' : ''}>${esc(task.name)}</option>`
      )].join('');

    return `<span class="cond-row">
        <span class="dep-lbl">≥</span>
        <input type="number" class="cond-val" min="0" value="${cond.value}"
            oninput="saveTaskCondition('${slug}',${ci},'value',this.value)">
        <select class="cond-unit" onchange="saveTaskCondition('${slug}',${ci},'unit',this.value)">${unitOpts}</select>
        <span class="cond-sep">after</span>
        <select class="cond-task" onchange="saveTaskCondition('${slug}',${ci},'refTask',this.value)">${taskOpts}</select>
        <select class="cond-event" onchange="saveTaskCondition('${slug}',${ci},'event',this.value)">
          <option value="started"${cond.event === 'started' ? ' selected' : ''}>started</option>
          <option value="completed"${cond.event === 'completed' ? ' selected' : ''}>completed</option>
        </select>
        <span class="cond-sep">unless</span>
        <select class="cond-comp" onchange="saveTaskCondition('${slug}',${ci},'competing',this.value)">${compOpts}</select>
        <button class="dep-remove" onclick="removeTaskCondition('${slug}',${ci})" title="Remove condition">×</button>
      </span>`;
  }).join('');
}

function renderTaskConditions(slug, taskName, conditions) {
  const allTasks = getOtherTasks(taskName);
  if (allTasks.length === 0) {
    return { inlineAddSelect: '', sectionHtml: '' };
  }

  const addCondOpts = allTasks.map(task =>
    `<option value="${esc(task.name)}">${esc(task.name)}</option>`
  ).join('');
  const inlineAddSelect = `<select class="dep-add-select task-cond-add" style="margin-left:auto"
          onchange="addTaskCondition('${slug}',this.value);this.value=''">
        <option value="">⏱ + time condition…</option>${addCondOpts}
      </select>`;
  const sectionHtml = conditions.length === 0 ? '' : `
      <div class="task-cond-wrap">
        <span class="dep-lbl">Starts when:</span>
        ${renderConditionRows(slug, conditions, allTasks)}
        <select class="dep-add-select" onchange="addTaskCondition('${slug}',this.value);this.value=''">
          <option value="">+ add time condition…</option>${addCondOpts}
        </select>
      </div>`;

  return { inlineAddSelect, sectionHtml };
}

// ─────────────────────────────────────────────────────
// Agentic hints section (only rendered when engine = Agentic)
// ─────────────────────────────────────────────────────

/**
 * Render the "Agentic hints" sub-section for a task card.
 * Only called when state.simEngine === 'agentic'. Uses oninput handlers that
 * follow the same pattern as other task-card controls in this file.
 * Does NOT contain user-supplied data in event handler strings — only the
 * sanitised slug (from slugify()) and fixed field-name strings.
 */
function renderAgenticHints(slug, cfg) {
  const issueSel = ['low', 'medium', 'high'].map(v =>
    `<option value="${v}"${(cfg.agenticIssueHint || 'medium') === v ? ' selected' : ''}>${v.charAt(0).toUpperCase() + v.slice(1)}</option>`
  ).join('');
  const volatilitySel = ['low', 'medium', 'high'].map(v =>
    `<option value="${v}"${(cfg.agenticDurationVolatility || 'low') === v ? ' selected' : ''}>${v.charAt(0).toUpperCase() + v.slice(1)}</option>`
  ).join('');
  const maxRework = cfg.maxReworkPerTask === undefined ? 2 : Number(cfg.maxReworkPerTask);

  return `
    <div class="task-agentic-hints">
      <div class="col-lbl" style="margin-bottom:.4rem">
        Agentic hints
        <span class="setting-hint" style="font-size:.7rem;margin-left:.4rem">used only in agentic mode</span>
      </div>
      <div class="task-dur-row" style="flex-wrap:wrap;gap:.5rem">
        <div class="param-group">
          <label class="param-lbl">Issue likelihood</label>
          <select oninput="saveAgenticHint('${slug}','agenticIssueHint',this.value)">${issueSel}</select>
        </div>
        <div class="param-group">
          <label class="param-lbl">Duration volatility</label>
          <select oninput="saveAgenticHint('${slug}','agenticDurationVolatility',this.value)">${volatilitySel}</select>
        </div>
        <div class="param-group">
          <label class="param-lbl">Max rework</label>
          <input type="number" min="0" step="1" value="${maxRework}" style="width:60px"
              oninput="saveAgenticHint('${slug}','maxReworkPerTask',this.value)">
        </div>
      </div>
    </div>`;
}

// ─────────────────────────────────────────────────────
// Render
// ─────────────────────────────────────────────────────
function renderTaskCardHtml(task, taskIndex, cfg, predecessors) {
  const s = slugify(task.name);

  const resOpts      = renderOptions(['(none)', ...state.resources.map(r => r.name)], cfg.resource);
  const distOpts     = renderOptions(DISTS, cfg.dist);
  const tuOpts       = renderOptions(TIME_UNITS, cfg.timeUnit);
  const costDistOpts = renderOptions(DISTS, cfg.costDist);

  const taskPreds = predecessors[task.name] ?? [];
  const issueRows = renderIssueRows(s, cfg.issues, taskPreds);

  const accentColor = CARD_COLORS[taskIndex % CARD_COLORS.length];
  const deps = cfg.deps ?? [];
  const branchDeps = cfg.branchDeps ?? [];
  const depsHtml = renderTaskDependencies(s, task.name, deps, branchDeps);

  const conditions = cfg.conditions || [];
  const { inlineAddSelect, sectionHtml: conditionsHtml } = renderTaskConditions(s, task.name, conditions);

  const summary = esc(buildTaskSummary(cfg));

  const hasAdvancedData = cfg.limitation.kind !== 'None' || cfg.issues.length > 0;
  // null = auto: open iff has data; explicit true/false = user's choice
  const advancedOpen = cfg.advancedOpen ?? hasAdvancedData;
  const issueCount = cfg.issues.length;
  const advancedBadge = issueCount > 0
    ? ` <span class="advanced-badge">${issueCount}</span>`
    : '';

  return `
      <div class="task-card${cfg.collapsed ? ' collapsed' : ''}${cfg.ignoreDuration ? ' dur-ignored' : ''}" data-card-id="${esc(cardIdFor('task', s))}" style="border-left:3px solid ${accentColor}">

        <div class="task-card-hd">
          <div class="task-idx" style="background:${accentColor}">${taskIndex + 1}</div>
          <div class="task-card-name-wrap">
            <div class="task-card-name-row">
              <span class="task-card-name">
                ${esc(task.name)}
                ${task.element_type ? `<span class="tag tag-muted" style="font-size:.67rem;margin-left:.3rem">${esc(task.element_type)}</span>` : ''}
              </span>
              <span class="task-summary">${summary}</span>
            </div>
            ${depsHtml}
            ${conditions.length > 0 ? conditionsHtml : ''}
          </div>
          <button class="task-delete-btn" onclick="deleteTask('${s}')"
              title="Delete this task from the simulation parameters">
            ✕
          </button>
          <button class="task-collapse-btn" onclick="toggleTaskCollapse('${s}')"
              title="${cfg.collapsed ? 'Expand' : 'Collapse'}">
            ▾
          </button>
        </div>

        <div class="task-card-detail">
          <div class="task-body-top">
            <div class="param-group">
              <label class="param-lbl">Resource</label>
              <select class="${aiClass(taskFieldKey(s, 'resource'))}" style="min-width:120px"
                  onchange="saveTask('${s}','resource',this.value,this)">${resOpts}</select>
            </div>
            ${(() => {
              // Per-task AND/OR join semantics. Hidden when ≤ 1 predecessor
              // (no choice to make). cfg.deps may be undefined (auto-detect);
              // use 0 in that case — toggle appears once user manually adds
              // a second dep.
              const totalDeps = (Array.isArray(cfg.deps) ? cfg.deps.length : 0)
                              + (Array.isArray(cfg.branchDeps) ? cfg.branchDeps.length : 0);
              if (totalDeps <= 1) return '';
              const joinMode = cfg.joinMode === 'or' ? 'or' : 'and';
              return `
                <div class="param-group join-mode-group"
                    title="AND waits for all listed predecessors; OR fires when any one completes.">
                  <label class="param-lbl">Join mode</label>
                  <select onchange="saveTask('${s}','joinMode',this.value,this)">
                    <option value="and" ${joinMode === 'and' ? 'selected' : ''}>AND (all)</option>
                    <option value="or"  ${joinMode === 'or'  ? 'selected' : ''}>OR (any)</option>
                  </select>
                </div>`;
            })()}
            <label class="ignore-dur-toggle"
                title="Mark this task as not contributing to total process duration">
              <input type="checkbox" ${cfg.ignoreDuration ? 'checked' : ''}
                  onchange="saveTask('${s}','ignoreDuration',this.checked)">
              Skip duration
            </label>
            ${conditions.length === 0 ? inlineAddSelect : ''}
          </div>

          <div class="task-card-body">
            <div class="task-dur-col">
              <div class="col-lbl">Duration</div>
              <div class="task-dur-row">
                <div class="param-group">
                  <label class="param-lbl">Distribution</label>
                  <select class="${aiClass(taskFieldKey(s, 'dist'))}"
                      onchange="saveTask('${s}','dist',this.value,this)">${distOpts}</select>
                </div>
                ${distFields(s, cfg.dist, cfg)}
                <div class="param-group">
                  <label class="param-lbl">Unit</label>
                  <select class="${aiClass(taskFieldKey(s, 'timeUnit'))}"
                      onchange="saveTask('${s}','timeUnit',this.value,this)">${tuOpts}</select>
                </div>
              </div>
              <div class="task-dist-graph" title="${esc(distributionSummary(cfg.dist, cfg, cfg.timeUnit))}">
                ${renderDistGraph(cfg.dist, cfg.mean, cfg.stddev, cfg.min, cfg.max, cfg.exponent)}
              </div>
            </div>

            <div class="task-cost-col">
              <div class="col-lbl">Cost</div>
              <div class="task-dur-row">
                <div class="param-group">
                  <label class="param-lbl">Distribution</label>
                  <select class="${aiClass(taskFieldKey(s, 'costDist'))}"
                      onchange="saveTask('${s}','costDist',this.value,this)">${costDistOpts}</select>
                </div>
                ${costDistFields(s, cfg.costDist, cfg)}
              </div>
              <div class="task-dist-graph" title="${esc(costDistributionSummary(cfg.costDist, cfg))}">
                ${renderDistGraph(cfg.costDist, cfg.costMean, cfg.costStddev, cfg.costMin, cfg.costMax, cfg.costExponent)}
              </div>
            </div>
          </div>

          <div class="task-advanced-wrap">
            <button class="advanced-toggle${advancedOpen ? ' is-open' : ''}"
                onclick="toggleTaskAdvanced('${s}')">
              ${advancedOpen ? '▾' : '▸'} Advanced${advancedBadge}
              <span class="advanced-hint">limitation · issues</span>
            </button>
            <div class="task-advanced${advancedOpen ? '' : ' hidden'}">
              ${renderLimitationFields(s, cfg.limitation)}
              <div class="task-issues">
                <div class="col-lbl" style="margin-bottom:.4rem">
                  Potential Issues
                  ${issueCount > 0 ? `<span class="tag tag-muted" style="font-size:.65rem">${issueCount}</span>` : ''}
                </div>
                ${issueRows}
                <button class="tbl-btn-add" onclick="addIssue('${s}')">+ Add issue</button>
              </div>
            </div>
          </div>

          ${state.simEngine === 'agentic' ? renderAgenticHints(s, cfg) : ''}
        </div>

      </div>`;
}


export function renderTaskCardElement(slug, predecessors) {
  if (!state.model?.tasks) return null;
  const taskIndex = state.model.tasks.findIndex(t => slugify(t.name) === slug);
  if (taskIndex < 0) return null;
  const task = state.model.tasks[taskIndex];
  const cfg = state.taskCfg[slug];
  if (!cfg) return null;
  const preds = predecessors ?? buildTaskPredecessors();
  // Normalize cfg so callers (e.g., the diagram-objects orchestrator) get
  // the same cfg shape regardless of how state was seeded.
  cfg.issues = (cfg.issues || []).map(normalizeIssue);
  cfg.limitation = normalizeLimitation(cfg.limitation);
  if (cfg.deps === undefined) cfg.deps = preds[task.name] ?? [];
  const wrap = document.createElement('div');
  wrap.innerHTML = renderTaskCardHtml(task, taskIndex, cfg, preds).trim();
  return wrap.firstElementChild;
}

const AGENTIC_ISSUE_HINT_VALUES = new Set(['low', 'medium', 'high']);
const AGENTIC_VOLATILITY_VALUES = new Set(['low', 'medium', 'high']);

/**
 * Persist an agentic hint field for a task.
 * Valid `field` values: 'agenticIssueHint', 'agenticDurationVolatility', 'maxReworkPerTask'.
 * These are stored directly on cfg and serialised by buildCurrentParameterSet.
 *
 * We accept only known enum values (for selects) or positive integers (for
 * maxReworkPerTask) to prevent XSS through crafted field values. The slug
 * comes from slugify(), which is already sanitised.
 */
export function saveAgenticHint(slug, field, value) {
  const cfg = state.taskCfg[slug];
  if (!cfg) return;
  if (field === 'agenticIssueHint') {
    cfg.agenticIssueHint = AGENTIC_ISSUE_HINT_VALUES.has(value) ? value : undefined;
  } else if (field === 'agenticDurationVolatility') {
    cfg.agenticDurationVolatility = AGENTIC_VOLATILITY_VALUES.has(value) ? value : undefined;
  } else if (field === 'maxReworkPerTask') {
    const n = Math.max(0, Math.floor(Number(value) || 0));
    cfg.maxReworkPerTask = n;
  } else {
    return; // unknown field — nothing to persist
  }
  // Route through the shared persistence trigger like every other task edit,
  // so agentic-hint changes survive the debounced save and refresh the overview.
  requestOverviewRender();
}

// Expose functions globally for onclick handlers
globalThis.saveTask = saveTask;
globalThis.commitTask = commitTask;
globalThis.saveTaskLimitation = saveTaskLimitation;
globalThis.addIssue = addIssue;
globalThis.removeIssue = removeIssue;
globalThis.saveIssue = saveIssue;
globalThis.addTaskDep = addTaskDep;
globalThis.removeTaskDep = removeTaskDep;
globalThis.removeTaskBranchDep = removeTaskBranchDep;
globalThis.addTaskCondition = addTaskCondition;
globalThis.removeTaskCondition = removeTaskCondition;
globalThis.saveTaskCondition = saveTaskCondition;
globalThis.toggleTaskCollapse = toggleTaskCollapse;
globalThis.toggleTaskAdvanced = toggleTaskAdvanced;
globalThis.deleteTask = deleteTask;
globalThis.collapseAllTasks = collapseAllTasks;
globalThis.expandAllTasks = expandAllTasks;
globalThis.saveAgenticHint = saveAgenticHint;
