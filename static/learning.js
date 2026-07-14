// ─────────────────────────────────────────────────────
// Self-learning: capture user overrides of AI values,
// persist them durably, sync to the backend, and
// surface reasonings.
// ─────────────────────────────────────────────────────
import { state } from './state.js?v=token-usage-1';
import { toast, slugify } from './utils.js?v=token-usage-1';
import { debugLog, debugWarn, debugError } from './debug.js?v=token-usage-1';

// ─────────────────────────────────────────────────────
// Constants
// ─────────────────────────────────────────────────────
const MAX_RETRIES = 3; // threshold for dead-letter logging, not dropping
const RETRY_BACKOFF_MS = [1000, 3000, 8000];
const STORAGE_KEY = 'ps_correction_queue';
const DEAD_LETTER_KEY = 'ps_correction_dead_letters';
const ACK_SIGS_KEY = 'ps_correction_ack_sigs';
const MAX_ACK_SIGS = 500; // bounded size for acknowledged signatures
const PERIODIC_SYNC_MS = 10_000; // 10 seconds
const DEBOUNCE_FLUSH_MS = 2000;  // debounce after field edits

// ─────────────────────────────────────────────────────
// Module state
// ─────────────────────────────────────────────────────
let _processTitle = '';

// Durable queue: idempotencyKey → correction entry
// Persisted to localStorage on every mutation.
// Items are ONLY removed after server acknowledgment.
let _queue = {};

// Acknowledged correction signatures (Set<string>).
// Once a correction with a given signature is server-acked, we remember
// it so that reconcile/periodic flush cannot re-enqueue the same
// (process, field, ai, user) tuple.
let _ackSigs = new Set();

// In-flight set: idempotencyKeys currently being sent
const _inflight = new Set();

// Debounce timer for flush after field edits
let _debouncedFlushTimer = null;

// Periodic sync interval handle
let _periodicSyncInterval = null;
let _isFlushing = false;
let _beforeUnloadRegistered = false;
let _onlineHookRegistered = false;
let _visibilityHookRegistered = false;
let _inputHookRegistered = false;
let _reconcileTimer = null;

// Sync status tracking
let _syncStatus = 'idle'; // 'idle' | 'syncing' | 'queued' | 'error'

// ─────────────────────────────────────────────────────
// Bundle layer: linked distribution learning
// ─────────────────────────────────────────────────────

/**
 * AI bundle snapshots: bundleKey → canonical spec string.
 * Set by parsers (v1/v2) after applying AI parameters.
 * Cleared when AI values are cleared (clearAllAiChosen).
 */
const _aiBundleSnapshots = {};

// Task duration member fields → durationBundle
const TASK_DURATION_MEMBERS = new Set(['dist', 'mean', 'stddev', 'min', 'max', 'mode']);
// Task cost member fields → taskCostBundle
const TASK_COST_MEMBERS = new Set(['costDist', 'costMean', 'costStddev', 'costMin', 'costMax', 'costMode']);
// Resource distribution member fields (within a distGroup)
const RESOURCE_DIST_MEMBERS = new Set(['dist', 'mean', 'stddev', 'min', 'max', 'mode']);

// Bundle field_kind constants (must match backend BUNDLE_FIELD_KINDS)
const BUNDLE_KINDS = {
  taskDuration: 'task_duration_distribution',
  taskCost: 'task_cost_distribution',
  resourceCount: 'resource_count_distribution',
  resourceCost: 'resource_cost_distribution',
};

function parseBundleKey(bundleKey) {
  const parts = String(bundleKey || '').split(':');
  if (parts[0] === 'task' && parts.length === 3) {
    return { entityType: 'task', slug: parts[1], suffix: parts[2] };
  }
  if (parts[0] === 'resource' && parts.length === 4) {
    return { entityType: 'resource', id: parts[1], distGroup: parts[2], suffix: parts[3] };
  }
  return null;
}

// ─────────────────────────────────────────────────────
// Bundle: resolution + serialization
// ─────────────────────────────────────────────────────

/**
 * Given a field key like "task:slug:mean", resolve to the bundle key
 * ("task:slug:durationBundle") if this field is a distribution member.
 * Returns null if the field is not part of a distribution bundle.
 */
function resolveBundleKey(fieldKey) {
  const parts = String(fieldKey || '').split(':');

  // Task fields: task:<slug>:<field>
  if (parts[0] === 'task' && parts.length === 3) {
    const slug = parts[1];
    const field = parts[2];
    if (TASK_DURATION_MEMBERS.has(field)) return `task:${slug}:durationBundle`;
    if (TASK_COST_MEMBERS.has(field)) return `task:${slug}:taskCostBundle`;
  }

  // Resource fields: resource:<id>:<distGroup>:<field>
  if (parts[0] === 'resource' && parts.length === 4) {
    const id = parts[1];
    const distGroup = parts[2];
    const field = parts[3];
    if (RESOURCE_DIST_MEMBERS.has(field)) return `resource:${id}:${distGroup}:bundle`;
  }

  return null;
}

/**
 * Determine the bundle field_kind for a bundle key.
 */
function bundleFieldKind(bundleKey) {
  const parsed = parseBundleKey(bundleKey);
  if (!parsed) return 'distribution';
  if (parsed.entityType === 'task') {
    if (parsed.suffix === 'durationBundle') return BUNDLE_KINDS.taskDuration;
    if (parsed.suffix === 'taskCostBundle') return BUNDLE_KINDS.taskCost;
  }
  if (parsed.entityType === 'resource') {
    if (parsed.distGroup === 'countDist') return BUNDLE_KINDS.resourceCount;
    if (parsed.distGroup === 'costDist') return BUNDLE_KINDS.resourceCost;
  }
  return 'distribution';
}

/**
 * Build a canonical distribution spec string from form state.
 * Format: "Normal(mean=4,stddev=1)" or "Uniform(min=3,max=7)", etc.
 * For task duration bundles, appends "; unit=Minutes".
 */
