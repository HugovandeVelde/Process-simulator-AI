// database.js — renders the Database inspection page.
// Plain browser-side module, no framework, no bundler.

import { initHealthPills } from './health-pill.js?v=token-usage-1';

// Page-only bootstrap (initHealthPills + the wireXxx calls + initial poll)
// is gated by the #db-hero sentinel at the bottom of this file. The
// helper-test pattern imports this module for its pure functions and
// would otherwise pick up global listeners + a stale fetch.

// ─────────────────────────────────────────────────────────────────────────────
// DOM handles
// ─────────────────────────────────────────────────────────────────────────────

const el = {
  heroEvents:       document.getElementById('hero-events'),
  heroPrefs:        document.getElementById('hero-prefs'),
  heroCorrections:  document.getElementById('hero-corrections'),
  heroRecent:       document.getElementById('hero-recent'),
  heroStatus:       document.getElementById('hero-status'),
  chroma:           document.getElementById('db-chroma'),
  insights:         document.getElementById('db-insights'),
  chartDaily:       document.getElementById('db-chart-daily'),
  chartTopEntities: document.getElementById('db-chart-top-entities'),
  chartFieldKinds:  document.getElementById('db-chart-field-kinds'),
  prefs:            document.getElementById('db-prefs'),
  prefsCount:       document.getElementById('db-prefs-count'),
  events:           document.getElementById('db-events'),
  eventsCount:      document.getElementById('db-events-count'),
  showAll:          document.getElementById('db-events-show-all'),
  clearBtn:         document.getElementById('db-clear-btn'),
  clearStatus:      document.getElementById('db-clear-status'),
};

let allEventRows = [];
let showingAll = false;
let clearInFlight = false;

// Polling for live ChromaDB reachability. The /api/chroma/status endpoint
// does a live heartbeat probe on each request, so re-fetching every few
// seconds keeps the card in sync with the actual server state.
const STATUS_POLL_MS = 5000;
let _statusPollTimer = null;

// ─────────────────────────────────────────────────────────────────────────────
// Formatting helpers
// ─────────────────────────────────────────────────────────────────────────────

