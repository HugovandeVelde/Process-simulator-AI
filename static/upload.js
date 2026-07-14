import { state, uid, clearAllAiChosen, syncGeneralAiHighlights, savePersistedState, clearPersistedState, markStateDirty } from './state.js?v=token-usage-1';
import { renderBpmn } from './bpmn-viewer.js?v=token-usage-1';
import { show, hide, toast, fuzzyMatch, slugify, md2html, wrapResultsSections } from './utils.js?v=token-usage-1';
import { renderTimetablesTable } from './timetables.js?v=token-usage-1';
import { renderResourcesTable, makeResource } from './resources.js?v=token-usage-1';
import { defaultTaskCfg } from './tasks.js?v=token-usage-1';
import { synthesizeDefaultGatewaysFromGraph } from './gateways.js?v=token-usage-1';
import { renderDiagramObjects } from './diagram-objects.js?v=token-usage-1';
import { initLearning } from './learning.js?v=token-usage-1';
import { requestOverviewRender } from './overview.js?v=token-usage-1';
import { debugLog, debugError } from './debug.js?v=token-usage-1';
import {
  appendAiReasoning,
  consumeAgentOutput,
  consumeAgentStatus,
  prepareReasoningUi,
  streamSSEv2,
} from './simulation.js?v=token-usage-1';

// ─────────────────────────────────────────────────────
// File drop zones
// ─────────────────────────────────────────────────────
function setupDropZone(dzId, inputId, onFile) {
  const dz  = document.getElementById(dzId);
  const inp = document.getElementById(inputId);

  inp.addEventListener('change', () => { if (inp.files[0]) onFile(inp.files[0]); });
  dz.addEventListener('dragover',  e => { e.preventDefault(); dz.classList.add('dragging'); });
  dz.addEventListener('dragleave', () => dz.classList.remove('dragging'));
  dz.addEventListener('drop', e => {
    e.preventDefault(); dz.classList.remove('dragging');
    const f = e.dataTransfer.files[0];
    if (f) onFile(f);
  });
}

// Extensions the backend's analyzer and markdown-parser pipelines understand.
// Anything outside this list is rejected at the file-picker step so users get
// a clear, actionable error instead of an opaque server failure (e.g. .docx
// is a zipped archive that neither parser can read and would otherwise either
// trigger HTTP 413 — pre-32MB-limit — or a cryptic parse error downstream).
const SUPPORTED_EXTS = ['md', 'markdown', 'xml', 'bpmn', 'json', 'yaml', 'yml'];

function isSupportedSourceFile(file) {
  return SUPPORTED_EXTS.includes(sourceExtension(file?.name || ''));
}

function unsupportedFileMessage(file) {
  const ext = sourceExtension(file?.name || '');
  const supported = SUPPORTED_EXTS.map(e => `.${e}`).join(', ');
  const head = ext ? `Unsupported file type ".${ext}".` : 'File has no extension.';
  return `${head} Supported: ${supported}.`;
}

export function initFileUploadHandlers() {
  setupDropZone('dz-source', 'inp-source', f => {
    if (!isSupportedSourceFile(f)) {
      toast('❌ ' + unsupportedFileMessage(f), 6000);
      // Reset the input value so the same file can be re-picked after the
      // user notices the message (browsers suppress `change` for identical
      // re-selections otherwise).
      const inp = document.getElementById('inp-source');
      if (inp) inp.value = '';
      return;
    }
    state.sourceFile = f;
    document.getElementById('source-name').textContent = '✓ ' + f.name;
    document.getElementById('source-name').classList.remove('hidden');
    document.getElementById('dz-source').classList.add('ok');
    document.getElementById('upload-btn').disabled = false;
  });
}

function sourceExtension(fileName = '') {
  const lower = fileName.toLowerCase();
  const match = /\.([^.]+)$/.exec(lower);
  return match ? match[1] : '';
}

function isMarkdownSource(file) {
  return ['md', 'markdown'].includes(sourceExtension(file?.name || ''));
}

function analysisDownloadName(fileName = '') {
  const trimmed = String(fileName || '').trim();
  if (!trimmed) return 'analysis-report.md';
  const base = trimmed.replace(/\.[^.]+$/, '').trim();
  return `${base || 'analysis-report'}-analysis.md`;
}

