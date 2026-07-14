import { state, aiClass, unmarkAiChosen, pruneAiKeysByPrefix } from './state.js?v=token-usage-1';
import { cardIdFor, esc } from './utils.js?v=token-usage-1';
import { formatBranchDepLabel } from './tasks.js?v=token-usage-1';
import { requestOverviewRender } from './overview.js?v=token-usage-1';

// ─────────────────────────────────────────────────────
// Escape helpers
// ─────────────────────────────────────────────────────

function escapeAttr(s) {
    return String(s).replaceAll(/[&<>"']/g, c => (
        { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }
    )[c]);
}

function escapeText(s) {
    return String(s).replaceAll(/[&<>]/g, c => (
        { '&': '&amp;', '<': '&lt;', '>': '&gt;' }
    )[c]);
}

// ─────────────────────────────────────────────────────
// Public API: keys
// ─────────────────────────────────────────────────────

/**
 * Build the AI-correctable learning key for a gateway field.
 * - Branch probability: gateway:${gatewayId}:branch:${branchId}
 * - Max iterations:    gateway:${gatewayId}:max_iterations
 */
export function gatewayFieldKey(gatewayId, branchId, field) {
    if (field === 'max_iterations') {
        return `gateway:${gatewayId}:max_iterations`;
    }
    if (field === 'branch_probability') {
        return `gateway:${gatewayId}:branch:${branchId}`;
    }
    return `gateway:${gatewayId}:${field}`;
}

// ─────────────────────────────────────────────────────
// Visual constants
// ─────────────────────────────────────────────────────

// Cyan accent — distinguishes gateway cards from tasks (which vary by lane
// color) at a glance while still using the shared `.task-card` styling.
const GATEWAY_ACCENT = '#22d3ee';

// ─────────────────────────────────────────────────────
// Render helpers
// ─────────────────────────────────────────────────────

/**
 * Render `value` (a decimal in [0, 1]) as a percent input with `%` suffix.
 * The input width is sized for 0–100 entry; the displayed string keeps one
 * decimal place ("70.0%"), matching the precision the redistribute math
 * preserves under proportional scaling.
 */
function renderPctInput(cls, key, gatewayId, branchId, decimalValue) {
    const pct = (Number(decimalValue) * 100);
    const valueStr = Number.isFinite(pct) ? pct.toFixed(1) : '0.0';
    const dataBranch = branchId ? ` data-branch-id="${escapeAttr(branchId)}"` : '';
    // step="0.1" matches the one-decimal `valueStr` formatting and the
    // fractional values produced by `redistributeBranchProbabilities`'s
    // proportional scaling (e.g. 33.3 / 66.7). step="1" would silently
    // round those when the user clicks the up/down arrow.
    return `<input type="number" class="${cls}" min="0" max="100" step="0.1"
        value="${valueStr}"
        data-key="${escapeAttr(key)}"
        data-gateway-id="${escapeAttr(gatewayId)}"${dataBranch}>`;
}

function renderBranchRow(gw, b) {
    const key = gatewayFieldKey(gw.gateway_id, b.branch_id, 'branch_probability');
    const branches = gw.branches || [];
    const uniform = 1 / Math.max(1, branches.length);
    const isNonUniform = Math.abs(Number(b.probability) - uniform) > 0.01;
    const aiCls = isNonUniform ? aiClass(key) : '';
    const label = b.branch_label || b.branch_id;
    const cls = `gw-prob${aiCls ? ' ' + aiCls : ''}`;
    return `
<tr data-branch-id="${escapeAttr(b.branch_id)}">
    <td>${escapeText(label)}</td>
    <td>
        ${renderPctInput(cls, key, gw.gateway_id, b.branch_id, b.probability)}
        <span class="issue-pct">%</span>
    </td>
</tr>`;
}

function renderMaxIterRow(gw) {
    const key = gatewayFieldKey(gw.gateway_id, null, 'max_iterations');
    const aiCls = aiClass(key);
    const v = gw.max_iterations ?? 10;
    return `
<div class="gateway-max-iter">
    <label>Max iterations:
        <input type="number" class="gw-max-iter${aiCls ? ' ' + aiCls : ''}" min="1" step="1" value="${v}"
            data-key="${escapeAttr(key)}"
            data-gateway-id="${escapeAttr(gw.gateway_id)}">
    </label>
</div>`;
}

