/**
 * ai-parser-v2.js — JSON-to-form mapper for the web parameter generation flow.
 *
 * Applies validated ParameterSet JSON directly to form state.
 */

import { state, markAiChosen, clearAllAiChosen, taskFieldKey, taskIssueFieldKey, resourceDistFieldKey, syncGeneralAiHighlights } from './state.js?v=token-usage-1';
import { slugify } from './utils.js?v=token-usage-1';
import { storeAiValue, captureAIBundleFromState } from './learning.js?v=token-usage-1';
import { renderResourcesTable, makeResource } from './resources.js?v=token-usage-1';
import { defaultTaskCfg, normalizeLimitation, serializeTaskDependenciesForPayload } from './tasks.js?v=token-usage-1';
import { renderDiagramObjects } from './diagram-objects.js?v=token-usage-1';
import { debugLog } from './debug.js?v=token-usage-1';

// ---------------------------------------------------------------------------
// Distribution mapping: JSON tagged enum -> form fields
// ---------------------------------------------------------------------------

const DIST_TYPE_MAP = {
  fixed:       'Fixed',
  uniform:     'Uniform',
  normal:      'Normal',
  exponential: 'Exponential',
};

function mapDistribution(d) {
  if (!d) return null;
  const dist = DIST_TYPE_MAP[d.type] || 'Fixed';
  if (dist === 'Exponential') {
    // New canonical shape: {min, max, exponent}
    if (d.exponent != null) {
      return { dist, min: d.min ?? 0, max: d.max ?? 0, exponent: d.exponent, mean: d.mean ?? 0, stddev: 0, mode: 0 };
    }
    // Legacy: {mean} or {min, mean} — normalize to bounded shape
    const legacyMin = d.min ?? 0;
    const tailMean = Math.max(0, (d.mean ?? 0) - legacyMin);
    return { dist, min: legacyMin, max: legacyMin + 4 * tailMean, exponent: 2, mean: d.mean ?? 0, stddev: 0, mode: 0 };
  }
  return {
    dist,
    mean:     d.mean   ?? d.value ?? 0,
    stddev:   d.stddev ?? 0,
    min:      d.min    ?? 0,
    max:      d.max    ?? 0,
    mode:     d.mode   ?? 0,
    exponent: d.exponent ?? 2,
  };
}

function distDisplayValue(d) {
  if (!d) return '?';
  switch (d.type) {
    case 'fixed':       return `fixed ${d.value}`;
    case 'uniform':     return `uniform (${d.min}-${d.max})`;
    case 'normal':      return `normal (mean=${d.mean}, stddev=${d.stddev})`;
    case 'exponential': return `exponential (min=${d.min ?? 0}, max=${d.max ?? 0}, exponent=${d.exponent ?? 2})`;
    default:            return JSON.stringify(d);
  }
}

// ---------------------------------------------------------------------------
// Limitation kind mapping: JSON snake_case -> JS PascalCase
// ---------------------------------------------------------------------------

const LIMITATION_KIND_MAP = {
  batch_size:       'BatchSize',
  parallel_slots:   'ParallelSlots',
  hourly_capacity:  'HourlyCapacity',
};

// ---------------------------------------------------------------------------
// Impact mapping: JSON tagged enum -> form issue fields
// ---------------------------------------------------------------------------

function mapIssue(issue) {
  const impactRaw = issue.impact?.type;
  let impactType = 'delay';
  let restartFromTask = '';
  if (impactRaw === 'restart_task') {
    impactType = 'restart';
  } else if (impactRaw === 'restart_from_task') {
    impactType = 'restart_from_task';
    restartFromTask = issue.impact.task_name || '';
  }
  const delayMinutes = impactRaw === 'delay_minutes' ? (issue.impact.value ?? 0) : 0;
  return {
    description: issue.description || '',
    chance: Math.min(100, Math.max(0, Number(issue.chance_pct) || 0)),
    solution: issue.solution || '',
    impactType,
    delayMinutes: Math.max(0, Number(delayMinutes) || 0),
    restartFromTask,
  };
}

// ---------------------------------------------------------------------------
// Condition mapping
// ---------------------------------------------------------------------------