export function resetAnalysisPanel() {
  state.lastAnalysisText = '';
  state.lastAnalysisFilename = '';

  const body = document.getElementById('analysis-body');
  if (body) body.innerHTML = '';

  const actions = document.getElementById('analysis-actions');
  if (actions) actions.classList.add('hidden');

  hide('analysis-card');
}

export function copyAnalysis() {
  if (!state.lastAnalysisText) {
    toast('No analysis report yet');
    return;
  }
  navigator.clipboard.writeText(state.lastAnalysisText).then(
    () => toast('Analysis copied to clipboard'),
    () => toast('❌ Could not copy analysis')
  );
}

export function downloadAnalysis() {
  if (!state.lastAnalysisText) {
    toast('No analysis report yet');
    return;
  }
  const blob = new Blob([state.lastAnalysisText], { type: 'text/markdown;charset=utf-8' });
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = state.lastAnalysisFilename || 'analysis-report.md';
  a.click();
  URL.revokeObjectURL(url);
}

async function applyUploadedModel(m, successMessage) {
  // Drop any stale persisted blob from the previous upload before mutating
  // state — keeps half-saved fragments from leaking into the new session.
  clearPersistedState();
  state.model = m;
  debugLog('upload', 'Upload parsed successfully', {
    title: m.title,
    tasks: m.tasks?.length || 0,
    participants: m.participants?.length || 0,
    lanes: m.pools_and_lanes?.length || 0,
    hasXml: !!m.raw_xml,
  });
  initLearning(m.title);
  clearAllAiChosen();
  const laneMap = m.raw_xml ? enrichModelFromXml(m, m.raw_xml) : {};
  await renderBpmn(m.raw_xml || '');
  renderParamForm(m);
  applyLaneAssignments(laneMap);
  hide('params-placeholder');
  show('params-card');
  show('actions-card');
  toast(successMessage);
  // Immediate (non-debounced) save: a fast nav-away right after upload still
  // wins, even before any parameter-edit debounce fires.
  savePersistedState();
}

/**
 * Paint the analysis markdown into the analysis card. Extracted from
 * `showGeneratedAnalysis` so the restore path in `main.js` can re-paint
 * without re-running the state mutation.
 */
export function paintAnalysisBody(markdown) {
  const body = document.getElementById('analysis-body');
  if (body) body.innerHTML = wrapResultsSections(md2html(markdown));
  const analysisActions = document.getElementById('analysis-actions');
  if (analysisActions) analysisActions.classList.remove('hidden');
  show('analysis-card');
}

function showGeneratedAnalysis(markdown, sourceName) {
  state.lastAnalysisText = markdown;
  state.lastAnalysisFilename = analysisDownloadName(sourceName);
  paintAnalysisBody(markdown);
  // showGeneratedAnalysis doesn't go through requestOverviewRender, so we
  // need an explicit dirty mark to ensure the analysis text gets persisted.
  markStateDirty();
}

async function uploadMarkdownSource() {
  const fd = new FormData();
  fd.append('md', state.sourceFile);

  const resp = await fetch('/api/upload', { method: 'POST', body: fd });
  if (!resp.ok) {
    if (resp.status === 413) {
      throw new Error('File too large (server cap is 32 MB).');
    }
    const msg = await resp.text();
    throw new Error(msg.trim() || `HTTP ${resp.status}`);
  }
  return resp.json();
}

// ─────────────────────────────────────────────────────
// Analyzer inline progress indicator
// ─────────────────────────────────────────────────────
const ANALYZER_PHASES = ['parser', 'actors', 'structure', 'flow', 'data', 'reporter'];

// Module-level state so unit tests and the live run share the same object.
const _analyzerProgress = {
  done: new Set(),
  errored: false,
  hideTimer: null,
};

function resetAnalyzerProgress() {
  _analyzerProgress.done.clear();
  _analyzerProgress.errored = false;
  if (_analyzerProgress.hideTimer) {
    clearTimeout(_analyzerProgress.hideTimer);
    _analyzerProgress.hideTimer = null;
  }
}

