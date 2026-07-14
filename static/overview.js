import { state, markStateDirty } from './state.js?v=token-usage-1';
import { esc, slugify, cardIdFor, flashCard } from './utils.js?v=token-usage-1';

let renderQueued = false;

// ─────────────────────────────────────────────────────
// Duration helpers
// ─────────────────────────────────────────────────────
const UNIT_TO_MINUTES = { seconds: 1 / 60, minutes: 1, hours: 60, days: 1440 };

function meanDurationMinutes(cfg) {
  if (!cfg) return 0;
  const unit = (cfg.timeUnit || 'minutes').toLowerCase();
  const factor = UNIT_TO_MINUTES[unit] ?? 1;
  const mean = Number(cfg.mean) || 0;
  return mean * factor;
}

function taskDurationSummary(cfg) {
  const unit = String(cfg?.timeUnit || 'Minutes').toLowerCase();
  switch (cfg?.dist) {
    case 'Fixed':
      return `${cfg.mean} ${unit}`;
    case 'Normal':
      return `~${cfg.mean} ${unit}`;
    case 'Uniform':
      return `${cfg.min}-${cfg.max} ${unit}`;
    case 'Exponential':
      return `~${cfg.mean} ${unit}`;
    default:
      return `~${cfg?.mean ?? 0} ${unit}`;
  }
}

function conditionDelayMinutes(condition) {
  const unit = String(condition?.unit || 'Minutes').toLowerCase();
  const factor = UNIT_TO_MINUTES[unit] ?? 1;
  return Math.max(0, Number(condition?.value) || 0) * factor;
}

// ─────────────────────────────────────────────────────
// Flow graph helpers
// ─────────────────────────────────────────────────────
function buildTaskFlowMaps() {
  const taskNames = (state.model?.tasks || []).map(task => task.name);
  const known = new Set(taskNames);
  const dependencies = new Map();
  const dependents = new Map(taskNames.map(name => [name, []]));

  for (const task of state.model?.tasks || []) {
    const cfg = state.taskCfg[slugify(task.name)];
    const deps = (cfg?.deps || []).filter(dep => dep !== task.name && known.has(dep));
    dependencies.set(task.name, deps);
    for (const dep of deps) dependents.get(dep)?.push(task.name);
  }

  return { taskNames, dependencies, dependents };
}

function buildPreviewSchedule(taskNames, dependencies) {
  const known = new Set(taskNames);
  const prerequisites = new Map(taskNames.map(name => {
    const cfg = state.taskCfg[slugify(name)];
    const refs = (cfg?.conditions || [])
      .map(condition => condition?.refTask)
      .filter(refTask => refTask && refTask !== name && known.has(refTask));
    const all = [...(dependencies.get(name) || [])];
    for (const refTask of refs) {
      if (!all.includes(refTask)) all.push(refTask);
    }
    return [name, new Set(all)];
  }));

  const unscheduled = new Set(taskNames);
  const order = [];
  while (unscheduled.size > 0) {
    let ready = taskNames.filter(name => {
      if (!unscheduled.has(name)) return false;
      return [...(prerequisites.get(name) || [])].every(refTask => !unscheduled.has(refTask));
    });
    if (ready.length === 0) {
      const fallback = taskNames.find(name => unscheduled.has(name));
      if (!fallback) break;
      ready = [fallback];
    }
    for (const name of ready) {
      unscheduled.delete(name);
      order.push(name);
    }
  }

  const startTimes = new Map();
  const finishTimes = new Map();
  const preview = new Map();

  for (const name of order) {
    const cfg = state.taskCfg[slugify(name)];
    const deps = dependencies.get(name) || [];
    const dependencyStart = deps.reduce(
      (max, dep) => Math.max(max, finishTimes.get(dep) ?? 0),
      0,
    );

    const conditionStart = (cfg?.conditions || []).reduce((max, condition) => {
      const refTask = condition?.refTask;
      if (!refTask || !known.has(refTask)) return max;
      const event = condition?.event === 'started' ? 'started' : 'completed';
      const referenceTime = event === 'started'
        ? startTimes.get(refTask) ?? 0
        : finishTimes.get(refTask) ?? 0;
      return Math.max(max, referenceTime + conditionDelayMinutes(condition));
    }, 0);

    const start = Math.max(dependencyStart, conditionStart);
    const duration = cfg?.ignoreDuration ? 0 : meanDurationMinutes(cfg);
    const finish = start + duration;

    startTimes.set(name, start);
    finishTimes.set(name, finish);
    preview.set(name, {
      start,
      finish,
      duration,
      hasConditions: (cfg?.conditions || []).length > 0,
      hasCompetingCondition: (cfg?.conditions || []).some(condition => condition?.competing),
    });
  }

  return preview;
}

