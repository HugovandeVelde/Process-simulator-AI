import { state, unmarkAiChosen, markStateDirty } from './state.js?v=token-usage-1';
import { show, hide, toast, esc, md2html, wrapResultsSections } from './utils.js?v=token-usage-1';
import { applyParameterSetToForm, buildCurrentParameterSet } from './ai-parser-v2.js?v=token-usage-1';
import { flushCorrections } from './learning.js?v=token-usage-1';
import { requestOverviewRender } from './overview.js?v=token-usage-1';
import { debugLog, debugWarn, debugError } from './debug.js?v=token-usage-1';
import { updateRunProgressUI, clearRunProgressUI, showIndeterminateProgressUI } from './run-progress.js?v=token-usage-1';

// ─────────────────────────────────────────────────────
// Per-agent transcript state (v2 only)
// ─────────────────────────────────────────────────────
let _transcripts = {};
let _agentLabels = {};
let _selectedAgent = '';
let _transcriptPinned = false;
let _lastOutputMeta = {};
let _tabsInitialized = false;

export function saveThroughput(_value, el = null) {
  unmarkAiChosen('general:throughput', el);
  requestOverviewRender();
  debugLog('simulation', 'Throughput changed', { value: _value });
}

// ── Module-level helpers for the diagnostics panel ────────────────────────

function gapKindClass(kind) {
  switch (kind) {
    case 'missing_entity':   return 'gap-chip gap-missing-entity';
    case 'missing_field':    return 'gap-chip gap-missing-field';
    case 'invalid_value':    return 'gap-chip gap-invalid';
    case 'placeholder_value':return 'gap-chip gap-placeholder';
    case 'name_mismatch':    return 'gap-chip gap-mismatch';
    case 'dependency_cycle': return 'gap-chip gap-cycle';
    default:                 return 'gap-chip';
  }
}

function renderGapItem(gap) {
  return `<li><span class="${esc(gapKindClass(gap.kind))}">${esc(gap.kind || 'gap')}</span> ${esc(gap.message || gap.path || '')}</li>`;
}

function renderGapList(gaps, emptyLabel = 'None remaining.') {
  if (!gaps.length) return `<div class="diag-muted">${esc(emptyLabel)}</div>`;
  return `<ul class="gap-list">${gaps.map(renderGapItem).join('')}</ul>`;
}

function renderPhasePass(step) {
  const gaps = Array.isArray(step.gaps) ? step.gaps : [];
  const removals = Array.isArray(step.approved_removals) ? step.approved_removals : [];
  const escalated = Array.isArray(step.escalated_to_generator) ? step.escalated_to_generator : [];
  const label = `${formatDiagPhase(step.phase)} — cycle ${step.cycle} — ${gaps.length} gap(s)`;
  let extra = '';
  if (removals.length) {
    extra += `<div class="diag-muted" style="margin-top:.3rem">Approved removals: ${removals.map(n => esc(n)).join(', ')}</div>`;
  }
  if (escalated.length) {
    extra += `<div class="diag-muted" style="margin-top:.2rem">Escalated to generator: ${escalated.length} gap(s)</div>`;
  }
  return `
    <div class="phase-pass">
      <div class="phase-pass-header">${esc(label)}</div>
      ${renderGapList(gaps, 'No gaps after this pass.')}
      ${extra}
    </div>`;
}

function normalizeDiagnostics(diag) {
  return {
    history: Array.isArray(diag.history) ? diag.history : [],
    finalGaps: Array.isArray(diag.final_gaps) ? diag.final_gaps : [],
    repaired: Array.isArray(diag.repaired_fields) ? diag.repaired_fields : [],
    fallback: Array.isArray(diag.fallback_fields) ? diag.fallback_fields : [],
    actorAudits: Array.isArray(diag.actor_audits) ? diag.actor_audits : [],
    taskAudits: Array.isArray(diag.task_audits) ? diag.task_audits : [],
    suppressed: Array.isArray(diag.suppressed_entities) ? diag.suppressed_entities : [],
  };
}

function splitHistoryPasses(history) {
  return {
    generatorPasses: history.filter(step => step.phase !== 'validator' && step.phase !== 'fallback'),
    validatorPasses: history.filter(step => step.phase === 'validator'),
  };
}

function buildDiagnosticsStatus(diag, finalGaps) {
  return {
    statusLine: diag.complete
      ? 'Complete — no actionable gaps remain.'
      : `Incomplete — ${finalGaps.length} actionable gap(s) remain.`,
    noGapsMsg: diag.complete
      ? 'No actionable gaps — parameter set is complete.'
      : 'No gap data available.',
  };
}

function renderStandardList(items, emptyLabel = '') {
  if (!items.length) return renderEmptyLabel(emptyLabel);
  return `<ul>${items.map(renderListItem).join('')}</ul>`;
}

function renderDiagnosticsStatusLine(diag, statusLine) {
  return `
    <div class="diag-status-line ${diag.complete ? 'diag-ok' : 'diag-warn'}">
      ${esc(statusLine)}
      <span class="diag-meta">Cycles: ${Number(diag.cycles) || 0}${diag.fallback_applied ? ' · fallback applied' : ''}</span>
    </div>
  `;
}

function renderPhaseSection(title, passes, emptyLabel) {
  return `
    <div class="diag-section-header">${title}</div>
    ${passes.length ? passes.map(renderPhasePass).join('') : `<div class="diag-muted">${emptyLabel}</div>`}
  `;
}

function renderOptionalSuppressedSection(suppressed) {
  if (!suppressed.length) return '';
  return `
    <div class="diag-section-header">Suppressed entities</div>
    ${renderStandardList(suppressed, '')}
  `;
}

function renderQualitySections(actorQualityItems, taskQualityItems) {
  return `
    <div class="diag-section-header">Actor quality</div>
    ${renderStandardList(actorQualityItems, 'All actor counts and costs look explicit.')}

    <div class="diag-section-header">Task quality</div>
    ${renderStandardList(taskQualityItems, 'All task costs look explicit.')}
  `;
}

function diagSourceLabel(s) {
  if (s === 'placeholder_suspected') return '⚠ placeholder';
  if (s === 'default_filled') return 'fallback';
  return null;
}

function buildActorQualityItems(actorAudits) {
  return actorAudits.flatMap(a => {
    const rows = [];
    const cntLbl = diagSourceLabel(a.count_source);
    const cstLbl = diagSourceLabel(a.cost_source);
    if (cntLbl) rows.push(`${a.name}: count — ${cntLbl}`);
    if (cstLbl) rows.push(`${a.name}: cost — ${cstLbl}`);
    (a.warnings || []).forEach(w => rows.push(`${a.name}: ${w}`));
    return rows;
  });
}

function buildTaskQualityItems(taskAudits) {
  return taskAudits.flatMap(t => {
    const rows = [];
    const cstLbl = diagSourceLabel(t.cost_source);
    if (cstLbl) rows.push(`${t.task_name}: cost — ${cstLbl}`);
    (t.warnings || []).forEach(w => rows.push(`${t.task_name}: ${w}`));
    return rows;
  });
}

function formatDiagPhase(phase) {
  switch (phase) {
    case 'generator_initial': return 'Generator initial';
    case 'generator_retry':   return 'Generator retry';
    case 'validator':         return 'Validator';
    case 'fallback':          return 'Fallback';
    default: return phase || 'Unknown';
  }
}

// ── Main diagnostics renderer ──────────────────────────────────────────────

function renderParameterDiagnostics(diag) {
  const el = document.getElementById('reasoning-diagnostics');
  if (!el) return;

  if (!diag) {
    el.innerHTML = '';
    el.classList.add('hidden');
    return;
  }

  const { history, finalGaps, repaired, fallback, actorAudits, taskAudits, suppressed } =
    normalizeDiagnostics(diag);
  const { generatorPasses, validatorPasses } = splitHistoryPasses(history);
  const actorQualityItems = buildActorQualityItems(actorAudits);
  const taskQualityItems = buildTaskQualityItems(taskAudits);
  const { statusLine, noGapsMsg } = buildDiagnosticsStatus(diag, finalGaps);

  el.innerHTML = `
    ${renderDiagnosticsStatusLine(diag, statusLine)}

    <div class="diag-section-header">Current gaps</div>
    ${renderGapList(finalGaps, noGapsMsg)}

    ${renderPhaseSection('Generator passes', generatorPasses, 'No generator passes recorded.')}
    ${renderPhaseSection('Validator passes', validatorPasses, 'No validator passes recorded.')}

    <div class="diag-section-header">Repaired fields</div>
    ${renderStandardList(repaired, 'No fields were repaired (first pass was sufficient).')}

    <div class="diag-section-header">Fallback fields</div>
    ${renderStandardList(fallback, 'No deterministic fallback was needed.')}

    ${renderOptionalSuppressedSection(suppressed)}
    ${renderQualitySections(actorQualityItems, taskQualityItems)}
  `;
  el.classList.remove('hidden');
}