function renderAnalyzerProgress() {
  const root = document.getElementById('upload-progress');
  if (!root) return;
  const segs = root.querySelectorAll('.ai-inline-progress__seg');
  for (const seg of segs) {
    const phase = seg.dataset.phase;
    seg.classList.remove('ai-inline-progress__seg--done', 'ai-inline-progress__seg--error');
    if (_analyzerProgress.done.has(phase)) {
      seg.classList.add('ai-inline-progress__seg--done');
    }
  }
  // If errored, mark the first not-done segment as the error segment.
  if (_analyzerProgress.errored) {
    for (const seg of segs) {
      const phase = seg.dataset.phase;
      if (!_analyzerProgress.done.has(phase)) {
        seg.classList.add('ai-inline-progress__seg--error');
        break;
      }
    }
  }
  const textEl = document.getElementById('upload-progress-text');
  if (textEl) {
    const count = _analyzerProgress.done.size;
    if (count >= ANALYZER_PHASES.length) {
      textEl.textContent = `✓ ${count} / ${ANALYZER_PHASES.length} done`;
    } else {
      textEl.textContent = `${count} / ${ANALYZER_PHASES.length} done`;
    }
  }
}

export function showAnalyzerProgress() {
  resetAnalyzerProgress();
  const root = document.getElementById('upload-progress');
  if (root) root.hidden = false;
  renderAnalyzerProgress();
}

export function hideAnalyzerProgress() {
  const root = document.getElementById('upload-progress');
  if (root) root.hidden = true;
  resetAnalyzerProgress();
}

// SSE event shape (analyzer): {agent, label, phase, status, message, cycle}
// where phase ∈ {parser, actors, structure, flow, data, reporter}
// and status ∈ {working, done, error}.
export function updateAnalyzerProgress(rawEvent) {
  let parsed;
  try {
    parsed = typeof rawEvent === 'string' ? JSON.parse(rawEvent) : rawEvent;
  } catch {
    return;
  }
  if (!parsed || typeof parsed !== 'object') return;
  const phase = parsed.phase;
  const status = parsed.status;
  if (!ANALYZER_PHASES.includes(phase)) return;

  if (status === 'done') {
    if (!_analyzerProgress.errored) _analyzerProgress.done.add(phase);
  } else if (status === 'error') {
    _analyzerProgress.errored = true;
  }
  renderAnalyzerProgress();
}

export function finishAnalyzerProgress({ success = true } = {}) {
  if (success && !_analyzerProgress.errored) {
    // Force a final 6/6 visual.
    for (const phase of ANALYZER_PHASES) _analyzerProgress.done.add(phase);
    renderAnalyzerProgress();
    if (_analyzerProgress.hideTimer) clearTimeout(_analyzerProgress.hideTimer);
    _analyzerProgress.hideTimer = setTimeout(() => {
      hideAnalyzerProgress();
    }, 1500);
    return;
  }
  if (!success) {
    // Failures that did NOT arrive via an `agent_status: error` event
    // (HTTP failure, stream abort, terminal event without a model) leave
    // `errored` false. Force it true so renderAnalyzerProgress paints the
    // error class on the first not-done segment instead of leaving the bar
    // looking like it is still running.
    _analyzerProgress.errored = true;
    renderAnalyzerProgress();
  }
  // On failure: keep visible (counter frozen, error class on in-flight segment).
}

async function uploadDiagramSource() {
  resetAnalysisPanel();
  showAnalyzerProgress();
  const pre = prepareReasoningUi({
    hint: 'Analysing the uploaded diagram and generating markdown…',
    dotId: 'ai-dot',
    initialAgents: [{ agent: 'parser', label: 'Parser' }],
  });
  hide('results-card');

  const resp = await fetch('/api/stream/analyser', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      filename: state.sourceFile.name,
      content: await state.sourceFile.text(),
    }),
  });
  if (!resp.ok) {
    finishAnalyzerProgress({ success: false });
    // Read the response body so the user gets a meaningful message (e.g.,
    // "unsupported XML format" / "validation error: ...") instead of just
    // an opaque "HTTP 4xx". Mirrors the markdown branch's behavior.
    let serverMsg = '';
    try { serverMsg = await resp.text(); } catch { /* network already closed */ }
    if (resp.status === 413) {
      throw new Error('File too large (server cap is 32 MB).');
    }
    throw new Error(serverMsg.trim() || `HTTP ${resp.status}`);
  }

  // The error message itself is surfaced by doUpload's catch via toast()
  // (upload.js around line 339); the indicator only needs to know success
  // vs failure so it can paint the error class on the first not-done segment.
  let analysisResult = null;
  try {
    await streamSSEv2(resp, {
      onToken(token) {
        appendAiReasoning(pre, token);
      },
      onAgentOutput(data) {
        consumeAgentOutput(data);
      },
      onAgentStatus(status) {
        consumeAgentStatus(status);
        updateAnalyzerProgress(status);
      },
      onAnalysisResult(data) {
        analysisResult = JSON.parse(data);
        // Token-counting: stash analyser usage for the results-page panel.
        state.tokenUsage.analysis = {
          inputTokens: analysisResult.input_tokens || 0,
          outputTokens: analysisResult.output_tokens || 0,
        };
      },
    });
  } catch (err) {
    finishAnalyzerProgress({ success: false });
    throw err;
  }

  if (!analysisResult?.model) {
    finishAnalyzerProgress({ success: false });
    throw new Error('Diagram analysis completed without a process model.');
  }

  finishAnalyzerProgress({ success: true });
  showGeneratedAnalysis(analysisResult.markdown || '', state.sourceFile?.name || '');
  return analysisResult.model;
}

