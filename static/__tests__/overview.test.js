import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { state } from '../state.js';
import { slugify } from '../utils.js';
import { requestOverviewRender, buildFlowLanes, buildFlowLayout, renderOverview, scrollToCard } from '../overview.js';

function renderOverviewForTest() {
  requestOverviewRender();
}

beforeEach(() => {
  state.model = null;
  state.taskCfg = {};
  state.resources = [];
  state.timetables = [];
  state.lastParameterSet = null;

  document.body.innerHTML = `
    <div id="overview-card" class="hidden"><div id="overview-body"></div></div>
    <input id="gen-throughput" value="5">
    <table><tbody id="res-tbody"></tbody></table>
    <div id="resources-body"></div>
    <button id="res-toggle-btn"></button>
    <span id="resources-summary"></span>
  `;
});

describe('overview rendering', () => {
  it('hides card when no model', () => {
    renderOverviewForTest();
    expect(document.getElementById('overview-card').classList.contains('hidden')).toBe(true);
  });

  it('hides card when model has no tasks', () => {
    state.model = { tasks: [] };
    renderOverviewForTest();
    expect(document.getElementById('overview-card').classList.contains('hidden')).toBe(true);
  });

  it('renders overview for a simple two-task model', () => {
    state.resources = [{ id: 1, name: 'Chef', count: 1, costPerHr: 25 }];
    state.model = {
      tasks: [
        { name: 'Order Pizza' },
        { name: 'Bake Pizza' },
      ],
      flows: ['Order Pizza → Bake Pizza'],
    };
    state.taskCfg = {
      [slugify('Order Pizza')]: {
        resource: 'Chef', dist: 'Fixed', mean: 5, timeUnit: 'Minutes',
        deps: [], conditions: [], issues: [],
      },
      [slugify('Bake Pizza')]: {
        resource: 'Chef', dist: 'Fixed', mean: 15, timeUnit: 'Minutes',
        deps: ['Order Pizza'], conditions: [], issues: [],
      },
    };

    renderOverviewForTest();

    const card = document.getElementById('overview-card');
    expect(card.classList.contains('hidden')).toBe(false);

    const body = document.getElementById('overview-body');
    expect(body.innerHTML).toContain('Order Pizza');
    expect(body.innerHTML).toContain('Bake Pizza');
    expect(body.innerHTML).toContain('bottleneck');
    expect(body.innerHTML).toContain('Chef');
  });

  it('shows entry and final tasks', () => {
    state.model = {
      tasks: [{ name: 'Start' }, { name: 'End' }],
      flows: ['Start → End'],
    };
    state.taskCfg = {
      [slugify('Start')]: {
        resource: '(none)', dist: 'Fixed', mean: 10, timeUnit: 'Minutes',
        deps: [], conditions: [], issues: [],
      },
      [slugify('End')]: {
        resource: '(none)', dist: 'Fixed', mean: 5, timeUnit: 'Minutes',
        deps: ['Start'], conditions: [], issues: [],
      },
    };

    renderOverviewForTest();
    const body = document.getElementById('overview-body');
    expect(body.innerHTML).toContain('Start');
    expect(body.innerHTML).toContain('End');
  });

  it('handles tasks with conditions', () => {
    state.model = {
      tasks: [{ name: 'A' }, { name: 'B' }],
      flows: [],
    };
    state.taskCfg = {
      [slugify('A')]: {
        resource: '(none)', dist: 'Fixed', mean: 10, timeUnit: 'Minutes',
        deps: [], conditions: [], issues: [],
      },
      [slugify('B')]: {
        resource: '(none)', dist: 'Fixed', mean: 5, timeUnit: 'Minutes',
        deps: [],
        conditions: [{ refTask: 'A', event: 'completed', value: 30, unit: 'Minutes', competing: '' }],
        issues: [],
      },
    };

    renderOverviewForTest();
    const body = document.getElementById('overview-body');
    expect(body.innerHTML).toContain('B');
  });

  it('handles tasks with limitations', () => {
    state.model = {
      tasks: [{ name: 'Print' }],
      flows: [],
    };
    state.taskCfg = {
      [slugify('Print')]: {
        resource: '(none)', dist: 'Fixed', mean: 10, timeUnit: 'Minutes',
        deps: [], conditions: [], issues: [],
        limitation: { kind: 'BatchSize', label: 'Printer', value: 50, unit: 'pages', reason: '' },
      },
    };

    renderOverviewForTest();
    const body = document.getElementById('overview-body');
    expect(body.innerHTML).toContain('constrained');
  });

  it('shows issue count', () => {
    state.model = {
      tasks: [{ name: 'Risky' }],
      flows: [],
    };
    state.taskCfg = {
      [slugify('Risky')]: {
        resource: '(none)', dist: 'Fixed', mean: 10, timeUnit: 'Minutes',
        deps: [], conditions: [],
        issues: [{ description: 'Paper jam', chance: 10 }],
      },
    };

    renderOverviewForTest();
    const body = document.getElementById('overview-body');
    expect(body.innerHTML).toContain('risky');
  });

  it('returns early when the overview shell is incomplete', () => {
    document.body.innerHTML = '<div id="overview-card" class="hidden"></div>';
    state.model = { tasks: [{ name: 'A' }] };
    state.taskCfg = {
      a: { resource: '(none)', dist: 'Fixed', mean: 1, timeUnit: 'Minutes', deps: [], conditions: [], issues: [] },
    };

    expect(() => renderOverview()).not.toThrow();
    expect(document.getElementById('overview-card').classList.contains('hidden')).toBe(true);
  });

  it('renders duration, timing, limitation, and resource fallbacks', () => {
    document.getElementById('gen-throughput').remove();
    state.model = {
      tasks: [
        { name: 'Blink' },
        { name: 'Review' },
        { name: 'Archive' },
        { name: 'Wait' },
      ],
    };
    state.taskCfg = {
      blink: {
        resource: '(none)', dist: 'Fixed', mean: 0.5, timeUnit: 'Seconds',
        deps: [], conditions: [], issues: [], limitation: { kind: 'None' },
      },
      review: {
        resource: 'Analyst', dist: 'Uniform', min: 1, max: 3, mean: 2, timeUnit: 'Hours',
        deps: ['Blink'], conditions: [{ refTask: 'Blink', event: 'started', value: 1, unit: 'Days', competing: 'Archive' }],
        issues: [{ description: 'Check failed' }],
        limitation: { kind: 'ParallelSlots', label: '', value: 'bad', unit: '', reason: '' },
      },
      archive: {
        resource: '', dist: 'Exponential', mean: 2, timeUnit: 'Fortnights',
        deps: ['Review'], conditions: [{ refTask: 'Missing', event: 'completed', value: 5, unit: 'Minutes' }],
        issues: [], limitation: { kind: 'Custom', label: 'Special cap', value: 2, unit: 'jobs' },
        joinMode: 'or', branchDeps: [{ gateway_id: 'gw', branch_id: 'yes' }],
      },
      wait: {
        resource: 'Robot', dist: 'Normal', mean: 2, timeUnit: 'Days',
        deps: ['Archive'], conditions: [], issues: [], ignoreDuration: true,
      },
    };

    renderOverview();

    const body = document.getElementById('overview-body');
    expect(body.textContent).toContain('2 constrained, 1 risky');
    expect(body.textContent).toContain('? units/hr');
    expect(body.textContent).toContain('Analyst, Robot');
    expect(body.innerHTML).toContain('1-3 hours');
    expect(body.innerHTML).toContain('~2 fortnights');
    expect(body.innerHTML).toContain('◆ OR');
    expect(body.innerHTML).toContain('~1.1 days');
  });
});