function renderEmptyLabel(label) {
  return label ? `<div class="diag-muted">${esc(label)}</div>` : '';
}

function renderListItem(item) {
  return '<li>' + esc(String(item)) + '</li>';
}

const KNOWN_AGENT_LABELS = {
  gateway_agent: 'Gateway agent',
};

function agentLabel(agent, fallbackLabel = '') {
  return _agentLabels[agent] || fallbackLabel || KNOWN_AGENT_LABELS[agent] || capitalize(agent);
}

function ensureAgent(agent, label = '') {
  if (!agent) return null;
  if (!_transcripts[agent]) _transcripts[agent] = '';
  if (!_lastOutputMeta[agent]) _lastOutputMeta[agent] = { phase: null, cycle: null };
  if (label) _agentLabels[agent] = label;
  if (!_selectedAgent) _selectedAgent = agent;
  ensureAgentStatusDom(agent, agentLabel(agent, label));
  ensureTranscriptTab(agent, agentLabel(agent, label));
  return agent;
}

// Status chips are mirrored across two containers so the user can see "what's
// working" both when the drawer is collapsed (rail, vertical letter glyphs)
// and when it's open (header strip inside the panel, horizontal pills). The
// rail container keeps the original IDs so external readers — including
// `static/__tests__/simulation.test.js` which queries `${agent}-status-value`
// directly — keep working.
const _STATUS_CHIP_TARGETS = [
  { containerId: 'agent-statuses',         chipIdSuffix: '',         valueIdSuffix: '-value'         },
  { containerId: 'agent-statuses-header',  chipIdSuffix: '-header',  valueIdSuffix: '-header-value' },
];

// Apply the visible name, hover title, and rail-letter to a chip. Used both
// when the chip is freshly created and on every subsequent ensureAgentStatusDom
// call so a later event with an updated label refreshes the existing chip.
//
// Only writes when `label` is truthy: callers (notably consumeAgentStatus) pass
// `parsed.label || ''` which can be the empty string when the server omits the
// field, and we don't want an absent label to clobber a previously-set one.
function _applyChipLabel(chip, label) {
  if (!label) return;
  const nameEl = chip.querySelector('.agent-status-name');
  if (nameEl) nameEl.textContent = label;
  chip.title = label;
  chip.dataset.letter = (label[0] || '?').toUpperCase();
}

function _createStatusChip(agent, label, chipId, valueId) {
  const chip = document.createElement('div');
  chip.className = 'agent-status-chip is-idle';
  chip.id = chipId;
  chip.innerHTML = `
    <span class="agent-status-name"></span>
    <span class="agent-status-value" id="${valueId}">Idle</span>
  `;
  _applyChipLabel(chip, label);
  return chip;
}

function ensureAgentStatusDom(agent, label) {
  const chips = [];
  const valueEls = [];
  for (const target of _STATUS_CHIP_TARGETS) {
    const chipId = `${agent}-status${target.chipIdSuffix}`;
    const valueId = `${agent}-status${target.valueIdSuffix}`;
    // Look for an existing chip globally first — some test fixtures pre-create
    // chips outside any container. Only fall back to creation (which requires
    // the container) when no chip with this ID exists yet.
    let chip = document.getElementById(chipId);
    if (chip) {
      // Refresh stale label/title/letter from a later event that supplies a
      // new label. A no-op when `label` is empty (see _applyChipLabel).
      _applyChipLabel(chip, label);
    } else {
      const container = document.getElementById(target.containerId);
      if (!container) continue;
      chip = _createStatusChip(agent, label, chipId, valueId);
      container.appendChild(chip);
    }
    // Prefer ID lookup so test fixtures with `<span id="${agent}-status-value">`
    // (but no `.agent-status-value` class) still resolve. Falls back to the
    // class selector for chips built by `_createStatusChip`.
    const valueEl = document.getElementById(valueId)
      || chip.querySelector('.agent-status-value');
    chips.push(chip);
    valueEls.push(valueEl);
  }
  // Keep the legacy single-chip return shape for any caller that destructures
  // `{ chip, valueEl }`; new code uses `chips` / `valueEls` to update both.
  return { chip: chips[0] || null, valueEl: valueEls[0] || null, chips, valueEls };
}

function ensureTranscriptTab(agent, label) {
  const container = document.getElementById('transcript-tabs');
  if (!container) return null;
  container.classList.remove('hidden');
  let tab = container.querySelector(`.transcript-tab[data-agent="${agent}"]`);
  if (!tab) {
    tab = document.createElement('button');
    tab.className = 'transcript-tab';
    tab.dataset.agent = agent;
    container.appendChild(tab);
  }
  tab.textContent = label;
  return tab;
}

function resetAgentStatusIndicators() {
  for (const target of _STATUS_CHIP_TARGETS) {
    const container = document.getElementById(target.containerId);
    if (container) container.innerHTML = '';
  }
}

export function resetSimulationPanel() {
  // Reset module-level transcript state
  _transcripts = {};
  _agentLabels = {};
  _selectedAgent = '';
  _transcriptPinned = false;
  _lastOutputMeta = {};
  _tabsInitialized = false;
  // Phase B: clear any pending arrival-stream headline from a previous run.
  renderPhaseBHeadline._pending = null;

  // Reset DOM
  resetAgentStatusIndicators();

  const pre = document.getElementById('reasoning-pre');
  if (pre) pre.textContent = '';

  const diagnosticsEl = document.getElementById('reasoning-diagnostics');
  if (diagnosticsEl) { diagnosticsEl.innerHTML = ''; diagnosticsEl.classList.add('hidden'); }

  const resultsBody = document.getElementById('results-body');
  if (resultsBody) resultsBody.innerHTML = '';

  const resultsActions = document.getElementById('results-actions');
  if (resultsActions) resultsActions.classList.add('hidden');

  const aiDot = document.getElementById('ai-dot');
  if (aiDot) aiDot.style.display = 'none';

  const simDot = document.getElementById('sim-dot');
  if (simDot) simDot.style.display = 'none';

  const actionsHint = document.getElementById('actions-hint');
  if (actionsHint) actionsHint.textContent = 'Set parameters manually or let the AI reason about realistic values.';

  const aiBtn = document.getElementById('ai-btn');
  if (aiBtn) { aiBtn.disabled = false; aiBtn.innerHTML = '🤖 Let AI Decide'; }

  const simBtn = document.getElementById('sim-btn');
  if (simBtn) { simBtn.disabled = false; simBtn.innerHTML = '▶ Run Simulation'; }

  const transcriptTabs = document.getElementById('transcript-tabs');
  if (transcriptTabs) {
    transcriptTabs.innerHTML = '';
    transcriptTabs.classList.add('hidden');
  }
}

function setAgentStatusIndicator(agent, stateName, text) {
  const { chips, valueEls } = ensureAgentStatusDom(agent, agentLabel(agent));
  if (!chips.length) return;
  for (const chip of chips) {
    chip.classList.remove('is-idle', 'is-working', 'is-done', 'is-error');
    chip.classList.add(`is-${stateName}`);
  }
  for (const valueEl of valueEls) {
    if (valueEl) valueEl.textContent = text;
  }
}

export function consumeAgentStatus(status) {
  const parsed = JSON.parse(status);
  const agent = ensureAgent(parsed.agent || 'agent', parsed.label || '');
  const statusName = parsed.status || 'idle';
  const phaseLabel = formatAgentPhase(parsed.phase);
  const text = buildAgentStatusText(statusName, phaseLabel, parsed.cycle);
  const label = agentLabel(agent, parsed.label || '');

  setAgentStatusIndicator(agent, statusName, text);
  const hintEl = document.getElementById('actions-hint');
  if (hintEl) hintEl.textContent = agentStatusHint(label, statusName, phaseLabel);

  if (statusName === 'working') {
    autoSwitchTranscript(agent);
  }

  // Drive the inline AI Decide spinner from the same dispatch path so a single
  // SSE event updates both the drawer chip and the inline indicator.
  updateAiDecideSpinner(parsed);

  debugLog('simulation', 'Agent status update', parsed);
}