// ─────────────────────────────────────────────────────
// Upload & parse
// ─────────────────────────────────────────────────────
export async function doUpload() {
  debugLog('upload', 'Upload started', {
    source: state.sourceFile?.name || null,
  });
  if (!state.sourceFile) return;
  // Defensive: setupDropZone gates picked files by extension, but a future
  // caller (e.g., direct state mutation, programmatic test setup) could
  // bypass that. Re-check here so the user never sees an opaque server
  // failure caused by an unsupported file format.
  if (!isSupportedSourceFile(state.sourceFile)) {
    toast('❌ ' + unsupportedFileMessage(state.sourceFile), 6000);
    return;
  }
  resetAnalysisPanel();
  // Token-counting: clear the previous model's per-phase counts so a new upload
  // doesn't show stale numbers. The analyser (XML path) repopulates `analysis`
  // via onAnalysisResult below; markdown uploads run no analyser so it stays null.
  state.tokenUsage = { analysis: null, params: null, simulator: null };
  const btn = document.getElementById('upload-btn');
  btn.disabled = true;
  btn.innerHTML = `<span class="spin"></span> ${isMarkdownSource(state.sourceFile) ? 'Parsing…' : 'Analyzing…'}`;

  try {
    const m = isMarkdownSource(state.sourceFile)
      ? await uploadMarkdownSource()
      : await uploadDiagramSource();
    await applyUploadedModel(
      m,
      isMarkdownSource(state.sourceFile)
        ? 'Process parsed successfully'
        : 'Diagram analysed and converted into a process report'
    );
    btn.textContent = '✓ Ready';
  } catch (err) {
    debugError('upload', 'Upload failed', { message: err.message });
    btn.disabled = false;
    btn.textContent = 'Analyze & Continue →';
    toast('❌ ' + err.message, 5000);
  }
}

// ─────────────────────────────────────────────────────
// XML enrichment
// ─────────────────────────────────────────────────────
function isWordChar(ch) {
  return (
    (ch >= 'a' && ch <= 'z') ||
    (ch >= 'A' && ch <= 'Z') ||
    (ch >= '0' && ch <= '9') ||
    ch === '_'
  );
}

function trimEndSpaces(value) {
  let end = value.length;
  while (end > 0 && ' \t\r\n'.includes(value[end - 1])) end -= 1;
  return value.slice(0, end);
}

function extractUnderSuffix(value) {
  const raw = String(value || '');
  const trimmedEnd = trimEndSpaces(raw);
  if (!trimmedEnd.endsWith(')')) return null;

  const close = trimmedEnd.length - 1;
  const open = trimmedEnd.lastIndexOf('(', close);
  if (open < 0) return null;

  const inner = trimmedEnd.slice(open + 1, close).trimStart();
  const innerLower = inner.toLowerCase();
  if (!innerLower.startsWith('under')) return null;
  const next = inner.charAt('under'.length);
  if (next && isWordChar(next)) return null;

  return {
    before: trimEndSpaces(trimmedEnd.slice(0, open)),
    parent: inner.slice('under'.length).trim(),
  };
}

function normalizeActorName(name) {
  if (!name) return '';
  const base = String(name)
    .replaceAll('**', '')
    .replace(/^\s*(?:pool|lane|role)\s*:\s*/i, '')
    .trim();
  const under = extractUnderSuffix(base);
  return (under ? under.before : base).trim();
}