function serializeBundleSpec(bundleKey) {
  const parsed = parseBundleKey(bundleKey);
  if (!parsed) return null;
  if (parsed.entityType === 'task') return serializeTaskBundle(parsed.slug, parsed.suffix);
  if (parsed.entityType === 'resource') return serializeResourceBundle(parsed.id, parsed.distGroup);
  return null;
}

function serializeTaskBundle(slug, suffix) {
  const cfg = state.taskCfg?.[slug];
  if (!cfg) return null;
  if (suffix === 'durationBundle') {
    const spec = canonicalDistSpec(cfg.dist, cfg.mean, cfg.stddev, cfg.min, cfg.max, cfg.mode, cfg.exponent);
    return `${spec}; unit=${cfg.timeUnit || 'Minutes'}`;
  }
  if (suffix === 'taskCostBundle') {
    return canonicalDistSpec(cfg.costDist, cfg.costMean, cfg.costStddev, cfg.costMin, cfg.costMax, cfg.costMode, cfg.costExponent);
  }
  return null;
}

function serializeResourceBundle(idStr, distGroup) {
  const resource = state.resources?.find(r => Number(r.id) === Number(idStr));
  if (!resource) return null;
  const cfg = distGroup === 'countDist' ? resource.countDistCfg : resource.costDistCfg;
  if (!cfg) return null;
  return canonicalDistSpec(cfg.dist, cfg.mean, cfg.stddev, cfg.min, cfg.max, cfg.mode, cfg.exponent);
}

/**
 * Produce a canonical readable spec string for a distribution.
 */
function canonicalDistSpec(dist, mean, stddev, min, max, mode, exponent) {
  const d = String(dist || 'Fixed');
  const dl = d.toLowerCase();
  switch (dl) {
    case 'fixed':       return `Fixed(value=${n(mean)})`;
    case 'normal':      return `Normal(mean=${n(mean)},stddev=${n(stddev)})`;
    case 'exponential': return `Exponential(min=${n(min)},max=${n(max)},exponent=${n(exponent)})`;
    case 'uniform':     return `Uniform(min=${n(min)},max=${n(max)})`;
    default:            return `${d}(?)`;
  }
}

function n(v) { return Number(v) || 0; }

/**
 * Store the AI's bundle snapshot for a given bundle key.
 * Called by parsers (v1/v2) after applying AI parameters.
 */
export function storeAiBundleSnapshot(bundleKey, specString) {
  if (!bundleKey || !specString) return;
  _aiBundleSnapshots[bundleKey] = specString;
  debugLog('learning', 'Stored AI bundle snapshot', { bundleKey, spec: specString });
}

/**
 * Capture the current form state as the AI bundle snapshot for a given key.
 * Called by parsers after applying AI distributions to state, so the snapshot
 * matches exactly what serializeBundleSpec would return at that moment.
 */
export function captureAIBundleFromState(bundleKey) {
  const spec = serializeBundleSpec(bundleKey);
  if (spec) storeAiBundleSnapshot(bundleKey, spec);
}

/**
 * Clear all AI bundle snapshots (called alongside clearAllAiChosen).
 */
export function clearAiBundleSnapshots() {
  for (const key of Object.keys(_aiBundleSnapshots)) {
    delete _aiBundleSnapshots[key];
  }
}

// ─────────────────────────────────────────────────────
// Public API
// ─────────────────────────────────────────────────────

/** Call this after a process file is parsed so the title is known. */
export function initLearning(processTitle) {
  _processTitle = processTitle || '';
  restoreAckSigs();
  restoreQueue();
  ensureSyncStatusElement();
  startPeriodicSync();
  registerConnectivitySync();
  registerVisibilityFlush();
  registerBeforeUnload();
  registerInputCaptureHooks();
  _syncStatus = queueSize() > 0 ? 'queued' : 'idle';
  updateSyncStatus();
  debugLog('learning', 'Initialized learning module', {
    processTitle: _processTitle,
    queued: queueSize(),
  });
  // Flush any corrections that survived a reload
  if (queueSize() > 0) debouncedFlush();
}

/**
 * Store what value the AI suggested for a given field key.
 * Called from the JSON parameter application flow alongside markAiChosen().
 */
export function storeAiValue(key, value) {
  if (!key) return;
  state.aiValues[key] = String(value ?? '');
  debugLog('learning', 'Stored AI value', { key, value: state.aiValues[key] });
}

/**
 * Unified correction capture.  Called whenever an AI-chosen field is
 * overridden by the user.  The correction is persisted to localStorage
 * immediately and a debounced flush is scheduled.
 *
 * Conditions checked:
 *  - key must be non-empty and process title must be set
 *  - field must have been AI-chosen (aiValue known and not '?')
 *  - userValue must differ from aiValue
 *
 * @param {string} key         - Internal field key e.g. "task:order-pizza:dist"
 * @param {string} fieldLabel  - Human-readable label
 * @param {string} aiValue     - What the AI suggested
 * @param {string} userValue   - What the user set
 */
export function captureCorrection(key, fieldLabel, aiValue, userValue) {
  return captureCorrectionInternal(key, fieldLabel, aiValue, userValue, {
    source: 'direct',
    scheduleFlush: true,
  });
}