// ─────────────────────────────────────────────────────
// AI Decide inline spinner indicator
// ─────────────────────────────────────────────────────
const _aiDecideProgress = {
  hideTimer: null,
};

export function showAiDecideProgress() {
  if (_aiDecideProgress.hideTimer) {
    clearTimeout(_aiDecideProgress.hideTimer);
    _aiDecideProgress.hideTimer = null;
  }
  const root = document.getElementById('ai-decide-progress');
  if (root) root.hidden = false;
  const spinner = document.getElementById('ai-decide-progress-spinner');
  if (spinner) spinner.classList.remove('is-stopped', 'is-error');
  const textEl = document.getElementById('ai-decide-progress-text');
  if (textEl) textEl.textContent = 'Starting AI…';
}

export function hideAiDecideProgress() {
  const root = document.getElementById('ai-decide-progress');
  if (root) root.hidden = true;
  if (_aiDecideProgress.hideTimer) {
    clearTimeout(_aiDecideProgress.hideTimer);
    _aiDecideProgress.hideTimer = null;
  }
}

// Agents that belong to the AI Decide / parameter-generation pipeline.
// Analyzer agents (parser, actors, structure, flow, data, reporter) share
// `consumeAgentStatus` but must not write to this spinner — otherwise an
// analyzer run on page 1 would clobber a stuck AI-Decide error indicator
// on page 2.
const AI_DECIDE_AGENTS = new Set(['generator', 'validator', 'gateway_agent']);

function applyAiDecideWorking(spinner, textEl, message) {
  if (spinner) spinner.classList.remove('is-stopped', 'is-error');
  if (textEl && message) textEl.textContent = message;
}

function applyAiDecideDone(textEl, message) {
  // Spinner keeps animating until terminal params_json arrives or another
  // working event takes over — per-phase done events alone do not stop the run.
  if (textEl && message) textEl.textContent = message;
}

function applyAiDecideError(spinner, textEl, message) {
  if (spinner) {
    spinner.classList.remove('is-stopped');
    spinner.classList.add('is-error');
  }
  if (textEl) textEl.textContent = message || 'Error';
}

// Accepts the parsed `agent_status` event ({agent, label, phase, status, message, cycle}).
export function updateAiDecideSpinner(parsed) {
  if (!parsed || typeof parsed !== 'object') return;
  if (parsed.agent && !AI_DECIDE_AGENTS.has(parsed.agent)) return;
  const root = document.getElementById('ai-decide-progress');
  if (!root || root.hidden) return; // only react while a run is active
  const spinner = document.getElementById('ai-decide-progress-spinner');
  const textEl = document.getElementById('ai-decide-progress-text');
  const message = typeof parsed.message === 'string' ? parsed.message : '';

  switch (parsed.status) {
    case 'working': applyAiDecideWorking(spinner, textEl, message); break;
    case 'done':    applyAiDecideDone(textEl, message); break;
    case 'error':   applyAiDecideError(spinner, textEl, message); break;
  }
}

export function finishAiDecideProgress({ success = true, message = '' } = {}) {
  const root = document.getElementById('ai-decide-progress');
  if (!root) return;
  root.hidden = false;
  const spinner = document.getElementById('ai-decide-progress-spinner');
  const textEl = document.getElementById('ai-decide-progress-text');
  if (spinner) {
    if (success) {
      spinner.classList.remove('is-error');
      spinner.classList.add('is-stopped');
    } else {
      // .is-error already sets animation:none in the stylesheet, so it also
      // stops the spinner — and it paints var(--danger) so the failure is
      // visually distinguishable from a green ✓ success.
      spinner.classList.remove('is-stopped');
      spinner.classList.add('is-error');
    }
  }
  if (textEl) textEl.textContent = success ? '✓ Done' : (message || 'Error');
  if (success) {
    if (_aiDecideProgress.hideTimer) clearTimeout(_aiDecideProgress.hideTimer);
    _aiDecideProgress.hideTimer = setTimeout(() => {
      hideAiDecideProgress();
    }, 1500);
  }
  // On error: leave visible per spec.
}

function formatAgentPhase(phase) {
  switch (phase) {
    case 'generator_initial': return 'initial pass';
    case 'generator_retry': return 'retry pass';
    case 'validator': return 'review';
    case 'fallback': return 'fallback';
    case 'gateway_enrichment': return 'gateway enrichment';
    case 'parser': return 'parsing';
    case 'actors': return 'actor analysis';
    case 'structure': return 'structure analysis';
    case 'flow': return 'flow analysis';
    case 'data': return 'data analysis';
    case 'reporter': return 'report assembly';
    default: return 'idle';
  }
}

function buildAgentStatusText(statusName, phaseLabel, cycle) {
  const cycleLabel = cycle ? ` (cycle ${cycle})` : '';
  switch (statusName) {
    case 'working': return `Working: ${phaseLabel}${cycleLabel}`;
    case 'done': return `Done: ${phaseLabel}${cycleLabel}`;
    case 'error': return `Error: ${phaseLabel}${cycleLabel}`;
    default: return 'Idle';
  }
}

function agentStatusHint(label, statusName, phaseLabel) {
  if (statusName === 'working') {
    return `${label} is ${phaseLabel}.`;
  }
  if (statusName === 'error') {
    return `${label} hit an error during ${phaseLabel}.`;
  }
  if (statusName === 'done') {
    return `${label} finished ${phaseLabel}.`;
  }
  return 'Generating realistic parameters…';
}

function capitalize(value) {
  const text = String(value || '');
  return text ? text[0].toUpperCase() + text.slice(1) : '';
}

// ─────────────────────────────────────────────────────
// Transcript management (v2 per-agent viewer)
// ─────────────────────────────────────────────────────
function resetTranscripts() {
  for (const agent of Object.keys(_transcripts)) {
    _transcripts[agent] = '';
    _lastOutputMeta[agent] = { phase: null, cycle: null };
  }
  _selectedAgent = Object.keys(_transcripts)[0] || '';
  _transcriptPinned = false;
  updateTranscriptTabs();
  renderActiveTranscript();
}

function initTranscriptTabs() {
  if (_tabsInitialized) return;
  _tabsInitialized = true;
  const container = document.getElementById('transcript-tabs');
  if (!container) return;
  container.addEventListener('click', (e) => {
    const tab = e.target.closest('.transcript-tab');
    if (!tab) return;
    switchTranscript(tab.dataset.agent);
  });
}

function switchTranscript(agent) {
  _selectedAgent = agent;
  _transcriptPinned = true;
  updateTranscriptTabs();
  renderActiveTranscript();
}

function autoSwitchTranscript(agent) {
  if (_transcriptPinned) return;
  _selectedAgent = agent;
  updateTranscriptTabs();
  renderActiveTranscript();
}

function updateTranscriptTabs() {
  const tabs = document.querySelectorAll('#transcript-tabs .transcript-tab');
  for (const tab of tabs) {
    tab.classList.toggle('is-active', tab.dataset.agent === _selectedAgent);
  }
}

function renderActiveTranscript() {
  const pre = document.getElementById('reasoning-pre');
  if (!pre) return;
  if (!_selectedAgent) {
    pre.textContent = 'No agent output yet.';
    return;
  }
  const content = _transcripts[_selectedAgent];
  if (content) {
    pre.textContent = content;
  } else {
    pre.textContent = `No output yet for ${agentLabel(_selectedAgent)}.`;
  }
  pre.scrollTop = pre.scrollHeight;
}

export function consumeAgentOutput(data) {
  const parsed = JSON.parse(data);
  const { agent, label, phase, cycle, chunk } = parsed;
  const agentName = ensureAgent(agent || 'agent', label || '');

  const meta = _lastOutputMeta[agentName];
  if (meta.phase !== phase || meta.cycle !== cycle) {
    const phaseLabel = formatAgentPhase(phase);
    _transcripts[agentName] += `\n[${agentLabel(agentName)} \u2022 ${phaseLabel} \u2022 cycle ${cycle}]\n`;
    meta.phase = phase;
    meta.cycle = cycle;
  }

  _transcripts[agentName] += chunk;

  if (agentName === _selectedAgent) {
    renderActiveTranscript();
  }
}