describe('requestOverviewRender', () => {
  it('does not crash when called multiple times', () => {
    expect(() => {
      requestOverviewRender();
      requestOverviewRender();
    }).not.toThrow();
  });

  it('coalesces queued renders until the animation frame runs', () => {
    const originalRaf = globalThis.requestAnimationFrame;
    const callbacks = [];
    globalThis.requestAnimationFrame = vi.fn(cb => {
      callbacks.push(cb);
      return 7;
    });

    requestOverviewRender();
    requestOverviewRender();

    expect(globalThis.requestAnimationFrame).toHaveBeenCalledTimes(1);
    callbacks[0](performance.now());

    globalThis.requestAnimationFrame = originalRaf;
  });
});

describe('buildFlowLanes (legacy task-only) regression baseline', () => {
  it('pins the lane/step assignment for a 4-task linear-then-fork graph', () => {
    const taskNames = ['Submit', 'Review', 'Approve', 'Reject'];
    const dependencies = new Map([
      ['Submit', []],
      ['Review', ['Submit']],
      ['Approve', ['Review']],
      ['Reject',  ['Review']],
    ]);
    const { lanes, taskPos } = buildFlowLanes(taskNames, dependencies);

    // Pin the exact output. The current algorithm stacks fork-group tasks
    // (same deps) into the SAME lane[step] slot — Approve and Reject share
    // (laneIdx=0, stepIdx=2). If this test fails after the rewrite, the
    // graph-aware version changed task positions for tasks-only inputs.
    expect(taskPos.get('Submit')).toEqual({ laneIdx: 0, stepIdx: 0 });
    expect(taskPos.get('Review')).toEqual({ laneIdx: 0, stepIdx: 1 });
    expect(taskPos.get('Approve')).toEqual({ laneIdx: 0, stepIdx: 2 });
    expect(taskPos.get('Reject')).toEqual({ laneIdx: 0, stepIdx: 2 });

    // Verify they share the same group within the lane structure.
    expect(lanes[0][2]).toEqual(['Approve', 'Reject']);
  });

  it('handles cycles and missing dependency entries without hanging', () => {
    const taskNames = ['A', 'B', 'C'];
    const dependencies = new Map([
      ['A', ['B']],
      ['B', ['A']],
    ]);

    const { lanes, taskPos } = buildFlowLanes(taskNames, dependencies);

    expect(taskPos.has('A')).toBe(true);
    expect(taskPos.has('B')).toBe(true);
    expect(taskPos.has('C')).toBe(true);
    expect(lanes.flat(2)).toContain('C');
  });
});