function captureCorrectionInternal(key, fieldLabel, aiValue, userValue, options = {}) {
  const source = options.source || 'direct';
  const scheduleFlush = options.scheduleFlush !== false;
  if (!key || !_processTitle) {
    debugWarn('learning', 'Skipped correction capture (missing key/process title)', {
      key,
      processTitle: _processTitle,
      source,
    });
    return false;
  }

  // ── Bundle redirect: distribution member fields capture as bundles ──
  const bundleKey = resolveBundleKey(key);
  if (bundleKey) {
    return captureBundleCorrection(bundleKey, source, scheduleFlush);
  }

  const aiNorm = normalizeComparableValue(aiValue);
  const userNorm = normalizeComparableValue(userValue);

  // Don't record if AI value is unknown or values are identical
  if (!aiNorm || aiNorm === '?' || valuesEquivalent(aiNorm, userNorm)) {
    // If there was a pending correction for this key and the user reverted
    // back to the AI value, remove it from the queue.
    removeCorrectionByFieldKey(key);
    debugLog('learning', 'Skipped correction capture (no-op or unknown AI value)', {
      key,
      aiValue,
      userValue,
      aiNorm,
      userNorm,
      source,
    });
    return false;
  }

  // Signature-based dedupe: skip if already queued or already acknowledged
  const sig = correctionSignature(_processTitle, key, aiNorm, userNorm);
  if (isAlreadyQueued(sig)) {
    debugLog('learning', 'Skipped correction capture (already queued with same signature)', {
      key, source,
    });
    return false;
  }
  if (_ackSigs.has(sig)) {
    debugLog('learning', 'Skipped correction capture (already acknowledged with same signature)', {
      key, source,
    });
    return false;
  }

  const semantic = semanticMetaFromKey(key);
  const idempotencyKey = crypto.randomUUID();

  const entry = {
    fieldKey: key,
    fieldLabel,
    aiValue: aiNorm,
    userValue: userNorm,
    semantic,
    idempotencyKey,
    timestamp: new Date().toISOString(),
    processTitle: _processTitle,
    modelName: state.currentModel || '',
    attempts: 0,
  };

  // Last-write-wins per field key: remove any previous pending correction
  removeCorrectionByFieldKey(key);

  // Persist immediately
  _queue[idempotencyKey] = entry;
  persistQueue();
  updateSyncStatus();
  debugLog('learning', 'Captured correction', {
    key,
    fieldLabel,
    aiValue: aiNorm,
    userValue: userNorm,
    idempotencyKey,
    queued: queueSize(),
    source,
  });

  // Schedule a debounced flush so rapid edits don't spam the server
  if (scheduleFlush) {
    debouncedFlush();
  }
  return true;
}

/**
 * Capture a bundle-level correction by comparing the current form state
 * against the AI bundle snapshot. Called when any distribution member field
 * is edited.
 */
function captureBundleCorrection(bundleKey, source, scheduleFlush) {
  const aiSpec = _aiBundleSnapshots[bundleKey];
  if (!aiSpec) {
    debugLog('learning', 'Skipped bundle capture (no AI snapshot)', { bundleKey, source });
    return false;
  }

  const currentSpec = serializeBundleSpec(bundleKey);
  if (!currentSpec) {
    debugLog('learning', 'Skipped bundle capture (cannot read form state)', { bundleKey, source });
    return false;
  }

  // If the user reverted back to the AI value, remove any pending bundle correction
  if (normalizeComparableValue(currentSpec) === normalizeComparableValue(aiSpec)) {
    removeCorrectionByFieldKey(bundleKey);
    debugLog('learning', 'Bundle reverted to AI value; removed pending correction', { bundleKey });
    return false;
  }

  // Signature-based dedupe
  const sig = correctionSignature(_processTitle, bundleKey, aiSpec, currentSpec);
  if (isAlreadyQueued(sig)) {
    debugLog('learning', 'Skipped bundle capture (already queued)', { bundleKey, source });
    return false;
  }
  if (_ackSigs.has(sig)) {
    debugLog('learning', 'Skipped bundle capture (already acknowledged)', { bundleKey, source });
    return false;
  }

  const semantic = bundleSemanticMeta(bundleKey);
  const idempotencyKey = crypto.randomUUID();

  const entry = {
    fieldKey: bundleKey,
    fieldLabel: bundleLabelFromKey(bundleKey),
    aiValue: aiSpec,
    userValue: currentSpec,
    semantic,
    idempotencyKey,
    timestamp: new Date().toISOString(),
    processTitle: _processTitle,
    modelName: state.currentModel || '',
    attempts: 0,
  };

  // Last-write-wins per bundle key
  removeCorrectionByFieldKey(bundleKey);

  _queue[idempotencyKey] = entry;
  persistQueue();
  updateSyncStatus();
  debugLog('learning', 'Captured bundle correction', {
    bundleKey,
    aiSpec,
    currentSpec,
    idempotencyKey,
    source,
  });

  if (scheduleFlush) debouncedFlush();
  return true;
}

/**
 * Derive semantic metadata for a bundle key.
 */
function bundleSemanticMeta(bundleKey) {
  const parsed = parseBundleKey(bundleKey);
  if (!parsed) return { entityType: 'general', entityName: 'process', fieldKind: 'distribution' };

  if (parsed.entityType === 'task') {
    const taskName = normalizeEntityName(taskNameFromSlug(parsed.slug));
    const kind = bundleFieldKind(bundleKey);
    return { entityType: 'task', entityName: taskName || parsed.slug, fieldKind: kind };
  }

  if (parsed.entityType === 'resource') {
    const id = Number(parsed.id);
    const resource = state.resources?.find(r => Number(r.id) === id);
    const name = normalizeEntityName(resource?.name || '');
    const kind = bundleFieldKind(bundleKey);
    return { entityType: 'resource', entityName: name || `resource ${parsed.id}`, fieldKind: kind };
  }

  return { entityType: 'general', entityName: 'process', fieldKind: 'distribution' };
}

/**
 * Human-readable label for a bundle key.
 */
function bundleLabelFromKey(bundleKey) {
  const parsed = parseBundleKey(bundleKey);
  if (!parsed) return bundleKey;

  if (parsed.entityType === 'task') {
    const taskName = taskNameFromSlug(parsed.slug);
    if (parsed.suffix === 'durationBundle') return `Duration distribution for task '${taskName}'`;
    if (parsed.suffix === 'taskCostBundle') return `Cost distribution for task '${taskName}'`;
  }

  if (parsed.entityType === 'resource') {
    const id = Number(parsed.id);
    const resource = state.resources?.find(r => Number(r.id) === id);
    const name = resource?.name ?? `resource ${parsed.id}`;
    const group = parsed.distGroup === 'countDist' ? 'Count' : 'Cost';
    return `${group} distribution for resource '${name}'`;
  }

  return bundleKey;
}