function initializeAiDecideUi() {
  const btn = document.getElementById('ai-btn');
  const simBtn = document.getElementById('sim-btn');

  btn.disabled = true;
  simBtn.disabled = true;
  btn.innerHTML = '<span class="spin"></span> AI Reasoning…';
  state.lastParameterDiagnostics = null;
  const pre = prepareReasoningUi({
    hint: 'Generating realistic parameters…',
    dotId: 'ai-dot',
    initialAgents: [
      { agent: 'generator', label: 'Generator' },
      { agent: 'validator', label: 'Validator' },
    ],
  });
  showAiDecideProgress();

  return { btn, simBtn, pre };
}

function finalizeAiDecideUi(btn, simBtn) {
  btn.disabled = false;
  simBtn.disabled = false;
  btn.innerHTML = '🤖 Let AI Decide';
  document.getElementById('ai-dot').style.display = 'none';
}

export function appendAiReasoning(pre, token) {
  pre.textContent += token;
  pre.scrollTop = pre.scrollHeight;
}

export function prepareReasoningUi({
  hint = 'Generating realistic parameters…',
  dotId = 'ai-dot',
  initialAgents = [],
} = {}) {
  const pre = document.getElementById('reasoning-pre');
  const diagnosticsEl = document.getElementById('reasoning-diagnostics');
  if (pre) pre.textContent = '';
  if (diagnosticsEl) {
    diagnosticsEl.innerHTML = '';
    diagnosticsEl.classList.add('hidden');
  }
  resetAgentStatusIndicators();
  resetTranscripts();
  initTranscriptTabs();
  for (const item of initialAgents) {
    ensureAgent(item.agent, item.label);
    setAgentStatusIndicator(item.agent, 'idle', 'Idle');
  }
  updateTranscriptTabs();
  renderActiveTranscript();
  show('reasoning-card');
  const dot = document.getElementById(dotId);
  if (dot) dot.style.display = '';
  const hintEl = document.getElementById('actions-hint');
  if (hintEl) hintEl.textContent = hint;
  const tabs = document.getElementById('transcript-tabs');
  if (tabs) tabs.classList.toggle('hidden', Object.keys(_transcripts).length === 0);
  return pre;
}

function handleV2ParamsJson(json) {
  const parameterSet = JSON.parse(json);
  state.lastParameterSet = parameterSet;
  const report = applyParameterSetToForm(parameterSet);
  debugLog('simulation', 'V2 parse report', report);
  toast('✓ Parameters populated from AI');
  document.getElementById('actions-hint').textContent =
    'Parameters updated. Adjust if needed, then run the simulation.';
  finishAiDecideProgress({ success: true });
}

function handleV2Diagnostics(diag) {
  const parsed = JSON.parse(diag);
  state.lastParameterDiagnostics = parsed;
  // Token-counting: stash parameter-generation usage for the results-page panel.
  state.tokenUsage.params = {
    inputTokens: parsed.input_tokens || 0,
    outputTokens: parsed.output_tokens || 0,
  };
  debugLog('simulation', 'Agent diagnostics', parsed);
  renderParameterDiagnostics(parsed);
  if ((parsed.cycles || 0) > 1) {
    _transcripts.generator += `\n\n[Validator/Generator cycles: ${parsed.cycles}]`;
    if (_selectedAgent === 'generator') renderActiveTranscript();
  }
}

async function runAiDecideV2(resp, pre, accumulatedRef) {
  let receivedParamsJson = false;
  await streamSSEv2(resp, {
    onToken(token) {
      accumulatedRef.value += token;
      appendAiReasoning(pre, token);
    },
    onAgentOutput(data) {
      try {
        consumeAgentOutput(data);
      } catch (e) {
        debugWarn('simulation', 'Failed to handle agent output', { message: e.message });
      }
    },
    onParamsJson(json) {
      receivedParamsJson = true;
      try {
        handleV2ParamsJson(json);
      } catch (e) {
        debugError('simulation', 'V2 JSON parse failed', { message: e.message });
        toast('⚠ Could not parse AI response', 5000);
      }
    },
    onDiagnostics(diag) {
      try {
        handleV2Diagnostics(diag);
      } catch (error) {
        debugWarn('simulation', 'Failed to parse diagnostics event', { message: error.message });
      }
    },
    onAgentStatus(status) {
      try {
        consumeAgentStatus(status);
      } catch (error) {
        debugWarn('simulation', 'Failed to parse agent status event', { message: error.message });
      }
    },
  });
  // Guard against streams that close gracefully without ever emitting
  // params_json (e.g., backend serialization failure that emits a plain
  // `data` error event and then closes). Without this throw, the inline
  // spinner would stay running indefinitely. Re-uses the existing catch
  // path in doAiDecide for consistent error handling.
  if (!receivedParamsJson) {
    throw new Error('AI run ended without producing parameters.');
  }
}

function handleAiDecideError(error, pre) {
  pre.textContent += `\n\n❌ ${error.message}`;
  toast('❌ ' + error.message, 5000);
  document.getElementById('actions-hint').textContent = 'Error — check that Ollama is running.';
  finishAiDecideProgress({ success: false, message: error.message });
  debugError('simulation', 'AI decide failed', { message: error.message });
}

// ─────────────────────────────────────────────────────
// AI Decide
// ─────────────────────────────────────────────────────
export async function doAiDecide() {
  if (!state.model) return;
  debugLog('simulation', 'AI decide started', {
    process: state.model.title,
    tasks: state.model.tasks?.length || 0,
    resources: state.resources?.length || 0,
  });
  const { btn, simBtn, pre } = initializeAiDecideUi();

  const accumulated = { value: '' };
  const endpoint = '/api/stream/params/v2';

  try {
    const resp = await fetch(endpoint, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ model: state.model, engine: state.simEngine }),
    });
    if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
    debugLog('simulation', 'AI params stream opened (v2)', { status: resp.status });
    await runAiDecideV2(resp, pre, accumulated);
  } catch (err) {
    handleAiDecideError(err, pre);
  } finally {
    finalizeAiDecideUi(btn, simBtn);
  }
}