// ─────────────────────────────────────────────────────
// Lane-based flow layout
// ─────────────────────────────────────────────────────

// Topological sort — returns task names in ancestor-first order.
function topoSort(taskNames, dependencies) {
  const visited = new Set();
  const result = [];
  function visit(name) {
    if (visited.has(name)) return;
    visited.add(name);
    for (const dep of dependencies.get(name) || []) visit(dep);
    result.push(name);
  }
  for (const name of taskNames) visit(name);
  return result;
}

// Assigns each task to a (laneIdx, stepIdx) slot.
// lanes[laneIdx][stepIdx] = [taskName, ...]
// Tasks are "truly parallel" (fork group) when they share the same predecessor set
// and land at the same (laneIdx, stepIdx).
export function buildFlowLanes(taskNames, dependencies) {
  const topoOrder = topoSort(taskNames, dependencies);
  const lanes = [];            // lanes[laneIdx][stepIdx] = [taskName, ...]
  const taskPos = new Map();   // taskName → { laneIdx, stepIdx }

  for (const name of topoOrder) {
    const deps = dependencies.get(name) || [];

    if (deps.length === 0) {
      // Entry task: new lane
      const laneIdx = lanes.length;
      lanes.push([[name]]);
      taskPos.set(name, { laneIdx, stepIdx: 0 });
      continue;
    }

    // Find the primary predecessor's position
    const primaryDep = deps[0];
    const primary = taskPos.get(primaryDep);
    if (!primary) {
      // Predecessor not yet placed (cycle guard) — start new lane
      const laneIdx = lanes.length;
      lanes.push([[name]]);
      taskPos.set(name, { laneIdx, stepIdx: 0 });
      continue;
    }

    const { laneIdx, stepIdx } = primary;
    const nextStep = stepIdx + 1;
    const lane = lanes[laneIdx];

    if (lane.length > nextStep) {
      // Something already at nextStep — check if it's a fork group with identical deps
      const existingFirst = lane[nextStep][0];
      const strCmp = (a, b) => {
        if (a < b) { return -1; }
        if (a > b) { return 1; }
        return 0;
      };
      const existingDeps = [...(dependencies.get(existingFirst) || [])].sort(strCmp).join('\0');
      const myDeps       = [...deps].sort(strCmp).join('\0');
      if (existingDeps === myDeps) {
        // Same fork group — stack here
        lane[nextStep].push(name);
        taskPos.set(name, { laneIdx, stepIdx: nextStep });
      } else {
        // Different deps at this slot — new lane
        const newLane = lanes.length;
        lanes.push([[name]]);
        taskPos.set(name, { laneIdx: newLane, stepIdx: 0 });
      }
    } else {
      // Slot is free — extend this lane
      lane.push([name]);
      taskPos.set(name, { laneIdx, stepIdx: nextStep });
    }
  }

  return { lanes, taskPos };
}

// ─────────────────────────────────────────────────────
// Card scroll + flash
// ─────────────────────────────────────────────────────
export function scrollToCard(cardId) {
  const escaped = (typeof CSS !== 'undefined' && CSS.escape)
    ? CSS.escape(cardId)
    : cardId.replaceAll(/[^\w-]/g, c => '\\' + c);
  const el = document.querySelector(`.task-card[data-card-id="${escaped}"]`);
  if (!el) return;
  el.scrollIntoView({ behavior: 'smooth', block: 'center' });
  flashCard(el);
}

// ─────────────────────────────────────────────────────
// Graph-aware lane layout
// ─────────────────────────────────────────────────────
const LANE_RENDERABLE_TASK_KINDS = new Set(['task']);
// Parallel gateways are intentionally NOT in this set. They carry no user-
// editable parameters and clutter the live overview as empty boxes; we
// collapse them out of the rendered flow by re-routing their edges (see
// collapseParallelGatewayEdges below). Exclusive gateways stay because
// the user configures their branch probabilities.
const LANE_RENDERABLE_GATEWAY_KINDS = new Set(['exclusive_gateway']);

function nodeKindStr(node) {
  return typeof node.kind === 'string' ? node.kind : node.kind?.kind;
}