/**
 * Render the "Runs after:" section for a gateway, mirroring the task version
 * in `tasks.js::renderTaskDependencies`. Pills show existing branch + task
 * deps; the dropdown offers branches from other gateways (self-deps are
 * filtered out) and task names.
 */
function renderGatewayRunsAfter(gw) {
    const branchDeps = gw.branch_dependencies || [];
    const taskDeps = gw.task_dependencies || [];
    const escId = escapeAttr(gw.gateway_id);

    // The dep pills and dropdown use `data-gateway-id` plus
    // `data-dep-kind` / `data-dep-idx` and bind via addEventListener in
    // `attachGatewayHandlers`. Inline `onclick="fn('${id}')"` would be
    // unsafe: the value lands inside a JS string literal inside an HTML
    // attribute, and the browser decodes HTML entities before the JS
    // engine sees them — so a `'` in `gw.gateway_id` would break the
    // string and let arbitrary JS run.
    const branchPillsHtml = branchDeps.map((dep, index) => {
        const label = formatBranchDepLabel(dep, state.lastParameterSet, state.model?.graph);
        return '<span class="dep-pill dep-pill-branch">◆ ' + esc(label) +
            '<button class="dep-remove gw-dep-remove" data-gateway-id="' + escId +
            '" data-dep-kind="branch" data-dep-idx="' + index +
            '" title="Remove branch dependency">×</button>' +
            '</span>';
    }).join('');

    const taskPillsHtml = taskDeps.map((dep, index) =>
        '<span class="dep-pill">' + esc(dep) +
        '<button class="dep-remove gw-dep-remove" data-gateway-id="' + escId +
        '" data-dep-kind="task" data-dep-idx="' + index +
        '" title="Remove task dependency">×</button>' +
        '</span>'
    ).join('');

    // Pull from `state.model.tasks` (parsed from the BPMN model — always
    // populated) the same way `tasks.js::getOtherTasks` does, NOT from
    // `state.lastParameterSet.tasks` (which is empty until parameter
    // generation has run). Field is `.name` here, not `.task_name`.
    const allTasks = state.model?.tasks ?? [];
    const availableTasks = allTasks
        .map(t => t.name)
        .filter(name => name && !taskDeps.includes(name));
    const taskOptsHtml = availableTasks.map(name =>
        '<option value="task:' + esc(name) + '">' + esc(name) + '</option>'
    ).join('');
    const tasksOptgroup = availableTasks.length > 0
        ? '<optgroup label="Tasks">' + taskOptsHtml + '</optgroup>'
        : '';

    const allGateways = state.lastParameterSet?.gateways ?? [];
    const branchOptItems = allGateways
        .filter(other => other.gateway_id !== gw.gateway_id) // no self-deps
        .flatMap(other => (other.branches ?? [])
            .filter(br => !branchDeps.some(d => d.gateway_id === other.gateway_id && d.branch_id === br.branch_id))
            .map(br => {
                const label = formatBranchDepLabel(
                    { gateway_id: other.gateway_id, branch_id: br.branch_id },
                    state.lastParameterSet,
                    state.model?.graph ?? null
                );
                return '<option value="branch:' + esc(other.gateway_id) + '|' + esc(br.branch_id) + '">' + esc(label) + '</option>';
            }));
    const branchOptgroup = branchOptItems.length > 0
        ? '<optgroup label="Gateway branches">' + branchOptItems.join('') + '</optgroup>'
        : '';

    const hasOptions = availableTasks.length > 0 || branchOptItems.length > 0;

    return `
<div class="task-deps-wrap">
    <span class="dep-lbl">Runs after:</span>
    ${branchPillsHtml}${taskPillsHtml}
    ${hasOptions ? `<select class="dep-add-select gw-dep-add" data-gateway-id="${escId}"><option value="">+ add…</option>${tasksOptgroup}${branchOptgroup}</select>` : ''}
    ${branchDeps.length === 0 && taskDeps.length === 0 ? '<span class="dep-none">no dependencies</span>' : ''}
</div>`;
}

