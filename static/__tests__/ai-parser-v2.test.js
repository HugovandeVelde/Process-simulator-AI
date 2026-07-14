import { beforeEach, describe, expect, it } from 'vitest';

import { state } from '../state.js';
import { defaultCountDistCfg, defaultCostDistCfg } from '../resources.js';
import { defaultTaskCfg } from '../tasks.js';
import { slugify } from '../utils.js';
import { applyParameterSetToForm, buildCurrentParameterSet } from '../ai-parser-v2.js';

beforeEach(() => {
  state.model = {
    title: 'Pizza Process',
    tasks: [
      { name: 'Bake Pizza' },
      { name: 'Deliver Pizza' },
    ],
  };
  state.resources = [
    {
      id: 1,
      name: 'Chef',
      count: 1,
      costPerHr: 20,
      timetableId: 1,
      countDistCfg: defaultCountDistCfg(1),
      costDistCfg: defaultCostDistCfg(20),
    },
    {
      id: 2,
      name: 'Driver',
      count: 1,
      costPerHr: 15,
      timetableId: 1,
      countDistCfg: defaultCountDistCfg(1),
      costDistCfg: defaultCostDistCfg(15),
    },
  ];
  state.taskCfg = {
    [slugify('Bake Pizza')]: defaultTaskCfg(),
    [slugify('Deliver Pizza')]: defaultTaskCfg(),
  };
  state.timetables = [];
  state.lastParameterSet = null;
  state.aiChosenKeys.clear();
  state.userOverriddenKeys.clear();
  state.aiValues = {};

  document.body.innerHTML = `
    <input id="gen-throughput" value="5">
    <table><tbody id="res-tbody"></tbody></table>
    <div id="process-objects-section" class="task-list"></div>
    <div id="overview-card"></div>
    <div id="overview-body"></div>
  `;
});

describe('applyParameterSetToForm', () => {
  it('maps structured JSON into resources, tasks, and throughput', () => {
    applyParameterSetToForm({
      actors: [
        {
          name: 'Chef',
          count_distribution: { type: 'uniform', min: 2, max: 4 },
          cost_distribution: { type: 'fixed', value: 30 },
        },
      ],
      tasks: [
        {
          task_name: 'Bake Pizza',
          duration: { type: 'normal', mean: 12, stddev: 2 },
          unit: 'minutes',
          resource: 'Chef',
          ignore_duration: false,
          cost_distribution: { type: 'fixed', value: 8 },
          dependencies: [],
          limitation: {
            kind: 'batch_size',
            label: 'Oven',
            value: 6,
            unit: 'pizzas',
            reason: 'Single oven capacity',
          },
          conditions: [],
          issues: [
            {
              chance_pct: 10,
              description: 'Oven delay',
              solution: 'Restart oven',
              impact: { type: 'delay_minutes', value: 5 },
            },
          ],
        },
      ],
      throughput_per_hour: 18,
    });

    expect(state.resources[0].countDistCfg.dist).toBe('Uniform');
    expect(state.resources[0].countDistCfg.min).toBe(2);
    expect(state.resources[0].countDistCfg.max).toBe(4);
    expect(state.resources[0].costDistCfg.dist).toBe('Fixed');
    expect(state.resources[0].costDistCfg.mean).toBe(30);

    const bakeCfg = state.taskCfg[slugify('Bake Pizza')];
    expect(bakeCfg.dist).toBe('Normal');
    expect(bakeCfg.mean).toBe(12);
    expect(bakeCfg.stddev).toBe(2);
    expect(bakeCfg.resource).toBe('Chef');
    expect(bakeCfg.costDist).toBe('Fixed');
    expect(bakeCfg.costMean).toBe(8);
    expect(bakeCfg.limitation.kind).toBe('BatchSize');
    expect(bakeCfg.issues).toHaveLength(1);
    expect(bakeCfg.issues[0].impactType).toBe('delay');
    expect(document.getElementById('gen-throughput').value).toBe('18');
  });

  it('creates missing actors and maps edge-case task fields', () => {
    const report = applyParameterSetToForm({
      actors: [
        {
          name: 'Inspector',
          count_distribution: { type: 'exponential', min: 5, mean: 3 },
          cost_distribution: { type: 'mystery', value: 12 },
        },
      ],
      tasks: [
        {
          task_name: 'Review Order',
          duration: { type: 'mystery', value: 7 },
          unit: 'fortnights',
          ignore_duration: true,
          dependencies: ['Bake Pizza'],
          limitation: {
            kind: 'hourly_capacity',
            label: 'Desk',
            value: 3,
            unit: 'orders/hr',
            reason: 'Manual review throughput',
          },
          conditions: [
            { reference_task: 'Bake Pizza', event: 'started', delay_minutes: 12, competing_task: 'Deliver Pizza' },
          ],
          issues: [
            { chance_pct: 150, description: 'Hard fail', solution: 'Restart', impact: { type: 'restart_task' } },
            { chance_pct: -5, description: 'Negative delay', solution: '', impact: { type: 'delay_minutes', value: -2 } },
            { description: 'Unknown impact', impact: { type: 'unknown' } },
          ],
        },
      ],
      throughput_per_hour: null,
    });

    expect(report.createdActors).toEqual(['Inspector']);
    const inspector = state.resources.find(r => r.name === 'Inspector');
    expect(inspector.countDistCfg.dist).toBe('Exponential');
    expect(inspector.countDistCfg.min).toBe(5);
    expect(inspector.countDistCfg.max).toBe(5);
    expect(inspector.costDistCfg.dist).toBe('Fixed');
    expect(inspector.costDistCfg.mean).toBe(12);

    const cfg = state.taskCfg[slugify('Review Order')];
    expect(cfg.dist).toBe('Fixed');
    expect(cfg.mean).toBe(7);
    expect(cfg.timeUnit).toBe('Minutes');
    expect(cfg.ignoreDuration).toBe(true);
    expect(cfg.deps).toEqual(['Bake Pizza']);
    expect(cfg.limitation.kind).toBe('HourlyCapacity');
    expect(cfg.conditions[0]).toMatchObject({ refTask: 'Bake Pizza', event: 'started', value: 12, competing: 'Deliver Pizza' });
    expect(cfg.issues[0]).toMatchObject({ impactType: 'restart', chance: 100 });
    expect(cfg.issues[1]).toMatchObject({ impactType: 'delay', chance: 0, delayMinutes: 0 });
    expect(cfg.issues[2]).toMatchObject({ impactType: 'delay', delayMinutes: 0 });
  });
});