function looksLikeGatewayNode(node) {
  // Mirrors the defensive logic in gateways.js synthesizeDefaultGatewaysFromGraph
  // (line 169): treat unsupported nodes as gateways ONLY when name/id matches.
  const kindStr = nodeKindStr(node);
  if (LANE_RENDERABLE_GATEWAY_KINDS.has(kindStr)) return true;
  if (kindStr === 'unsupported') {
    return /gateway/i.test(node.name || '') || /gateway/i.test(node.id || '');
  }
  return false;
}

function isParallelGatewayNode(node) {
  return nodeKindStr(node) === 'parallel_gateway';
}

function isRenderableLaneNode(node) {
  const kindStr = nodeKindStr(node);
  return LANE_RENDERABLE_TASK_KINDS.has(kindStr) || looksLikeGatewayNode(node);
}

/**
 * Re-route edges that touch parallel-gateway nodes so the lane layout can
 * treat them as invisible connectors.
 *
 * `A → parallel-split → {B, C, D}` becomes synthetic edges `A → B`, `A → C`,
 * `A → D`. `{B, C} → parallel-join → D` becomes `B → D` and `C → D`. Chains
 * of parallel gateways are collapsed transitively. Non-parallel edges pass
 * through unchanged.
 *
 * Returns `[{ source_id, target_id }, ...]` — the shape buildFlowLayout's
 * dep-builder consumes (no id/name/condition fields needed for layout).
 */
function collapseParallelGatewayEdges(graph) {
  const nodeById = new Map(graph.nodes.map(n => [n.id, n]));
  const outgoingByNode = new Map();
  for (const e of (graph.edges || [])) {
    if (!outgoingByNode.has(e.source_id)) outgoingByNode.set(e.source_id, []);
    outgoingByNode.get(e.source_id).push(e.target_id);
  }

  // Walk forward from `startId`, descending through chains of parallel
  // gateways, returning every non-parallel downstream node ID reachable.
  // `visited` prevents infinite recursion on malformed cyclic graphs.
  function reachableNonParallel(startId, visited) {
    if (visited.has(startId)) return [];
    visited.add(startId);
    const out = [];
    for (const targetId of outgoingByNode.get(startId) || []) {
      const target = nodeById.get(targetId);
      if (target && isParallelGatewayNode(target)) {
        out.push(...reachableNonParallel(targetId, visited));
      } else {
        out.push(targetId);
      }
    }
    return out;
  }

  const collapsed = [];
  for (const e of (graph.edges || [])) {
    const sourceNode = nodeById.get(e.source_id);
    const targetNode = nodeById.get(e.target_id);
    // Edges *originating* from a parallel gateway are emitted when we
    // process the edge that goes *into* the gateway (we re-route them to
    // the non-parallel downstream nodes). Skip here to avoid duplicates.
    if (sourceNode && isParallelGatewayNode(sourceNode)) continue;
    if (targetNode && isParallelGatewayNode(targetNode)) {
      // Tag every synthetic edge with the *first* parallel gateway we passed
      // through (e.target_id). The lane layout uses this tag to distinguish
      // "siblings via the same parallel split" (which should stack into one
      // parallel group) from "siblings via different paths" (which should
      // get separate lanes). e.g., in Deliver Success? → Refund | Yes →
      // parallel-split → {IssueReceipt, CompleteOrder}, after collapse
      // Refund's edge has via=null while IssueReceipt and CompleteOrder
      // share via=ParallelSplit — so the layout no longer mistakes Refund
      // for a parallel sibling.
      for (const downstreamId of reachableNonParallel(e.target_id, new Set())) {
        collapsed.push({
          source_id: e.source_id,
          target_id: downstreamId,
          via_parallel: e.target_id,
          // The branch label belongs to the FIRST hop (gateway → parallel-
          // split). The second-hop edges (parallel-split → A, parallel-split
          // → B) are unnamed structural connectors. So Issue Receipt and
          // Complete Order both inherit "Yes" from the gateway-to-split edge.
          edge_name: e.name || null,
        });
      }
    } else {
      collapsed.push({
        source_id: e.source_id,
        target_id: e.target_id,
        via_parallel: null,
        edge_name: e.name || null,
      });
    }
  }
  return collapsed;
}

function classifyLaneKind(node) {
  return looksLikeGatewayNode(node) ? 'gateway' : 'task';
}

function cardIdForLayoutNode(node) {
  return classifyLaneKind(node) === 'gateway'
    ? cardIdFor('gateway', node.id)
    : cardIdFor('task', slugify(node.name || node.id));
}

// ── Lane-placement helpers (extracted to keep buildFlowLayout under the
//    SonarQube cognitive-complexity threshold) ──────────────────────────