/**
 * Render one gateway as a `.task-card` (reusing the existing class for
 * visual consistency — same border accent, header bar, collapse, body).
 * Mirrors the structure built in `tasks.js::renderTaskCard` so the eye reads
 * gateways as siblings of tasks rather than orphan content.
 */
function renderGatewayCard(gw, gatewayIndex) {
    const branchRows = (gw.branches || []).map(b => renderBranchRow(gw, b)).join('');
    const maxIterRow = (gw.kind === 'exclusive') ? renderMaxIterRow(gw) : '';
    const runsAfterRow = renderGatewayRunsAfter(gw);
    const ui = state.gatewayUiState[gw.gateway_id] || {};
    const collapsed = !!ui.collapsed;
    const escId = escapeAttr(gw.gateway_id);
    const headerName = escapeText(gw.gateway_name || gw.gateway_id);
    const kindChip = `<span class="tag tag-muted" style="font-size:.67rem;margin-left:.3rem">${escapeText(gw.kind)}</span>`;
    const summary = (gw.kind === 'exclusive')
        ? `${(gw.branches || []).length} branches · max iter ${gw.max_iterations ?? 10}`
        : `${(gw.branches || []).length} branches`;
    return `
<div class="task-card${collapsed ? ' collapsed' : ''}" data-gateway-id="${escId}" data-card-id="${esc(cardIdFor('gateway', gw.gateway_id))}" style="border-left:3px solid ${GATEWAY_ACCENT}">
    <div class="task-card-hd">
        <div class="task-idx" style="background:${GATEWAY_ACCENT}">◆</div>
        <div class="task-card-name-wrap">
            <div class="task-card-name-row">
                <span class="task-card-name">${headerName}${kindChip}</span>
                <span class="task-summary">${escapeText(summary)}</span>
            </div>
            ${runsAfterRow}
        </div>
        <button class="task-delete-btn gw-delete-btn" data-gateway-id="${escId}"
            title="Delete this gateway from the simulation parameters">✕</button>
        <button class="task-collapse-btn gw-collapse-btn" data-gateway-id="${escId}"
            title="${collapsed ? 'Expand' : 'Collapse'}">▾</button>
    </div>
    <div class="task-card-detail">
        <table class="gateway-branches">
            <thead><tr><th>Branch</th><th>Probability</th></tr></thead>
            <tbody>${branchRows}</tbody>
        </table>
        ${maxIterRow}
    </div>
</div>`;
}

// ─────────────────────────────────────────────────────
// Public API: synthesize default gateways from a graph
// ─────────────────────────────────────────────────────

/**
 * JS port of Rust's `synthesize_default_gateways`. Builds uniform-default
 * GatewayParams from a ProcessGraph so the user can see and edit them on the
 * parameter-edit page even before V2 parameter generation has run.
 *
 * - ExclusiveGateway / Unsupported → uniform `1/n` probability per outgoing edge,
 *   max_iterations = 10 (covers the common loop case; user-editable).
 * - ParallelGateway → empty branches array, no max_iterations.
 *
 * Loop-back detection (Tarjan SCC in the Rust version) is omitted here because
 * it only affects the `is_loop_back` flag, which doesn't impact the visible UI.
 * The backend re-validates at simulate time.
 */