function formatBytes(n) {
  if (n == null || Number.isNaN(n)) return '–';
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  if (n < 1024 * 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)} MB`;
  return `${(n / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

function formatNumber(n) {
  if (n == null || Number.isNaN(n)) return '–';
  return Number(n).toLocaleString();
}

export function formatDate(iso) {
  if (!iso) return '–';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return d.toLocaleString(undefined, {
    year: 'numeric', month: 'short', day: '2-digit',
    hour: '2-digit', minute: '2-digit',
  });
}

const RELATIVE_TIME_UNITS = [
  [1000 * 60 * 60 * 24 * 365, 'year'],
  [1000 * 60 * 60 * 24 * 30, 'month'],
  [1000 * 60 * 60 * 24 * 7, 'week'],
  [1000 * 60 * 60 * 24, 'day'],
  [1000 * 60 * 60, 'hour'],
  [1000 * 60, 'minute'],
];

export function pluralize(n, unit) {
  const suffix = n === 1 ? '' : 's';
  return `${n} ${unit}${suffix}`;
}

export function relativeTime(iso) {
  if (!iso) return '';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return '';
  const diff = Date.now() - d.getTime();
  const abs = Math.abs(diff);
  const past = diff >= 0;
  for (const [ms, label] of RELATIVE_TIME_UNITS) {
    if (abs >= ms) {
      const phrase = pluralize(Math.floor(abs / ms), label);
      return past ? `${phrase} ago` : `in ${phrase}`;
    }
  }
  return past ? 'just now' : 'in a moment';
}

export function spanDays(oldestIso, newestIso) {
  if (!oldestIso || !newestIso) return '–';
  const a = new Date(oldestIso).getTime();
  const b = new Date(newestIso).getTime();
  if (Number.isNaN(a) || Number.isNaN(b)) return '–';
  const days = Math.max(1, Math.round((b - a) / (1000 * 60 * 60 * 24)));
  return `${days} day${days === 1 ? '' : 's'}`;
}

// ─────────────────────────────────────────────────────────────────────────────
// DOM helpers
// ─────────────────────────────────────────────────────────────────────────────

function clear(node) {
  while (node.firstChild) {
    node.firstChild.remove();
  }
  return node;
}

function tag(name, attrs = {}, text = null) {
  const n = document.createElement(name);
  for (const [k, v] of Object.entries(attrs)) {
    if (k === 'class') n.className = v;
    else if (k === 'style') n.setAttribute('style', v);
    else if (k.startsWith('data-')) n.setAttribute(k, v);
    else n[k] = v;
  }
  if (text != null) n.textContent = String(text);
  return n;
}

const DOT_CLASS_BY_LEVEL = {
  ok: 'db-dot db-dot-ok',
  warn: 'db-dot db-dot-warn',
};

function dot(level) {
  const cls = DOT_CLASS_BY_LEVEL[level] ?? 'db-dot db-dot-err';
  return tag('span', { class: cls });
}

function dl(pairs) {
  const root = tag('dl', { class: 'db-dl' });
  for (const [label, value] of pairs) {
    root.appendChild(tag('dt', {}, label));
    const dd = tag('dd');
    if (value instanceof Node) dd.appendChild(value);
    else dd.textContent = value == null ? '–' : String(value);
    root.appendChild(dd);
  }
  return root;
}

function yesNo(flag) {
  const span = tag('span');
  span.appendChild(dot(flag ? 'ok' : 'err'));
  span.appendChild(tag('span', {}, flag ? 'Yes' : 'No'));
  return span;
}

function errorBanner(message) {
  return tag('div', { class: 'db-error-banner' }, message);
}

// ─────────────────────────────────────────────────────────────────────────────
// Hero strip
// ─────────────────────────────────────────────────────────────────────────────

function updateHeroStatus(chroma) {
  clear(el.heroStatus);
  if (!chroma) {
    el.heroStatus.appendChild(dot('err'));
    el.heroStatus.appendChild(tag('span', {}, 'Offline'));
    updateClearButtonEnabled(null);
    return;
  }
  const ready = chroma.collections_ready && chroma.heartbeat_ok;
  let level;
  let label;
  if (ready) {
    level = 'ok';
    label = 'Connected';
  } else if (chroma.heartbeat_ok) {
    level = 'warn';
    label = 'Degraded';
  } else {
    level = 'err';
    label = 'Offline';
  }
  el.heroStatus.appendChild(dot(level));
  el.heroStatus.appendChild(tag('span', {}, label));
  updateClearButtonEnabled(chroma);
}

// The button must not flip to enabled while a clear is in flight, even if
// the 5-second poll fires mid-request. `clearInFlight` guards that race.
function updateClearButtonEnabled(chroma) {
  if (!el.clearBtn || clearInFlight) return;
  const healthy = Boolean(chroma?.heartbeat_ok && chroma?.collections_ready);
  el.clearBtn.disabled = !healthy;
}

function updateHeroCounts(prefs, events) {
  const totalCorrections = prefs
    ? prefs.rows.reduce((s, r) => s + (r.correction_count || 0), 0)
    : null;

  const sevenDaysAgo = Date.now() - 7 * 24 * 60 * 60 * 1000;
  const recentEvents = events
    ? events.rows.filter(r => new Date(r.timestamp).getTime() >= sevenDaysAgo).length
    : null;

  el.heroEvents.textContent        = events ? formatNumber(events.count) : '–';
  el.heroPrefs.textContent         = prefs  ? formatNumber(prefs.count)  : '–';
  el.heroCorrections.textContent   = totalCorrections == null ? '–' : formatNumber(totalCorrections);
  el.heroRecent.textContent        = recentEvents == null ? '–' : formatNumber(recentEvents);
}

// ─────────────────────────────────────────────────────────────────────────────
// Status cards
// ─────────────────────────────────────────────────────────────────────────────

function renderChromaCard(chroma) {
  clear(el.chroma);
  if (!chroma) {
    el.chroma.appendChild(errorBanner('ChromaDB status could not be loaded.'));
    return;
  }
  const reachable = yesNo(Boolean(chroma.heartbeat_ok));
  const ready = yesNo(Boolean(chroma.collections_ready));

  el.chroma.appendChild(dl([
    ['Reachable',         reachable],
    ['Collections ready', ready],
    ['URL',               tag('span', { class: 'db-mono' }, chroma.chroma_url)],
    ['Tenant / database', `${chroma.tenant} / ${chroma.database}`],
    ['Embedding model',   chroma.embedding_model || '(none)'],
    ['Embedding dims',    chroma.embedding_native_dim == null
      ? `${chroma.embedding_target_dim}`
      : `${chroma.embedding_native_dim} → ${chroma.embedding_target_dim}`],
    ['Events collection', tag('span', { class: 'db-mono' }, chroma.events_collection || '(none)')],
    ['Preferences coll.', tag('span', { class: 'db-mono' }, chroma.preferences_collection || '(none)')],
    ['Failed embeddings', formatNumber(chroma.failed_embeddings_since_start)],
  ]));

  const now = new Date();
  const stamp = now.toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit', second: '2-digit' });
  el.chroma.appendChild(tag('div', { class: 'db-chart-caption' },
    `Live — last checked ${stamp} (refreshes every ${Math.round(STATUS_POLL_MS / 1000)}s)`));
}

// ─────────────────────────────────────────────────────────────────────────────
// Insights (derived client-side)
// ─────────────────────────────────────────────────────────────────────────────

function renderInsights(prefs, events) {
  clear(el.insights);
  const pRows = prefs?.rows ?? [];
  const eRows = events?.rows ?? [];

  if (pRows.length === 0 && eRows.length === 0) {
    el.insights.appendChild(tag('div', { class: 'db-empty' }, 'No data available yet — record a few corrections to see stats.'));
    return;
  }

  // Preference-derived
  const topPref = pRows.reduce((best, r) => (!best || r.correction_count > best.correction_count) ? r : best, null);
  const fieldKindCounts = new Map();
  for (const r of pRows) {
    fieldKindCounts.set(r.field_kind, (fieldKindCounts.get(r.field_kind) || 0) + 1);
  }
  const topFieldKind = [...fieldKindCounts.entries()].sort((a, b) => b[1] - a[1])[0];

  // Event-derived
  const uniqueProcesses = new Set(eRows.map(r => r.process_title).filter(Boolean)).size;
  const uniqueModels    = new Set(eRows.map(r => r.model_name).filter(Boolean)).size;
  const timestamps      = eRows.map(r => r.timestamp).filter(Boolean).sort();
  const oldest          = timestamps[0] || null;
  const newest          = timestamps[timestamps.length - 1] || null;

  const topPrefNode = topPref
    ? tag('span', {}, `${topPref.entity_name} (${topPref.field_kind}) · ${formatNumber(topPref.correction_count)} corrections`)
    : '–';

  let topFieldKindNode = '–';
  if (topFieldKind) {
    const suffix = topFieldKind[1] === 1 ? 'y' : 'ies';
    topFieldKindNode = `${topFieldKind[0]} (${topFieldKind[1]} entit${suffix})`;
  }

  const oldestNode = oldest
    ? tag('span', {}, `${formatDate(oldest)} · ${relativeTime(oldest)}`)
    : '–';

  const newestNode = newest
    ? tag('span', {}, `${formatDate(newest)} · ${relativeTime(newest)}`)
    : '–';

  el.insights.appendChild(dl([
    ['Most-corrected',    topPrefNode],
    ['Most common field', topFieldKindNode],
    ['Unique processes',  formatNumber(uniqueProcesses)],
    ['Unique AI models',  formatNumber(uniqueModels)],
    ['Data spans',        spanDays(oldest, newest)],
    ['Oldest event',      oldestNode],
    ['Most recent event', newestNode],
  ]));
}

// ─────────────────────────────────────────────────────────────────────────────
// Charts
// ─────────────────────────────────────────────────────────────────────────────

const SVG_NS = 'http://www.w3.org/2000/svg';

function svgEl(name, attrs = {}) {
  const n = document.createElementNS(SVG_NS, name);
  for (const [k, v] of Object.entries(attrs)) n.setAttribute(k, String(v));
  return n;
}

function renderDailyBars(events, container) {
  clear(container);
  const days = 30;
  const today = new Date();
  today.setHours(0, 0, 0, 0);

  const buckets = new Array(days).fill(0);
  const bucketDates = new Array(days);
  for (let i = 0; i < days; i++) {
    const d = new Date(today);
    d.setDate(d.getDate() - (days - 1 - i));
    bucketDates[i] = d;
  }
  for (const ev of events) {
    if (!ev.timestamp) continue;
    const t = new Date(ev.timestamp);
    if (Number.isNaN(t.getTime())) continue;
    const diffDays = Math.floor((today.getTime() - t.getTime()) / (1000 * 60 * 60 * 24));
    const idx = days - 1 - diffDays;
    if (idx >= 0 && idx < days) buckets[idx] += 1;
  }

  const total = buckets.reduce((a, b) => a + b, 0);
  if (total === 0) {
    container.appendChild(tag('div', { class: 'db-empty' }, 'No events in the last 30 days.'));
    return;
  }

  const max = Math.max(1, ...buckets);
  const W = 800, H = 180;
  const padL = 32, padR = 12, padT = 12, padB = 28;
  const plotW = W - padL - padR;
  const plotH = H - padT - padB;
  const stride = plotW / days;
  const barW = stride * 0.75;

  const svg = svgEl('svg', {
    class: 'db-chart',
    viewBox: `0 0 ${W} ${H}`,
    preserveAspectRatio: 'xMidYMid meet',
    role: 'img',
    'aria-label': `Events per day over the last ${days} days`,
  });

  // Y gridlines + labels at 0, max/2, max
  for (const frac of [0, 0.5, 1]) {
    const y = padT + plotH - plotH * frac;
    svg.appendChild(svgEl('line', {
      class: 'grid', x1: padL, x2: W - padR, y1: y, y2: y,
    }));
    const label = svgEl('text', {
      class: 'axis-label',
      x: padL - 6, y: y + 3,
      'text-anchor': 'end',
    });
    label.textContent = String(Math.round(max * frac));
    svg.appendChild(label);
  }

  // Bars
  buckets.forEach((count, i) => {
    if (count === 0) return;
    const x = padL + (i * stride) + (stride - barW) / 2;
    const h = Math.max(1, (count / max) * plotH);
    const y = padT + plotH - h;
    const rect = svgEl('rect', {
      class: 'bar',
      x, y, width: barW, height: h, rx: 1,
    });
    const titleEl = svgEl('title');
    titleEl.textContent = `${bucketDates[i].toLocaleDateString(undefined, { month: 'short', day: 'numeric' })}: ${count} event${count === 1 ? '' : 's'}`;
    rect.appendChild(titleEl);
    svg.appendChild(rect);
  });

  // Baseline
  svg.appendChild(svgEl('line', {
    class: 'baseline',
    x1: padL, x2: W - padR, y1: padT + plotH, y2: padT + plotH,
  }));

  // X-axis date labels — every 5 days plus the last day
  const tickIndices = new Set([days - 1]);
  for (let i = 0; i < days; i += 5) tickIndices.add(i);
  for (const i of tickIndices) {
    const x = padL + (i * stride) + stride / 2;
    const label = svgEl('text', {
      class: 'axis-label',
      x, y: H - padB + 14,
      'text-anchor': 'middle',
    });
    label.textContent = bucketDates[i].toLocaleDateString(undefined, { month: 'short', day: 'numeric' });
    svg.appendChild(label);
  }

  container.appendChild(svg);

  const activeDays = buckets.filter(c => c > 0).length;
  const peak = Math.max(...buckets);
  container.appendChild(tag('div', { class: 'db-chart-caption' },
    `${formatNumber(total)} events across ${activeDays} active day${activeDays === 1 ? '' : 's'} · peak ${peak} in one day.`));
}

function renderHorizontalBars(items, container, { maxRows = 10, emptyMessage = 'No data.' } = {}) {
  clear(container);
  if (!items || items.length === 0) {
    container.appendChild(tag('div', { class: 'db-empty' }, emptyMessage));
    return;
  }
  const rows = items.slice(0, maxRows);
  const max = Math.max(1, ...rows.map(r => r.value));
  const root = tag('div', { class: 'db-hbar' });
  for (const row of rows) {
    const line = tag('div', { class: 'db-hbar-row' });

    const label = tag('div', { class: 'db-hbar-label' });
    label.appendChild(document.createTextNode(row.label));
    if (row.sublabel) {
      label.appendChild(tag('span', { class: 'db-hbar-sublabel' }, row.sublabel));
    }
    line.appendChild(label);

    const track = tag('div', { class: 'db-hbar-track' });
    const fill = tag('div', { class: 'db-hbar-fill', style: `width:${(row.value / max * 100).toFixed(1)}%` });
    track.appendChild(fill);
    line.appendChild(track);

    line.appendChild(tag('div', { class: 'db-hbar-value' }, formatNumber(row.value)));

    root.appendChild(line);
  }
  container.appendChild(root);
}

function renderChartTopEntities(prefs, container) {
  const rows = prefs?.rows ?? [];
  const items = [...rows]
    .sort((a, b) => (b.correction_count || 0) - (a.correction_count || 0))
    .slice(0, 10)
    .map(p => ({
      label: p.entity_name || '(unnamed)',
      sublabel: p.field_kind || '',
      value: p.correction_count || 0,
    }));
  renderHorizontalBars(items, container, { emptyMessage: 'No preferences stored yet.' });
}

function renderChartFieldKinds(prefs, container) {
  const rows = prefs?.rows ?? [];
  const totals = new Map();
  for (const p of rows) {
    const key = p.field_kind || '(unknown)';
    totals.set(key, (totals.get(key) || 0) + (p.correction_count || 0));
  }
  const items = [...totals.entries()]
    .map(([label, value]) => ({ label, value }))
    .sort((a, b) => b.value - a.value);
  renderHorizontalBars(items, container, { emptyMessage: 'No preferences stored yet.' });
}

// ─────────────────────────────────────────────────────────────────────────────
// Preferences table
// ─────────────────────────────────────────────────────────────────────────────

function buildTable(headers) {
  const wrap = tag('div', { class: 'db-overflow-x' });
  const table = tag('table', { class: 'db-table' });
  const thead = tag('thead');
  const headerRow = tag('tr');
  for (const h of headers) headerRow.appendChild(tag('th', {}, h));
  thead.appendChild(headerRow);
  table.appendChild(thead);
  const tbody = tag('tbody');
  table.appendChild(tbody);
  wrap.appendChild(table);
  return { wrap, tbody, columnCount: headers.length };
}

// Make an expandable table row keyboard-accessible and announce its state
// to assistive tech. Click anywhere on the row, Enter, or Space all toggle
// the collapsed/expanded state, and `aria-expanded` stays in sync so screen
// readers can narrate it.
//
// Known trade-off: we set tabIndex=0 on every row, so a table with many
// rows becomes a lot of tab stops. A roving tabindex pattern (one row
// focusable at a time, arrow keys navigate) would be cleaner — deferred.
export function attachRowToggle(mainRow) {
  const syncExpandedState = () => {
    mainRow.setAttribute(
      'aria-expanded',
      String(mainRow.classList.contains('is-open'))
    );
  };
  const toggle = () => {
    mainRow.classList.toggle('is-open');
    syncExpandedState();
  };
  if (!mainRow.hasAttribute('tabindex')) mainRow.tabIndex = 0;
  syncExpandedState();
  mainRow.addEventListener('click', toggle);
  mainRow.addEventListener('keydown', (event) => {
    if (event.key === 'Enter' || event.key === ' ') {
      event.preventDefault();
      toggle();
    }
  });
}

function barCell(value, max) {
  const td = tag('td', { class: 'db-bar-cell db-num' }, formatNumber(value));
  const width = max > 0 ? Math.max(4, Math.round((value / max) * 100)) : 0;
  td.appendChild(tag('span', { class: 'db-bar', style: `width:${width}%` }));
  return td;
}

function renderPrefsTable(rows) {
  if (rows.length === 0) return tag('div', { class: 'db-empty' }, 'No preferences stored yet.');

  const { wrap, tbody, columnCount } = buildTable([
    'Entity', 'Field', 'Corrections', 'Preferred value', 'Last seen',
  ]);

  const max = rows.reduce((m, r) => Math.max(m, r.correction_count || 0), 0);

  for (const r of rows) {
    const row = tag('tr', { class: 'db-row' });

    const entityTd = tag('td');
    entityTd.appendChild(tag('div', {}, r.entity_name || '(unnamed)'));
    if (r.entity_type) entityTd.appendChild(tag('div', { class: 'db-muted', style: 'font-size:0.75rem' }, r.entity_type));
    row.appendChild(entityTd);

    row.appendChild(tag('td', {}, r.field_kind || '–'));
    row.appendChild(barCell(r.correction_count || 0, max));

    // Build the preferred-value <td> element-style so the muted span actually
    // renders with its class. (Previously this was a one-liner that grabbed
    // `.textContent` off a freshly-constructed span, which collapsed to plain
    // text and dropped the db-muted styling.)
    const preferredTd = tag('td');
    if (r.preferred_value) {
      preferredTd.appendChild(document.createTextNode(r.preferred_value));
    } else {
      preferredTd.appendChild(tag('span', { class: 'db-muted' }, '(none)'));
    }
    row.appendChild(preferredTd);

    const seenTd = tag('td', {}, formatDate(r.last_seen_at));
    if (r.last_seen_at) seenTd.appendChild(tag('span', { class: 'db-relative' }, relativeTime(r.last_seen_at)));
    row.appendChild(seenTd);

    attachRowToggle(row);
    tbody.appendChild(row);

    // Details row
    const detailsRow = tag('tr', { class: 'db-row-details' });
    const detailsTd = tag('td');
    detailsTd.colSpan = columnCount;
    const scopeConfidenceSuffix = r.scope_confidence == null
      ? ''
      : ` (confidence ${r.scope_confidence.toFixed(2)})`;
    const scopeText = `${r.scope}${scopeConfidenceSuffix}`;
    detailsTd.appendChild(dl([
      ['Match key',          tag('span', { class: 'db-mono' }, r.match_key)],
      ['Process title',      r.process_title || '(n/a)'],
      ['Scope',              scopeText],
      ['Average confidence', r.avg_confidence == null ? '–' : r.avg_confidence.toFixed(2)],
      ['Variance score',     r.variance_score == null ? '–' : r.variance_score.toFixed(2)],
      ['Retrieval count',    formatNumber(r.retrieval_count)],
      ['Source processes',   (r.source_process_titles || []).join(', ') || '(none)'],
    ]));
    detailsRow.appendChild(detailsTd);
    tbody.appendChild(detailsRow);
  }

  return wrap;
}

async function loadPreferences() {
  try {
    const res = await fetch('/api/learnings/preferences');
    if (!res.ok) {
      const text = await res.text();
      clear(el.prefs).appendChild(errorBanner(`Error ${res.status}: ${text || 'failed to load preferences'}`));
      return null;
    }
    const data = await res.json();
    const sorted = [...data.rows].sort((a, b) => (b.correction_count || 0) - (a.correction_count || 0));
    el.prefsCount.textContent = formatNumber(data.count);
    clear(el.prefs).appendChild(renderPrefsTable(sorted));
    return { count: data.count, rows: sorted };
  } catch (err) {
    clear(el.prefs).appendChild(errorBanner(`Failed to load preferences: ${err.message}`));
    return null;
  }
}

// ─────────────────────────────────────────────────────────────────────────────
// Events table
// ─────────────────────────────────────────────────────────────────────────────

function renderEventsTable(rows) {
  if (rows.length === 0) return tag('div', { class: 'db-empty' }, 'No events recorded yet.');

  const { wrap, tbody, columnCount } = buildTable([
    'When', 'Process', 'Entity', 'Field', 'AI → User',
  ]);

  for (const r of rows) {
    const row = tag('tr', { class: 'db-row' });

    const whenTd = tag('td');
    whenTd.appendChild(tag('div', {}, formatDate(r.timestamp)));
    if (r.timestamp) whenTd.appendChild(tag('div', { class: 'db-muted', style: 'font-size:0.75rem' }, relativeTime(r.timestamp)));
    row.appendChild(whenTd);

    row.appendChild(tag('td', {}, r.process_title || '(n/a)'));

    const entityTd = tag('td');
    entityTd.appendChild(tag('div', {}, r.entity_name || '(unnamed)'));
    if (r.entity_type) entityTd.appendChild(tag('div', { class: 'db-muted', style: 'font-size:0.75rem' }, r.entity_type));
    row.appendChild(entityTd);

    row.appendChild(tag('td', {}, r.field_kind || r.field_label || '–'));

    const delta = tag('td', { class: 'db-ai-user' });
    delta.appendChild(tag('span', { class: 'db-ai' }, r.ai_value || '∅'));
    delta.appendChild(tag('span', { class: 'db-arrow' }, '→'));
    delta.appendChild(tag('span', { class: 'db-user' }, r.user_value || '∅'));
    row.appendChild(delta);

    attachRowToggle(row);
    tbody.appendChild(row);

    // Details row
    const detailsRow = tag('tr', { class: 'db-row-details' });
    const detailsTd = tag('td');
    detailsTd.colSpan = columnCount;

    const reasoning = tag('div');
    reasoning.appendChild(tag('div', { class: 'db-muted', style: 'font-size:0.75rem;margin-bottom:0.25rem' }, 'Reasoning'));
    reasoning.appendChild(tag('div', { style: 'white-space:pre-wrap' }, r.reasoning || '(none)'));
    detailsTd.appendChild(reasoning);

    detailsTd.appendChild(tag('div', { style: 'height:0.75rem' }));
    detailsTd.appendChild(dl([
      ['Change kind',      r.change_kind || '–'],
      ['Change magnitude', r.change_magnitude == null ? '–' : r.change_magnitude.toFixed(2)],
      ['Confidence',       r.confidence == null ? '–' : r.confidence.toFixed(2)],
      ['Model',            r.model_name || '(unknown)'],
      ['Field key',        tag('span', { class: 'db-mono' }, r.field_key)],
      ['Match key',        tag('span', { class: 'db-mono' }, r.match_key)],
      ['Idempotency key',  tag('span', { class: 'db-mono' }, r.idempotency_key)],
      ['Event id',         tag('span', { class: 'db-mono' }, r.event_id)],
    ]));

    detailsRow.appendChild(detailsTd);
    tbody.appendChild(detailsRow);
  }

  return wrap;
}

function paintEvents() {
  const slice = showingAll ? allEventRows : allEventRows.slice(0, 50);
  clear(el.events).appendChild(renderEventsTable(slice));
  el.showAll.textContent = showingAll ? 'Show recent 50' : 'Show all';
  el.showAll.disabled = allEventRows.length <= 50;
}

async function loadEvents() {
  try {
    const res = await fetch('/api/learnings/events');
    if (!res.ok) {
      const text = await res.text();
      clear(el.events).appendChild(errorBanner(`Error ${res.status}: ${text || 'failed to load events'}`));
      el.showAll.disabled = true;
      return null;
    }
    const data = await res.json();
    allEventRows = [...data.rows].sort((a, b) => {
      if (!a.timestamp && !b.timestamp) return 0;
      if (!a.timestamp) return 1;
      if (!b.timestamp) return -1;
      if (a.timestamp < b.timestamp) return 1;
      if (a.timestamp > b.timestamp) return -1;
      return 0;
    });
    el.eventsCount.textContent = formatNumber(data.count);
    paintEvents();
    return { count: data.count, rows: allEventRows };
  } catch (err) {
    clear(el.events).appendChild(errorBanner(`Failed to load events: ${err.message}`));
    el.showAll.disabled = true;
    return null;
  }
}

function wireShowAllButton() {
  el.showAll.addEventListener('click', () => {
    showingAll = !showingAll;
    paintEvents();
  });
}

function wireClearButton() {
  el.clearBtn.addEventListener('click', async () => {
    if (!confirm('Clear the entire database?\nThis removes all learned preferences and events.')) return;
    if (!confirm('This is permanent and cannot be undone. Proceed?')) return;

    clearInFlight = true;
    el.clearBtn.disabled = true;
    el.clearStatus.textContent = 'Clearing…';
    try {
      const res = await fetch('/api/chroma/clear', { method: 'POST' });
      if (!res.ok) {
        const text = await res.text();
        el.clearStatus.textContent = `Error ${res.status}: ${text || 'clear failed'}`;
        return;
      }
      const data = await res.json();
      el.clearStatus.textContent =
        `Cleared ${data.events_deleted} event${data.events_deleted === 1 ? '' : 's'} and ` +
        `${data.preferences_deleted} preference${data.preferences_deleted === 1 ? '' : 's'}.`;
      await init();
    } catch (err) {
      el.clearStatus.textContent = `Failed: ${err.message}`;
    } finally {
      clearInFlight = false;
      // Refresh the status card once so the button state reflects current Chroma health
      // immediately, without waiting up to 5 s for the next poll.
      loadStatusBlock();
    }
  });
}

// ─────────────────────────────────────────────────────────────────────────────
// Orchestration
// ─────────────────────────────────────────────────────────────────────────────

// In-flight guard so overlapping callers share one fetch rather than piling
// up. The status endpoint is hit from four places (init, the 5 s interval,
// the visibility-change handler, and the clear button's finally block); if
// the backend is slow the interval could otherwise fire a new request on top
// of an in-progress one every 5 s, and the later-completing response could
// race past the earlier one to overwrite the UI. Returning the same promise
// to every concurrent caller means nobody is short-changed (e.g., the tab
// returning to focus mid-poll still gets the same fresh result) without
// issuing a redundant fetch.
let _statusFetchPromise = null;

async function loadStatusBlock() {
  if (_statusFetchPromise) return _statusFetchPromise;
  _statusFetchPromise = (async () => {
    let chroma = null;
    try {
      const res = await fetch('/api/chroma/status');
      if (res.ok) chroma = await res.json();
    } catch (err) {
      console.warn('loadStatusBlock: /api/chroma/status fetch failed', err);
      chroma = null;
    }
    renderChromaCard(chroma);
    updateHeroStatus(chroma);
    return { chroma };
  })().finally(() => {
    _statusFetchPromise = null;
  });
  return _statusFetchPromise;
}

async function init() {
  const [, prefs, events] = await Promise.all([
    loadStatusBlock(),
    loadPreferences(),
    loadEvents(),
  ]);
  updateHeroCounts(prefs, events);
  renderInsights(prefs, events);
  renderDailyBars(events?.rows ?? [], el.chartDaily);
  renderChartTopEntities(prefs, el.chartTopEntities);
  renderChartFieldKinds(prefs, el.chartFieldKinds);
}

function startStatusPolling() {
  if (_statusPollTimer) return;
  _statusPollTimer = setInterval(() => { loadStatusBlock(); }, STATUS_POLL_MS);
}

function stopStatusPolling() {
  if (_statusPollTimer) {
    clearInterval(_statusPollTimer);
    _statusPollTimer = null;
  }
}

function wireLifecycleHooks() {
  document.addEventListener('visibilitychange', () => {
    if (document.hidden) {
      stopStatusPolling();
    } else {
      loadStatusBlock();      // fetch immediately on return so the card isn't stale
      startStatusPolling();
    }
  });
  window.addEventListener('beforeunload', stopStatusPolling);
}

// Sentinel check: everything below runs only on the real Database page,
// detected via the #db-hero container. Vitest imports this module with an
// empty document when testing pure helpers — skipping these side effects
// keeps those tests free of null-deref crashes (buttons don't exist) and
// of global listener leaks into the test jsdom.
if (typeof document !== 'undefined' && document.getElementById('db-hero')) {
  initHealthPills();
  wireShowAllButton();
  wireClearButton();
  wireLifecycleHooks();
  try {
    await init();
    startStatusPolling();
  } catch (err) {
    console.error('database page init failed', err);
  }
}