function strCmpAlpha(a, b) {
  if (a < b) return -1;
  if (a > b) return 1;
  return 0;
}

function depKey(dep) {
  // dep is either { source_id, via_parallel, edge_name } (graph layout) or
  // a bare string source-id (legacy task-only layout). Build a stable
  // composite key so two siblings are considered "matching" only when
  // they share ALL THREE of:
  //   • the same predecessor (source_id)
  //   • the same parallel-bypass tag (via_parallel)
  //   • the same outgoing-edge label (edge_name)
  //
  // Including edge_name keeps two distinct exclusive-gateway branches
  // ("Approved" vs "Rejected" out of the same gateway) from collapsing
  // into one parallel group while still letting parallel siblings
  // (both inheriting "Yes" from a single gateway→split hop) merge.
  if (typeof dep === 'string') return `${dep}|`;
  return `${dep.source_id}|${dep.via_parallel || ''}|${dep.edge_name || ''}`;
}

function depsMatch(a, b) {
  return a.map(depKey).sort(strCmpAlpha).join('\0')
       === b.map(depKey).sort(strCmpAlpha).join('\0');
}

function depSourceId(dep) {
  return typeof dep === 'string' ? dep : dep.source_id;
}

function placeAsNewLane(node, nodeId, lanes, pos, buildItem, branchLabel = null) {
  const laneIdx = lanes.length;
  const item = buildItem(node);
  // The branch label rides on the first item of the lane so the lane
  // structure stays a plain Item[][][]. renderFlowLanes pulls it off the
  // first item when emitting the lane wrapper.
  if (branchLabel) item.branchLabel = branchLabel;
  lanes.push([[item]]);
  pos.set(nodeId, { laneIdx, stepIdx: 0 });
}

function depsKeyOf(myDeps) {
  return myDeps.map(depKey).sort(strCmpAlpha).join('\0');
}

// ── Placement helpers (refactored from inlined `if (myKey) depKeyToPos.set…`
//    blocks so placeNodeInLanes stays under SonarQube's cognitive-complexity
//    threshold and below the 7-parameter limit) ────────────────────────────

function recordKey(ctx, slot, myKey) {
  if (myKey) ctx.depKeyToPos.set(myKey, slot);
}

function newLaneRecording(ctx, node, nodeId, branchLabel, myKey) {
  placeAsNewLane(node, nodeId, ctx.lanes, ctx.pos, ctx.buildItem, branchLabel);
  recordKey(ctx, ctx.pos.get(nodeId), myKey);
}

function pushIntoSlot(ctx, node, nodeId, slot, myKey) {
  ctx.lanes[slot.laneIdx][slot.stepIdx].push(ctx.buildItem(node));
  ctx.pos.set(nodeId, slot);
  recordKey(ctx, slot, myKey);
}

function extendLaneRecording(ctx, node, nodeId, slot, myKey) {
  ctx.lanes[slot.laneIdx].push([ctx.buildItem(node)]);
  ctx.pos.set(nodeId, slot);
  recordKey(ctx, slot, myKey);
}

function placeAfterPrimary(ctx, node, nodeId, primary, myDeps, myKey) {
  const nextSlot = { laneIdx: primary.laneIdx, stepIdx: primary.stepIdx + 1 };
  const lane = ctx.lanes[primary.laneIdx];
  if (lane.length <= nextSlot.stepIdx) {
    // Slot is free — extend the predecessor's lane.
    extendLaneRecording(ctx, node, nodeId, nextSlot, myKey);
    return;
  }
  // Slot occupied — fork-group stack OR different-deps fallback.
  const existingFirstDeps = ctx.deps.get(lane[nextSlot.stepIdx][0].id) || [];
  if (depsMatch(existingFirstDeps, myDeps)) {
    pushIntoSlot(ctx, node, nodeId, nextSlot, myKey);
  } else {
    newLaneRecording(ctx, node, nodeId, null, myKey);
  }
}