export function synthesizeDefaultGatewaysFromGraph(graph) {
    if (!graph || !Array.isArray(graph.nodes)) return [];
    const edgesBySource = {};
    for (const e of (graph.edges || [])) {
        if (!edgesBySource[e.source_id]) edgesBySource[e.source_id] = [];
        edgesBySource[e.source_id].push(e);
    }
    const result = [];
    for (const node of graph.nodes) {
        const kindStr = typeof node.kind === 'string' ? node.kind : node.kind?.kind;
        // Defense-in-depth: the topology parser now skips non-gateway tags,
        // but if anything ever slips through as `unsupported` (e.g., a future
        // BPMN element type), only treat it as XOR when its name/id actually
        // looks like a gateway — protecting against laneSet-style false positives.
        const looksLikeGateway = /gateway/i.test(node.name || '') || /gateway/i.test(node.id || '');
        const isXor = kindStr === 'exclusive_gateway' || (kindStr === 'unsupported' && looksLikeGateway);
        const isParallel = kindStr === 'parallel_gateway';
        if (!isXor && !isParallel) continue;
        const outgoing = edgesBySource[node.id] || [];
        if (isParallel) {
            result.push({
                gateway_id: node.id,
                gateway_name: node.name || '',
                kind: 'parallel',
                branches: [],
                max_iterations: null,
            });
        } else {
            const n = Math.max(1, outgoing.length);
            const uniform = 1 / n;
            result.push({
                gateway_id: node.id,
                gateway_name: node.name || '',
                kind: 'exclusive',
                branches: outgoing.map(e => ({
                    branch_id: e.id,
                    branch_label: e.name || null,
                    target_node_id: e.target_id,
                    probability: uniform,
                    is_default: !!e.is_default,
                    is_loop_back: false,
                })),
                max_iterations: 10,
            });
        }
    }
    return result;
}

// ─────────────────────────────────────────────────────
// Public API: render
// ─────────────────────────────────────────────────────


// ─────────────────────────────────────────────────────
// State helpers
// ─────────────────────────────────────────────────────

function findGateway(gatewayId) {
    return (state.lastParameterSet?.gateways || []).find(g => g.gateway_id === gatewayId);
}

function findBranch(gatewayId, branchId) {
    const gw = findGateway(gatewayId);
    return gw?.branches?.find(b => b.branch_id === branchId);
}

function applyBranches(gatewayId, newBranches) {
    const gw = findGateway(gatewayId);
    if (gw) gw.branches = newBranches;
}

function rerenderGatewayCard(gatewayId) {
    const gw = findGateway(gatewayId);
    if (!gw) return;
    // Escape any double-quotes in the id for the attribute selector
    const backslash = String.fromCodePoint(92);
    const escapedId = gatewayId
        .replaceAll(backslash, backslash + backslash)
        .replaceAll('"', `${backslash}"`);
    // Note: gateway cards now reuse `.task-card` (matching task styling), so
    // the selector targets that class with the gateway-id data attribute.
    const selector = `.task-card[data-gateway-id="${escapedId}"]`;
    const card = document.querySelector(selector);
    if (!card) return;
    const idx = (state.lastParameterSet?.gateways || []).findIndex(g => g.gateway_id === gatewayId);
    card.outerHTML = renderGatewayCard(gw, Math.max(0, idx));
    // Re-attach handlers SCOPED to the freshly-rendered card only. A
    // section-wide re-attach (the old behavior) would pile a duplicate
    // listener onto every untouched sibling card on each rerender, since
    // those cards still have their original listener wired up.
    const newCard = document.querySelector(selector);
    if (newCard) attachGatewayHandlers(newCard);
}

// ─────────────────────────────────────────────────────
// Handler implementations
// ─────────────────────────────────────────────────────

function onBranchProbabilityChange(e) {
    const el = e.target;
    const gatewayId = el.dataset.gatewayId;
    const branchId = el.dataset.branchId;
    // Input is in percentage units (0–100). Convert to decimal (0–1) for the
    // redistribute math and internal storage; the input re-renders as percent.
    const parsedPct = Number.parseFloat(el.value.trim());
    if (Number.isNaN(parsedPct)) {
        // Reject: revert to existing state value (formatted as percent).
        const current = findBranch(gatewayId, branchId);
        if (current) el.value = (current.probability * 100).toFixed(1);
        return;
    }
    const decimal = parsedPct / 100;
    const updated = redistributeBranchProbabilities(gatewayId, branchId, decimal);
    applyBranches(gatewayId, updated);
    unmarkAiChosen(el.dataset.key, el);
    rerenderGatewayCard(gatewayId);
}