function queuedEntriesReadyForFlush() {
  return Object.values(_queue).filter(entry => !_inflight.has(entry.idempotencyKey));
}

function markCorrectionAcknowledged(entry) {
  delete _queue[entry.idempotencyKey];
  // Remember this signature so reconcile/periodic flush can't re-enqueue it
  const sig = correctionSignature(entry.processTitle, entry.fieldKey, entry.aiValue, entry.userValue);
  _ackSigs.add(sig);
  persistAckSigs();
  debugLog('learning', 'Correction acknowledged', {
    key: entry.fieldKey,
    idempotencyKey: entry.idempotencyKey,
  });
}

function markCorrectionFailed(entry) {
  entry.attempts = (entry.attempts || 0) + 1;

  // Keep entries queued forever so we never lose learning data.
  // At MAX_RETRIES we log to dead-letter once for diagnostics.
  if (entry.attempts >= MAX_RETRIES && !entry.deadLettered) {
    moveToDeadLetter(entry);
    entry.deadLettered = true;
    debugWarn('learning', 'Correction still failing after retry threshold; keeping queued', {
      key: entry.fieldKey,
      attempts: entry.attempts,
      maxRetries: MAX_RETRIES,
    });
  }
  scheduleRetry(entry);
}

function applyFlushResults(entries, results) {
  let anyFailed = false;
  for (let i = 0; i < entries.length; i += 1) {
    const entry = entries[i];
    const result = results[i];
    const ok = result.status === 'fulfilled' && result.value === true;
    if (ok) {
      markCorrectionAcknowledged(entry);
      continue;
    }
    anyFailed = true;
    markCorrectionFailed(entry);
  }
  return anyFailed;
}

function updateSyncStatusAfterFlush(anyFailed) {
  persistQueue();
  if (anyFailed) {
    _syncStatus = 'error';
  } else if (queueSize() > 0) {
    _syncStatus = 'queued';
  } else {
    _syncStatus = 'idle';
  }
  updateSyncStatus();
  debugLog('learning', 'Flush completed', {
    queued: queueSize(),
    anyFailed,
    status: _syncStatus,
  });
}

/**
 * Send all queued corrections to the backend.
 * Called on: debounced edit, periodic sync, Run Simulation, beforeunload.
 *
 * Corrections are NOT removed until the server acknowledges them.
 * Failed corrections stay in the queue and are retried with backoff.
 */
export async function flushCorrections(options = {}) {
  // Default: do NOT reconcile. Only explicit callers (simulate, manual) opt in.
  if (options.reconcile === true) {
    reconcilePendingCorrections('flush');
  }
  if (_isFlushing) return;
  const entries = queuedEntriesReadyForFlush();
  if (entries.length === 0) {
    if (queueSize() === 0) {
      _syncStatus = 'idle';
      updateSyncStatus();
    }
    return;
  }

  _isFlushing = true;
  _syncStatus = 'syncing';
  updateSyncStatus();
  debugLog('learning', 'Flushing corrections', { count: entries.length });

  try {
    const results = await Promise.allSettled(
      entries.map(entry => sendCorrectionWithAck(entry))
    );
    const anyFailed = applyFlushResults(entries, results);
    updateSyncStatusAfterFlush(anyFailed);
  } finally {
    _isFlushing = false;
  }
}

export async function flushLearningNow() {
  reconcilePendingCorrections('manual');
  await flushCorrections({ reconcile: false });
  return {
    queued: queueSize(),
    status: _syncStatus,
  };
}

export function learningQueueSnapshot() {
  return {
    processTitle: _processTitle,
    queued: queueSize(),
    inflight: _inflight.size,
    status: _syncStatus,
    entries: Object.values(_queue).map(entry => ({
      fieldKey: entry.fieldKey,
      aiValue: entry.aiValue,
      userValue: entry.userValue,
      attempts: entry.attempts || 0,
      idempotencyKey: entry.idempotencyKey,
      timestamp: entry.timestamp,
    })),
  };
}

/**
 * Convert an internal field key to a human-readable label.
 * Format: "task:<slug>:<field>", "resource:<id>:<group>:<field>", "general:throughput"
 */
export function fieldLabelFromKey(key) {
  if (!key) return key;

  const parts = key.split(':');

  if (parts[0] === 'general' && parts[1] === 'throughput') {
    return 'Throughput (units/hr)';
  }
  if (parts[0] === 'task' && parts.length >= 3) {
    return taskLabelFromParts(parts);
  }
  if (parts[0] === 'resource' && parts.length >= 3) {
    return resourceLabelFromParts(parts);
  }
  if (key.startsWith('gateway:')) {
    return gatewayLabelFromKey(key);
  }
  return key;
}

function gatewayLabelFromKey(key) {
  const rest = key.slice('gateway:'.length); // e.g. "GW1:max_iterations" or "GW1:branch:e_yes"
  const firstColon = rest.indexOf(':');
  if (firstColon === -1) return key; // malformed
  const gatewayId = rest.slice(0, firstColon);
  const tail = rest.slice(firstColon + 1);
  if (tail === 'max_iterations') {
    return `Gateway ${gatewayId} → Max iterations`;
  }
  if (tail.startsWith('branch:')) {
    const branchId = tail.slice('branch:'.length);
    return `Gateway ${gatewayId} → Branch ${branchId} probability`;
  }
  return key;
}

function taskLabelFromParts(parts) {
  const taskName = taskNameFromSlug(parts[1]);
  const fieldDesc = taskFieldDescription(parts[2]);
  return `${fieldDesc} for task '${taskName}'`;
}