function laneParentName(raw) {
  const under = extractUnderSuffix(String(raw || ''));
  return under ? normalizeActorName(under.parent) : '';
}

function mergeUniqueNames(...lists) {
  const out = [];
  const seen = new Set();
  for (const list of lists) {
    for (const raw of list || []) {
      const normalized = normalizeActorName(raw);
      if (!normalized) continue;
      const key = normalized.toLowerCase();
      if (seen.has(key)) continue;
      seen.add(key);
      out.push(normalized);
    }
  }
  return out;
}

function enrichModelFromXml(m, xmlString) {
  const doc  = new DOMParser().parseFromString(xmlString, 'text/xml');
  const tags = name => Array.from(doc.getElementsByTagNameNS('*', name));

  // Find which process IDs contain a laneSet (i.e., have lanes → pool is a container, not a direct actor)
  const processesWithLanes = new Set();
  tags('laneSet').forEach(ls => {
    const proc = ls.parentElement;
    if (proc) {
      const id = proc.getAttribute('id');
      if (id) processesWithLanes.add(id);
    }
  });

  // Names of participant pools that are containers (have lanes) — not direct actors
  const poolsWithLaneNames = new Set(
    tags('participant')
      .filter(e => processesWithLanes.has(e.getAttribute('processRef')))
      .map(e => e.getAttribute('name'))
      .map(normalizeActorName)
      .filter(Boolean)
      .map(n => n.toLowerCase())
  );

  const lanes = tags('lane')
    .map(e => e.getAttribute('name'))
    .map(normalizeActorName)
    .filter(Boolean);

  // Only include participants whose referenced process has NO lanes
  const participants = tags('participant')
    .filter(e => !processesWithLanes.has(e.getAttribute('processRef')))
    .map(e => e.getAttribute('name'))
    .map(normalizeActorName)
    .filter(Boolean);

  const taskTagNames = ['task','serviceTask','userTask','manualTask','scriptTask',
    'businessRuleTask','sendTask','receiveTask'];
  const taskElements = taskTagNames.flatMap(t => tags(t));
  const taskNames = taskElements.map(e => e.getAttribute('name'))
    .map(normalizeActorName).filter(Boolean);

  // Filter pool-container names out of MD-parsed participants/pools before merging
  const filterContainers = list => (list || []).filter(
    p => !poolsWithLaneNames.has(p.toLowerCase())
  );

  m.participants    = mergeUniqueNames(filterContainers(m.participants), participants);
  m.pools_and_lanes = mergeUniqueNames(filterContainers(m.pools_and_lanes), lanes);

  // MD tasks are primary — only append XML-only tasks (tasks not in the MD).
  // Strip trailing parenthesised suffixes (e.g. "(task)", "(userTask)") when
  // matching, since the AI reporter sometimes appends them to task names.
  // When a match is found, prefer the clean XML name over the AI-generated one.
  if (taskNames.length > 0) {
    const stripTrailingParenGroup = value => {
      const trimmed = String(value).trimEnd();
      if (!trimmed.endsWith(')')) return trimmed;

      const openIdx = trimmed.lastIndexOf('(');
      if (openIdx === -1) return trimmed;
      if (trimmed.slice(openIdx + 1, -1).includes(')')) return trimmed;

      return trimmed.slice(0, openIdx).trimEnd();
    };

    const normModel = name => stripTrailingParenGroup(name)
      .toLowerCase()
      .replaceAll(/[^a-z0-9]/g, '');
    const normXml = name => String(name)
      .toLowerCase()
      .replaceAll(/[^a-z0-9]/g, '');

    // Build norm → XML name for fast lookup; first XML task wins on collision
    const xmlByNorm = new Map(taskNames.map(n => [normXml(n), n]));

    // Update model task names where XML has a cleaner match
    for (const t of (m.tasks || [])) {
      const key = normModel(t.name);
      if (xmlByNorm.has(key)) {
        t.name = xmlByNorm.get(key);  // prefer clean BPMN name
        xmlByNorm.delete(key);         // mark as matched
      }
    }

    // Append truly XML-only tasks (no match in the model at all)
    const xmlOnly = [...xmlByNorm.values()];
    if (xmlOnly.length > 0) {
      m.tasks = [
        ...(m.tasks || []),
        ...xmlOnly.map(n => ({ name: n, element_type: 'Task' })),
      ];
    }
  }

  // Build taskId → taskName map
  const taskIdToName = {};
  taskElements.forEach(el => {
    const id   = el.getAttribute('id');
    const name = normalizeActorName(el.getAttribute('name'));
    if (id && name) taskIdToName[id] = name;
  });

  // Build taskName(lowercase) → laneName from lane's flowNodeRef children
  const taskNameToLane = {};
  tags('lane').forEach(lane => {
    const laneName = normalizeActorName(lane.getAttribute('name'));
    if (!laneName) return;
    Array.from(lane.getElementsByTagNameNS('*', 'flowNodeRef')).forEach(ref => {
      const taskName = taskIdToName[ref.textContent.trim()];
      if (taskName) taskNameToLane[taskName.toLowerCase()] = laneName;
    });
  });

  return taskNameToLane;
}