function onMaxIterChange(e) {
    const el = e.target;
    const gatewayId = el.dataset.gatewayId;
    const parsed = Number.parseInt(el.value, 10);
    if (Number.isNaN(parsed) || parsed < 1) {
        // Reject: revert to existing state value.
        const gw = findGateway(gatewayId);
        if (gw) el.value = gw.max_iterations ?? 10;
        return;
    }
    const gw = findGateway(gatewayId);
    if (gw) gw.max_iterations = parsed;
    unmarkAiChosen(el.dataset.key, el);
    // Rerender so the card's header summary ("max iter N") reflects the
    // new value immediately. Mirrors `onBranchProbabilityChange`. Safe on
    // a `change` (vs `input`) event — the user has already committed
    // the value, so we won't yank focus mid-typing.
    rerenderGatewayCard(gatewayId);
}

// ─────────────────────────────────────────────────────
// Public API: handlers
// ─────────────────────────────────────────────────────

/**
 * Wire up change handlers on rendered gateway cards. Called by
 * `renderDiagramObjects` after a full render with no argument
 * (binds across the whole `#process-objects-section`), and by
 * `rerenderGatewayCard` with a specific card element so per-card
 * rerenders don't double-bind handlers on untouched siblings.
 */
export function attachGatewayHandlers(scope) {
    const root = scope || document.getElementById('process-objects-section') || document;
    root.querySelectorAll('.gw-prob').forEach(el => {
        el.addEventListener('change', onBranchProbabilityChange);
    });
    root.querySelectorAll('.gw-max-iter').forEach(el => {
        el.addEventListener('change', onMaxIterChange);
    });
    // Runs-after dropdown + remove buttons. Reading IDs/indices from
    // `data-*` (rather than embedding them in inline `onclick=` strings)
    // means a gateway_id with `'` or `\` cannot break the JS string and
    // execute arbitrary code.
    root.querySelectorAll('.gw-dep-add').forEach(el => {
        el.addEventListener('change', onGatewayDepAdd);
    });
    root.querySelectorAll('.gw-dep-remove').forEach(el => {
        el.addEventListener('click', onGatewayDepRemove);
    });
    // Collapse chevron — `data-gateway-id` + addEventListener instead of
    // inline `onclick="toggleGatewayCollapse('${id}')"` so a gateway_id
    // with `'` cannot escape the JS string and inject code.
    root.querySelectorAll('.gw-collapse-btn').forEach(el => {
        el.addEventListener('click', onGatewayCollapseClick);
    });
    root.querySelectorAll('.gw-delete-btn').forEach(el => {
        el.addEventListener('click', onGatewayDeleteClick);
    });
}

function onGatewayCollapseClick(e) {
    const gid = e.currentTarget.dataset.gatewayId;
    if (gid) toggleGatewayCollapse(gid);
}

function onGatewayDeleteClick(e) {
    const gid = e.currentTarget.dataset.gatewayId;
    if (gid) deleteGateway(gid);
}

function onGatewayDepAdd(e) {
    const sel = e.currentTarget;
    addGatewayDep(sel.dataset.gatewayId, sel.value);
    sel.value = '';
}

function onGatewayDepRemove(e) {
    const btn = e.currentTarget;
    const gid = btn.dataset.gatewayId;
    const idx = Number.parseInt(btn.dataset.depIdx, 10);
    if (Number.isNaN(idx)) return;
    if (btn.dataset.depKind === 'branch') {
        removeGatewayBranchDep(gid, idx);
    } else if (btn.dataset.depKind === 'task') {
        removeGatewayTaskDep(gid, idx);
    }
}

function countBranchDepRefs(branchDeps, gatewayId) {
    if (!Array.isArray(branchDeps)) return 0;
    return branchDeps.filter(d => d && d.gateway_id === gatewayId).length;
}

function buildDeleteRefSuffix(refs) {
    if (refs <= 0) return '';
    const plural = refs === 1 ? '' : 's';
    return ` This also removes ${refs} reference${plural} from tasks/gateways.`;
}

/**
 * Count how many tasks reference `gatewayId` via cfg.branchDeps, plus how many
 * other gateways reference it via branch_dependencies. Used by deleteGateway()
 * for an informed confirm dialog.
 */