function mapCondition(cond) {
  return {
    refTask: cond.reference_task || '',
    event: cond.event === 'started' ? 'started' : 'completed',
    value: cond.delay_minutes ?? 0,
    unit: 'Minutes',
    competing: cond.competing_task || '',
  };
}

// ---------------------------------------------------------------------------
// Main entry point
// ---------------------------------------------------------------------------

export function applyParameterSetToForm(parameterSet) {
  clearAllAiChosen();

  const applyReport = {
    appliedActorCount: 0,
    createdActors: [],
    unknownActors: [],
    appliedTaskCount: 0,
    taskMismatches: [],
  };

  const resourcesChanged = applyActorParameters(parameterSet.actors || [], applyReport);
  applyTaskParameters(parameterSet.tasks || []);
  applyReport.appliedTaskCount = (parameterSet.tasks || []).length;

  // --- Throughput ---
  if (parameterSet.throughput_per_hour != null) {
    const el = document.getElementById('gen-throughput');
    if (el) {
      el.value = parameterSet.throughput_per_hour;
      markAiChosen('general:throughput');
      storeAiValue('general:throughput', String(parameterSet.throughput_per_hour));
    }
  }

  // --- Re-render ---
  if (resourcesChanged) renderResourcesTable();
  renderDiagramObjects();
  syncGeneralAiHighlights();

  debugLog('ai-parser-v2', 'Applied ParameterSet to form', {
    actors: parameterSet.actors.length,
    tasks: parameterSet.tasks.length,
    createdActors: applyReport.createdActors,
    unknownActors: applyReport.unknownActors,
  });

  return applyReport;
}

function applyActorParameters(actors, applyReport) {
  let changed = false;
  const defaultTimetableId = state.timetables[0]?.id ?? null;

  for (const actor of actors) {
    let resource = findResourceByName(actor.name);

    if (!resource) {
      // Create a new resource row so a validated actor is never silently dropped.
      resource = makeResource(actor.name, 1, 25, defaultTimetableId);
      state.resources.push(resource);
      applyReport.createdActors.push(actor.name);
      debugLog('ai-parser-v2', 'Created missing resource for actor', { name: actor.name });
      changed = true;
    }

    applyReport.appliedActorCount += 1;

    if (applyActorDistribution(resource, actor.count_distribution, 'countDist')) {
      captureAIBundleFromState(`resource:${resource.id}:countDist:bundle`);
      changed = true;
    }
    if (applyActorDistribution(resource, actor.cost_distribution, 'costDist')) {
      captureAIBundleFromState(`resource:${resource.id}:costDist:bundle`);
      changed = true;
    }
  }
  return changed;
}

function findResourceByName(name) {
  const lowered = String(name || '').toLowerCase();
  return state.resources.find(resource => resource.name.toLowerCase() === lowered);
}

function applyActorDistribution(resource, distribution, distGroup) {
  if (!distribution) return false;
  const mapped = mapDistribution(distribution);
  if (!mapped) return false;
  const cfgField = distGroup === 'countDist' ? 'countDistCfg' : 'costDistCfg';
  resource[cfgField] = { ...resource[cfgField], ...mapped };
  const displayVal = distDisplayValue(distribution);
  for (const field of ['dist', 'mean', 'stddev', 'min', 'max', 'mode', 'exponent']) {
    const key = resourceDistFieldKey(resource.id, distGroup, field);
    markAiChosen(key);
    storeAiValue(key, field === 'dist' ? displayVal : String(mapped[field]));
  }
  return true;
}

function applyTaskParameters(tasks) {
  let changed = false;
  for (const task of tasks) {
    applyTaskParameter(task);
    changed = true;
  }
  return changed;
}