function placeNodeInLanes(node, nodeId, ctx) {
  const myDeps = ctx.deps.get(nodeId) || [];

  // Entry node (no predecessors): start a new lane. Entry nodes are NOT
  // grouped via depKeyToPos because two unrelated entries shouldn't join.
  if (myDeps.length === 0) {
    newLaneRecording(ctx, node, nodeId, null, null);
    return;
  }

  // Cross-lane sibling join: a previously-placed sibling with the same
  // dep-key marks the canonical position for this group. Handles the case
  // where the first sibling got bumped to a new lane (because the primary's
  // slot was occupied by a non-matching node) — subsequent siblings need to
  // find their twin even when it's no longer on the primary's lane.
  const myKey = depsKeyOf(myDeps);
  if (myKey && ctx.depKeyToPos.has(myKey)) {
    pushIntoSlot(ctx, node, nodeId, ctx.depKeyToPos.get(myKey), null);
    return;
  }

  const primaryDep = myDeps[0];
  const primary = ctx.pos.get(depSourceId(primaryDep));
  if (!primary) {
    // Predecessor not yet placed (cycle guard) — start a new lane.
    newLaneRecording(ctx, node, nodeId, null, myKey);
    return;
  }

  // Forking exclusive gateway: each branch gets its own labeled lane so the
  // Yes/No fan-out reads as branching, not as a linear continuation. The
  // edge_name (e.g., "Yes", "No") is attached as a branchLabel on the first
  // item — rendered as a badge at the lane's start.
  if (ctx.gatewayForkSourceIds.has(depSourceId(primaryDep))) {
    newLaneRecording(ctx, node, nodeId, primaryDep.edge_name, myKey);
    return;
  }

  placeAfterPrimary(ctx, node, nodeId, primary, myDeps, myKey);
}

/**
 * Adapter that wraps `buildFlowLanes` (the legacy task-only fn) so its
 * `{ lanes: string[][][], taskPos }` output looks like the BPMN graph
 * layout's `{ lanes: Item[][][], pos }` shape — same `renderFlowLanes`
 * contract. Used for markdown-only models where `state.model.graph` is
 * null and there are no gateway/event nodes to render.
 */
function buildLegacyTaskLayout(taskNames, dependencies) {
  const { lanes: rawLanes, taskPos } = buildFlowLanes(taskNames, dependencies);
  const lanes = rawLanes.map(lane =>
    lane.map(group => group.map(name => ({
      id: name,
      name,
      kind: 'task',
      cardId: cardIdFor('task', slugify(name)),
    })))
  );
  return { lanes, pos: taskPos };
}

// ── buildFlowLayout helpers ────────────────────────────────────────────
// Extracted so the orchestrator stays under SonarQube's cognitive-complexity
// threshold. Each function captures one concern from the lane-layout pipeline.

function buildDepsMap(renderable, renderableIds, layoutEdges) {
  // Each dep entry is { source_id, via_parallel, edge_name } so the lane
  // layout can tell parallel siblings apart from exclusive-branch siblings
  // even when they share a source, AND so each branch gets its outgoing-
  // edge label (e.g. "Yes" / "No") propagated to the lane's branch badge.
  const deps = new Map(renderable.map(n => [n.id, []]));
  for (const e of layoutEdges) {
    if (renderableIds.has(e.source_id) && renderableIds.has(e.target_id)) {
      deps.get(e.target_id).push({
        source_id: e.source_id,
        via_parallel: e.via_parallel || null,
        edge_name: e.edge_name || null,
      });
    }
  }
  return deps;
}

function computeGatewayForks(graph, renderable) {
  // Use the ORIGINAL graph.edges (not collapsed): a gateway whose single
  // outgoing edge fans into a parallel split has one user-visible branch,
  // even though the collapsed view shows it pointing at every parallel-
  // split target. Single-outgoing gateways (rare BPMN merges acting as
  // markers) don't need branching visuals and stay linear.
  const outgoingCount = new Map();
  for (const e of (graph.edges || [])) {
    outgoingCount.set(e.source_id, (outgoingCount.get(e.source_id) || 0) + 1);
  }
  const forks = new Set();
  for (const node of renderable) {
    if (looksLikeGatewayNode(node) && (outgoingCount.get(node.id) || 0) > 1) {
      forks.add(node.id);
    }
  }
  return forks;
}

function topoSortGraph(renderable, deps) {
  // DFS-based topological order (mirrors topoSort at overview.js:137).
  // Dep entries are { source_id, … } — unwrap to source_id for recursion.
  const visited = new Set();
  const topoOrder = [];
  function visit(id) {
    if (visited.has(id)) return;
    visited.add(id);
    for (const dep of deps.get(id) || []) visit(dep.source_id);
    topoOrder.push(id);
  }
  for (const n of renderable) visit(n.id);
  return topoOrder;
}

function placeAllNodes(topoOrder, renderableById, ctx) {
  for (const id of topoOrder) {
    const node = renderableById.get(id);
    if (!node) continue;
    placeNodeInLanes(node, id, ctx);
  }
}