describe('buildFlowLayout (graph-aware)', () => {
  it('preserves the existing fork-group stacking for tasks-only graphs', () => {
    const graph = {
      nodes: [
        { id: 'StartEvent_1', kind: 'start_event', name: 'Start' },
        { id: 'task_submit',  kind: 'task', name: 'Submit' },
        { id: 'task_review',  kind: 'task', name: 'Review' },
        { id: 'task_approve', kind: 'task', name: 'Approve' },
        { id: 'task_reject',  kind: 'task', name: 'Reject' },
        { id: 'EndEvent_1',   kind: 'end_event', name: 'End' },
      ],
      edges: [
        { source_id: 'StartEvent_1', target_id: 'task_submit' },
        { source_id: 'task_submit',  target_id: 'task_review' },
        { source_id: 'task_review',  target_id: 'task_approve' },
        { source_id: 'task_review',  target_id: 'task_reject' },
        { source_id: 'task_approve', target_id: 'EndEvent_1' },
        { source_id: 'task_reject',  target_id: 'EndEvent_1' },
      ],
    };
    const { lanes, pos } = buildFlowLayout(graph);

    expect(pos.get('task_submit')).toEqual({ laneIdx: 0, stepIdx: 0 });
    expect(pos.get('task_review')).toEqual({ laneIdx: 0, stepIdx: 1 });
    expect(pos.get('task_approve')).toEqual({ laneIdx: 0, stepIdx: 2 });
    expect(pos.get('task_reject')).toEqual({ laneIdx: 0, stepIdx: 2 });

    expect(pos.has('StartEvent_1')).toBe(false);
    expect(pos.has('EndEvent_1')).toBe(false);
  });

  it('places gateways in lanes alongside tasks with gateway kind', () => {
    const graph = {
      nodes: [
        { id: 'StartEvent_1',   kind: 'start_event', name: 'Start' },
        { id: 'task_submit',    kind: 'task', name: 'Submit' },
        { id: 'gw_review',      kind: 'exclusive_gateway', name: 'Contract review' },
        { id: 'task_approve',   kind: 'task', name: 'Approve' },
        { id: 'task_reject',    kind: 'task', name: 'Reject' },
        { id: 'EndEvent_1',     kind: 'end_event', name: 'End' },
      ],
      edges: [
        { source_id: 'StartEvent_1', target_id: 'task_submit' },
        { source_id: 'task_submit',  target_id: 'gw_review' },
        { source_id: 'gw_review',    target_id: 'task_approve', name: 'Approved' },
        { source_id: 'gw_review',    target_id: 'task_reject',  name: 'Rejected' },
        { source_id: 'task_approve', target_id: 'EndEvent_1' },
        { source_id: 'task_reject',  target_id: 'EndEvent_1' },
      ],
    };
    const { lanes, pos } = buildFlowLayout(graph);

    expect(pos.get('task_submit').stepIdx).toBe(0);
    expect(pos.get('gw_review').stepIdx).toBe(1);
    // Approve and Reject are the two user-visible branches of a forking
    // exclusive gateway — each gets its own labeled lane, NOT a stacked
    // parallel group on the gateway's lane. The first branch in topo order
    // (Approve) stays on the gateway's lane at the next step; the other
    // (Reject) peels off to a new lane. Both lanes are distinct from the
    // gateway's lane only when both branches peel off — but since the
    // first-placed branch can extend the gateway's lane, accept either
    // shape and assert what matters: their lanes differ from each other.
    const approvePos = pos.get('task_approve');
    const rejectPos = pos.get('task_reject');
    expect(approvePos.laneIdx).not.toBe(rejectPos.laneIdx);

    // Each branch carries its outgoing-edge label so the UI can render a
    // chip ("↳ Approved" / "↳ Rejected") at the start of the lane.
    const approveItem = lanes[approvePos.laneIdx][approvePos.stepIdx][0];
    const rejectItem = lanes[rejectPos.laneIdx][rejectPos.stepIdx][0];
    expect(approveItem.branchLabel).toBe('Approved');
    expect(rejectItem.branchLabel).toBe('Rejected');

    const submitItem = lanes.flat().flat().find(item => item.id === 'task_submit');
    expect(submitItem.kind).toBe('task');
    expect(submitItem.cardId).toBe('task:submit');

    const gwItem = lanes.flat().flat().find(item => item.id === 'gw_review');
    expect(gwItem.kind).toBe('gateway');
    expect(gwItem.cardId).toBe('gateway:gw_review');
  });

  it('treats unsupported nodes whose name/id contains "gateway" as gateways (defense-in-depth)', () => {
    const graph = {
      nodes: [
        { id: 'task_a', kind: 'task', name: 'A' },
        { id: 'EventBasedGateway_1', kind: 'unsupported', name: 'Decision' },
        { id: 'task_b', kind: 'task', name: 'B' },
      ],
      edges: [
        { source_id: 'task_a', target_id: 'EventBasedGateway_1' },
        { source_id: 'EventBasedGateway_1', target_id: 'task_b' },
      ],
    };
    const { lanes } = buildFlowLayout(graph);
    const gwItem = lanes.flat().flat().find(item => item.id === 'EventBasedGateway_1');
    expect(gwItem).toBeTruthy();
    expect(gwItem.kind).toBe('gateway');
    expect(gwItem.cardId).toBe('gateway:EventBasedGateway_1');
  });

  it('does NOT include unsupported nodes whose name/id is unrelated to gateways', () => {
    const graph = {
      nodes: [
        { id: 'task_a', kind: 'task', name: 'A' },
        { id: 'LaneSet_1', kind: 'unsupported', name: '' },
      ],
      edges: [],
    };
    const { lanes, pos } = buildFlowLayout(graph);
    expect(pos.has('LaneSet_1')).toBe(false);
    expect(lanes.flat().flat().find(i => i.id === 'LaneSet_1')).toBeFalsy();
  });

  it('returns empty layout for an empty graph', () => {
    const { lanes, pos } = buildFlowLayout({ nodes: [], edges: [] });
    expect(lanes).toEqual([]);
    expect(pos.size).toBe(0);
  });

  it('handles missing graph gracefully', () => {
    const { lanes, pos } = buildFlowLayout(null);
    expect(lanes).toEqual([]);
    expect(pos.size).toBe(0);
  });

  it('hides parallel gateways from the lane layout', () => {
    // task_a → parallel-split → {task_b, task_c} → parallel-join → task_d.
    // The two parallel gateways carry no user-editable parameters (no branch
    // probabilities, no max_iterations) so they shouldn't render in the
    // overview flow. Their edges collapse so the flow stays connected.
    const graph = {
      nodes: [
        { id: 'task_a', kind: 'task', name: 'A' },
        { id: 'gw_split', kind: 'parallel_gateway', name: '' },
        { id: 'task_b', kind: 'task', name: 'B' },
        { id: 'task_c', kind: 'task', name: 'C' },
        { id: 'gw_join', kind: 'parallel_gateway', name: '' },
        { id: 'task_d', kind: 'task', name: 'D' },
      ],
      edges: [
        { source_id: 'task_a',   target_id: 'gw_split' },
        { source_id: 'gw_split', target_id: 'task_b' },
        { source_id: 'gw_split', target_id: 'task_c' },
        { source_id: 'task_b',   target_id: 'gw_join' },
        { source_id: 'task_c',   target_id: 'gw_join' },
        { source_id: 'gw_join',  target_id: 'task_d' },
      ],
    };
    const { lanes, pos } = buildFlowLayout(graph);

    // Parallel gateway nodes never get a layout position.
    expect(pos.has('gw_split')).toBe(false);
    expect(pos.has('gw_join')).toBe(false);

    // The four tasks all land in the layout.
    expect(pos.has('task_a')).toBe(true);
    expect(pos.has('task_b')).toBe(true);
    expect(pos.has('task_c')).toBe(true);
    expect(pos.has('task_d')).toBe(true);

    // Collapsed edges keep the flow connected: task_a precedes both b and c,
    // and both b and c precede d. The step indices reflect that connectivity.
    expect(pos.get('task_a').stepIdx).toBe(0);
    expect(pos.get('task_b').stepIdx).toBe(1);
    expect(pos.get('task_c').stepIdx).toBe(1);
    // task_d sits after both b and c — at the next step on b's lane.
    expect(pos.get('task_d').stepIdx).toBe(2);

    // No item in the rendered lanes claims kind === 'gateway' for the
    // parallel ones — they're filtered out.
    const allItems = lanes.flat().flat();
    expect(allItems.find(i => i.id === 'gw_split')).toBeFalsy();
    expect(allItems.find(i => i.id === 'gw_join')).toBeFalsy();
  });

  it('separates exclusive-No branch from parallel Yes-fanout (order.xml scenario)', () => {
    // Real-world BPMN shape from order.xml:
    //   Deliver Goods → Deliver Success? → "No"  → Refund → end_refund
    //                                    → "Yes" → ParallelSplit → IssueReceipt → ParallelJoin → end_success
    //                                                            → CompleteOrder ┘
    //
    // Before via_parallel tagging, the parallel-edge collapse made
    // Refund, IssueReceipt, and CompleteOrder all direct successors of
    // DeliverSuccess with matching deps, so they got stacked into one
    // "PARALLEL" group. Refund (the exclusive-No branch) doesn't belong
    // with the parallel pair. With via_parallel tagging the dep-keys
    // diverge: Refund has via=null, the two parallel tasks share
    // via=ParallelSplit — Refund peels off to its own branch.
    const graph = {
      nodes: [
        { id: 'deliver_goods',   kind: 'task',               name: 'Deliver Goods' },
        { id: 'gw_check',        kind: 'exclusive_gateway',  name: 'Deliver Success?' },
        { id: 'task_refund',     kind: 'task',               name: 'Refund' },
        { id: 'end_refund',      kind: 'end_event',          name: '' },
        { id: 'gw_split',        kind: 'parallel_gateway',   name: '' },
        { id: 'task_receipt',    kind: 'task',               name: 'Issue Receipt' },
        { id: 'task_complete',   kind: 'task',               name: 'Complete Order' },
        { id: 'gw_join',         kind: 'parallel_gateway',   name: '' },
        { id: 'end_success',     kind: 'end_event',          name: '' },
      ],
      edges: [
        { source_id: 'deliver_goods', target_id: 'gw_check' },
        { source_id: 'gw_check',      target_id: 'task_refund',   name: 'No' },
        { source_id: 'task_refund',   target_id: 'end_refund' },
        { source_id: 'gw_check',      target_id: 'gw_split',      name: 'Yes' },
        { source_id: 'gw_split',      target_id: 'task_receipt' },
        { source_id: 'gw_split',      target_id: 'task_complete' },
        { source_id: 'task_receipt',  target_id: 'gw_join' },
        { source_id: 'task_complete', target_id: 'gw_join' },
        { source_id: 'gw_join',       target_id: 'end_success' },
      ],
    };
    const { lanes, pos } = buildFlowLayout(graph);

    // Parallel gateway nodes are hidden from the rendered layout.
    expect(pos.has('gw_split')).toBe(false);
    expect(pos.has('gw_join')).toBe(false);

    // The exclusive gateway IS visible (configurable).
    expect(pos.has('gw_check')).toBe(true);

    // The two parallel tasks share one position (parallel group).
    const receiptPos = pos.get('task_receipt');
    const completePos = pos.get('task_complete');
    expect(receiptPos).toEqual(completePos);

    // Refund is in a DIFFERENT position from the parallel pair.
    const refundPos = pos.get('task_refund');
    expect(refundPos).not.toEqual(receiptPos);

    // Concretely: the parallel pair's lane group has length 2 (both tasks),
    // and that group does NOT contain Refund.
    const parallelGroup = lanes[receiptPos.laneIdx][receiptPos.stepIdx];
    expect(parallelGroup.length).toBe(2);
    const parallelIds = parallelGroup.map(item => item.id).sort();
    expect(parallelIds).toEqual(['task_complete', 'task_receipt']);

    // Refund's group has just Refund (no PARALLEL badge for it).
    const refundGroup = lanes[refundPos.laneIdx][refundPos.stepIdx];
    expect(refundGroup.length).toBe(1);
    expect(refundGroup[0].id).toBe('task_refund');

    // Each branch from the forking exclusive gateway lives on its own lane
    // (not the gateway's lane), and the first item of that lane carries the
    // gateway-edge label as `branchLabel` ("No" for Refund, "Yes" for the
    // parallel pair). This is the visual cue that makes the Yes/No fan-out
    // obvious; without it the first-placed branch silently extends the
    // gateway's lane and the user can't tell which task is the "Yes" path.
    const gwPos = pos.get('gw_check');
    expect(refundPos.laneIdx).not.toBe(gwPos.laneIdx);
    expect(receiptPos.laneIdx).not.toBe(gwPos.laneIdx);
    expect(refundGroup[0].branchLabel).toBe('No');
    // Both parallel siblings live in the same group; the branchLabel is on
    // whichever was placed first (whoever opened the lane). Either ordering
    // is acceptable — what matters is that one of them carries "Yes".
    const labels = parallelGroup.map(i => i.branchLabel).filter(Boolean);
    expect(labels).toContain('Yes');
  });

  it('records branchOrigins for each branch lane pointing at the originating gateway', () => {
    // branchOrigins is what lets renderFlowLanes prepend invisible
    // placeholders that align the branch lane's first real step with the
    // gateway's column — without it, "↳ NO Refund" and "↳ YES ‖ PARALLEL …"
    // start at the far left of the diagram, visually disconnected from the
    // "Deliver Success?" gateway they fork from.
    const graph = {
      nodes: [
        { id: 'deliver_goods', kind: 'task',              name: 'Deliver Goods' },
        { id: 'gw_check',      kind: 'exclusive_gateway', name: 'Deliver Success?' },
        { id: 'task_refund',   kind: 'task',              name: 'Refund' },
        { id: 'gw_split',      kind: 'parallel_gateway',  name: '' },
        { id: 'task_receipt',  kind: 'task',              name: 'Issue Receipt' },
        { id: 'task_complete', kind: 'task',              name: 'Complete Order' },
      ],
      edges: [
        { source_id: 'deliver_goods', target_id: 'gw_check' },
        { source_id: 'gw_check',      target_id: 'task_refund', name: 'No' },
        { source_id: 'gw_check',      target_id: 'gw_split',    name: 'Yes' },
        { source_id: 'gw_split',      target_id: 'task_receipt' },
        { source_id: 'gw_split',      target_id: 'task_complete' },
      ],
    };
    const { pos, branchOrigins } = buildFlowLayout(graph);

    expect(branchOrigins).toBeInstanceOf(Map);
    const gwPos = pos.get('gw_check');
    const refundPos = pos.get('task_refund');
    const receiptPos = pos.get('task_receipt');

    // Each branch lane has a recorded origin pointing at the gateway's
    // (laneIdx, stepIdx). renderFlowLanes uses these to size the invisible
    // prefix correctly.
    expect(branchOrigins.has(refundPos.laneIdx)).toBe(true);
    expect(branchOrigins.get(refundPos.laneIdx)).toEqual({
      gatewayLaneIdx: gwPos.laneIdx,
      gatewayStepIdx: gwPos.stepIdx,
    });
    expect(branchOrigins.has(receiptPos.laneIdx)).toBe(true);
    expect(branchOrigins.get(receiptPos.laneIdx)).toEqual({
      gatewayLaneIdx: gwPos.laneIdx,
      gatewayStepIdx: gwPos.stepIdx,
    });

    // The gateway's own lane is NOT a branch lane — no origin recorded.
    expect(branchOrigins.has(gwPos.laneIdx)).toBe(false);
  });

  it('keeps non-forking gateways (single outgoing) on the same lane without branch labels', () => {
    // A "gateway" with just one outgoing edge is effectively a marker — it
    // doesn't represent a decision and shouldn't trigger branch-label
    // rendering. Regression guard for the `outgoingCount > 1` threshold in
    // buildFlowLayout's gatewayForkSourceIds computation.
    const graph = {
      nodes: [
        { id: 'task_a',   kind: 'task',               name: 'A' },
        { id: 'gw_merge', kind: 'exclusive_gateway',  name: 'Merge' },
        { id: 'task_b',   kind: 'task',               name: 'B' },
      ],
      edges: [
        { source_id: 'task_a',   target_id: 'gw_merge' },
        { source_id: 'gw_merge', target_id: 'task_b', name: 'next' },
      ],
    };
    const { lanes, pos } = buildFlowLayout(graph);

    // The non-forking gateway and its lone successor stay on one lane.
    const gwPos = pos.get('gw_merge');
    const bPos = pos.get('task_b');
    expect(bPos.laneIdx).toBe(gwPos.laneIdx);

    // No branchLabel was stamped — the "next" edge name doesn't surface.
    const bItem = lanes[bPos.laneIdx][bPos.stepIdx][0];
    expect(bItem.branchLabel).toBeUndefined();
  });

  it('renders exclusive gateways but collapses parallel ones in mixed diagrams', () => {
    // task_a → exclusive → parallel-split → {task_b, task_c}.
    // The exclusive gateway remains visible (configurable); the parallel
    // split is invisible (structural).
    const graph = {
      nodes: [
        { id: 'task_a',   kind: 'task', name: 'A' },
        { id: 'gw_check', kind: 'exclusive_gateway', name: 'OK?' },
        { id: 'gw_split', kind: 'parallel_gateway', name: '' },
        { id: 'task_b',   kind: 'task', name: 'B' },
        { id: 'task_c',   kind: 'task', name: 'C' },
      ],
      edges: [
        { source_id: 'task_a',   target_id: 'gw_check' },
        { source_id: 'gw_check', target_id: 'gw_split' },
        { source_id: 'gw_split', target_id: 'task_b' },
        { source_id: 'gw_split', target_id: 'task_c' },
      ],
    };
    const { lanes, pos } = buildFlowLayout(graph);

    // Exclusive present, parallel absent.
    expect(pos.has('gw_check')).toBe(true);
    expect(pos.has('gw_split')).toBe(false);

    // gw_check is the predecessor of both task_b and task_c via the
    // collapsed edges (exclusive → [parallel-skipped] → b/c).
    expect(pos.get('gw_check').stepIdx).toBe(1);
    expect(pos.get('task_b').stepIdx).toBe(2);
    expect(pos.get('task_c').stepIdx).toBe(2);

    const allItems = lanes.flat().flat();
    expect(allItems.find(i => i.id === 'gw_check')?.kind).toBe('gateway');
    expect(allItems.find(i => i.id === 'gw_split')).toBeFalsy();
  });

  it('creates a new lane when same slot is occupied by a task with different deps', () => {
    // Submit and Other are both entries.
    // task_a depends on Submit only.
    // task_b depends on Submit AND Other → wants slot (0,1), but task_a is there
    // with different aggregated deps. Algorithm must fall back to a new lane.
    const graph = {
      nodes: [
        { id: 'submit', kind: 'task', name: 'Submit' },
        { id: 'other',  kind: 'task', name: 'Other' },
        { id: 'task_a', kind: 'task', name: 'A' },
        { id: 'task_b', kind: 'task', name: 'B' },
      ],
      edges: [
        { source_id: 'submit', target_id: 'task_a' },
        { source_id: 'submit', target_id: 'task_b' },
        { source_id: 'other',  target_id: 'task_b' },
      ],
    };
    const { pos } = buildFlowLayout(graph);

    expect(pos.get('submit')).toEqual({ laneIdx: 0, stepIdx: 0 });
    expect(pos.get('task_a')).toEqual({ laneIdx: 0, stepIdx: 1 });
    // task_b cannot stack with task_a (different deps) and cannot extend lane 0
    // through Other because Other is in its own lane → new lane at step 0.
    expect(pos.get('task_b').stepIdx).toBe(0);
    expect(pos.get('task_b').laneIdx).toBeGreaterThan(0);
    // task_b's lane index must differ from both Submit's lane (0) and Other's lane.
    expect(pos.get('task_b').laneIdx).not.toBe(pos.get('other').laneIdx);
  });

  it('handles a cycle (A↔B) by placing the second-visited node via the unplaced-primary fallback', () => {
    // 2-cycle: A → B and B → A. DFS topo will produce [B, A] (visiting A first
    // descends into B, which descends into A — already visiting — and returns).
    // When B is placed first, its primary (A) is unplaced → cycle-guard branch
    // fires, creating a new lane for B at step 0.
    const graph = {
      nodes: [
        { id: 'task_a', kind: 'task', name: 'A' },
        { id: 'task_b', kind: 'task', name: 'B' },
      ],
      edges: [
        { source_id: 'task_a', target_id: 'task_b' },
        { source_id: 'task_b', target_id: 'task_a' },
      ],
    };
    const { pos } = buildFlowLayout(graph);

    // Both nodes must be placed without infinite recursion or crash.
    expect(pos.has('task_a')).toBe(true);
    expect(pos.has('task_b')).toBe(true);
    // The first-visited cycle node (B) should land at step 0 (new lane via guard).
    expect(pos.get('task_b').stepIdx).toBe(0);
  });

  it('uses object-shaped node kinds and raw ids when graph nodes omit names', () => {
    const graph = {
      nodes: [
        { id: 'Task_1', kind: { kind: 'task' } },
        { id: 'Gateway_1', kind: { kind: 'unsupported' }, name: 'Fallback Gateway' },
        { id: 'Task_2', kind: { kind: 'task' }, name: 'Done' },
      ],
      edges: [
        { source_id: 'Task_1', target_id: 'Gateway_1' },
        { source_id: 'Gateway_1', target_id: 'Task_2', name: '' },
      ],
    };

    const { lanes, pos } = buildFlowLayout(graph);
    const taskItem = lanes.flat(2).find(item => item.id === 'Task_1');
    const gatewayItem = lanes.flat(2).find(item => item.id === 'Gateway_1');

    expect(pos.has('Task_1')).toBe(true);
    expect(taskItem.name).toBe('Task_1');
    expect(taskItem.cardId).toBe('task:task_1');
    expect(gatewayItem.kind).toBe('gateway');
    expect(gatewayItem.cardId).toBe('gateway:Gateway_1');
  });
});