// ─────────────────────────────────────────────────────
// Run Simulation
// ─────────────────────────────────────────────────────
export async function doSimulate() {
  if (!state.model) return;
  debugLog('simulation', 'Simulation started', { process: state.model.title });
  await flushCorrections({ reconcile: true });
  debugLog('simulation', 'Corrections flush completed');
  const btn    = document.getElementById('sim-btn');
  const aiBtn  = document.getElementById('ai-btn');
  const runsEl = document.getElementById('gen-runs');
  const rawRuns = Number.parseInt(runsEl?.value || '1', 10);
  const runs = Math.max(1, Math.min(1000000, Number.isFinite(rawRuns) ? rawRuns : 1));
  if (runsEl) runsEl.value = String(runs);
  btn.disabled = true;
  aiBtn.disabled = true;
  btn.innerHTML = '<span class="spin"></span> Simulating…';
  document.getElementById('actions-hint').textContent =
    `Running ${runs} simulation${runs > 1 ? 's' : ''}…`;

  const modelPayload = { ...state.model, n_runs: runs };
  debugLog('simulation', 'Simulation request prepared', { runs });

  const body = document.getElementById('results-body');
  body.innerHTML = '';
  state.lastResultsText = '';
  // Phase B: clear any pending arrival-stream headline from a previous run so
  // injectPhaseBHeadlineIfPending() (which no longer self-clears) starts fresh.
  renderPhaseBHeadline._pending = null;
  show('results-card');
  hide('results-actions');
  // Hide the page-3 idle placeholder once a real run starts.
  const resultsPlaceholder = document.getElementById('results-placeholder');
  if (resultsPlaceholder) resultsPlaceholder.classList.add('hidden');
  document.getElementById('sim-dot').style.display = '';

  // Wall-clock baseline for elapsed/ETA calculations. Captured before the
  // fetch opens so latency to first byte counts as elapsed time.
  const tStart = performance.now();

  try {
    const parameterSet = buildCurrentParameterSet();
    const resp = await fetch('/api/stream/simulate/v2', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: buildSimulateRequestBody(modelPayload, parameterSet, runs),
    });
    if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
    debugLog('simulation', 'Simulation stream opened', { status: resp.status, runs });

    let renderScheduled = false;
    const flushMarkdownRender = () => {
      renderScheduled = false;
      body.innerHTML = wrapResultsSections(md2html(state.lastResultsText));
      // Phase B: inject arrival-stream headline chip at top if one was received.
      injectPhaseBHeadlineIfPending();
    };

    // Mutable flags live on a context object so the module-level SSE event
    // handler can update them (extracted to keep this callback within the
    // Sonar cognitive-complexity threshold).
    const sseCtx = {
      actionsHint: document.getElementById('actions-hint'),
      tStart,
      validationFailed: false,
      // Once a determinate `run_progress` ("Run X/N") arrives, it owns the bar and
      // the hint text for the rest of the run. The 2s heartbeat then only serves
      // as SSE keep-alive — it must NOT revert the bar to the indeterminate
      // animation or overwrite the "Run X/N • ETA" text, or the two fight and the
      // user only ever sees the spinner.
      determinateProgressStarted: false,
    };
    await streamSSE(resp, token => {
      state.lastResultsText += token;
      if (!renderScheduled) {
        renderScheduled = true;
        requestAnimationFrame(flushMarkdownRender);
      }
    }, (eventName, data) => handleSimulationSseEvent(eventName, data, sseCtx));

    const actionsHint = sseCtx.actionsHint;
    if (sseCtx.validationFailed) {
      if (actionsHint) actionsHint.textContent = 'Validation failed — fix the issues above and try again.';
      return;
    }

    // Filter out verbose thinking
    state.lastResultsText = filterThinkingOutput(state.lastResultsText);
    flushMarkdownRender();
    debugLog('simulation', 'Simulation stream completed', { chars: state.lastResultsText.length });
    // Persist the finalised result text so it survives a Settings round-trip
    // without requiring an unrelated parameter edit to trigger the next save.
    markStateDirty();

    show('results-actions');
    // Token-counting: render the cost-estimation panel for every engine. The
    // agentic path also renders it on its agentic_decisions event (the call is
    // idempotent); this ensures DES runs — which emit no agentic event — still
    // show analysis + parameter-generation token totals.
    renderTokenUsagePanel();
    document.getElementById('actions-hint').textContent = 'Simulation complete.';
    toast('✓ Simulation done');
    // Auto-navigate to the dedicated results page once the run finishes
    // successfully. Cross-module call goes through globalThis to avoid a
    // circular import (main.js already imports doSimulate from this file).
    if (typeof globalThis.goToPage === 'function') globalThis.goToPage(3);
  } catch (err) {
    body.innerHTML += `<p style="color:var(--danger)">❌ ${esc(err.message)}</p>`;
    toast('❌ ' + err.message, 5000);
    document.getElementById('actions-hint').textContent = 'Error — check that Ollama is running.';
    debugError('simulation', 'Simulation failed', { message: err.message });
  } finally {
    btn.disabled = false;
    aiBtn.disabled = false;
    btn.innerHTML = '▶ Run Simulation';
    document.getElementById('sim-dot').style.display = 'none';
    clearRunProgressUI();
    // Tear down cancellation state: the run is over (completed, errored, or
    // stopped — the partial result already streamed through the normal path).
    state.currentCancelId = null;
    const stopBtn = document.getElementById('sim-stop-btn');
    if (stopBtn) { stopBtn.hidden = true; stopBtn.disabled = false; }
  }
}

/**
 * Build the JSON body for the /api/stream/simulate/v2 request. Extracted from
 * doSimulate to keep it within the Sonar cognitive-complexity threshold.
 */
function buildSimulateRequestBody(modelPayload, parameterSet, runs) {
  return JSON.stringify({
    model: modelPayload,
    parameter_set: parameterSet,
    runs,
    engine: state.simEngine,
    ...(state.simEngine === 'agentic' && {
      agentic_gateway_mode: state.agenticGatewayMode,
      agentic_refusal_enabled: state.agenticRefusalEnabled,
      agentic_pace_enabled: state.agenticPaceEnabled,
      agentic_narration_enabled: state.agenticNarrationEnabled,
      // Decision cache toggle (opt-out, default true). When false the server
      // selects the uncached policy chain so every decision is a real LLM call.
      agentic_cache_enabled: state.agenticCacheEnabled,
      // Emergent variables: realism strength dial (0.0–1.0).
      // Always included when engine is agentic so the server uses the
      // user's chosen value rather than its env-var default.
      agentic_realism_strength: typeof state.agenticRealismStrength === 'number'
        ? state.agenticRealismStrength
        : 0.5,
      // Phase 6: only include num_ctx / num_predict overrides when the
      // user has explicitly set them. Truthy-and-integer guards keep
      // the no-override case clean on the wire — the server then uses
      // its env-var defaults. Number.isInteger (not isFinite) because
      // Rust u32 deserialization rejects JSON floats.
      ...(Number.isInteger(state.agenticNumCtx) && state.agenticNumCtx > 0 && {
        agentic_num_ctx: state.agenticNumCtx,
      }),
      ...(Number.isInteger(state.agenticThinkBudget) && state.agenticThinkBudget > 0 && {
        agentic_think_budget: state.agenticThinkBudget,
      }),
    }),
  });
}

/**
 * Handle one named SSE event from the simulate stream. `ctx` carries the
 * mutable per-run flags shared with doSimulate. Extracted from the inline
 * callback to keep it within the Sonar cognitive-complexity threshold.
 */
function handleSimulationSseEvent(eventName, data, ctx) {
  switch (eventName) {
    case 'sim_id': {
      // First event of the stream: the server's cancel id. Store it and
      // reveal the Stop button so the user can halt this run.
      state.currentCancelId = data;
      const stopBtn = document.getElementById('sim-stop-btn');
      if (stopBtn) { stopBtn.hidden = false; stopBtn.disabled = false; }
      break;
    }
    case 'precompute_progress':
      if (ctx.actionsHint) ctx.actionsHint.textContent = `Computing skill profiles: ${data}…`;
      break;
    case 'run_heartbeat':
      // Backend liveness during the run. Before the first determinate
      // `run_progress`, show an indeterminate (animated) bar — a single
      // agentic run has no knowable total decision count, so a percentage
      // would be a lie. Once determinate progress starts, this branch stops
      // matching, so the heartbeat no longer reverts the bar or text.
      if (ctx.actionsHint && !ctx.determinateProgressStarted) {
        ctx.actionsHint.textContent = `Simulating… ${data}`;
        showIndeterminateProgressUI();
      }
      break;
    case 'run_progress':
      ctx.determinateProgressStarted = true;
      updateRunProgressUI(data, ctx.tStart);
      break;
    case 'validation_failed':
      ctx.validationFailed = true;
      renderValidationGaps(parseValidationGapsPayload(data));
      break;
    case 'agentic_decisions':
      renderAgenticDecisionsEvent(data);
      break;
    case 'simulation_summary':
      renderSimulationSummaryEvent(data);
      break;
    default:
      break;
  }
}

/** Parse a validation_failed payload; a non-JSON payload becomes a single gap message. */
function parseValidationGapsPayload(data) {
  try {
    return JSON.parse(data).gaps || [];
  } catch {
    return [{ message: data }];
  }
}

/** Parse and render an agentic_decisions payload (narration + decisions panel). */
function renderAgenticDecisionsEvent(data) {
  try {
    const payload = JSON.parse(data);
    // Token-counting: stash projected simulator usage for the results-page panel.
    state.tokenUsage.simulator = {
      inputTokens: payload.sim_input_tokens_total || 0,
      outputTokens: payload.sim_output_tokens_total || 0,
      inputMedianPerRun: payload.sim_input_tokens_per_run_median || 0,
      outputMedianPerRun: payload.sim_output_tokens_per_run_median || 0,
    };
    renderAgenticNarration(payload);
    renderAgenticDecisionsPanel(payload);
    // Token panel is rendered once at run completion (and on restore), AFTER the
    // markdown body and this agentic panel exist, so it is reliably the last
    // child of #results-card-content. Rendering it mid-stream risked an
    // ordering race.
  } catch (err) {
    debugLog('simulation', 'failed to parse agentic_decisions payload', { err, data });
  }
}

/** Parse and render a simulation_summary payload (Phase B arrival headline). */
function renderSimulationSummaryEvent(data) {
  try {
    const summary = JSON.parse(data);
    renderPhaseBHeadline(summary);
  } catch (err) {
    debugLog('simulation', 'failed to parse simulation_summary payload', { err, data });
  }
}

/**
 * Stop a running simulation. POSTs to the cancel endpoint with the id the
 * server sent as the first SSE event, then leaves the stream open: the engine
 * stops between runs and streams the partial aggregate plus a "stopped after
 * X/N runs" banner through the normal render path, which restores the buttons
 * in doSimulate's `finally`.
 */