function resourceLabelFromParts(parts) {
  const id = Number(parts[1]);
  const resource = state.resources.find(r => r.id === id);
  const resourceName = resource?.name ?? `resource ${parts[1]}`;

  if (parts.length === 3) {
    return `${resourceFieldDescription(parts[2])} for resource '${resourceName}'`;
  }
  if (parts.length === 4 && parts[3] === 'bundle') {
    const group = parts[2] === 'countDist' ? 'Count' : 'Cost';
    return `${group} distribution for resource '${resourceName}'`;
  }
  const group = parts[2] === 'countDist' ? 'count distribution' : 'cost distribution';
  return `${group} ${parts[3]} for resource '${resourceName}'`;
}

/** Return the number of queued (unsent) corrections. */
export function queueSize() {
  return Object.keys(_queue).length;
}

/** Tear down periodic sync (call on page teardown if needed). */
export function destroyLearning() {
  if (_periodicSyncInterval) {
    clearInterval(_periodicSyncInterval);
    _periodicSyncInterval = null;
  }
  if (_debouncedFlushTimer) {
    clearTimeout(_debouncedFlushTimer);
    _debouncedFlushTimer = null;
  }
}

// ─────────────────────────────────────────────────────
// Correction sending with ack
// ─────────────────────────────────────────────────────

async function sendCorrectionWithAck(entry) {
  _inflight.add(entry.idempotencyKey);
  debugLog('learning', 'Sending correction', {
    key: entry.fieldKey,
    idempotencyKey: entry.idempotencyKey,
    attempts: entry.attempts,
  });
  try {
    const resp = await fetch('/api/corrections', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: correctionPayload(entry),
    });

    if (!resp.ok) {
      debugWarn('learning', 'Correction POST failed', {
        status: resp.status,
        key: entry.fieldKey,
      });
      return false;
    }

    const data = await resp.json();
    if (data?.duplicate) {
      debugLog('learning', 'Correction marked duplicate by server', {
        key: entry.fieldKey,
        idempotencyKey: entry.idempotencyKey,
      });
      return true;
    }
    if (data?.reasoning) {
      toast(`🧠 Learned: ${data.reasoning}`, 4500);
    }
    debugLog('learning', 'Correction accepted by server', {
      key: entry.fieldKey,
      idempotencyKey: entry.idempotencyKey,
    });
    return true;
  } catch (err) {
    debugError('learning', 'Failed to send correction', {
      key: entry.fieldKey,
      message: err?.message || String(err),
    });
    return false;
  } finally {
    _inflight.delete(entry.idempotencyKey);
  }
}

function correctionPayload(entry) {
  return JSON.stringify({
    process_title: entry.processTitle,
    field_key: entry.fieldKey,
    field_label: entry.fieldLabel,
    ai_value: entry.aiValue,
    user_value: entry.userValue,
    entity_type: entry.semantic.entityType,
    entity_name: entry.semantic.entityName,
    field_kind: entry.semantic.fieldKind,
    idempotency_key: entry.idempotencyKey,
    model_name: entry.modelName,
  });
}

// ─────────────────────────────────────────────────────
// Retry with backoff
// ─────────────────────────────────────────────────────

function scheduleRetry(entry) {
  const delay = RETRY_BACKOFF_MS[entry.attempts - 1] || RETRY_BACKOFF_MS.at(-1);
  debugLog('learning', 'Scheduling retry', {
    key: entry.fieldKey,
    attempts: entry.attempts,
    delay,
  });
  setTimeout(async () => {
    if (!_queue[entry.idempotencyKey]) return; // already removed
    const ok = await sendCorrectionWithAck(entry);
    if (ok) {
      delete _queue[entry.idempotencyKey];
      persistQueue();
      updateSyncStatus();
    }
  }, delay);
}

// ─────────────────────────────────────────────────────
// Dead-letter bucket (debugging)
// ─────────────────────────────────────────────────────

function moveToDeadLetter(entry) {
  try {
    const raw = localStorage.getItem(DEAD_LETTER_KEY);
    const deadLetters = raw ? JSON.parse(raw) : [];
    deadLetters.push({ ...entry, failedAt: new Date().toISOString() });
    // Cap at 50 dead letters
    if (deadLetters.length > 50) deadLetters.splice(0, deadLetters.length - 50);
    localStorage.setItem(DEAD_LETTER_KEY, JSON.stringify(deadLetters));
    debugWarn('learning', 'Moved correction to dead letter', {
      key: entry.fieldKey,
      idempotencyKey: entry.idempotencyKey,
      deadLetters: deadLetters.length,
    });
  } catch { /* ignore storage errors */ }
}

// ─────────────────────────────────────────────────────
// Signature-based dedupe
// ─────────────────────────────────────────────────────

/** Deterministic signature for a correction: process + fieldKey + normalized values. */
function correctionSignature(processTitle, fieldKey, aiValue, userValue) {
  const parts = [
    normalizeComparableValue(processTitle),
    fieldKey,
    normalizeComparableValue(aiValue),
    normalizeComparableValue(userValue),
  ];
  return parts.join('\0');
}

/** Check if this exact correction is already queued (same signature). */
function isAlreadyQueued(sig) {
  return Object.values(_queue).some(
    e => correctionSignature(e.processTitle, e.fieldKey, e.aiValue, e.userValue) === sig
  );
}

function persistAckSigs() {
  try {
    // Keep bounded: if over limit, drop oldest half
    const arr = [..._ackSigs];
    if (arr.length > MAX_ACK_SIGS) {
      const keep = arr.slice(arr.length - Math.floor(MAX_ACK_SIGS / 2));
      _ackSigs = new Set(keep);
    }
    localStorage.setItem(ACK_SIGS_KEY, JSON.stringify([..._ackSigs]));
  } catch { /* ignore */ }
}