function computeBranchOrigins(lanes, deps, pos) {
  // For each lane originating from a forking gateway (first item carries
  // a branchLabel), record where its parent gateway lives so the renderer
  // can prepend invisible placeholders aligning the branch's first real
  // step with the gateway's column.
  const branchOrigins = new Map();
  for (let lIdx = 0; lIdx < lanes.length; lIdx++) {
    const firstItem = lanes[lIdx][0]?.[0];
    if (!firstItem?.branchLabel) continue;
    const firstDep = (deps.get(firstItem.id) || [])[0];
    if (!firstDep) continue;
    const gwPos = pos.get(firstDep.source_id);
    if (gwPos && gwPos.laneIdx !== lIdx) {
      branchOrigins.set(lIdx, { gatewayLaneIdx: gwPos.laneIdx, gatewayStepIdx: gwPos.stepIdx });
    }
  }
  return branchOrigins;
}

export function buildFlowLayout(graph) {
  if (!graph || !Array.isArray(graph.nodes)) {
    return { lanes: [], pos: new Map() };
  }

  const renderable = graph.nodes.filter(isRenderableLaneNode);
  const renderableIds = new Set(renderable.map(n => n.id));
  const renderableById = new Map(renderable.map(n => [n.id, n]));

  // Re-route edges that pass through parallel gateways so the lane layout
  // stays connected after those nodes are filtered out (parallel gateways
  // aren't in LANE_RENDERABLE_GATEWAY_KINDS by design).
  const layoutEdges = collapseParallelGatewayEdges(graph);
  const deps = buildDepsMap(renderable, renderableIds, layoutEdges);
  const gatewayForkSourceIds = computeGatewayForks(graph, renderable);
  const topoOrder = topoSortGraph(renderable, deps);

  const lanes = [];                  // lanes[laneIdx][stepIdx] = [layoutItem, ...]
  const pos = new Map();             // nodeId → { laneIdx, stepIdx }
  const buildItem = (node) => ({
    id: node.id,
    kind: classifyLaneKind(node),
    name: node.name || node.id,
    cardId: cardIdForLayoutNode(node),
  });

  // depKeyToPos enables cross-lane sibling joining — two nodes with the
  // same dep-key share a position so they always render as one group.
  const ctx = { deps, lanes, pos, buildItem, depKeyToPos: new Map(), gatewayForkSourceIds };
  placeAllNodes(topoOrder, renderableById, ctx);

  const branchOrigins = computeBranchOrigins(lanes, deps, pos);
  return { lanes, pos, topoOrder, branchOrigins };
}

function renderTaskBox(name, laneIdx, taskPos, dependents, bottleneckTask, cardId = '') {
  const cfg = state.taskCfg[slugify(name)];
  const isBottleneck = name === bottleneckTask;
  const dur = cfg ? taskDurationSummary(cfg) : '';
  const res = cfg?.resource && cfg.resource !== '(none)' ? cfg.resource : null;
  const metaText = [dur, res].filter(Boolean).join(' · ');

  const successors = dependents.get(name) || [];
  const crossFeeds = successors.filter(s => taskPos.get(s)?.laneIdx !== laneIdx);
  const forkLabel = crossFeeds.length > 0
    ? `<div class="flow-fork-label">⤵ ${crossFeeds.map(n => esc(n)).join(', ')}</div>`
    : '';

  // OR-join indicator: only shown when the task is configured for OR-mode
  // AND actually has multiple predecessors (toggle is otherwise hidden in
  // the editor — keep the visual marker consistent).
  const totalDeps = (Array.isArray(cfg?.deps) ? cfg.deps.length : 0)
                  + (Array.isArray(cfg?.branchDeps) ? cfg.branchDeps.length : 0);
  const orBadge = (cfg?.joinMode === 'or' && totalDeps > 1)
    ? '<span class="flow-or-badge" title="OR join: fires on first predecessor">◆ OR</span>'
    : '';

  const dataCardAttr = cardId ? ` data-card-id="${esc(cardId)}"` : '';
  return `<div class="flow-task-box${isBottleneck ? ' is-bottleneck' : ''}"${dataCardAttr}>
    <div class="flow-task-name">${esc(name)}</div>
    ${metaText ? `<div class="flow-task-meta">${esc(metaText)}</div>` : ''}
    ${orBadge}
    ${forkLabel}
  </div>`;
}

function renderLaneItem(item, laneIdx, posByName, dependents, bottleneckTask) {
  if (item.kind === 'gateway') {
    return `<div class="overview-flow-box gateway-box" data-card-id="${esc(item.cardId)}">${esc(item.name)}</div>`;
  }
  // Task path: delegate to existing renderTaskBox semantics.
  return renderTaskBox(item.name, laneIdx, posByName, dependents, bottleneckTask, item.cardId);
}