function applyTaskParameter(task) {
  const slug = slugify(task.task_name);
  const cfg = state.taskCfg[slug] || (state.taskCfg[slug] = defaultTaskCfg());
  applyTaskDuration(cfg, slug, task);
  applyTaskUnit(cfg, slug, task.unit);
  applyTaskResource(cfg, slug, task.resource);
  cfg.ignoreDuration = task.ignore_duration || false;
  applyTaskCost(cfg, slug, task.cost_distribution);
  applyTaskDependencies(cfg, slug, task.dependencies || []);
  applyTaskLimitation(cfg, slug, task.limitation);
  cfg.conditions = (task.conditions || []).map(mapCondition);
  cfg.issues = (task.issues || []).map(mapIssue);
  markAiChosen(taskFieldKey(slug, 'issues'));
  cfg.issues.forEach((issue, idx) => {
    for (const [field, value] of Object.entries(issue)) {
      const key = taskIssueFieldKey(slug, idx, field);
      markAiChosen(key);
      storeAiValue(key, String(value));
    }
  });
  // Capture bundle snapshots after duration+unit and cost are both applied to cfg
  if (task.duration) captureAIBundleFromState(`task:${slug}:durationBundle`);
  if (task.cost_distribution) captureAIBundleFromState(`task:${slug}:taskCostBundle`);
}

function applyTaskDuration(cfg, slug, task) {
  const duration = mapDistribution(task.duration);
  if (!duration) return;
  Object.assign(cfg, duration);
  const displayVal = distDisplayValue(task.duration);
  for (const field of ['dist', 'mean', 'stddev', 'min', 'max', 'mode', 'exponent']) {
    const key = taskFieldKey(slug, field);
    markAiChosen(key);
    storeAiValue(key, field === 'dist' ? displayVal : String(duration[field]));
  }
}

function applyTaskUnit(cfg, slug, unit) {
  if (!unit) return;
  const unitMap = { seconds: 'Seconds', minutes: 'Minutes', hours: 'Hours', days: 'Days' };
  cfg.timeUnit = unitMap[String(unit).toLowerCase()] || 'Minutes';
  const key = taskFieldKey(slug, 'timeUnit');
  markAiChosen(key);
  storeAiValue(key, cfg.timeUnit);
}

function applyTaskResource(cfg, slug, resource) {
  if (resource === undefined) return;
  cfg.resource = resource || '(none)';
  const key = taskFieldKey(slug, 'resource');
  markAiChosen(key);
  storeAiValue(key, cfg.resource);
}

function applyTaskCost(cfg, slug, costDistribution) {
  if (!costDistribution) return;
  const cost = mapDistribution(costDistribution);
  if (!cost) return;
  cfg.costDist = cost.dist;
  cfg.costMean = cost.mean;
  cfg.costStddev = cost.stddev;
  cfg.costMin = cost.min;
  cfg.costMax = cost.max;
  cfg.costMode = cost.mode;
  const displayVal = distDisplayValue(costDistribution);
  const leafMap = { dist: 'costDist', mean: 'costMean', stddev: 'costStddev', min: 'costMin', max: 'costMax', mode: 'costMode', exponent: 'costExponent' };
  for (const [distField, cfgField] of Object.entries(leafMap)) {
    const key = taskFieldKey(slug, cfgField);
    markAiChosen(key);
    storeAiValue(key, distField === 'dist' ? displayVal : String(cost[distField]));
  }
}

function applyTaskDependencies(cfg, slug, dependencies) {
  cfg.deps = dependencies.slice();
  const depsKey = taskFieldKey(slug, 'dependencies');
  markAiChosen(depsKey);
  storeAiValue(depsKey, cfg.deps.join(' | ') || 'none');
}

function applyTaskLimitation(cfg, slug, limitation) {
  cfg.limitation = limitation
    ? normalizeLimitation({
      kind: LIMITATION_KIND_MAP[limitation.kind] || 'None',
      label: limitation.label || '',
      value: limitation.value ?? 1,
      unit: limitation.unit || '',
      reason: limitation.reason || '',
    })
    : normalizeLimitation({ kind: 'None' });
  markAiChosen(taskFieldKey(slug, 'limitation'));
  const lim = cfg.limitation;
  const leafFields = { limitationKind: lim.kind, limitationLabel: lim.label, limitationValue: lim.value, limitationUnit: lim.unit, limitationReason: lim.reason };
  for (const [field, value] of Object.entries(leafFields)) {
    const key = taskFieldKey(slug, field);
    markAiChosen(key);
    storeAiValue(key, String(value));
  }
}

// ---------------------------------------------------------------------------
// Reverse: build ParameterSet JSON from current form state
// ---------------------------------------------------------------------------