function restoreAckSigs() {
  try {
    const raw = localStorage.getItem(ACK_SIGS_KEY);
    if (!raw) return;
    const arr = JSON.parse(raw);
    if (Array.isArray(arr)) {
      for (const sig of arr) _ackSigs.add(sig);
    }
  } catch { /* ignore */ }
}

// ─────────────────────────────────────────────────────
// Durable persistence (localStorage)
// ─────────────────────────────────────────────────────

function persistQueue() {
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(_queue));
    debugLog('learning', 'Persisted queue', { queued: queueSize() });
  } catch (err) {
    debugError('learning', 'Failed to persist queue to localStorage', {
      message: err?.message || String(err),
    });
  }
}

function restoreQueue() {
  // One-time migration: clear pre-dedupe queue that was polluted by the re-queue loop.
  // The 'ps_queue_v2' flag marks that we've done this migration.
  if (!localStorage.getItem('ps_queue_v2')) {
    localStorage.removeItem(STORAGE_KEY);
    localStorage.removeItem(ACK_SIGS_KEY);
    localStorage.removeItem('ps_pending_corrections');
    localStorage.setItem('ps_queue_v2', '1');
    debugLog('learning', 'Cleared pre-dedupe correction queue (one-time migration)');
    return;
  }

  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return;
    const saved = JSON.parse(raw);
    // Merge: existing entries take precedence (in case of race)
    for (const [key, val] of Object.entries(saved)) {
      if (!_queue[key]) _queue[key] = val;
    }
    debugLog('learning', 'Restored queue from localStorage', { restored: Object.keys(saved).length });
    // Don't remove from localStorage until flushed successfully
  } catch { /* corrupted data — ignore */ }

  // Also migrate old-format corrections (pre-refactor)
  try {
    const oldRaw = localStorage.getItem('ps_pending_corrections');
    if (oldRaw) {
      const oldData = JSON.parse(oldRaw);
      for (const [fieldKey, val] of Object.entries(oldData)) {
        // Convert old format to new queue entry
        const idempotencyKey = val.idempotencyKey || crypto.randomUUID();
        if (!Object.values(_queue).some(e => e.fieldKey === fieldKey)) {
          _queue[idempotencyKey] = {
            fieldKey,
            fieldLabel: val.fieldLabel,
            aiValue: val.aiValue,
            userValue: val.userValue,
            semantic: val.semantic,
            idempotencyKey,
            timestamp: new Date().toISOString(),
            processTitle: _processTitle,
            modelName: state.currentModel || '',
            attempts: 0,
          };
        }
      }
      localStorage.removeItem('ps_pending_corrections');
      debugLog('learning', 'Migrated legacy correction queue');
    }
  } catch { /* ignore migration errors */ }
}

function removeCorrectionByFieldKey(fieldKey) {
  let removed = 0;
  for (const [key, entry] of Object.entries(_queue)) {
    if (entry.fieldKey === fieldKey && !_inflight.has(key)) {
      delete _queue[key];
      removed += 1;
    }
  }
  if (removed > 0) {
    persistQueue();
    debugLog('learning', 'Removed pending correction(s) by field key', { fieldKey, removed });
  }
}

// ─────────────────────────────────────────────────────
// Multiple flush triggers
// ─────────────────────────────────────────────────────

function debouncedFlush() {
  if (_debouncedFlushTimer) clearTimeout(_debouncedFlushTimer);
  _debouncedFlushTimer = setTimeout(() => {
    _debouncedFlushTimer = null;
    flushCorrections();
  }, DEBOUNCE_FLUSH_MS);
}

function startPeriodicSync() {
  if (_periodicSyncInterval) return;
  _periodicSyncInterval = setInterval(() => {
    if (queueSize() > 0) flushCorrections();
  }, PERIODIC_SYNC_MS);
  debugLog('learning', 'Started periodic sync', { intervalMs: PERIODIC_SYNC_MS });
}

function registerBeforeUnload() {
  if (_beforeUnloadRegistered) return;
  _beforeUnloadRegistered = true;

  const beaconFlush = () => {
    bestEffortBeaconFlush();
  };

  globalThis.addEventListener('beforeunload', () => {
    beaconFlush();
  });
  globalThis.addEventListener('pagehide', beaconFlush);
  debugLog('learning', 'Registered beforeunload/pagehide hooks');
}

function registerInputCaptureHooks() {
  if (_inputHookRegistered) return;
  _inputHookRegistered = true;

  const onPotentialEdit = event => {
    const tag = event?.target?.tagName?.toLowerCase?.() || '';
    if (tag !== 'input' && tag !== 'select' && tag !== 'textarea') return;
    scheduleReconcile('ui-event');
  };

  document.addEventListener('change', onPotentialEdit, true);
  document.addEventListener('blur', onPotentialEdit, true);
  debugLog('learning', 'Registered input capture hooks');
}

function registerConnectivitySync() {
  if (_onlineHookRegistered) return;
  _onlineHookRegistered = true;
  globalThis.addEventListener('online', () => {
    debugLog('learning', 'Browser came online; flushing queue', { queued: queueSize() });
    if (queueSize() > 0) flushCorrections();
  });
}

function registerVisibilityFlush() {
  if (_visibilityHookRegistered) return;
  _visibilityHookRegistered = true;
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'hidden') {
      debugLog('learning', 'Document hidden; beacon flush');
      bestEffortBeaconFlush();
    } else if (document.visibilityState === 'visible' && queueSize() > 0) {
      debugLog('learning', 'Document visible; flushing queue', { queued: queueSize() });
      flushCorrections();
    }
  });
}

function scheduleReconcile(source) {
  if (_reconcileTimer) clearTimeout(_reconcileTimer);
  _reconcileTimer = setTimeout(() => {
    _reconcileTimer = null;
    reconcilePendingCorrections(source);
  }, 250);
}

function serializeDependenciesForLearning(deps) {
  const values = Array.isArray(deps)
    ? deps.map(dep => String(dep || '').trim()).filter(Boolean)
    : [];
  return values.length ? values.join(' | ') : 'none';
}