describe('applyParameterSetToForm — restart_from_task impact', () => {
  it('maps restart_from_task impact correctly', () => {
    applyParameterSetToForm({
      actors: [],
      tasks: [
        {
          task_name: 'Bake Pizza',
          duration: { type: 'fixed', value: 10 },
          unit: 'minutes',
          resource: 'Chef',
          ignore_duration: false,
          cost_distribution: { type: 'fixed', value: 0 },
          dependencies: [],
          limitation: null,
          conditions: [],
          issues: [
            {
              chance_pct: 8,
              description: 'Oven failure',
              solution: 'Reset oven',
              impact: { type: 'restart_from_task', task_name: 'Deliver Pizza' },
            },
          ],
        },
      ],
      throughput_per_hour: 10,
    });

    const bakeCfg = state.taskCfg[slugify('Bake Pizza')];
    expect(bakeCfg.issues).toHaveLength(1);
    expect(bakeCfg.issues[0].impactType).toBe('restart_from_task');
    expect(bakeCfg.issues[0].restartFromTask).toBe('Deliver Pizza');
    expect(bakeCfg.issues[0].chance).toBe(8);
  });
});

describe('buildCurrentParameterSet', () => {
  it('serializes current state back into ParameterSet JSON', () => {
    const bakeCfg = state.taskCfg[slugify('Bake Pizza')];
    bakeCfg.resource = 'Chef';
    bakeCfg.dist = 'Uniform';
    bakeCfg.min = 10;
    bakeCfg.max = 20;
    bakeCfg.timeUnit = 'Minutes';
    bakeCfg.costDist = 'Normal';
    bakeCfg.costMean = 8;
    bakeCfg.costStddev = 1.5;
    bakeCfg.deps = ['Deliver Pizza'];
    bakeCfg.limitation = {
      kind: 'ParallelSlots',
      label: 'Oven slots',
      value: 2,
      unit: 'slots',
      reason: 'Only two trays fit',
    };
    bakeCfg.conditions = [
      { refTask: 'Deliver Pizza', event: 'completed', value: 15, unit: 'Minutes', competing: '' },
    ];
    bakeCfg.issues = [
      {
        description: 'Burnt pizza',
        chance: 7,
        solution: 'Bake again',
        impactType: 'restart',
        delayMinutes: 0,
      },
    ];

    document.getElementById('gen-throughput').value = '22';

    const parameterSet = buildCurrentParameterSet();
    const bake = parameterSet.tasks.find(t => t.task_name === 'Bake Pizza');

    expect(parameterSet.actors).toHaveLength(2);
    expect(bake.duration).toEqual({ type: 'uniform', min: 10, max: 20 });
    expect(bake.resource).toBe('Chef');
    expect(bake.cost_distribution).toEqual({ type: 'normal', mean: 8, stddev: 1.5 });
    expect(bake.dependencies).toEqual(['Deliver Pizza']);
    expect(bake.limitation.kind).toBe('parallel_slots');
    expect(bake.conditions[0].reference_task).toBe('Deliver Pizza');
    expect(bake.issues[0].impact).toEqual({ type: 'restart_task' });
    expect(parameterSet.throughput_per_hour).toBe(22);
  });

  it('serializes restart_from_task issues correctly', () => {
    const bakeCfg = state.taskCfg[slugify('Bake Pizza')];
    bakeCfg.issues = [
      {
        description: 'Oven failure',
        chance: 8,
        solution: 'Reset oven',
        impactType: 'restart_from_task',
        delayMinutes: 0,
        restartFromTask: 'Deliver Pizza',
      },
    ];

    const parameterSet = buildCurrentParameterSet();
    const bake = parameterSet.tasks.find(t => t.task_name === 'Bake Pizza');

    expect(bake.issues).toHaveLength(1);
    expect(bake.issues[0].impact).toEqual({ type: 'restart_from_task', task_name: 'Deliver Pizza' });
    expect(bake.issues[0].chance_pct).toBe(8);
  });

  it('serializes availability wraparounds, agentic hints, delay issues, and null throughput', () => {
    document.getElementById('gen-throughput').remove();
    state.timetables = [
      { id: 10, name: 'Night Shift', beginDay: 'Friday', endDay: 'Monday', beginTime: '22:30', endTime: '23:30' },
      { id: 11, name: 'Broken Shift', beginDay: 'noday', endDay: 'Friday', beginTime: '17:00', endTime: '09:00' },
    ];
    state.resources = [
      { id: 1, name: 'Night Chef', timetableId: 10 },
      { id: 2, name: 'Broken Resource', timetableId: 11 },
    ];
    state.model = { title: 'Night Process', tasks: [{ name: 'Bake Pizza' }] };

    const cfg = state.taskCfg[slugify('Bake Pizza')];
    cfg.resource = '(none)';
    cfg.dist = 'Fixed';
    cfg.mean = 11;
    cfg.timeUnit = '';
    cfg.costDist = 'Exponential';
    cfg.costMin = 2;
    cfg.costMax = 9;
    cfg.costExponent = Number.NaN;
    cfg.conditions = [{ refTask: 'Order', event: 'started', value: 'bad', competing: 'Cancel' }];
    cfg.issues = [
      { description: 'Delay', chance: 'bad', solution: '', impactType: 'delay', delayMinutes: 12 },
      { description: 'Go back', chance: 4, solution: 'Replay', impactType: 'restart_from_task', restartFromTask: '' },
    ];
    cfg.agenticIssueHint = 'high';
    cfg.agenticDurationVolatility = 'medium';
    cfg.maxReworkPerTask = '3.8';

    const ps = buildCurrentParameterSet();
    expect(ps.throughput_per_hour).toBeNull();
    expect(ps.actors[0].availability_weekly.map(w => w.day)).toEqual(['friday', 'saturday', 'sunday', 'monday']);
    expect(ps.actors[1].availability_weekly).toBeUndefined();

    const bake = ps.tasks[0];
    expect(bake.unit).toBe('minutes');
    expect(bake.resource).toBeNull();
    expect(bake.cost_distribution).toEqual({ type: 'exponential', min: 2, max: 9, exponent: 2 });
    expect(bake.conditions[0]).toEqual({ reference_task: 'Order', event: 'started', delay_minutes: 0, competing_task: 'Cancel' });
    expect(bake.issues[0].impact).toEqual({ type: 'delay_minutes', value: 12 });
    expect(bake.issues[0].chance_pct).toBe(0);
    expect(bake.issues[0].solution).toBeNull();
    expect(bake.issues[1].impact).toEqual({ type: 'restart_from_task', task_name: '' });
    expect(bake.agentic_issue_hint).toBe('high');
    expect(bake.agentic_duration_volatility).toBe('medium');
    expect(bake.max_rework_per_task).toBe(3);
  });

  it('includes gateways from state.lastParameterSet in the payload', () => {
    state.lastParameterSet = {
      gateways: [
        {
          gateway_id: 'GW1',
          gateway_name: 'Approve?',
          kind: 'exclusive',
          branches: [
            { branch_id: 'e_yes', branch_label: 'Yes', probability: 0.6 },
            { branch_id: 'e_no', branch_label: 'No', probability: 0.4 },
          ],
          max_iterations: 3,
        },
      ],
    };

    const parameterSet = buildCurrentParameterSet();

    expect(parameterSet.gateways).toHaveLength(1);
    expect(parameterSet.gateways[0].gateway_id).toBe('GW1');
    expect(parameterSet.gateways[0].branches).toHaveLength(2);
  });

  it('returns empty gateways array when state.lastParameterSet has no gateways', () => {
    state.lastParameterSet = null;
    const parameterSet = buildCurrentParameterSet();
    expect(parameterSet.gateways).toEqual([]);
  });
});