describe('scrollToCard', () => {
  beforeEach(() => {
    document.body.innerHTML = `
      <div class="task-card" data-card-id="task:submit"></div>
      <div class="task-card" data-card-id="gateway:gw_review"></div>
    `;
  });

  it('calls scrollIntoView and adds flash-card class to the target', () => {
    const target = document.querySelector('[data-card-id="task:submit"]');
    target.scrollIntoView = vi.fn();
    scrollToCard('task:submit');
    expect(target.scrollIntoView).toHaveBeenCalledWith({ behavior: 'smooth', block: 'center' });
    expect(target.classList.contains('flash-card')).toBe(true);
  });

  it('silently no-ops when card not found', () => {
    expect(() => scrollToCard('task:does-not-exist')).not.toThrow();
  });

  it('finds gateway cards', () => {
    const target = document.querySelector('[data-card-id="gateway:gw_review"]');
    target.scrollIntoView = vi.fn();
    scrollToCard('gateway:gw_review');
    expect(target.scrollIntoView).toHaveBeenCalled();
  });

  it('uses the selector escaping fallback when CSS.escape is unavailable', () => {
    const originalCss = globalThis.CSS;
    globalThis.CSS = undefined;
    document.body.innerHTML = '<div class="task-card" data-card-id="task:a.b"></div>';
    const target = document.querySelector('[data-card-id="task:a.b"]');
    target.scrollIntoView = vi.fn();

    scrollToCard('task:a.b');

    expect(target.scrollIntoView).toHaveBeenCalled();
    globalThis.CSS = originalCss;
  });
});