// Indent ghost: for branch lanes, prepend invisible copies of the gateway's
// lane prefix (steps 0..gatewayStepIdx + a trailing arrow). Each `flow-lane`
// is its own flex container, so widths aren't shared across rows — generating
// the exact same item HTML and hiding it with visibility:hidden lets flex
// compute matching widths so the first real step of the branch lines up
// under the gateway's column. The ghost is aria-hidden (assistive tech
// skips it) and pointer-events are blocked by visibility:hidden so clicks
// pass through.
function renderGhostPrefix(lanes, origin, laneIdx, posByName, dependents, bottleneckTask) {
  const gwLane = lanes[origin.gatewayLaneIdx] || [];
  const parts = [];
  for (let i = 0; i <= origin.gatewayStepIdx; i++) {
    const group = gwLane[i];
    if (!group) continue;
    if (i > 0) {
      parts.push('<span class="flow-arrow flow-indent-ghost" aria-hidden="true">→</span>');
    }
    const itemBoxes = group.map(item => renderLaneItem(item, laneIdx, posByName, dependents, bottleneckTask)).join('');
    parts.push(`<div class="flow-step flow-indent-ghost" aria-hidden="true">${itemBoxes}</div>`);
  }
  parts.push('<span class="flow-arrow flow-indent-ghost" aria-hidden="true">→</span>');
  return parts;
}

function renderRealStep(group, stepIdx, laneIdx, posByName, dependents, bottleneckTask) {
  const parts = [];
  if (stepIdx > 0) parts.push('<span class="flow-arrow">→</span>');
  const isParallel = group.length > 1;
  const itemBoxes = group.map(item => renderLaneItem(item, laneIdx, posByName, dependents, bottleneckTask)).join('');
  const parallelBadge = isParallel ? '<span class="flow-parallel-badge">‖ parallel</span>' : '';
  parts.push(`<div class="flow-step">${parallelBadge}${itemBoxes}</div>`);
  return parts;
}

function renderFlowLanes({ lanes, pos: _pos, branchOrigins = new Map() }, posByName, dependents, bottleneckTask) {
  if (lanes.length === 0) return '';

  const laneHtmls = lanes.map((steps, laneIdx) => {
    // Lane-level branch label: placeNodeInLanes stamps `branchLabel` on the
    // first item when the lane originates from a forking exclusive gateway.
    // Render it as a chip ahead of the first step so the Yes/No fan-out is
    // visually obvious.
    const branchLabel = steps[0]?.[0]?.branchLabel || null;
    const origin = branchOrigins.get(laneIdx);

    const parts = [];
    if (origin) {
      parts.push(...renderGhostPrefix(lanes, origin, laneIdx, posByName, dependents, bottleneckTask));
    }
    if (branchLabel) {
      parts.push(`<span class="flow-branch-label">↳ ${esc(branchLabel)}</span>`);
    }
    for (const [stepIdx, group] of steps.entries()) {
      parts.push(...renderRealStep(group, stepIdx, laneIdx, posByName, dependents, bottleneckTask));
    }

    const sep = laneIdx > 0 ? '<hr class="flow-lane-sep">' : '';
    return `${sep}<div class="flow-lane">${parts.join('')}</div>`;
  });

  return laneHtmls.join('');
}

// ─────────────────────────────────────────────────────
// Formatting helpers
// ─────────────────────────────────────────────────────
function formatMinutes(minutes) {
  if (minutes < 1) return `${Math.round(minutes * 60)} sec`;
  if (minutes < 120) return `~${Math.round(minutes)} min`;
  if (minutes < 1440) return `~${(minutes / 60).toFixed(1)} hr`;
  return `~${(minutes / 1440).toFixed(1)} days`;
}

// ─────────────────────────────────────────────────────
// Task list helpers
// ─────────────────────────────────────────────────────
function formatNames(items) {
  if (!items.length) return '(none)';
  return items.map(item => esc(item)).join(', ');
}

function limitationLabel(limitation) {
  if (!limitation || limitation.kind === 'None') return null;
  const kind = {
    BatchSize: 'batch limit',
    ParallelSlots: 'parallel limit',
    HourlyCapacity: 'hourly limit',
  }[limitation.kind] || 'constraint';
  const label = limitation.label ? esc(limitation.label) : kind;
  const value = Math.max(0, Number(limitation.value) || 0);
  const unit = limitation.unit ? ` ${esc(limitation.unit)}` : '';
  return `${label} (${value}${unit})`;
}