function formDistToJson(dist, mean, stddev, min, max, mode, exponent) {
  const TYPE_MAP = {
    Fixed:       'fixed',
    Uniform:     'uniform',
    Normal:      'normal',
    Exponential: 'exponential',
  };
  const type = TYPE_MAP[dist] || 'fixed';
  const exponentValue = Number(exponent);
  switch (type) {
    case 'fixed':       return { type, value: Number(mean) || 0 };
    case 'uniform':     return { type, min: Number(min) || 0, max: Number(max) || 0 };
    case 'normal':      return { type, mean: Number(mean) || 0, stddev: Number(stddev) || 0 };
    case 'exponential':
      return {
        type,
        min: Number(min) || 0,
        max: Number(max) || 0,
        exponent: Number.isFinite(exponentValue) ? exponentValue : 2,
      };
    default:            return { type: 'fixed', value: Number(mean) || 0 };
  }
}

const LIMITATION_KIND_REVERSE = {
  BatchSize:      'batch_size',
  ParallelSlots:  'parallel_slots',
  HourlyCapacity: 'hourly_capacity',
};

// ─────────────────────────────────────────────────────────────────────────────
// Phase C: timetable serialization helpers
// ─────────────────────────────────────────────────────────────────────────────

/** Ordered day names matching Weekday enum snake_case values expected by the backend. */
const WEEKDAY_NAMES = ['monday', 'tuesday', 'wednesday', 'thursday', 'friday', 'saturday', 'sunday'];

/**
 * Convert a "HH:MM" time string to minutes-of-day (float).
 * Returns 0 on any parse failure.
 * @param {string} hhmm
 * @returns {number}
 */
function hmToMin(hhmm) {
  const parts = String(hhmm || '00:00').split(':');
  const h = Number.parseInt(parts[0], 10) || 0;
  const m = Number.parseInt(parts[1], 10) || 0;
  return h * 60 + m;
}

/**
 * Expand a timetable's day-range + time-range into an array of DayWindow objects,
 * one per day in [beginDay, endDay] (inclusive).
 *
 * Overnight ranges (beginTime > endTime, e.g. 22:00 → 06:00) are split into two
 * windows per day, matching the backend contract (`start_min < end_min`; an
 * overnight shift = an evening window `[start, 24:00)` on day D plus a morning
 * window `[00:00, end)` on day D+1). A zero-length range (begin == end) yields
 * no windows.
 *
 * @param {{ beginDay: string, endDay: string, beginTime: string, endTime: string }} timetable
 * @returns {Array<{day: string, start_min: number, end_min: number}>}
 */
function timetableToDayWindows(timetable) {
  const beginIdx = WEEKDAY_NAMES.indexOf((timetable.beginDay || 'monday').toLowerCase());
  const endIdx   = WEEKDAY_NAMES.indexOf((timetable.endDay   || 'friday').toLowerCase());
  const startMin = hmToMin(timetable.beginTime);
  const endMin   = hmToMin(timetable.endTime);

  if (beginIdx < 0 || endIdx < 0 || startMin === endMin) return [];

  const MIN_PER_DAY = 1440;
  const overnight = startMin > endMin;
  const windows = [];
  // Support wrap-around (e.g. Friday → Monday) by allowing endIdx < beginIdx.
  const steps = endIdx >= beginIdx ? endIdx - beginIdx + 1 : 7 - beginIdx + endIdx + 1;
  for (let i = 0; i < steps; i++) {
    const dayIdx = (beginIdx + i) % 7;
    if (overnight) {
      // Evening portion ends at midnight (24:00 = 1440).
      windows.push({ day: WEEKDAY_NAMES[dayIdx], start_min: startMin, end_min: MIN_PER_DAY });
      // Morning portion spills onto the next day (skip the empty [0,0) case).
      if (endMin > 0) {
        const nextIdx = (dayIdx + 1) % 7;
        windows.push({ day: WEEKDAY_NAMES[nextIdx], start_min: 0, end_min: endMin });
      }
    } else {
      windows.push({ day: WEEKDAY_NAMES[dayIdx], start_min: startMin, end_min: endMin });
    }
  }
  return windows;
}