globalThis.copyAnalysis = copyAnalysis;
globalThis.downloadAnalysis = downloadAnalysis;

function allActors(m) {
  const parentPoolsWithLanes = new Set(
    (m.pools_and_lanes || [])
      .map(laneParentName)
      .filter(Boolean)
      .map(name => name.toLowerCase())
  );
  const topLevelActors = (m.participants || []).filter(actor =>
    !parentPoolsWithLanes.has(normalizeActorName(actor).toLowerCase())
  );
  return mergeUniqueNames(topLevelActors, m.pools_and_lanes);
}

// Pre-populate task resource dropdowns from BPMN lane→task assignments.
function applyLaneAssignments(taskNameToLane) {
  if (!taskNameToLane || !Object.keys(taskNameToLane).length) return;
  let changed = false;
  for (const t of state.model.tasks) {
    const slug = slugify(t.name);
    const cfg  = state.taskCfg[slug];
    if (!cfg) continue;
    const laneName = taskNameToLane[t.name.toLowerCase()];
    if (!laneName) continue;
    const resource = state.resources.find(r =>
      r.name.toLowerCase() === laneName.toLowerCase() || fuzzyMatch(r.name, laneName)
    );
    if (resource && cfg.resource !== resource.name) {
      cfg.resource = resource.name;
      changed = true;
    }
  }
  if (changed) renderDiagramObjects();
}

// ─────────────────────────────────────────────────────
// Render parameter form
// ─────────────────────────────────────────────────────
function renderParamForm(m) {
  clearAllAiChosen();

  // Seed timetables if first time
  if (state.timetables.length === 0) {
    state.timetables = [{
      id: uid(), name: 'Standard Hours',
      beginDay: 'Monday', endDay: 'Friday',
      beginTime: '09:00', endTime: '17:00',
    }];
  }

  // Seed resources from actors.
  // Use the canonical actor list from the backend when available (expected_actor_names
  // is computed by the same logic that drives prompts and validation, so it stays in sync).
  // Fall back to the frontend allActors() heuristic for models uploaded before this field existed.
  //
  // Resources are seeded WITHOUT a default timetableId. The "Standard Hours" timetable
  // is still seeded in state.timetables above so users can apply it manually from the UI,
  // but assigning it by default means every model behaves as Mon-Fri 09:00-17:00 the moment
  // Phase C's availability_weekly serialization is active — which silently shifts every
  // task start to t=540 and breaks regression assumptions for unconfigured models.
  const canonicalActors = (m.expected_actor_names && m.expected_actor_names.length > 0)
    ? m.expected_actor_names
    : allActors(m);
  const newResources = [];
  for (const a of canonicalActors) {
    newResources.push(makeResource(a, 1, 25, null));
  }
  if (newResources.length === 0) {
    newResources.push(makeResource('Resource 1', 1, 25, null));
  }
  state.resources = newResources;

  // Seed taskCfg
  const newTaskCfg = {};
  for (const t of m.tasks) {
    const slug = slugify(t.name);
    newTaskCfg[slug] = defaultTaskCfg();
  }
  state.taskCfg = newTaskCfg;

  renderTimetablesTable();
  renderResourcesTable();
  // Seed gateways from model.graph if V2 hasn't run yet. The card needs
  // *something* to show; the user can then edit, and the simulate request
  // carries gateways through to the backend.
  if (!state.lastParameterSet && state.model?.graph) {
    state.lastParameterSet = {
      gateways: synthesizeDefaultGatewaysFromGraph(state.model.graph),
    };
  }
  renderDiagramObjects();
  syncGeneralAiHighlights();
  requestOverviewRender();
}