export async function stopSimulation() {
  const id = state.currentCancelId;
  if (!id) return;
  const stopBtn = document.getElementById('sim-stop-btn');
  if (stopBtn) stopBtn.disabled = true; // guard against double-clicks
  const hint = document.getElementById('actions-hint');
  if (hint) hint.textContent = 'Stopping — finishing the current run…';
  debugLog('simulation', 'Cancellation requested', { id });
  try {
    const resp = await fetch('/api/cancel/' + encodeURIComponent(id), { method: 'POST' });
    // 404 means the run already finished (benign race) — treat as acknowledged.
    if (!resp.ok && resp.status !== 404) {
      debugWarn('simulation', 'cancel request returned error', { status: resp.status });
    }
  } catch (err) {
    debugWarn('simulation', 'cancel request failed', { message: err?.message });
  }
}

// ─────────────────────────────────────────────────────
// Filter verbose thinking output - keep only the structured response
// ─────────────────────────────────────────────────────
function filterThinkingOutput(text) {
  const originalLen = text.length;
  // Remove all repetitive thinking patterns that indicate looping
  text = text.replaceAll(/\*\*Wait, I need to check.*?\n/gi, '');
  text = text.replaceAll(/The prompt lists \d+ tasks\. I will use exactly those\.\n/gi, '');
  text = text.replaceAll(/The XML shows.*?\n/gi, '');
  text = text.replaceAll(/So the \d+ tasks match the XML logic\.\n/gi, '');
  
  // Remove repetitive "I will" statements
  const lines = text.split('\n');
  let result = [];
  let lastLine = '';
  
  for (const line of lines) {
    // Skip if this line is too similar to the last one (repetition detection)
    if (line === lastLine || line.trim() === '') {
      continue;
    }
    
    // Skip verbose meta-commentary
    if (line.includes('Wait, I') || 
        line.includes('Let me check') ||
        line.includes('I need to') ||
        line.includes('I should') ||
        line.includes('I will ensure') ||
        line.includes('I will also ensure') ||
        line.includes('Let me construct') ||
        line.includes('Let me output')) {
      continue;
    }
    
    // Only keep actual response content
    if (line.trim().length > 0) {
      result.push(line);
    }
    lastLine = line;
  }
  
  // Join and clean up excessive whitespace
  let cleaned = result.join('\n').replaceAll(/\n{3,}/g, '\n\n').trim();
  
  // If result is too short or mostly empty, return original
  const output = cleaned.length > 50 ? cleaned : text;
  debugLog('simulation', 'Filtered thinking output', {
    before: originalLen,
    after: output.length,
  });
  return output;
}

// ─────────────────────────────────────────────────────
// ─────────────────────────────────────────────────────
function parseSSEEvent(raw) {
  const lines = raw.split('\n');
  let eventName = null;
  const dataLines = [];
  for (const line of lines) {
    if (line.startsWith('event: ')) {
      eventName = line.slice(7).trim();
    } else if (line.startsWith('data: ')) {
      dataLines.push(line.slice(6));
    }
  }
  if (dataLines.length === 0) return null;
  return { eventName, data: dataLines.join('\n') };
}

function dispatchBufferedSSEEvents(buffer, onEvent, includeTrailingPartial = false) {
  const events = buffer.split('\n\n');
  const trailing = events.pop() ?? '';

  for (const event of events) {
    const parsed = parseSSEEvent(event);
    if (parsed) onEvent(parsed);
  }

  if (includeTrailingPartial && trailing.trim()) {
    const parsed = parseSSEEvent(trailing);
    if (parsed) onEvent(parsed);
    return '';
  }

  return trailing;
}

async function readSSEEvents(response, onEvent, onChunk) {
  const reader  = response.body.getReader();
  const decoder = new TextDecoder();
  let   buffer  = '';

  while (true) {
    const { done, value } = await reader.read();
    if (done) break;
    onChunk?.(value);

    buffer += decoder.decode(value, { stream: true });
    buffer = dispatchBufferedSSEEvents(buffer, onEvent);
  }

  buffer += decoder.decode();
  dispatchBufferedSSEEvents(buffer, onEvent, true);
}

async function streamSSE(response, onToken, onNamedEvent) {
  let chunkCount = 0;
  let eventCount = 0;
  let byteCount = 0;

  await readSSEEvents(response, ({ eventName, data }) => {
    eventCount += 1;
    if (eventName && onNamedEvent) {
      onNamedEvent(eventName, data);
    } else if (!eventName) {
      onToken(data);
    }
  }, value => {
    chunkCount += 1;
    byteCount += value?.length || 0;
  });
  debugLog('simulation', 'SSE stream stats', { chunkCount, eventCount, byteCount });
}

// ─────────────────────────────────────────────────────
// SSE v2: handles named events (event: params_json, event: diagnostics, event: agent_status)
// ─────────────────────────────────────────────────────
export async function streamSSEv2(response, { onToken, onParamsJson, onDiagnostics, onAgentStatus, onAgentOutput, onAnalysisResult }) {
  await readSSEEvents(response, ({ eventName, data }) => {
    if (eventName === 'agent_output') {
      onAgentOutput?.(data);
    } else if (eventName === 'analysis_result') {
      onAnalysisResult?.(data);
    } else if (eventName === 'params_json') {
      onParamsJson?.(data);
    } else if (eventName === 'diagnostics') {
      onDiagnostics?.(data);
    } else if (eventName === 'agent_status') {
      onAgentStatus?.(data);
    } else {
      onToken?.(data);
    }
  });
}

// ─────────────────────────────────────────────────────
// Agentic decisions panel renderer
// ─────────────────────────────────────────────────────

// The Agentic decisions table is a large diagnostic dump (one row per LLM
// decision — often thousands of near-identical rows). It always renders
// COLLAPSED and its open/closed state is intentionally NOT persisted: a single
// curious click should never doom every future run to a wall of rows. The
// collapsed header still shows the useful one-line summary; expand on demand.

// Narration collapse state. Mirrors the trace-expanded helpers above, but
// defaults to OPEN (true) when nothing is stored — the narration is a short,
// at-a-glance summary, so preserving its prior always-visible behavior is the
// least-surprising default. The user can collapse it and the choice persists.
const AGENTIC_NARRATION_EXPANDED_KEY = 'ps_agenticNarrationExpanded';

function readAgenticNarrationExpanded() {
  try {
    return globalThis.localStorage?.getItem(AGENTIC_NARRATION_EXPANDED_KEY) !== 'false';
  } catch {
    return true;
  }
}

function writeAgenticNarrationExpanded(value) {
  try {
    globalThis.localStorage?.setItem(AGENTIC_NARRATION_EXPANDED_KEY, String(value));
  } catch {
    // ignore — persistence is best-effort
  }
}

function resolveModeLabel(resolvedAgenticMode) {
  if (resolvedAgenticMode === 'think_off') return 'snap';
  if (resolvedAgenticMode === 'think_on') return 'chain-of-thought';
  return null;
}

/**
 * Builds the cache segment for the panel header, e.g.
 *   " · cache: 60% hits (saved 1.8s)"
 * Returns an empty string when the cache wrapper was not active for this run
 * (cache_hit_count and cache_miss_count both 0 or undefined). This keeps the
 * panel header structurally identical to Phase 1/1.5/2A in the cache-disabled
 * default — users who never opted into caching see zero visual change.
 */
function buildCacheSegment(payload) {
  const hits = payload.cache_hit_count || 0;
  const misses = payload.cache_miss_count || 0;
  const total = hits + misses;
  if (total === 0) return '';
  const hitRatePct = Math.round((hits / total) * 100);
  const savedMs = payload.cache_total_latency_saved_ms || 0;
  // Format saved time: <1s shows ms ("780 ms"), else seconds with 1 decimal ("1.8s").
  const savedLabel = savedMs < 1000
    ? `${savedMs} ms`
    : `${(savedMs / 1000).toFixed(1)}s`;
  return ` · cache: ${hitRatePct}% hits (saved ${savedLabel})`;
}

/**
 * Renders DecisionTrace.kind_label as a short, scannable column value.
 * Phase 2C.B introduced "task_assignment" alongside the existing "gateway_route"
 * — this helper keeps the column narrow and the two values visually distinct.
 */