describe('exponential distribution', () => {
  it('applyParameterSetToForm maps canonical exponential {min, max, exponent} into task cfg', () => {
    applyParameterSetToForm({
      actors: [],
      tasks: [
        {
          task_name: 'Bake Pizza',
          duration: { type: 'exponential', min: 2, max: 20, exponent: 3 },
          unit: 'minutes',
          resource: null,
          ignore_duration: false,
          cost_distribution: { type: 'fixed', value: 0 },
          dependencies: [],
          issues: [{ description: 'd', chance_pct: 5, impact: { type: 'delay_minutes', value: 1 } }],
        },
      ],
      throughput_per_hour: null,
    });
    const cfg = state.taskCfg[slugify('Bake Pizza')];
    expect(cfg.dist).toBe('Exponential');
    expect(cfg.min).toBe(2);
    expect(cfg.max).toBe(20);
    expect(cfg.exponent).toBe(3);
  });

  it('applyParameterSetToForm normalizes legacy exponential {mean} to bounded shape', () => {
    applyParameterSetToForm({
      actors: [],
      tasks: [
        {
          task_name: 'Bake Pizza',
          duration: { type: 'exponential', mean: 10 },
          unit: 'minutes',
          resource: null,
          ignore_duration: false,
          cost_distribution: { type: 'fixed', value: 0 },
          dependencies: [],
          issues: [{ description: 'd', chance_pct: 5, impact: { type: 'delay_minutes', value: 1 } }],
        },
      ],
      throughput_per_hour: null,
    });
    const cfg = state.taskCfg[slugify('Bake Pizza')];
    expect(cfg.dist).toBe('Exponential');
    expect(cfg.min).toBe(0);
    expect(cfg.max).toBe(40); // 4 * mean
    expect(cfg.exponent).toBe(2);
  });

  it('buildCurrentParameterSet serializes exponential with min, max, exponent', () => {
    const slug = slugify('Bake Pizza');
    state.taskCfg[slug] = {
      ...defaultTaskCfg(),
      dist: 'Exponential',
      min: 3,
      max: 15,
      exponent: 2,
    };

    const ps = buildCurrentParameterSet();
    const bake = ps.tasks.find(t => t.task_name === 'Bake Pizza');
    expect(bake.duration).toEqual({ type: 'exponential', min: 3, max: 15, exponent: 2 });
  });

  it('buildCurrentParameterSet falls back to exponent 2 when exponential exponent is not finite', () => {
    const slug = slugify('Bake Pizza');
    state.taskCfg[slug] = {
      ...defaultTaskCfg(),
      dist: 'Exponential',
      min: 4,
      max: 12,
      exponent: Number.NaN,
    };

    const ps = buildCurrentParameterSet();
    const bake = ps.tasks.find(t => t.task_name === 'Bake Pizza');

    expect(bake.duration).toEqual({ type: 'exponential', min: 4, max: 12, exponent: 2 });
  });
});


