// ─────────────────────────────────────────────────────
// Main entry point
// ─────────────────────────────────────────────────────
import { initBpmnViewerHandlers, fitBpmnDiagram, resetBpmnView, renderBpmn } from './bpmn-viewer.js?v=token-usage-1';
import { initFileUploadHandlers, doUpload, copyAnalysis, downloadAnalysis, resetAnalysisPanel, paintAnalysisBody } from './upload.js?v=token-usage-1';
import { initModelPicker } from './model-picker.js?v=token-usage-1';
import { doAiDecide, doSimulate, stopSimulation, copyResults, resetSimulationPanel, renderTokenUsagePanel } from './simulation.js?v=token-usage-1';
import { initDebugFromUrl, debugLog } from './debug.js?v=token-usage-1';
import { state, clearAllAiChosen, loadPersistedState, clearPersistedState, flushPersistedState, syncGeneralAiHighlights } from './state.js?v=token-usage-1';
import { show, md2html, wrapResultsSections } from './utils.js?v=token-usage-1';
import { renderTimetablesTable } from './timetables.js?v=token-usage-1';
import { renderResourcesTable } from './resources.js?v=token-usage-1';
import { renderDiagramObjects } from './diagram-objects.js?v=token-usage-1';
import { requestOverviewRender } from './overview.js?v=token-usage-1';
import { initHealthPills } from './health-pill.js?v=token-usage-1';
// Import remaining module files to ensure global functions are exposed
import './tasks.js?v=token-usage-1';
import './gateways.js?v=token-usage-1';

// Initialize on load
const debugEnabled = initDebugFromUrl();
console.info(`[ps-debug] frontend ${debugEnabled ? 'enabled' : 'disabled'} (use ?debug=1)`);
debugLog('main', 'Bootstrapping frontend');
initFileUploadHandlers();
initBpmnViewerHandlers();
initHealthPills();
// Restore prior session state (model, analysis, params) from sessionStorage
// BEFORE initModelPicker — model picker writes to state and we don't want it
// to race with the restore-time field assignments. The restore pipeline is
// synchronous; only the BPMN paint is async, and it's fired-and-forgotten
// inside (see `restoreFromPersistedState`).
restoreFromPersistedState();
initModelPicker();
// Defer page-height sync until DOM is fully parsed and styles applied.
queueMicrotask(() => {
  setupTrackHeightObserver();
  syncTrackHeight();
});

// Flush the debounced save synchronously when the page is being unloaded or
// backgrounded. Settings is a full-page navigation (`<a href="/settings">`),
// so without this a user who clicks Settings within ~400 ms of the last edit
// would lose it. `pagehide` covers navigation + BFCache eviction; the
// `visibilitychange→hidden` fallback covers mobile Safari, which doesn't
// always fire `pagehide` on tab switches.
window.addEventListener('pagehide', flushPersistedState);
document.addEventListener('visibilitychange', () => {
  if (document.visibilityState === 'hidden') flushPersistedState();
});

