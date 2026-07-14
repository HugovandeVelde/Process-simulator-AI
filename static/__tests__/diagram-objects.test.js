import { describe, it, expect, beforeEach } from 'vitest';
import { state } from '../state.js';
import { renderDiagramObjects } from '../diagram-objects.js';

describe('renderDiagramObjects', () => {
  beforeEach(() => {
    document.body.innerHTML = '<div id="process-objects-section"></div>';
    state.model = {
      tasks: [
        { name: 'Submit',  element_type: 'task' },
        { name: 'Approve', element_type: 'task' },
      ],
      graph: {
        nodes: [
          { id: 'task_submit',  kind: 'task', name: 'Submit' },
          { id: 'gw_review',    kind: 'exclusive_gateway', name: 'Review' },
          { id: 'task_approve', kind: 'task', name: 'Approve' },
        ],
        edges: [
          { source_id: 'task_submit', target_id: 'gw_review' },
          { source_id: 'gw_review',   target_id: 'task_approve' },
        ],
      },
    };
    // Empty cfg objects — renderTaskCardElement normalizes them in-place.
    state.taskCfg = { submit: {}, approve: {} };
    state.resources = [];
    state.lastParameterSet = {
      gateways: [{ gateway_id: 'gw_review', gateway_name: 'Review', kind: 'exclusive', branches: [], max_iterations: 10 }],
    };
  });

  it('renders task and gateway cards in flow-position order', () => {
    renderDiagramObjects();
    const cards = [...document.querySelectorAll('#process-objects-section .task-card')];
    expect(cards.map(c => c.dataset.cardId)).toEqual([
      'task:submit',
      'gateway:gw_review',
      'task:approve',
    ]);
  });

  it('renders only tasks when there is no graph', () => {
    state.model.graph = null;
    state.lastParameterSet = { gateways: [] };
    renderDiagramObjects();
    const cards = [...document.querySelectorAll('#process-objects-section .task-card')];
    expect(cards.length).toBe(2);
    expect(cards.every(c => c.dataset.cardId.startsWith('task:'))).toBe(true);
  });

  it('appends tasks not in the graph at the end', () => {
    // Orphan task: in state.model.tasks AND state.taskCfg, but NOT in graph.
    state.model.tasks.push({ name: 'Orphan', element_type: 'task' });
    state.taskCfg.orphan = {};
    renderDiagramObjects();
    const cards = [...document.querySelectorAll('#process-objects-section .task-card')];
    expect(cards[cards.length - 1].dataset.cardId).toBe('task:orphan');
  });

  it('clears existing children on re-render (no duplicates)', () => {
    renderDiagramObjects();
    renderDiagramObjects();
    const cards = [...document.querySelectorAll('#process-objects-section .task-card')];
    expect(cards.length).toBe(3);
  });

  it('no-ops when section element is missing', () => {
    document.body.innerHTML = '';
    expect(() => renderDiagramObjects()).not.toThrow();
  });

  it('attaches gateway change-handlers so probability inputs are interactive', () => {
    state.lastParameterSet = {
      gateways: [{
        gateway_id: 'gw_review',
        gateway_name: 'Review',
        kind: 'exclusive',
        branches: [
          { branch_id: 'flow_yes', probability: 0.5 },
          { branch_id: 'flow_no',  probability: 0.5 },
        ],
        max_iterations: 10,
      }],
    };
    renderDiagramObjects();
    // Find the .gw-prob input for the first branch.
    const probInput = document.querySelector('.task-card[data-gateway-id="gw_review"] .gw-prob');
    expect(probInput).toBeTruthy();
    // Simulate a user typing 70 (percent) and dispatching change.
    probInput.value = '70';
    probInput.dispatchEvent(new Event('change', { bubbles: true }));
    // The handler should redistribute: probability 0.7 for the first branch,
    // 0.3 for the second (since they were equal before).
    const branches = state.lastParameterSet.gateways[0].branches;
    expect(branches[0].probability + branches[1].probability).toBeCloseTo(1.0, 2);
    // First branch should be close to 0.7
    expect(branches[0].probability).toBeCloseTo(0.7, 1);
  });

  it('orders cards topologically (predecessors before successors) even for collision-fallback graphs', () => {
    // Submit and Other are entries; TaskA depends on Submit; TaskB depends on
    // BOTH Submit and Other. The "different-deps collision" path puts TaskB at
    // (lane=2, step=0), which would sort BEFORE TaskA at (lane=0, step=1) under
    // the old (stepIdx, laneIdx) ordering. Topological order MUST place both
    // TaskA and TaskB after Submit and Other.
    state.model = {
      tasks: [
        { name: 'Submit',  element_type: 'task' },
        { name: 'Other',   element_type: 'task' },
        { name: 'Task A',  element_type: 'task' },
        { name: 'Task B',  element_type: 'task' },
      ],
      graph: {
        nodes: [
          { id: 'task_submit', kind: 'task', name: 'Submit' },
          { id: 'task_other',  kind: 'task', name: 'Other' },
          { id: 'task_a',      kind: 'task', name: 'Task A' },
          { id: 'task_b',      kind: 'task', name: 'Task B' },
        ],
        edges: [
          { source_id: 'task_submit', target_id: 'task_a' },
          { source_id: 'task_submit', target_id: 'task_b' },
          { source_id: 'task_other',  target_id: 'task_b' },
        ],
      },
    };
    state.taskCfg = { submit: {}, other: {}, task_a: {}, task_b: {} };
    state.resources = [];
    state.lastParameterSet = { gateways: [] };

    renderDiagramObjects();
    const cardIds = [...document.querySelectorAll('#process-objects-section .task-card')]
      .map(c => c.dataset.cardId);

    // Submit and Other must appear before Task A and Task B (topological constraint).
    const submitIdx = cardIds.indexOf('task:submit');
    const otherIdx  = cardIds.indexOf('task:other');
    const aIdx      = cardIds.indexOf('task:task_a');
    const bIdx      = cardIds.indexOf('task:task_b');

    expect(submitIdx).toBeGreaterThanOrEqual(0);
    expect(otherIdx).toBeGreaterThanOrEqual(0);
    expect(aIdx).toBeGreaterThanOrEqual(0);
    expect(bIdx).toBeGreaterThanOrEqual(0);

    expect(aIdx).toBeGreaterThan(submitIdx);
    expect(bIdx).toBeGreaterThan(submitIdx);
    expect(bIdx).toBeGreaterThan(otherIdx);
  });

  it('hides parallel split/join gateways from the parameter form', () => {
    // Real BPMN diagrams (e.g. order.xml's My Shop pool) include parallel
    // splits and joins. They carry no user-editable parameters — the
    // simulator handles fan-out/synchronisation structurally from
    // model.graph. Hiding them keeps the parameter form focused on
    // configurable entries (tasks + exclusive gateways).
    state.model = {
      tasks: [
        { name: 'Submit', element_type: 'task' },
        { name: 'A',      element_type: 'task' },
        { name: 'B',      element_type: 'task' },
        { name: 'Merge',  element_type: 'task' },
      ],
      graph: {
        nodes: [
          { id: 'task_submit', kind: 'task', name: 'Submit' },
          { id: 'gw_split',    kind: 'parallel_gateway', name: '' },
          { id: 'task_a',      kind: 'task', name: 'A' },
          { id: 'task_b',      kind: 'task', name: 'B' },
          { id: 'gw_join',     kind: 'parallel_gateway', name: '' },
          { id: 'task_merge',  kind: 'task', name: 'Merge' },
        ],
        edges: [
          { source_id: 'task_submit', target_id: 'gw_split' },
          { source_id: 'gw_split',    target_id: 'task_a' },
          { source_id: 'gw_split',    target_id: 'task_b' },
          { source_id: 'task_a',      target_id: 'gw_join' },
          { source_id: 'task_b',      target_id: 'gw_join' },
          { source_id: 'gw_join',     target_id: 'task_merge' },
        ],
      },
    };
    state.taskCfg = { submit: {}, a: {}, b: {}, merge: {} };
    state.resources = [];
    state.lastParameterSet = {
      gateways: [
        { gateway_id: 'gw_split', gateway_name: '', kind: 'parallel', branches: [], max_iterations: null },
        { gateway_id: 'gw_join',  gateway_name: '', kind: 'parallel', branches: [], max_iterations: null },
      ],
    };

    renderDiagramObjects();
    const cardIds = [...document.querySelectorAll('#process-objects-section .task-card')]
      .map(c => c.dataset.cardId);

    // The 4 tasks render; the 2 parallel gateways do not.
    expect(cardIds).toEqual(['task:submit', 'task:a', 'task:b', 'task:merge']);
    expect(cardIds.some(id => id.startsWith('gateway:'))).toBe(false);
  });

  it('orders tasks by source-declaration order even when a loop body has only a non-renderable intermediate event as its true predecessor', () => {
    // Pizza-shaped regression: Calm's real predecessor is an intermediate
    // catch event (`event_wimp`). Renderable-subgraph filtering drops the
    // edge `Ask → event_wimp` and `event_wimp → Calm`, leaving Calm as a
    // fake root in the renderable view. DFS, seeded by node iteration
    // order, visits Ask second and recurses through the surviving loop
    // edge `Calm → Ask`, pushing Calm into topoOrder right after Order.
    // Pre-fix, that put badge 1 (Order) adjacent to badge 8 (Calm) in
    // the rendered card list. Source-declaration order sidesteps the DFS
    // ambiguity entirely.
    state.model = {
      tasks: [
        { name: 'Order',   element_type: 'task' },
        { name: 'Ask',     element_type: 'task' },
        { name: 'Pay',     element_type: 'task' },
        { name: 'Eat',     element_type: 'task' },
        { name: 'Bake',    element_type: 'task' },
        { name: 'Deliver', element_type: 'task' },
        { name: 'Receive', element_type: 'task' },
        { name: 'Calm',    element_type: 'task' },
      ],
      graph: {
        nodes: [
          { id: 'task_order',   kind: 'task', name: 'Order' },
          { id: 'task_ask',     kind: 'task', name: 'Ask' },
          { id: 'task_pay',     kind: 'task', name: 'Pay' },
          { id: 'task_eat',     kind: 'task', name: 'Eat' },
          { id: 'task_bake',    kind: 'task', name: 'Bake' },
          { id: 'task_deliver', kind: 'task', name: 'Deliver' },
          { id: 'task_receive', kind: 'task', name: 'Receive' },
          { id: 'task_calm',    kind: 'task', name: 'Calm' },
          { id: 'event_wimp',   kind: 'intermediate_catch_event', name: 'WIMP' },
        ],
        edges: [
          { source_id: 'task_order',   target_id: 'task_bake' },
          { source_id: 'task_bake',    target_id: 'task_deliver' },
          { source_id: 'task_deliver', target_id: 'task_pay' },
          { source_id: 'task_pay',     target_id: 'task_receive' },
          { source_id: 'task_pay',     target_id: 'task_eat' },
          { source_id: 'task_ask',     target_id: 'event_wimp' },
          { source_id: 'event_wimp',   target_id: 'task_calm' },
          { source_id: 'task_calm',    target_id: 'task_ask' },
        ],
      },
    };
    state.taskCfg = {
      order: {}, ask: {}, pay: {}, eat: {}, bake: {},
      deliver: {}, receive: {}, calm: {},
    };
    state.resources = [];
    state.lastParameterSet = { gateways: [] };

    renderDiagramObjects();
    const cardIds = [...document.querySelectorAll('#process-objects-section .task-card')]
      .map(c => c.dataset.cardId);

    expect(cardIds).toEqual([
      'task:order', 'task:ask', 'task:pay', 'task:eat',
      'task:bake', 'task:deliver', 'task:receive', 'task:calm',
    ]);
  });

  it('keeps exclusive gateways visible when shown alongside parallel ones', () => {
    // Mixed kinds: exclusive must still render, parallel must not.
    state.model = {
      tasks: [
        { name: 'Submit', element_type: 'task' },
        { name: 'A',      element_type: 'task' },
      ],
      graph: {
        nodes: [
          { id: 'task_submit', kind: 'task', name: 'Submit' },
          { id: 'gw_check',    kind: 'exclusive_gateway', name: 'OK?' },
          { id: 'gw_split',    kind: 'parallel_gateway', name: '' },
          { id: 'task_a',      kind: 'task', name: 'A' },
        ],
        edges: [
          { source_id: 'task_submit', target_id: 'gw_check' },
          { source_id: 'gw_check',    target_id: 'gw_split' },
          { source_id: 'gw_split',    target_id: 'task_a' },
        ],
      },
    };
    state.taskCfg = { submit: {}, a: {} };
    state.resources = [];
    state.lastParameterSet = {
      gateways: [
        { gateway_id: 'gw_check', gateway_name: 'OK?', kind: 'exclusive', branches: [], max_iterations: 10 },
        { gateway_id: 'gw_split', gateway_name: '',    kind: 'parallel',  branches: [], max_iterations: null },
      ],
    };

    renderDiagramObjects();
    const cardIds = [...document.querySelectorAll('#process-objects-section .task-card')]
      .map(c => c.dataset.cardId);

    expect(cardIds).toContain('gateway:gw_check');
    expect(cardIds).not.toContain('gateway:gw_split');
  });
});