describe('branch-heavy parser edge cases', () => {
  it('applies sparse task fields without clobbering defaults unnecessarily', () => {
    applyParameterSetToForm({
      actors: [
        {
          name: 'chef',
          count_distribution: { type: 'exponential', exponent: 4 },
          cost_distribution: null,
        },
      ],
      tasks: [
        {
          task_name: 'Bake Pizza',
          duration: null,
          unit: null,
          resource: '',
          ignore_duration: false,
          cost_distribution: null,
          dependencies: [],
          limitation: null,
          conditions: [{ event: 'paused' }],
          issues: [
            { chance_pct: 25, impact: { type: 'restart_from_task' } },
            { chance_pct: 5, impact: { type: 'delay_minutes' } },
          ],
        },
      ],
      throughput_per_hour: 0,
    });

    const chef = state.resources.find(r => r.name === 'Chef');
    expect(chef.countDistCfg).toMatchObject({ dist: 'Exponential', min: 0, max: 0, exponent: 4 });

    const cfg = state.taskCfg[slugify('Bake Pizza')];
    expect(cfg.dist).toBe('Fixed');
    expect(cfg.resource).toBe('(none)');
    expect(cfg.limitation.kind).toBe('None');
    expect(cfg.conditions[0]).toEqual({ refTask: '', event: 'completed', value: 0, unit: 'Minutes', competing: '' });
    expect(cfg.issues[0]).toMatchObject({ description: '', solution: '', impactType: 'restart_from_task', restartFromTask: '' });
    expect(cfg.issues[1]).toMatchObject({ impactType: 'delay', delayMinutes: 0 });
    expect(document.getElementById('gen-throughput').value).toBe('0');
  });

  it('serializes defaults, missing model fields, invalid hints, and unknown limitations', () => {
    state.resources = [
      { id: 1, name: 'No Dists', timetableId: null },
      { id: 2, name: 'Fallback Shift', timetableId: 44 },
    ];
    state.timetables = [
      { id: 44, name: 'Fallback', beginDay: '', endDay: '', beginTime: 'bad', endTime: 'bad' },
    ];
    state.model = {
      tasks: [
        { name: 'Missing Config' },
        { name: 'Odd Limitation' },
      ],
    };
    state.taskCfg = {
      [slugify('Odd Limitation')]: {
        ...defaultTaskCfg(),
        dist: 'Unknown',
        mean: 'bad',
        stddev: 'bad',
        min: 'bad',
        max: 'bad',
        costDist: 'Uniform',
        costMin: 'bad',
        costMax: 9,
        resource: '',
        limitation: { kind: 'Mystery', label: 'Mystery cap', value: 3, unit: 'x', reason: 'unknown' },
        conditions: [{ refTask: '', event: '', value: '', competing: '' }],
        issues: [{ description: '', chance: '', solution: '', impactType: '', delayMinutes: '' }],
        agenticIssueHint: 'invalid',
        agenticDurationVolatility: 'low',
        maxReworkPerTask: null,
      },
    };
    document.getElementById('gen-throughput').value = 'not-a-number';

    const ps = buildCurrentParameterSet();

    expect(ps.actors[0]).toEqual({ name: 'No Dists' });
    expect(ps.actors[1].availability_weekly).toBeUndefined();
    expect(ps.throughput_per_hour).toBeNull();

    const missing = ps.tasks.find(t => t.task_name === 'Missing Config');
    expect(missing.duration).toEqual({ type: 'fixed', value: 10 });
    expect(missing.resource).toBe('No Dists');

    const odd = ps.tasks.find(t => t.task_name === 'Odd Limitation');
    expect(odd.duration).toEqual({ type: 'fixed', value: 0 });
    expect(odd.cost_distribution).toEqual({ type: 'uniform', min: 0, max: 9 });
    expect(odd.limitation).toBeNull();
    expect(odd.conditions[0]).toEqual({ reference_task: '', event: 'completed', delay_minutes: 0, competing_task: null });
    expect(odd.issues[0].impact).toEqual({ type: 'delay_minutes', value: 0 });
    expect(odd.agentic_issue_hint).toBeUndefined();
    expect(odd.agentic_duration_volatility).toBe('low');
    expect(odd.max_rework_per_task).toBeUndefined();
  });

  it('returns an empty task list when no model is loaded', () => {
    state.model = null;
    state.resources = [];
    state.lastParameterSet = { gateways: [{ gateway_id: 'gw' }] };

    const ps = buildCurrentParameterSet();

    expect(ps.tasks).toEqual([]);
    expect(ps.actors).toEqual([]);
    expect(ps.gateways).toEqual([{ gateway_id: 'gw' }]);
  });
});