// ─────────────────────────────────────────────────────
// Main render
// ─────────────────────────────────────────────────────
export function renderOverview() {
  const card = document.getElementById('overview-card');
  const body = document.getElementById('overview-body');
  if (!card || !body) return;

  if (!state.model?.tasks?.length) {
    card.classList.add('hidden');
    body.innerHTML = '';
    return;
  }

  const { taskNames, dependencies, dependents } = buildTaskFlowMaps();
  const preview = buildPreviewSchedule(taskNames, dependencies);
  const entryTasks = taskNames.filter(name => (dependencies.get(name) || []).length === 0);
  const finalTasks = taskNames.filter(name => (dependents.get(name) || []).length === 0);
  const constrainedCount = taskNames.filter(name => limitationLabel(state.taskCfg[slugify(name)]?.limitation)).length;
  const riskyCount = taskNames.filter(name => (state.taskCfg[slugify(name)]?.issues || []).some(issue => issue?.description)).length;
  const throughput = document.getElementById('gen-throughput')?.value || '?';

  const totalTimeMin = Math.max(0, ...[...preview.values()].map(v => v.finish));
  const usedResources = [...new Set(
    taskNames.map(n => state.taskCfg[slugify(n)]?.resource).filter(r => r && r !== '(none)')
  )];

  const bottleneckTask = taskNames.reduce((best, name) => {
    const dur = meanDurationMinutes(state.taskCfg[slugify(name)]);
    return dur > meanDurationMinutes(state.taskCfg[slugify(best)]) ? name : best;
  }, taskNames[0] ?? '');

  // Pick the layout strategy: BPMN graph if available, legacy task-only
  // lanes otherwise. The legacy path keeps the overview flow diagram
  // working for markdown-only models (pasted markdown, failed XML parse,
  // pizza demo, etc.) — without this fallback those models render an
  // empty diagram.
  let flowLayout, posByName;
  if (state.model?.graph) {
    flowLayout = buildFlowLayout(state.model.graph);
    posByName = new Map();
    const graphNodesById = new Map((state.model.graph.nodes || []).map(n => [n.id, n]));
    for (const [nodeId, p] of flowLayout.pos) {
      const node = graphNodesById.get(nodeId);
      const kindStr = typeof node?.kind === 'string' ? node.kind : node?.kind?.kind;
      if (kindStr === 'task' && node?.name) posByName.set(node.name, p);
    }
  } else {
    flowLayout = buildLegacyTaskLayout(taskNames, dependencies);
    // `buildFlowLanes` keys positions by task name directly, so the map
    // is already in the shape `renderFlowLanes` expects via `posByName`.
    posByName = flowLayout.pos;
  }
  const stageHtml = renderFlowLanes(flowLayout, posByName, dependents, bottleneckTask);

  body.innerHTML = `
    <div class="overview-meta">
      <div class="overview-meta-item"><span class="overview-meta-label">Starts</span><span>${formatNames(entryTasks)}</span></div>
      <div class="overview-meta-item"><span class="overview-meta-label">Ends</span><span>${formatNames(finalTasks)}</span></div>
      <div class="overview-meta-item"><span class="overview-meta-label">Est. Total</span><span>${formatMinutes(totalTimeMin)}</span></div>
      <div class="overview-meta-item"><span class="overview-meta-label">Throughput</span><span>${esc(String(throughput))} units/hr</span></div>
      <div class="overview-meta-item"><span class="overview-meta-label">Checks</span><span>${constrainedCount} constrained, ${riskyCount} risky</span></div>
      <div class="overview-meta-item"><span class="overview-meta-label">Resources</span><span>${usedResources.length > 0 ? usedResources.map(r => esc(r)).join(', ') : '(none)'}</span></div>
    </div>
    <div class="overview-flow">${stageHtml}</div>
  `;

  body.querySelectorAll('[data-card-id]').forEach(box => {
    if (!box.classList.contains('flow-task-box') && !box.classList.contains('overview-flow-box')) return;
    box.addEventListener('click', () => scrollToCard(box.dataset.cardId));
  });

  card.classList.remove('hidden');
}

export function requestOverviewRender() {
  // Every parameter-edit handler (resources, timetables, tasks, gateways)
  // routes through here. One markStateDirty call covers all of them —
  // adding new edit handlers automatically inherits persistence for free.
  markStateDirty();
  if (renderQueued) return;
  renderQueued = true;
  requestAnimationFrame(() => {
    renderQueued = false;
    renderOverview();
  });
}