describe('lane box click → scrollToCard', () => {
  beforeEach(() => {
    document.body.innerHTML = `
      <div id="overview-card" class="hidden">
        <div id="overview-body"></div>
      </div>
      <input id="gen-throughput" value="10" />
      <div class="task-card" data-card-id="gateway:gw_review"></div>
    `;
    state.model = {
      tasks: [{ name: 'Submit' }],
      graph: {
        nodes: [
          { id: 'task_submit', kind: 'task', name: 'Submit' },
          { id: 'gw_review',   kind: 'exclusive_gateway', name: 'Review' },
        ],
        edges: [{ source_id: 'task_submit', target_id: 'gw_review' }],
      },
    };
    state.taskCfg = {
      submit: { displayName: 'Submit', resource: '(none)', dist: 'Fixed', mean: 5,
                conditions: [], issues: [], limitation: { kind: 'None' }, costMean: 0 },
    };
    state.resources = [];
    state.lastParameterSet = { gateways: [] };
  });

  afterEach(() => {
    state.lastParameterSet = null;
  });

  it('clicking a gateway box scrolls to its card', () => {
    renderOverview();
    const card = document.querySelector('.task-card[data-card-id="gateway:gw_review"]');
    card.scrollIntoView = vi.fn();
    document.querySelector('.overview-flow-box[data-card-id="gateway:gw_review"]').click();
    expect(card.scrollIntoView).toHaveBeenCalled();
  });

  it('clicking a task box also scrolls to its card', () => {
    // Add a task detail card to the DOM so scrollToCard can find it.
    // NOTE: don't use Object.assign with `dataset: {...}` — DOMStringMap is read-only.
    // Set className and dataset.cardId individually.
    const taskDetailCard = document.createElement('div');
    taskDetailCard.className = 'task-card';
    taskDetailCard.dataset.cardId = 'task:submit';
    document.body.appendChild(taskDetailCard);

    renderOverview();
    const card = document.querySelector('.task-card[data-card-id="task:submit"]');
    card.scrollIntoView = vi.fn();
    document.querySelector('.flow-task-box[data-card-id="task:submit"]').click();
    expect(card.scrollIntoView).toHaveBeenCalled();
  });
});