// ─────────────────────────────────────────────────────────────────────────────
// Phase C: timetable → availability_weekly serialization
// ─────────────────────────────────────────────────────────────────────────────

describe('buildCurrentParameterSet — Phase C availability_weekly', () => {
  beforeEach(() => {
    // Single resource on a Mon-Fri 09:00-17:00 timetable.
    state.timetables = [
      { id: 10, name: 'Standard Hours', beginDay: 'Monday', endDay: 'Friday', beginTime: '09:00', endTime: '17:00' },
    ];
    state.resources = [
      {
        id: 1,
        name: 'Chef',
        count: 1,
        costPerHr: 20,
        timetableId: 10,
        countDistCfg: defaultCountDistCfg(1),
        costDistCfg: defaultCostDistCfg(20),
      },
    ];
    state.model = { title: 'Test', tasks: [{ name: 'Bake Pizza' }] };
    state.taskCfg = { [slugify('Bake Pizza')]: defaultTaskCfg() };
    state.lastParameterSet = null;
  });

  it('emits availability_weekly with 5 DayWindow entries for Mon-Fri 09:00-17:00', () => {
    const ps = buildCurrentParameterSet();
    expect(ps.actors).toHaveLength(1);

    const actor = ps.actors[0];
    expect(actor.name).toBe('Chef');
    expect(actor.availability_weekly).toBeDefined();
    expect(actor.availability_weekly).toHaveLength(5);

    // Verify each day window
    const expectedDays = ['monday', 'tuesday', 'wednesday', 'thursday', 'friday'];
    actor.availability_weekly.forEach((w, i) => {
      expect(w.day).toBe(expectedDays[i]);
      expect(w.start_min).toBe(540);   // 09:00 = 9*60 = 540
      expect(w.end_min).toBe(1020);    // 17:00 = 17*60 = 1020
    });
  });

  it('omits availability_weekly when resource has no timetableId', () => {
    state.resources[0].timetableId = null;
    const ps = buildCurrentParameterSet();
    expect(ps.actors[0].availability_weekly).toBeUndefined();
  });

  it('omits availability_weekly when timetableId does not match any timetable', () => {
    state.resources[0].timetableId = 999; // non-existent
    const ps = buildCurrentParameterSet();
    expect(ps.actors[0].availability_weekly).toBeUndefined();
  });

  it('splits an overnight timetable into evening + next-morning windows', () => {
    // Regression: an overnight range (22:00 → 06:00) used to serialise to [],
    // silently making the actor always-available. It must split into an
    // evening window [22:00, 24:00) on each day and a morning window
    // [00:00, 06:00) on the following day.
    state.timetables = [
      { id: 11, name: 'Night', beginDay: 'Monday', endDay: 'Tuesday', beginTime: '22:00', endTime: '06:00' },
    ];
    state.resources[0].timetableId = 11;
    const ps = buildCurrentParameterSet();
    const w = ps.actors[0].availability_weekly;
    expect(w).toBeDefined();
    // Mon + Tue each produce an evening + a morning window → 4 total.
    expect(w).toHaveLength(4);
    expect(w).toContainEqual({ day: 'monday', start_min: 1320, end_min: 1440 });   // 22:00–24:00
    expect(w).toContainEqual({ day: 'tuesday', start_min: 0, end_min: 360 });        // 00:00–06:00 (Mon spill)
    expect(w).toContainEqual({ day: 'tuesday', start_min: 1320, end_min: 1440 });    // 22:00–24:00
    expect(w).toContainEqual({ day: 'wednesday', start_min: 0, end_min: 360 });      // 00:00–06:00 (Tue spill)
    // Every emitted window satisfies the backend's start_min < end_min contract.
    w.forEach(win => expect(win.start_min).toBeLessThan(win.end_min));
  });

  it('omits availability_weekly for a zero-length timetable (begin == end)', () => {
    state.timetables = [
      { id: 12, name: 'Zero', beginDay: 'Monday', endDay: 'Monday', beginTime: '09:00', endTime: '09:00' },
    ];
    state.resources[0].timetableId = 12;
    const ps = buildCurrentParameterSet();
    expect(ps.actors[0].availability_weekly).toBeUndefined();
  });
});