function formatKindLabel(kindLabel) {
  if (kindLabel === 'gateway_route') return 'Gateway';
  if (kindLabel === 'task_assignment') return 'Assign';
  if (kindLabel === 'task_refusal') return 'Refuse';
  if (kindLabel === 'pace_decision') return 'Pace';
  if (kindLabel === 'trace_narration') return 'Narrate';
  return kindLabel ?? '';
}

/**
 * Render the LLM-generated run narration. Phase 3.3 — only present when
 * the backend's `narration_text` is set (narration was enabled AND the LLM
 * produced non-empty text). When absent, this is a no-op and no section
 * is rendered.
 *
 * Inserted ABOVE the agentic-decisions panel so it reads as a top-level
 * stakeholder summary rather than a sub-detail of the trace.
 */
export function renderAgenticNarration(payload) {
  // Remove any existing narration section first (re-render on every payload)
  const existing = document.getElementById('agentic-narration-section');
  if (existing) existing.remove();

  if (!payload?.narration_text) return;

  const section = document.createElement('section');
  section.id = 'agentic-narration-section';
  section.className = 'agentic-narration-section';

  // Clickable header (chevron + title) — toggles the body below. Mirrors the
  // agentic-decisions-panel collapse pattern so both sections feel the same.
  const expanded = readAgenticNarrationExpanded();

  const header = document.createElement('header');
  header.className = 'agentic-narration-header';
  header.style.cursor = 'pointer';

  const chevron = document.createElement('span');
  chevron.className = 'agentic-chevron';
  chevron.textContent = expanded ? '▾' : '▸';
  header.appendChild(chevron);

  const title = document.createElement('h3');
  title.textContent = 'Run narration';
  header.appendChild(title);

  section.appendChild(header);

  // Collapsible body — paragraph + disclaimer.
  const body = document.createElement('div');
  body.className = 'agentic-narration-body';
  body.style.display = expanded ? '' : 'none';

  const para = document.createElement('p');
  para.textContent = payload.narration_text;
  body.appendChild(para);

  // Honest disclaimer per spec §10 risk row "narration hallucinations"
  const disclaimer = document.createElement('div');
  disclaimer.className = 'agentic-narration-disclaimer';
  disclaimer.textContent = 'LLM-generated narration — verify against the data';
  body.appendChild(disclaimer);

  section.appendChild(body);

  // Toggle expansion + persist the choice.
  header.addEventListener('click', () => {
    const isOpen = body.style.display !== 'none';
    body.style.display = isOpen ? 'none' : '';
    chevron.textContent = isOpen ? '▸' : '▾';
    writeAgenticNarrationExpanded(!isOpen);
  });

  // Attach below the run results. renderAgenticNarration runs before
  // renderAgenticDecisionsPanel on the same payload, and both append to this
  // anchor — so the order ends up: results-body (run table) → narration →
  // decisions panel. Decision telemetry reads as a follow-up to the results
  // rather than sitting on top of them.
  const anchor = document.getElementById('results-card-content')
    ?? document.getElementById('results-body')?.parentElement
    ?? document.getElementById('results-body')
    ?? document.body;
  anchor.appendChild(section);
}

/**
 * Build the emergent-variable telemetry rows (Phase 6 — QualityOutcome /
 * DurationModulator). Returns a `<div>` element, or `null` when the payload
 * carries no emergent activity (older / pre-spec simulations) so we don't show
 * spurious "0 quality outcomes" rows. Gracefully defaults every field.
 */
function buildEmergentStatsRows(payload, decisionCount) {
  const qualityCount = payload.quality_outcome_count ?? 0;
  const reworkCount = payload.quality_outcome_rework_count ?? 0;
  const durationAvg = payload.duration_modulator_avg ?? 1;
  const totalEmergentFallbacks =
    (payload.quality_outcome_fallbacks ?? 0) + (payload.duration_modulator_fallbacks ?? 0);

  if (qualityCount <= 0 && durationAvg === 1 && totalEmergentFallbacks <= 0) {
    return null;
  }

  const emergentStats = document.createElement('div');
  emergentStats.className = 'agentic-emergent-stats';

  const qualityRow = document.createElement('div');
  qualityRow.textContent = `Quality outcomes triggered: ${qualityCount} (${reworkCount} rework)`;
  emergentStats.appendChild(qualityRow);

  const durationRow = document.createElement('div');
  durationRow.textContent = `Avg duration multiplier: ${durationAvg.toFixed(2)}`;
  emergentStats.appendChild(durationRow);

  if (totalEmergentFallbacks > 0) {
    const fallbackRow = document.createElement('div');
    const totalEmergentCalls = decisionCount > 0 ? decisionCount : 1;
    const fallbackRate = totalEmergentFallbacks / totalEmergentCalls;
    fallbackRow.textContent = `Emergent-variable fallbacks: ${totalEmergentFallbacks}`;
    fallbackRow.className = emergentFallbackClass(fallbackRate);
    emergentStats.appendChild(fallbackRow);
  }

  return emergentStats;
}

/** Severity CSS class for an emergent-variable fallback rate (empty = normal). */
function emergentFallbackClass(rate) {
  if (rate >= 0.5) return 'agentic-fallback-high';
  if (rate >= 0.1) return 'agentic-fallback-amber';
  return '';
}

export function renderAgenticDecisionsPanel(payload) {
  // Remove any existing panel from a prior run.
  const existing = document.getElementById('agentic-decisions-panel');
  if (existing) existing.remove();

  const panel = document.createElement('section');
  panel.id = 'agentic-decisions-panel';
  panel.className = 'agentic-decisions-panel';

  // Header (always visible — chevron + title + summary)
  const header = document.createElement('header');
  header.style.cursor = 'pointer';

  const chevron = document.createElement('span');
  // Always start collapsed (see note above the helpers) — no persisted state.
  const expanded = false;
  chevron.textContent = expanded ? '▾' : '▸';
  chevron.className = 'agentic-chevron';
  header.appendChild(chevron);

  const title = document.createElement('h3');
  title.textContent = 'Agentic decisions';
  header.appendChild(title);

  const summary = document.createElement('div');
  summary.className = 'agentic-summary';
  const fallbackCount = (payload.decision_traces || []).filter(t => t.fallback_used).length;
  const modeLabel = resolveModeLabel(payload.resolved_agentic_mode);
  const modeSuffix = modeLabel ? ` (${modeLabel})` : '';
  const decisionCount = payload.llm_decision_count ?? 0;
  const latencyTotal = payload.llm_latency_ms_total ?? 0;
  const modelUsed = payload.model_used ?? '?';
  summary.textContent = `${decisionCount} calls · ${latencyTotal} ms total · ${fallbackCount} fallback${fallbackCount === 1 ? '' : 's'} · ${modelUsed}${modeSuffix}${buildCacheSegment(payload)}`;
  header.appendChild(summary);

  if (payload.decision_traces_truncated) {
    const note = document.createElement('div');
    note.className = 'agentic-truncation-note';
    note.textContent = `showing first ${(payload.decision_traces || []).length} of ${payload.llm_decision_count} decisions — raise via PS_AGENTIC_TRACE_LIMIT`;
    header.appendChild(note);
  }

  // Emergent-variable telemetry rows (Phase 6). Extracted into a helper to keep
  // this function under the cognitive-complexity threshold (Sonar §11.5).
  const emergentStats = buildEmergentStatsRows(payload, decisionCount);
  if (emergentStats) header.appendChild(emergentStats);

  panel.appendChild(header);

  // Table body (toggled by chevron click)
  const tableWrap = document.createElement('div');
  tableWrap.className = 'agentic-table-wrap';
  tableWrap.style.display = expanded ? '' : 'none';

  const table = document.createElement('table');
  const thead = document.createElement('thead');
  const headRow = document.createElement('tr');
  ['Kind', 'Target', 'Decision', 'Latency (ms)', 'Fallback', 'Reason'].forEach(label => {
    const th = document.createElement('th');
    th.textContent = label;
    headRow.appendChild(th);
  });
  thead.appendChild(headRow);
  table.appendChild(thead);

  const tbody = document.createElement('tbody');
  (payload.decision_traces || []).forEach(trace => {
    const tr = document.createElement('tr');
    [
      formatKindLabel(trace.kind_label),
      trace.kind_target ?? '',
      trace.decision ?? '',
      String(trace.latency_ms ?? 0),
      trace.fallback_used ? '✓' : '',
      trace.fallback_used ? (trace.fallback_reason ?? '') : '',
    ].forEach(cell => {
      const td = document.createElement('td');
      td.textContent = cell;
      tr.appendChild(td);
    });
    tbody.appendChild(tr);
  });
  table.appendChild(tbody);
  tableWrap.appendChild(table);
  panel.appendChild(tableWrap);

  // Click handler — toggle expansion for this view only (not persisted, so the
  // panel reverts to collapsed on the next render).
  header.addEventListener('click', () => {
    const isOpen = tableWrap.style.display !== 'none';
    tableWrap.style.display = isOpen ? 'none' : '';
    chevron.textContent = isOpen ? '▸' : '▾';
  });

  // Attach to the results card content area (same parent as results-body)
  const anchor = document.getElementById('results-card-content')
    ?? document.getElementById('results-body')?.parentElement
    ?? document.getElementById('results-body')
    ?? document.body;
  anchor.appendChild(panel);
}