// ─────────────────────────────────────────────────────
// Session-state restore
// ─────────────────────────────────────────────────────
function restoreFromPersistedState() {
  const result = loadPersistedState();
  if (!result) return;

  try {
    // BPMN diagram — renderBpmn handles empty-string as a no-op and toggles
    // bpmn-card visibility itself. When the persisted blob is degraded the
    // raw_xml was dropped; an empty render leaves the card hidden.
    // Fire-and-forget: the rest of the restore pipeline (param tables,
    // results, banner) doesn't depend on the BPMN paint completing, so we
    // don't await. Errors land in console.warn rather than crashing the rest.
    const xml = state.model?.raw_xml || state.currentBpmnXml || '';
    if (xml) {
      renderBpmn(xml).catch((err) => console.warn('[persist] BPMN restore failed:', err));
    }

    // Restore the throughput input value from the persisted ParameterSet
    // BEFORE requestOverviewRender (which reads `#gen-throughput.value` for
    // its summary line) and BEFORE syncGeneralAiHighlights (which only toggles
    // the class — it doesn't set the value). Without this, the input would
    // show its HTML default after restore even though the AI-chosen highlight
    // claims it was set by the AI.
    const throughputEl = document.getElementById('gen-throughput');
    if (throughputEl && state.lastParameterSet?.throughput_per_hour != null) {
      throughputEl.value = String(state.lastParameterSet.throughput_per_hour);
    }

    // Parameter tables — these read directly from `state.timetables`,
    // `state.resources`, `state.taskCfg` so no additional seeding is needed.
    renderTimetablesTable();
    renderResourcesTable();
    renderDiagramObjects();
    requestOverviewRender();
    // Reapply the ai-chosen / user-overridden class on `#gen-throughput`. The
    // table renderers above handle their own elements via `aiClass(key)`, but
    // `#gen-throughput` is standalone and only `syncGeneralAiHighlights` sees it.
    syncGeneralAiHighlights();

    if (state.lastAnalysisText) {
      paintAnalysisBody(state.lastAnalysisText);
    }

    if (state.lastResultsText) {
      const resultsBody = document.getElementById('results-body');
      if (resultsBody) resultsBody.innerHTML = wrapResultsSections(md2html(state.lastResultsText));
      show('results-card');
      // The page-3 placeholder is "no results yet"; hide it when we have prior results.
      const resultsPlaceholder = document.getElementById('results-placeholder');
      if (resultsPlaceholder) resultsPlaceholder.classList.add('hidden');
      // Token-counting: re-render the cost panel (below the restored results)
      // from the now-persisted per-phase counts.
      renderTokenUsagePanel();
    }

    if (state.model) {
      show('params-card');
      show('actions-card');
      // The page-2 placeholder is "no model yet"; hide it when a model is restored.
      const paramsPlaceholder = document.getElementById('params-placeholder');
      if (paramsPlaceholder) paramsPlaceholder.classList.add('hidden');
    }

    // A 'failed' status during this restore path is unreachable: loadPersistedState
    // only writes 'ok'/'degraded', and a fully-failed prior save left no envelope
    // to load. We only surface the degraded case here; same-session save failures
    // would need their own UI surface to be visible across navigation.
    if (result.degraded) showQuotaBanner();
  } catch (err) {
    console.warn('[persist] restore render pipeline failed:', err);
  }
}

function showQuotaBanner() {
  const banner = document.getElementById('session-storage-warning');
  if (!banner) return;
  const msg = banner.querySelector('.session-storage-warning__msg');
  if (msg) {
    msg.textContent = "Your BPMN diagram won't survive page navigation — the file is too large to cache. Settings, parameters, analysis, and simulation results are preserved.";
  }
  banner.classList.remove('hidden');
}

// ─────────────────────────────────────────────────────
// Step-card collapse
// ─────────────────────────────────────────────────────
function toggleCard(cardId) {
  const card = document.getElementById(cardId);
  if (!card) return;
  const collapsed = card.classList.toggle('collapsed');
  const toggle = card.querySelector('.card-hd, .stream-label');
  const controlledId = toggle?.getAttribute('aria-controls');
  const content = controlledId ? document.getElementById(controlledId) : null;
  if (content) content.hidden = collapsed;
  if (toggle) {
    toggle.title = collapsed ? 'Expand' : 'Collapse';
    toggle.setAttribute('aria-expanded', String(!collapsed));
  }
}

// ─────────────────────────────────────────────────────
// Full session reset
// ─────────────────────────────────────────────────────
function resetSimulatorApp() {
  if (!confirm('Reset the simulator? This will clear all uploaded files, parameters, and results.')) return;

  // Drop persistence first so a partial failure later in the reset still
  // leaves the next page load with a clean slate.
  clearPersistedState();
  // Also hide the quota banner if it was visible from a prior over-quota save.
  const banner = document.getElementById('session-storage-warning');
  if (banner) banner.classList.add('hidden');

  // ── State ──
  state.sourceFile = null;
  state.model = null;
  state.lastAnalysisText = '';
  state.lastAnalysisFilename = '';
  state.lastResultsText = '';
  state.lastParameterSet = null;
  state.lastParameterDiagnostics = null;
  state.timetables = [];
  state.resources = [];
  state.taskCfg = {};
  state.gatewayUiState = {};
  state.resourcesCollapsed = false;
  clearAllAiChosen();

  // ── BPMN ──
  resetBpmnView();

  // ── Reasoning / results panels ──
  resetAnalysisPanel();
  resetSimulationPanel();

  // ── Upload card / inputs / parameter tables (DOM mechanics) ──
  resetUploadCardDom();
  resetGeneralInputs();
  resetOverviewAndParams();

  // ── Hide post-upload cards and restore expanded state ──
  const postUploadCards = ['analysis-card', 'bpmn-card', 'params-card', 'overview-card', 'actions-card', 'reasoning-card', 'results-card'];
  for (const cardId of postUploadCards) {
    restoreCardExpanded(cardId, true /* hidden */);
  }

  // ── Upload card: ensure visible and expanded ──
  restoreCardExpanded('upload-card', false /* not hidden */);

  // ── Restore the page-2 and page-3 placeholders so empty parameter/results
  // pages read as intentional rather than blank after a reset.
  const paramsPlaceholder = document.getElementById('params-placeholder');
  if (paramsPlaceholder) paramsPlaceholder.classList.remove('hidden');
  const resultsPlaceholder = document.getElementById('results-placeholder');
  if (resultsPlaceholder) resultsPlaceholder.classList.remove('hidden');

  // ── Page + drawer ──
  goToPage(1);
  closeAiDrawer();
}