function countReferencesToGateway(gatewayId) {
    let count = 0;
    for (const cfg of Object.values(state.taskCfg || {})) {
        count += countBranchDepRefs(cfg?.branchDeps, gatewayId);
    }
    const gateways = state.lastParameterSet?.gateways ?? [];
    for (const gw of gateways) {
        if (gw.gateway_id === gatewayId) continue;
        count += countBranchDepRefs(gw.branch_dependencies, gatewayId);
    }
    return count;
}

function pruneBranchDepRefs(target, key, gatewayId) {
    if (!target || !Array.isArray(target[key])) return;
    target[key] = target[key].filter(d => !d || d.gateway_id !== gatewayId);
}

/**
 * Delete a gateway from the working parameter set. Removes it from
 * state.lastParameterSet.gateways, cleans cfg.branchDeps entries on every
 * task that referenced it, and cleans branch_dependencies on every other
 * gateway. Re-renders the diagram.
 *
 * The BPMN graph (state.model.graph) is intentionally left untouched — the
 * diagram view still shows the original gateway node, but the deleted gateway
 * no longer participates in simulation/parameter generation.
 */
export function deleteGateway(gatewayId) {
    const gateways = state.lastParameterSet?.gateways;
    if (!Array.isArray(gateways)) return;
    const idx = gateways.findIndex(g => g.gateway_id === gatewayId);
    if (idx < 0) return;
    const gw = gateways[idx];
    const headerName = gw.gateway_name || gw.gateway_id;
    const refSuffix = buildDeleteRefSuffix(countReferencesToGateway(gatewayId));
    if (!globalThis.confirm(`Delete gateway "${headerName}"?${refSuffix}`)) return;

    // 1) Remove the gateway itself.
    gateways.splice(idx, 1);

    // 2) Clean cfg.branchDeps on every task.
    for (const cfg of Object.values(state.taskCfg || {})) {
        pruneBranchDepRefs(cfg, 'branchDeps', gatewayId);
    }

    // 3) Clean branch_dependencies on every remaining gateway.
    for (const other of gateways) {
        pruneBranchDepRefs(other, 'branch_dependencies', gatewayId);
    }

    // 4) Drop any UI state we stored for this gateway.
    if (state.gatewayUiState?.[gatewayId]) {
        delete state.gatewayUiState[gatewayId];
    }

    // 5) Drop persisted AI highlight/correction keys for this gateway so stale
    //    highlights don't resurface if a gateway with the same id is re-added.
    pruneAiKeysByPrefix(`gateway:${gatewayId}:`);

    // Mark dirty + refresh the overview (which reads cfg.branchDeps for OR-join
    // markers). This is the documented persistence path for parameter edits —
    // without it, the deletion neither persists nor refreshes the overview.
    requestOverviewRender();

    // Trigger the same lazy diagram re-render the task delete uses, via tasks.js.
    import('./diagram-objects.js?v=token-usage-1')
        .then(({ renderDiagramObjects }) => renderDiagramObjects())
        .catch(err => console.error('[deleteGateway] re-render failed:', err));
}

/**
 * Flip the collapsed state of a gateway card and re-render it. Wired via
 * `addEventListener` on `.gw-collapse-btn` in `attachGatewayHandlers`,
 * not an inline `onclick=` attribute, so user-controlled gateway_id
 * values never reach an interpreted JS context.
 */
export function toggleGatewayCollapse(gatewayId) {
    const ui = state.gatewayUiState[gatewayId] || { collapsed: false };
    ui.collapsed = !ui.collapsed;
    state.gatewayUiState[gatewayId] = ui;
    rerenderGatewayCard(gatewayId);
}

// ─────────────────────────────────────────────────────
// Public API: gateway runs-after (branch_dependencies + task_dependencies)
// ─────────────────────────────────────────────────────

/**
 * Add a runs-after dependency to a gateway. `value` follows the same protocol
 * as `tasks.js::addTaskDep`: `branch:<gateway_id>|<branch_id>` for a gateway-
 * branch dep, or `task:<task_name>` for a task dep.
 */
