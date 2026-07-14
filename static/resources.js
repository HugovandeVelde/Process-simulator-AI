import { state, uid, resourceFieldKey, resourceDistFieldKey, aiClass, unmarkAiChosen, DISTS } from './state.js?v=token-usage-1';
import { esc, clamp } from './utils.js?v=token-usage-1';
import { requestOverviewRender } from './overview.js?v=token-usage-1';
import { renderDistributionFields } from './distribution-ui.js?v=token-usage-1';

// Lazy dynamic import to avoid a circular dep: diagram-objects.js → resources.js → diagram-objects.js.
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

// ─────────────────────────────────────────────────────
// Resources
// ─────────────────────────────────────────────────────
export function defaultCountDistCfg(count = 1) {
  const n = clamp(Math.round(Number(count) || 1), 1, 5);
  return { dist: 'Fixed', mean: n, stddev: 1, min: Math.max(1, n - 1), max: Math.max(1, n + 1), mode: n, exponent: 2 };
}

export function defaultCostDistCfg(cost = 25) {
  const c = Math.max(0, Number(cost) || 0);
  return { dist: 'Fixed', mean: c, stddev: 2, min: Math.max(0, c * 0.7), max: c * 1.3, mode: c, exponent: 2 };
}

export function makeResource(name, count, costPerHr, timetableId) {
  return {
    id: uid(),
    name,
    count,
    costPerHr,
    timetableId,
    countDistCfg: defaultCountDistCfg(count),
    costDistCfg: defaultCostDistCfg(costPerHr),
  };
}

export function addResource() {
  // Phase C bugfix: do not auto-assign the default timetable to new resources.
  // The user can still pick "Standard Hours" (or any other timetable) via the
  // resource form. Auto-assigning silently snaps every task start to Mon 09:00.
  state.resources.push(makeResource('New Resource', 1, 25, null));
  requestOverviewRender();
  renderResourcesTable();
  rerender();
}

export function removeResource(id) {
  if (state.resources.length <= 1) return;
  state.resources = state.resources.filter(r => r.id !== id);
  requestOverviewRender();
  renderResourcesTable();
  rerender();
}

export function saveResource(id, field, value, el = null) {
  const r = state.resources.find(r => r.id === id);
  if (!r) return;
  unmarkAiChosen(resourceFieldKey(id, field), el);
  r[field] = (field === 'count' || field === 'costPerHr') ? Number(value) : value;
  if (field === 'count') {
    r.count = clamp(Math.round(r.count || 1), 1, 5);
    r.countDistCfg = { ...defaultCountDistCfg(r.count), dist: 'Fixed' };
    unmarkAiChosen(resourceDistFieldKey(id, 'countDist', 'dist'), null, String(r.countDistCfg.dist));
    unmarkAiChosen(resourceDistFieldKey(id, 'countDist', 'mean'), null, String(r.countDistCfg.mean));
  } else if (field === 'costPerHr') {
    r.costPerHr = Math.max(0, Number(r.costPerHr) || 0);
    r.costDistCfg = { ...defaultCostDistCfg(r.costPerHr), dist: 'Fixed' };
    unmarkAiChosen(resourceDistFieldKey(id, 'costDist', 'dist'), null, String(r.costDistCfg.dist));
    unmarkAiChosen(resourceDistFieldKey(id, 'costDist', 'mean'), null, String(r.costDistCfg.mean));
  }
  if (field === 'name') {
    rerender();
  }
  requestOverviewRender();
  if (field === 'count' || field === 'costPerHr') renderResourcesTable();
}

export function saveResourceDist(id, distGroup, field, value, el = null) {
  const r = state.resources.find(x => x.id === id);
  if (!r) return;

  const cfg = distGroup === 'countDist' ? r.countDistCfg : r.costDistCfg;
  if (!cfg) return;

  unmarkAiChosen(resourceDistFieldKey(id, distGroup, field), el);
  if (field === 'dist') {
    cfg.dist = value;
    renderResourcesTable();
    return;
  }

  const num = Number(value);
  if (!Number.isFinite(num)) return;
  // Store raw value during typing — normalization deferred to commitResourceDist on blur
  cfg[field] = num;
  requestOverviewRender();
}

export function commitResourceDist(id, distGroup) {
  const r = state.resources.find(x => x.id === id);
  if (!r) return;
  const cfg = distGroup === 'countDist' ? r.countDistCfg : r.costDistCfg;
  if (!cfg) return;

  // Apply deferred normalization/clamping
  for (const f of ['mean', 'stddev', 'min', 'max', 'mode']) {
    if (distGroup === 'countDist') {
      cfg[f] = clamp(Math.round(cfg[f] || 0), 1, 5);
    } else {
      cfg[f] = Math.max(0, cfg[f] || 0);
    }
  }
  cfg.exponent = Math.max(0, Number(cfg.exponent) || 0);
  if (distGroup === 'countDist') {
    r.count = clamp(Math.round(cfg.mean || r.count || 1), 1, 5);
  } else {
    r.costPerHr = Math.max(0, Number(cfg.mean || r.costPerHr || 0));
  }

  requestOverviewRender();
  renderResourcesTable();
}