// Helpers extracted from resetSimulatorApp — each one keeps its own pile of
// `if (el)` guards out of the parent so the parent stays under SonarQube's
// cognitive-complexity threshold. Plain functions, no abstraction; they exist
// purely to chunk the reset DOM mechanics by category.
function resetUploadCardDom() {
  const uploadBtn = document.getElementById('upload-btn');
  if (uploadBtn) { uploadBtn.disabled = true; uploadBtn.textContent = 'Analyze & Continue →'; }

  const inpSource = document.getElementById('inp-source');
  if (inpSource) inpSource.value = '';

  const sourceName = document.getElementById('source-name');
  if (sourceName) { sourceName.textContent = ''; sourceName.classList.add('hidden'); }

  const dzSource = document.getElementById('dz-source');
  if (dzSource) dzSource.classList.remove('ok', 'dragging');
}

function resetGeneralInputs() {
  const runsEl = document.getElementById('gen-runs');
  if (runsEl) runsEl.value = '10';
  const throughputEl = document.getElementById('gen-throughput');
  if (throughputEl) throughputEl.value = '5';
}

function resetOverviewAndParams() {
  const overviewBody = document.getElementById('overview-body');
  if (overviewBody) overviewBody.innerHTML = '';
  const ttBody = document.getElementById('tt-tbody');
  if (ttBody) ttBody.innerHTML = '';
  const resBody = document.getElementById('res-tbody');
  if (resBody) resBody.innerHTML = '';
  const processObjectsSection = document.getElementById('process-objects-section');
  if (processObjectsSection) processObjectsSection.innerHTML = '';
}

function restoreCardExpanded(cardId, hidden) {
  const card = document.getElementById(cardId);
  if (!card) return;
  card.classList.remove('collapsed');
  if (hidden) {
    card.classList.add('hidden');
  } else {
    card.classList.remove('hidden');
  }
  const toggle = card.querySelector('.card-hd, .stream-label');
  const controlledId = toggle?.getAttribute('aria-controls');
  const content = controlledId ? document.getElementById(controlledId) : null;
  if (content) content.hidden = false;
  if (toggle) {
    toggle.title = 'Collapse';
    toggle.setAttribute('aria-expanded', 'true');
  }
}

// ─────────────────────────────────────────────────────
// Paged layout + AI drawer
// ─────────────────────────────────────────────────────
const TOTAL_PAGES = 3;
let _currentPage = 1;

// Small fudge added to the CSS slide duration so the BPMN re-fit fires
// strictly AFTER the transition is done, never during. Stays in JS because
// it's a JS-side scheduling concern, not a CSS animation parameter.
const BPMN_REFIT_BUFFER_MS = 30;

// Read the slide duration from the CSS custom property at call time so the JS
// timer can never drift from the CSS animation. Falls back to the historical
// 420ms if the variable is unset (e.g. in unit tests that don't load styles).
function getPageTransitionMs() {
  const raw = getComputedStyle(document.documentElement)
    .getPropertyValue('--page-transition').trim();
  const match = /^([\d.]+)(ms|s)\b/.exec(raw);
  if (!match) return 420;
  const value = Number.parseFloat(match[1]);
  return match[2] === 's' ? value * 1000 : value;
}

function goToPage(n) {
  const target = Math.max(1, Math.min(TOTAL_PAGES, n));
  _currentPage = target;
  const track = document.getElementById('page-track');
  if (track) track.dataset.current = String(target);
  const prev = document.getElementById('page-prev');
  const next = document.getElementById('page-next');
  if (prev) prev.disabled = target === 1;
  if (next) next.disabled = target === TOTAL_PAGES;
  document.querySelectorAll('.page-dot').forEach((d) => {
    d.classList.toggle('is-active', d.dataset.page === String(target));
  });
  // Reset scroll so the new page is read from the top rather than mid-content.
  // Instant rather than smooth: a smooth scroll would race the horizontal
  // slide and produce two competing animations.
  window.scrollTo(0, 0);
  syncTrackHeight();
  // BPMN.js can render at the wrong size if it measured while its slide was
  // off-screen. Re-fit after the slide-back transition completes.
  if (target === 1) {
    const refitDelay = getPageTransitionMs() + BPMN_REFIT_BUFFER_MS;
    setTimeout(() => {
      try {
        fitBpmnDiagram();
      } catch (err) {
        // BPMN viewer may not be initialized yet (e.g. before any upload, or
        // mid-teardown during reset). The re-fit is a best-effort polish step,
        // so swallow but leave a breadcrumb for anyone debugging missing fits.
        console.debug('fitBpmnDiagram skipped:', err);
      }
    }, refitDelay);
  }
}