describe('renderOverview with gateways', () => {
  beforeEach(() => {
    document.body.innerHTML = `
      <div id="overview-card" class="hidden">
        <div id="overview-body"></div>
      </div>
      <input id="gen-throughput" value="10" />
    `;
    state.model = {
      tasks: [{ name: 'Submit' }, { name: 'Approve' }],
      graph: {
        nodes: [
          { id: 'task_submit',  kind: 'task',                name: 'Submit' },
          { id: 'gw_review',    kind: 'exclusive_gateway',   name: 'Contract review' },
          { id: 'task_approve', kind: 'task',                name: 'Approve' },
        ],
        edges: [
          { source_id: 'task_submit', target_id: 'gw_review' },
          { source_id: 'gw_review',   target_id: 'task_approve' },
        ],
      },
    };
    state.taskCfg = {
      submit:  { displayName: 'Submit',  resource: '(none)', dist: 'Fixed', mean: 5,
                 conditions: [], issues: [], limitation: { kind: 'None' }, costMean: 0 },
      approve: { displayName: 'Approve', resource: '(none)', dist: 'Fixed', mean: 5,
                 conditions: [], issues: [], limitation: { kind: 'None' }, costMean: 0 },
    };
    state.resources = [];
    state.lastParameterSet = {
      gateways: [{ gateway_id: 'gw_review', name: 'Contract review', kind: 'exclusive', branches: [] }],
    };
  });

  afterEach(() => {
    state.lastParameterSet = null;
  });

  it('renders a gateway box with the gateway:<id> data-card-id', () => {
    renderOverview();
    const body = document.getElementById('overview-body');
    const gwBox = body.querySelector('[data-card-id="gateway:gw_review"]');
    expect(gwBox).toBeTruthy();
    expect(gwBox.classList.contains('gateway-box')).toBe(true);
    expect(gwBox.textContent).toContain('Contract review');
  });

  it('renders task boxes with task:<slug> data-card-id (matching card identity)', () => {
    renderOverview();
    const body = document.getElementById('overview-body');
    const taskBox = body.querySelector('[data-card-id="task:submit"]');
    expect(taskBox).toBeTruthy();
  });

  it('renders branch labels, ghost prefixes, and parallel badges for forked graph lanes', () => {
    state.model = {
      tasks: [{ name: 'Start' }, { name: 'No Path' }, { name: 'Yes One' }, { name: 'Yes Two' }],
      graph: {
        nodes: [
          { id: 'task_start', kind: 'task', name: 'Start' },
          { id: 'gw_check', kind: 'exclusive_gateway', name: 'Check' },
          { id: 'task_no', kind: 'task', name: 'No Path' },
          { id: 'pg_split', kind: 'parallel_gateway', name: '' },
          { id: 'task_yes_1', kind: 'task', name: 'Yes One' },
          { id: 'task_yes_2', kind: 'task', name: 'Yes Two' },
        ],
        edges: [
          { source_id: 'task_start', target_id: 'gw_check' },
          { source_id: 'gw_check', target_id: 'task_no', name: 'No' },
          { source_id: 'gw_check', target_id: 'pg_split', name: 'Yes' },
          { source_id: 'pg_split', target_id: 'task_yes_1' },
          { source_id: 'pg_split', target_id: 'task_yes_2' },
        ],
      },
    };
    state.taskCfg = {
      start: { resource: '(none)', dist: 'Fixed', mean: 1, timeUnit: 'Minutes', deps: [], conditions: [], issues: [], limitation: { kind: 'None' } },
      no_path: { resource: '(none)', dist: 'Fixed', mean: 1, timeUnit: 'Minutes', deps: [], conditions: [], issues: [], limitation: { kind: 'None' } },
      yes_one: { resource: '(none)', dist: 'Fixed', mean: 1, timeUnit: 'Minutes', deps: [], conditions: [], issues: [], limitation: { kind: 'None' } },
      yes_two: { resource: '(none)', dist: 'Fixed', mean: 1, timeUnit: 'Minutes', deps: [], conditions: [], issues: [], limitation: { kind: 'None' } },
    };

    renderOverview();

    const body = document.getElementById('overview-body');
    expect(body.querySelectorAll('.flow-branch-label').length).toBeGreaterThanOrEqual(2);
    expect(body.textContent).toContain('No');
    expect(body.textContent).toContain('Yes');
    expect(body.querySelector('.flow-parallel-badge')).toBeTruthy();
    expect(body.querySelector('.flow-indent-ghost')).toBeTruthy();
  });
});