function resourceDistFields(id, distGroup, cfg, isCountDist) {
  const toVal = v => isCountDist ? Math.round(Number(v) || 0) : Number(v) || 0;
  const n = (field, val, width = 65) => {
    const cls = aiClass(resourceDistFieldKey(id, distGroup, field));
    return `<input class="${cls}" type="number" value="${toVal(val)}" min="0" style="width:${width}px" oninput="saveResourceDist(${id},'${distGroup}','${field}',this.value,this)" onblur="commitResourceDist(${id},'${distGroup}')">`;
  };
  return renderDistributionFields({
    dist: cfg.dist,
    values: cfg,
    inputFactory: n,
  });
}

export function renderResourcesTable() {
  const tbody = document.getElementById('res-tbody');
  if (!tbody) return;

  applyResourcesCollapseState();
  tbody.innerHTML = state.resources.map(r => {
    if (!r.countDistCfg) r.countDistCfg = defaultCountDistCfg(r.count);
    if (!r.costDistCfg) r.costDistCfg = defaultCostDistCfg(r.costPerHr);

    // An explicit "(none)" option represents `timetableId === null` (always
    // available — the default for new resources). Without it the select would
    // misleadingly display the first timetable while the stored value is null.
    const noneSelected = r.timetableId == null ? ' selected' : '';
    const ttOpts = `<option value=""${noneSelected}>(none — always available)</option>` +
      state.timetables.map(t =>
        `<option value="${t.id}"${t.id === r.timetableId ? ' selected' : ''}>${esc(t.name)}</option>`
      ).join('');
    const distOpts = DISTS.map(d =>
      `<option value="${d}"${d === r.countDistCfg.dist ? ' selected' : ''}>${d}</option>`
    ).join('');
    const costDistOpts = DISTS.map(d =>
      `<option value="${d}"${d === r.costDistCfg.dist ? ' selected' : ''}>${d}</option>`
    ).join('');
    return `
      <tr>
        <td><input type="text" value="${esc(r.name)}" style="width:150px"
            oninput="saveResource(${r.id},'name',this.value)"></td>
        <td class="res-dist-cell">
          <div class="res-dist-grid">
            <div class="param-group">
              <label class="param-lbl">Distribution</label>
              <select class="${aiClass(resourceDistFieldKey(r.id, 'countDist', 'dist'))}" onchange="saveResourceDist(${r.id},'countDist','dist',this.value,this)">${distOpts}</select>
            </div>
            ${resourceDistFields(r.id, 'countDist', r.countDistCfg, true)}
          </div>
        </td>
        <td class="res-dist-cell">
          <div class="res-dist-grid">
            <div class="param-group">
              <label class="param-lbl">Distribution</label>
              <select class="${aiClass(resourceDistFieldKey(r.id, 'costDist', 'dist'))}" onchange="saveResourceDist(${r.id},'costDist','dist',this.value,this)">${costDistOpts}</select>
            </div>
            ${resourceDistFields(r.id, 'costDist', r.costDistCfg, false)}
          </div>
        </td>
        <td><select onchange="saveResource(${r.id},'timetableId',this.value === '' ? null : parseInt(this.value))">${ttOpts}</select></td>
        <td><button class="tbl-btn-remove" onclick="removeResource(${r.id})"
            ${state.resources.length === 1 ? 'disabled' : ''} title="Remove">✕</button></td>
      </tr>`;
  }).join('');
  requestOverviewRender();
}

function applyResourcesCollapseState() {
  const body = document.getElementById('resources-body');
  const btn  = document.getElementById('res-toggle-btn');
  const summ = document.getElementById('resources-summary');
  if (!body) return;
  body.classList.toggle('hidden', state.resourcesCollapsed);
  if (btn) btn.classList.toggle('collapsed', state.resourcesCollapsed);
  if (summ) {
    const count = state.resources.length;
    const plural = count === 1 ? 'resource' : 'resources';
    summ.textContent = state.resourcesCollapsed ? `${count} ${plural}` : '';
  }
}

export function toggleResourcesSection() {
  state.resourcesCollapsed = !state.resourcesCollapsed;
  applyResourcesCollapseState();
}

// Expose functions globally for onclick handlers
globalThis.addResource = addResource;
globalThis.removeResource = removeResource;
globalThis.saveResource = saveResource;
globalThis.saveResourceDist = saveResourceDist;
globalThis.commitResourceDist = commitResourceDist;
globalThis.toggleResourcesSection = toggleResourcesSection;
