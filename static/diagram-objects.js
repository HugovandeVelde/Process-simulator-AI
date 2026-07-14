import { state } from './state.js?v=token-usage-1';
import { renderTaskCardElement, buildTaskPredecessors } from './tasks.js?v=token-usage-1';
import { renderGatewayCardElement, attachGatewayHandlers } from './gateways.js?v=token-usage-1';
import { buildFlowLayout } from './overview.js?v=token-usage-1';
import { slugify } from './utils.js?v=token-usage-1';

export function renderDiagramObjects() {
  const container = document.getElementById('process-objects-section');
  if (!container) return;

  container.innerHTML = '';

  // Compute predecessors ONCE for this render pass — task-card render needs them.
  const predecessors = buildTaskPredecessors();

  for (const item of computeOrderedItems()) {
    const el = item.kind === 'task'
      ? renderTaskCardElement(item.slug, predecessors)
      : renderGatewayCardElement(item.gw, item.idx);
    if (el) container.appendChild(el);
  }

  attachGatewayHandlers();
}

// Map each graph task node id → matching state.taskCfg slug. Extracted from
// computeOrderedItems to keep its cognitive complexity within the Sonar budget.
function buildTaskSlugByGraphId(graph, taskSlugs) {
  const map = new Map();
  for (const node of (graph?.nodes || [])) {
    const kindStr = typeof node.kind === 'string' ? node.kind : node.kind?.kind;
    if (kindStr !== 'task') continue;
    const slug = slugify(node.name || node.id);
    if (taskSlugs.has(slug)) map.set(node.id, slug);
  }
  return map;
}

// Append items with no graph slot, mutating `ordered`: tasks in source-array
// declaration order, then any remaining taskCfg slugs, then ungraphed gateways.
// Extracted from computeOrderedItems for cognitive-complexity reasons.
function appendUngraphedItems(ordered, ctx) {
  const { taskNamesInSourceOrder, taskSlugs, placedTasks, gateways, placedGateways } = ctx;
  const orphansInSourceOrder = taskNamesInSourceOrder.filter(
    slug => taskSlugs.has(slug) && !placedTasks.has(slug)
  );
  for (const slug of orphansInSourceOrder) {
    ordered.push({ kind: 'task', slug });
  }
  for (const slug of taskSlugs) {
    if (!placedTasks.has(slug) && !orphansInSourceOrder.includes(slug)) {
      ordered.push({ kind: 'task', slug });
    }
  }
  gateways.forEach((gw, idx) => {
    if (!placedGateways.has(gw.gateway_id)) ordered.push({ kind: 'gateway', gw, idx });
  });
}

function computeOrderedItems() {
  const graph = state.model?.graph;       // topology source — NOT lastParameterSet
  const taskSlugs = new Set(Object.keys(state.taskCfg || {}));
  // Parallel split/join gateways carry no user-editable parameters
  // (no branch probabilities, no max_iterations); the simulator handles
  // their fan-out/synchronisation structurally from model.graph. Filter
  // them out of the rendered list so the parameter form only shows
  // entries the user can actually configure (tasks + exclusive gateways).
  const gateways = (state.lastParameterSet?.gateways || []).filter(
    gw => gw.kind !== 'parallel'
  );
  const gwByGraphId = new Map(gateways.map(gw => [gw.gateway_id, gw]));
  const gwIndexByGraphId = new Map(gateways.map((gw, i) => [gw.gateway_id, i]));
  const layout = buildFlowLayout(graph);

  // Map each graph task node to the matching state.taskCfg slug.
  const taskSlugByGraphId = buildTaskSlugByGraphId(graph, taskSlugs);

  // Two-pass layout:
  //   pass 1 — walk topoOrder to fix gateway positions (gateways have no
  //            natural source-array slot, so we keep their topological
  //            position relative to the surrounding tasks);
  //   pass 2 — fill the task slots in `state.model.tasks` declaration
  //            order. Pure topo placement misorders loop-body tasks whose
  //            real predecessor is a non-renderable intermediate event
  //            (e.g. pizza's Calm Customer, whose Catch_WhereIsMyPizza
  //            predecessor is filtered out → Calm appears as a fake
  //            root and DFS visits it second). Source-declaration order
  //            matches what the BPMN author wrote top-to-bottom and is
  //            stable across re-renders.
  const slots = [];
  const placedTasks = new Set();
  const placedGateways = new Set();
  for (const id of layout.topoOrder || []) {
    if (taskSlugByGraphId.has(id)) {
      slots.push({ kind: 'task' });
      placedTasks.add(taskSlugByGraphId.get(id));
    } else if (gwByGraphId.has(id)) {
      const gw = gwByGraphId.get(id);
      slots.push({ kind: 'gateway', gw, idx: gwIndexByGraphId.get(id) });
      placedGateways.add(gw.gateway_id);
    }
  }

  const taskNamesInSourceOrder = (state.model?.tasks || []).map(t => slugify(t.name));
  const taskSlotFill = taskNamesInSourceOrder.filter(slug => placedTasks.has(slug));

  const ordered = [];
  let taskCursor = 0;
  for (const slot of slots) {
    if (slot.kind === 'task') {
      ordered.push({ kind: 'task', slug: taskSlotFill[taskCursor++] });
    } else {
      ordered.push(slot);
    }
  }

  // Append tasks/gateways not represented in the graph (defensive).
  appendUngraphedItems(ordered, {
    taskNamesInSourceOrder, taskSlugs, placedTasks, gateways, placedGateways,
  });

  return ordered;
}