function valueForGeneralKey(parts) {
  if (parts[0] !== 'general' || parts[1] !== 'throughput') return null;
  const el = document.getElementById('gen-throughput');
  return String(el?.value ?? '').trim();
}

function valueForTaskKey(parts) {
  if (parts[0] !== 'task' || parts.length < 3) return null;
  const slug = parts[1];
  const field = parts[2];
  const cfg = state.taskCfg?.[slug];
  if (!cfg) return null;

  if (field === 'dependencies') return serializeDependenciesForLearning(cfg.deps);
  if (field === 'conditions') return JSON.stringify(cfg.conditions || []);
  if (field === 'limitationKind') return String(cfg.limitation?.kind || 'None');
  if (field === 'limitationLabel') return String(cfg.limitation?.label || '');
  if (field === 'limitationValue') return String(cfg.limitation?.value ?? 1);
  if (field === 'limitationUnit') return String(cfg.limitation?.unit || '');
  if (field === 'limitationReason') return String(cfg.limitation?.reason || '');

  const value = cfg[field];
  return value === undefined || value === null ? '' : String(value);
}

function valueForResourceKey(parts) {
  if (parts[0] !== 'resource' || parts.length < 3) return null;
  const id = Number(parts[1]);
  const resource = state.resources?.find(r => Number(r.id) === id);
  if (!resource) return null;

  if (parts.length === 3) {
    const value = resource[parts[2]];
    return value === undefined || value === null ? '' : String(value);
  }

  const group = parts[2];
  const field = parts[3];
  const cfg = group === 'countDist' ? resource.countDistCfg : resource.costDistCfg;
  if (!cfg) return null;
  const value = cfg[field];
  return value === undefined || value === null ? '' : String(value);
}

function currentValueForFieldKey(key) {
  const parts = String(key || '').split(':');
  return valueForGeneralKey(parts)
    ?? valueForTaskKey(parts)
    ?? valueForResourceKey(parts);
}

function normalizeComparableValue(value) {
  return String(value ?? '')
    .replaceAll(/\s+/g, ' ')
    .trim();
}

function valuesEquivalent(left, right) {
  const a = normalizeComparableValue(left);
  const b = normalizeComparableValue(right);
  if (!a && !b) return true;

  const na = Number(a);
  const nb = Number(b);
  if (Number.isFinite(na) && Number.isFinite(nb)) {
    return Math.abs(na - nb) < 1e-9;
  }

  return a.toLowerCase() === b.toLowerCase();
}

function reconcilePendingCorrections(source = 'reconcile') {
  let captured = 0;
  let skippedMissingCurrent = 0;
  let skippedNoAi = 0;

  // 1. Reconcile non-distribution field-level corrections
  const keys = Object.keys(state.aiValues || {});
  for (const key of keys) {
    // Skip distribution member fields — they're handled by bundle reconcile below
    if (resolveBundleKey(key)) continue;

    const aiValue = state.aiValues[key];
    if (aiValue === undefined || aiValue === null || aiValue === '?') {
      skippedNoAi += 1;
      continue;
    }
    const currentValue = currentValueForFieldKey(key);
    if (currentValue === null) {
      skippedMissingCurrent += 1;
      continue;
    }
    const label = fieldLabelFromKey(key);
    if (
      captureCorrectionInternal(key, label, String(aiValue), String(currentValue), {
        source,
        scheduleFlush: false,
      })
    ) {
      captured += 1;
    }
  }

  // 2. Reconcile bundle-level corrections
  for (const bundleKey of Object.keys(_aiBundleSnapshots)) {
    if (captureBundleCorrection(bundleKey, source, false)) {
      captured += 1;
    }
  }

  if (captured > 0 || skippedMissingCurrent > 0) {
    debugLog('learning', 'Reconciled pending corrections', {
      source,
      aiKeys: keys.length,
      bundleKeys: Object.keys(_aiBundleSnapshots).length,
      captured,
      skippedMissingCurrent,
      skippedNoAi,
      queued: queueSize(),
    });
  }
}

function bestEffortBeaconFlush() {
  // Persist queue one final time
  persistQueue();
  if (!navigator.sendBeacon) return;

  // Use sendBeacon for a last-chance sync of any pending corrections.
  // sendBeacon is fire-and-forget — we can't wait for ack, but the
  // corrections are still in localStorage and will retry on next load.
  for (const entry of Object.values(_queue)) {
    if (_inflight.has(entry.idempotencyKey)) continue;
    try {
      navigator.sendBeacon(
        '/api/corrections',
        new Blob([correctionPayload(entry)], { type: 'application/json' })
      );
      debugLog('learning', 'sendBeacon queued correction', {
        key: entry.fieldKey,
        idempotencyKey: entry.idempotencyKey,
      });
    } catch { /* best-effort */ }
  }
}

// ─────────────────────────────────────────────────────
// Sync status indicator
// ─────────────────────────────────────────────────────

function ensureSyncStatusElement() {
  if (document.getElementById('learning-sync-status')) return;
  const actionsCard = document.getElementById('actions-card');
  if (!actionsCard) return;

  const el = document.createElement('span');
  el.id = 'learning-sync-status';
  el.className = 'sync-status sync-idle';
  el.textContent = 'All synced';

  const hint = document.getElementById('actions-hint');
  if (hint?.parentElement === actionsCard) {
    hint.before(el);
  } else {
    actionsCard.appendChild(el);
  }
}