export function buildCurrentParameterSet() {
  const actors = state.resources.map(r => {
    const actor = { name: r.name };
    if (r.countDistCfg) {
      actor.count_distribution = formDistToJson(
        r.countDistCfg.dist, r.countDistCfg.mean, r.countDistCfg.stddev,
        r.countDistCfg.min, r.countDistCfg.max, r.countDistCfg.mode, r.countDistCfg.exponent
      );
    }
    if (r.costDistCfg) {
      actor.cost_distribution = formDistToJson(
        r.costDistCfg.dist, r.costDistCfg.mean, r.costDistCfg.stddev,
        r.costDistCfg.min, r.costDistCfg.max, r.costDistCfg.mode, r.costDistCfg.exponent
      );
    }
    // Phase C: serialize timetable → availability_weekly if the resource has an
    // assigned timetable. Omit the field entirely when absent (backend treats
    // absence as None = always available, matching #[serde(default)]).
    if (r.timetableId != null) {
      const tt = state.timetables.find(t => t.id === r.timetableId);
      if (tt) {
        const windows = timetableToDayWindows(tt);
        if (windows.length > 0) {
          actor.availability_weekly = windows;
        }
      }
    }
    return actor;
  });

  const tasks = (state.model?.tasks || []).map(t => {
    const slug = slugify(t.name);
    const cfg = state.taskCfg[slug] || defaultTaskCfg();

    const task = {
      task_name: t.name,
      duration: formDistToJson(cfg.dist, cfg.mean, cfg.stddev, cfg.min, cfg.max, cfg.mode, cfg.exponent),
      unit: (cfg.timeUnit || 'Minutes').toLowerCase(),
      resource: cfg.resource === '(none)' ? null : (cfg.resource || null),
      ignore_duration: cfg.ignoreDuration || false,
      cost_distribution: formDistToJson(cfg.costDist, cfg.costMean, cfg.costStddev, cfg.costMin, cfg.costMax, cfg.costMode, cfg.costExponent),
      ...serializeTaskDependenciesForPayload(cfg),
      limitation: null,
      conditions: (cfg.conditions || []).map(c => ({
        reference_task: c.refTask || '',
        event: c.event || 'completed',
        delay_minutes: Number(c.value) || 0,
        competing_task: c.competing || null,
      })),
      issues: (cfg.issues || []).map(issue => {
        let impact;
        if (issue.impactType === 'restart_from_task') {
          impact = { type: 'restart_from_task', task_name: issue.restartFromTask || '' };
        } else if (issue.impactType === 'restart') {
          impact = { type: 'restart_task' };
        } else {
          impact = { type: 'delay_minutes', value: Number(issue.delayMinutes) || 0 };
        }
        return {
          chance_pct: Number(issue.chance) || 0,
          description: issue.description || '',
          solution: issue.solution || null,
          impact,
        };
      }),
    };

    // Limitation
    const lim = cfg.limitation;
    if (lim?.kind && lim.kind !== 'None') {
      const kind = LIMITATION_KIND_REVERSE[lim.kind];
      if (kind) {
        task.limitation = {
          kind,
          label: lim.label || '',
          value: Number(lim.value) || 1,
          unit: lim.unit || '',
          reason: lim.reason || '',
        };
      }
    }

    // Agentic hints — only serialized when explicitly set (backend uses its
    // own defaults when absent: issue_hint→Medium, volatility→Low, max_rework→2).
    const VALID_HINTS = new Set(['low', 'medium', 'high']);
    if (cfg.agenticIssueHint && VALID_HINTS.has(cfg.agenticIssueHint)) {
      task.agentic_issue_hint = cfg.agenticIssueHint;
    }
    if (cfg.agenticDurationVolatility && VALID_HINTS.has(cfg.agenticDurationVolatility)) {
      task.agentic_duration_volatility = cfg.agenticDurationVolatility;
    }
    if (cfg.maxReworkPerTask !== undefined && cfg.maxReworkPerTask !== null) {
      const n = Math.max(0, Math.floor(Number(cfg.maxReworkPerTask) || 0));
      task.max_rework_per_task = n;
    }

    return task;
  });

  const throughputEl = document.getElementById('gen-throughput');
  const throughput = throughputEl ? Number(throughputEl.value) || null : null;

  const gateways = state.lastParameterSet?.gateways ?? [];

  return { actors, tasks, throughput_per_hour: throughput, gateways };
}