export function addGatewayDep(gatewayId, value) {
    if (!value) return;
    const gw = findGateway(gatewayId);
    if (!gw) return;

    if (value.startsWith('branch:')) {
        const rest = value.slice('branch:'.length);
        const pipeIdx = rest.indexOf('|');
        if (pipeIdx < 0) return;
        const otherGw = rest.slice(0, pipeIdx);
        const branch_id = rest.slice(pipeIdx + 1);
        if (otherGw === gatewayId) return; // never self-dep
        gw.branch_dependencies = gw.branch_dependencies || [];
        const exists = gw.branch_dependencies.some(d =>
            d.gateway_id === otherGw && d.branch_id === branch_id);
        if (!exists) {
            gw.branch_dependencies.push({ gateway_id: otherGw, branch_id });
        }
    } else if (value.startsWith('task:')) {
        const taskName = value.slice('task:'.length);
        gw.task_dependencies = gw.task_dependencies || [];
        if (!gw.task_dependencies.includes(taskName)) {
            gw.task_dependencies.push(taskName);
        }
    } else {
        return;
    }
    rerenderGatewayCard(gatewayId);
}

export function removeGatewayBranchDep(gatewayId, idx) {
    const gw = findGateway(gatewayId);
    if (!gw || !Array.isArray(gw.branch_dependencies)) return;
    if (idx < 0 || idx >= gw.branch_dependencies.length) return;
    gw.branch_dependencies.splice(idx, 1);
    rerenderGatewayCard(gatewayId);
}

export function removeGatewayTaskDep(gatewayId, idx) {
    const gw = findGateway(gatewayId);
    if (!gw || !Array.isArray(gw.task_dependencies)) return;
    if (idx < 0 || idx >= gw.task_dependencies.length) return;
    gw.task_dependencies.splice(idx, 1);
    rerenderGatewayCard(gatewayId);
}

// Note: addGatewayDep / removeGatewayBranchDep / removeGatewayTaskDep are
// NOT exposed on globalThis — they're invoked via addEventListener bindings
// in `attachGatewayHandlers`, not from inline `onclick=` strings. Tests
// import them directly via the ES module export.

// ─────────────────────────────────────────────────────
// Public API: redistribute
// ─────────────────────────────────────────────────────

/**
 * Auto-distribute remaining probability mass across siblings when one branch is edited.
 * - `gatewayId`, `editedEdgeId`, `newValueRaw` define the user's edit.
 * - Clamps `newValueRaw` to [0, 1].
 * - Scales siblings proportionally; falls back to even split when siblings sum to 0.
 * - Returns a new branches array (never mutates state directly).
 */
export function redistributeBranchProbabilities(gatewayId, editedEdgeId, newValueRaw) {
    const gw = findGateway(gatewayId);
    if (!gw) return [];

    // Shallow-clone each branch object so we never mutate state.
    const branches = gw.branches.map(b => ({ ...b }));

    const edited = branches.find(b => b.branch_id === editedEdgeId);
    if (!edited) return branches;

    // Clamp to [0, 1].
    const newValue = Math.max(0, Math.min(1, newValueRaw));
    edited.probability = newValue;

    const siblings = branches.filter(b => b.branch_id !== editedEdgeId);
    if (siblings.length === 0) {
        // Single-branch gateway: edited absorbs all mass.
        edited.probability = 1;
        return branches;
    }

    const remainder = 1 - newValue;
    const siblingTotalOld = siblings.reduce((sum, b) => sum + b.probability, 0);

    if (siblingTotalOld === 0 || !Number.isFinite(siblingTotalOld)) {
        // All-zero siblings: even split of remainder.
        const each = remainder / siblings.length;
        siblings.forEach(b => { b.probability = each; });
    } else {
        // Proportional scale.
        const scale = remainder / siblingTotalOld;
        siblings.forEach(b => { b.probability = b.probability * scale; });
    }

    return branches;
}

export function renderGatewayCardElement(gw, idx) {
    const wrap = document.createElement('div');
    wrap.innerHTML = renderGatewayCard(gw, idx).trim();
    return wrap.firstElementChild;
}