// ─────────────────────────────────────────────────────
// Token-counting panel (cloud-API cost estimation)
// ─────────────────────────────────────────────────────

/** Format a token count with thousands separators, or '—' when the phase
 *  did not run this session. */
function fmtTokens(value) {
  if (value === null || value === undefined) return '—';
  return Number(value).toLocaleString();
}

/**
 * Render the Token Usage panel at the bottom of the results page. Reads the
 * three per-phase totals stashed on `state.tokenUsage` as each SSE stream
 * completes. Idempotent — removes any prior instance before re-appending, so
 * it can be called both on the agentic_decisions event and at run completion.
 *
 * Simulator figures are "projected" (decision cache ignored — every decision
 * counted at its representative cost) so they estimate cloud cost without
 * caching. Counts use Ollama's tokenizer; a cloud model's tokenizer differs
 * slightly, so treat the numbers as an estimate.
 */
export function renderTokenUsagePanel() {
  const existing = document.getElementById('token-usage-panel');
  if (existing) existing.remove();

  const tu = (state.tokenUsage) || { analysis: null, params: null, simulator: null };
  const sim = tu.simulator;

  const panel = document.createElement('section');
  panel.id = 'token-usage-panel';
  panel.className = 'agentic-decisions-panel';

  const header = document.createElement('header');
  const title = document.createElement('h3');
  title.textContent = 'Token usage (cost estimate)';
  header.appendChild(title);
  const summary = document.createElement('div');
  summary.className = 'agentic-summary';
  summary.textContent = 'Input/output tokens per phase for estimating cloud-API cost. '
    + 'Simulator figures are projected (decision cache ignored); counts use the local '
    + "tokenizer, so a cloud model's billing will differ slightly.";
  header.appendChild(summary);
  panel.appendChild(header);

  const tableWrap = document.createElement('div');
  tableWrap.className = 'agentic-table-wrap';

  const table = document.createElement('table');
  const thead = document.createElement('thead');
  const headRow = document.createElement('tr');
  ['Phase', 'Input tokens', 'Output tokens'].forEach(label => {
    const th = document.createElement('th');
    th.textContent = label;
    headRow.appendChild(th);
  });
  thead.appendChild(headRow);
  table.appendChild(thead);

  const rows = [
    ['Analysis', tu.analysis ? tu.analysis.inputTokens : null, tu.analysis ? tu.analysis.outputTokens : null],
    ['Parameter generation', tu.params ? tu.params.inputTokens : null, tu.params ? tu.params.outputTokens : null],
    ['Simulator (total, projected)', sim ? sim.inputTokens : null, sim ? sim.outputTokens : null],
    ['Simulator (median per run)', sim ? sim.inputMedianPerRun : null, sim ? sim.outputMedianPerRun : null],
  ];

  const tbody = document.createElement('tbody');
  rows.forEach(([label, inTok, outTok]) => {
    const tr = document.createElement('tr');
    [label, fmtTokens(inTok), fmtTokens(outTok)].forEach((cell, idx) => {
      const td = document.createElement('td');
      td.textContent = cell;
      if (idx > 0) td.style.textAlign = 'right';
      tr.appendChild(td);
    });
    tbody.appendChild(tr);
  });
  table.appendChild(tbody);
  tableWrap.appendChild(table);
  panel.appendChild(tableWrap);

  const anchor = document.getElementById('results-card-content')
    ?? document.getElementById('results-body')?.parentElement
    ?? document.getElementById('results-body')
    ?? document.body;
  anchor.appendChild(panel);
}

// ─────────────────────────────────────────────────────
// Phase B: arrival-stream headline renderer
// ─────────────────────────────────────────────────────

/**
 * Build a Phase B arrival-stream headline string from a SummaryResult payload.
 * Exported for unit-testing; also called by renderPhaseBHeadline.
 * Returns null when arrival streams were not active (no Phase B fields).
 */
export function buildPhaseBHeadlineText(summary) {
  const completed = summary?.total_cases_completed_across_runs;
  const inFlight = summary?.total_cases_still_in_flight_across_runs ?? 0;
  if (completed === undefined || completed === null || completed === 0 && inFlight === 0) {
    return null;
  }
  const avg = summary.avg_case_cycle_time_min;
  const avgStr = (avg === null || avg === undefined) ? null : `avg cycle time ${avg.toFixed(2)} min`;
  const parts = [];
  if (avgStr) parts.push(avgStr);
  parts.push(`${completed} case${completed === 1 ? '' : 's'} completed`);
  if (inFlight > 0) {
    parts.push(`${inFlight} case${inFlight === 1 ? '' : 's'} still in-flight at window end`);
  }
  return parts.join(' · ');
}

/**
 * Render a Phase B arrival-stream headline chip into the results-body.
 * Injected BEFORE the markdown renders (named SSE events fire before
 * the terminal data event). A subsequent flushMarkdownRender call will
 * replace results-body.innerHTML, so this prepend approach only works
 * if the headline is appended AFTER the final markdown render — but
 * since SSE named events come before the markdown data event we instead
 * store the summary and inject the headline element after the final render.
 */
export function renderPhaseBHeadline(summary) {
  // Store for post-render injection (flushMarkdownRender overwrites innerHTML).
  renderPhaseBHeadline._pending = summary;
}

/**
 * Called after flushMarkdownRender to inject a stored Phase B headline
 * at the top of results-body. No-op when no Phase B summary was received.
 */
export function injectPhaseBHeadlineIfPending() {
  // NOTE: do NOT clear `_pending` here. flushMarkdownRender() overwrites
  // results-body innerHTML on every streamed token, so the chip must be
  // re-prepended after each render. Clearing on first inject made the headline
  // flash once mid-stream and then vanish on the next overwrite. `_pending` is
  // reset per-run in doSimulate(), so it never carries stale data across runs.
  const summary = renderPhaseBHeadline._pending;
  if (!summary) return;
  const text = buildPhaseBHeadlineText(summary);
  if (!text) return;
  const body = document.getElementById('results-body');
  if (!body) return;
  const inFlight = summary.total_cases_still_in_flight_across_runs ?? 0;
  const chipClass = inFlight > 0 ? 'phase-b-headline phase-b-headline--warn' : 'phase-b-headline';
  const chip = document.createElement('div');
  chip.className = chipClass;
  chip.textContent = text;
  body.prepend(chip);
}

// ─────────────────────────────────────────────────────
// Validation-failed renderer
// ─────────────────────────────────────────────────────
export function renderValidationGaps(gaps) {
  const body = document.getElementById('results-body');
  if (!body) return;
  const items = (gaps || []).map(g => `<li>${esc(g.message || JSON.stringify(g))}</li>`).join('');
  body.innerHTML = `
    <div class="validation-error">
      <strong>Cannot simulate: validation failed</strong>
      <ul>${items}</ul>
    </div>
  `;
}

// ─────────────────────────────────────────────────────
// Copy results
// ─────────────────────────────────────────────────────
export function copyResults() {
  navigator.clipboard.writeText(state.lastResultsText).then(
    () => toast('Copied to clipboard'),
    () => toast('❌ Could not copy')
  );
}

// ─────────────────────────────────────────────────────
// Export step-by-step run details as .txt
// ─────────────────────────────────────────────────────
export async function exportRuns() {
  const resp = await fetch('/api/export/runs');
  if (!resp.ok) {
    toast('No simulation data yet — run a simulation first');
    return;
  }
  const blob = await resp.blob();
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = 'simulation-runs.txt';
  a.click();
  URL.revokeObjectURL(url);
}

// Expose functions globally for onclick handlers
globalThis.saveThroughput = saveThroughput;
globalThis.exportRuns = exportRuns;