function updateSyncStatus() {
  const el = document.getElementById('learning-sync-status');
  if (!el) return;

  const count = queueSize();

  if (count === 0 && _syncStatus !== 'syncing') {
    el.className = 'sync-status sync-idle';
    el.textContent = 'All synced';
    el.title = 'All corrections synced';
    return;
  }

  if (_syncStatus === 'syncing') {
    el.className = 'sync-status sync-syncing';
    el.textContent = `Syncing ${count}…`;
    el.title = `Sending ${count} correction${count === 1 ? '' : 's'} to server`;
    return;
  }

  if (_syncStatus === 'error') {
    el.className = 'sync-status sync-error';
    el.textContent = `${count} queued (retrying)`;
    el.title = 'Some corrections failed to send — retrying automatically';
    return;
  }

  // queued
  el.className = 'sync-status sync-queued';
  el.textContent = `${count} queued`;
  el.title = `${count} correction${count === 1 ? '' : 's'} waiting to sync`;
  debugLog('learning', 'Sync status updated', { status: _syncStatus, queued: count });
}

// ─────────────────────────────────────────────────────
// Semantic helpers
// ─────────────────────────────────────────────────────

function taskNameFromSlug(slug) {
  if (!state.model?.tasks?.length) return slug;
  const match = state.model.tasks.find(t => slugify(t.name) === slug);
  return match ? match.name : slug;
}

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

function stripTrailingUnderSuffix(value) {
  const raw = String(value || '');
  const trimmedEnd = trimEndSpaces(raw);
  if (!trimmedEnd.endsWith(')')) return raw;

  const close = trimmedEnd.length - 1;
  const open = trimmedEnd.lastIndexOf('(', close);
  if (open < 0) return raw;

  const inner = trimmedEnd.slice(open + 1, close).trimStart();
  const innerLower = inner.toLowerCase();
  if (!innerLower.startsWith('under')) return raw;
  const next = inner.charAt('under'.length);
  if (next && isWordChar(next)) return raw;

  return trimEndSpaces(trimmedEnd.slice(0, open));
}

function normalizeEntityName(value) {
  return stripTrailingUnderSuffix(String(value || '')
    .replaceAll('**', '')
    .replace(/^\s*(pool|lane|role)\s*:\s*/i, '')
    .replaceAll(/\s+/g, ' ')
    .trim());
}

export function semanticMetaFromKey(key) {
  const fallback = {
    entityType: 'general',
    entityName: normalizeEntityName(_processTitle) || 'process',
    fieldKind: 'general_setting',
  };
  if (!key) return fallback;

  const parts = key.split(':');
  if (parts[0] === 'general' && parts[1] === 'throughput') {
    return { entityType: 'general', entityName: normalizeEntityName(_processTitle) || 'process', fieldKind: 'throughput_per_hour' };
  }

  if (parts[0] === 'task' && parts.length >= 3) {
    const taskName = normalizeEntityName(taskNameFromSlug(parts[1]));
    const field = parts[2];
    if (!taskName) return fallback;
    return {
      entityType: 'task',
      entityName: taskName,
      fieldKind: taskFieldKind(field),
    };
  }

  if (parts[0] === 'resource' && parts.length >= 3) {
    const id = Number(parts[1]);
    const resource = state.resources.find(r => r.id === id);
    const resourceName = normalizeEntityName(resource?.name || '');
    if (!resourceName) return fallback;
    const group = parts[2];
    const field = parts[3] || parts[2];
    return {
      entityType: 'resource',
      entityName: resourceName,
      fieldKind: resourceFieldKind(group, field),
    };
  }

  if (key.startsWith('gateway:')) {
    return semanticMetaForGatewayKey(key);
  }

  return fallback;
}

function semanticMetaForGatewayKey(key) {
  const rest = key.slice('gateway:'.length);
  const firstColon = rest.indexOf(':');
  if (firstColon === -1) {
    return { entityType: 'gateway', entityName: '', fieldKind: 'unknown' };
  }
  const gatewayId = rest.slice(0, firstColon);
  const tail = rest.slice(firstColon + 1);
  let fieldKind = 'gateway_misc';
  if (tail === 'max_iterations') fieldKind = 'max_iterations';
  else if (tail.startsWith('branch:')) fieldKind = 'branch_probability';
  return { entityType: 'gateway', entityName: gatewayId, fieldKind };
}

export function taskFieldKind(field) {
  if (field === 'resource') return 'resource_assignment';
  if (field === 'dependencies') return 'dependencies';
  if (field === 'conditions') return 'start_conditions';
  if (field === 'durationBundle') return BUNDLE_KINDS.taskDuration;
  if (field === 'taskCostBundle') return BUNDLE_KINDS.taskCost;
  if (['dist', 'mean', 'stddev', 'min', 'max', 'mode'].includes(field)) return 'duration';
  if (['costDist', 'costMean', 'costStddev', 'costMin', 'costMax', 'costMode'].includes(field)) return 'task_cost';
  if (field.startsWith('limitation')) return 'limitation';
  return field || 'task_setting';
}

export function resourceFieldKind(group, field) {
  if (field === 'bundle') return group === 'countDist' ? BUNDLE_KINDS.resourceCount : BUNDLE_KINDS.resourceCost;
  if (group === 'countDist' || field === 'count') return 'worker_count';
  if (group === 'costDist' || field === 'costPerHr') return 'cost_per_hour';
  return field || group || 'resource_setting';
}

function taskFieldDescription(field) {
  const map = {
    dependencies:     'Dependencies',
    dist:             'Distribution type',
    mean:             'Duration mean',
    stddev:           'Duration std dev',
    min:              'Duration min',
    max:              'Duration max',
    mode:             'Duration mode',
    resource:         'Assigned resource',
    costDist:         'Cost distribution type',
    costMean:         'Cost mean',
    costStddev:       'Cost std dev',
    costMin:          'Cost min',
    costMax:          'Cost max',
    costMode:         'Cost mode',
    limitationKind:   'Limitation kind',
    limitationLabel:  'Limitation label',
    limitationValue:  'Limitation value',
    limitationUnit:   'Limitation unit',
    limitationReason: 'Limitation reason',
  };
  return map[field] ?? field;
}

function resourceFieldDescription(field) {
  const map = {
    count:    'Worker count',
    costPerHr:'Cost per hour',
  };
  return map[field] ?? field;
}