// Each page is absolutely positioned so the track has no intrinsic height.
// We measure the active page after layout settles and apply its height to the
// track via a CSS variable, which transitions smoothly between page changes.
//
// We take the max of three measurement strategies as a defensive guard:
//   - offsetHeight: integer-rounded layout box height (the historical default)
//   - scrollHeight: includes overflowing content
//   - getBoundingClientRect().height: handles transformed/scaled descendants
// Today `.page` is `position: absolute` (a new BFC), so child margins can't
// escape and offsetHeight is correct in isolation. The max() guards against
// future refactors that drop the abspos BFC, or descendants that introduce
// CSS transforms — both are zero-cost to defend against here.
function syncTrackHeight() {
  const track = document.getElementById('page-track');
  if (!track) return;
  requestAnimationFrame(() => {
    const active = track.querySelector(`.page[data-page="${_currentPage}"]`);
    if (!active) return;
    const rectHeight = Math.ceil(active.getBoundingClientRect().height);
    const h = Math.max(active.offsetHeight, active.scrollHeight, rectHeight);
    if (h > 0) track.style.setProperty('--track-height', h + 'px');
  });
}

// Module-scoped so the ResizeObserver isn't garbage-collected. The spec keeps
// observers alive while they have observations on connected nodes, but engines
// have historically been inconsistent about this; holding our own reference
// removes any doubt.
let _trackHeightObserver = null;

function setupTrackHeightObserver() {
  const track = document.getElementById('page-track');
  if (!track || typeof ResizeObserver === 'undefined') return;
  _trackHeightObserver = new ResizeObserver(() => syncTrackHeight());
  track.querySelectorAll('.page').forEach((p) => _trackHeightObserver.observe(p));
}

function nextPage() { goToPage(_currentPage + 1); }
function prevPage() { goToPage(_currentPage - 1); }

function setAiDrawerState(drawerState) {
  const drawer = document.getElementById('ai-drawer');
  const toggle = document.getElementById('ai-drawer-toggle');
  const panel = document.getElementById('ai-drawer-panel');
  if (!drawer) return;
  drawer.dataset.state = drawerState;
  const isOpen = drawerState === 'open';
  if (toggle) {
    toggle.setAttribute('aria-expanded', String(isOpen));
    toggle.textContent = isOpen ? '⟩' : '⟨';
    const label = isOpen ? 'Hide AI activity' : 'Show AI activity';
    toggle.title = label;
    toggle.setAttribute('aria-label', label);
  }
  // Keep the panel out of the keyboard tab order and screen-reader tree while
  // it's slid off-screen — `inert` is the modern one-liner for both.
  if (panel) {
    if (isOpen) panel.removeAttribute('inert');
    else panel.setAttribute('inert', '');
  }
}

function toggleAiDrawer() {
  const drawer = document.getElementById('ai-drawer');
  if (!drawer) return;
  setAiDrawerState(drawer.dataset.state === 'open' ? 'collapsed' : 'open');
}

function closeAiDrawer() { setAiDrawerState('collapsed'); }

// Expose main functions globally for HTML onclick handlers
globalThis.doUpload = doUpload;
globalThis.doAiDecide = doAiDecide;
globalThis.doSimulate = doSimulate;
globalThis.stopSimulation = stopSimulation;
globalThis.copyAnalysis = copyAnalysis;
globalThis.downloadAnalysis = downloadAnalysis;
globalThis.copyResults = copyResults;
globalThis.fitBpmnDiagram = fitBpmnDiagram;
globalThis.toggleCard = toggleCard;
globalThis.resetSimulatorApp = resetSimulatorApp;
globalThis.goToPage = goToPage;
globalThis.nextPage = nextPage;
globalThis.prevPage = prevPage;
globalThis.toggleAiDrawer = toggleAiDrawer;
globalThis.closeAiDrawer = closeAiDrawer;
