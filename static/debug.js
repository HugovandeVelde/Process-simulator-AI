const STORAGE_KEY = 'ps_debug';
const TRUE_VALUES = new Set(['1', 'true', 'yes', 'on', 'debug']);
const FALSE_VALUES = new Set(['0', 'false', 'no', 'off']);

let _initialized = false;
let _enabled = false;

function parseFlag(value) {
  const normalized = String(value ?? '').trim().toLowerCase();
  if (TRUE_VALUES.has(normalized)) return true;
  if (FALSE_VALUES.has(normalized)) return false;
  return null;
}

function readStoredFlag() {
  try {
    return parseFlag(localStorage.getItem(STORAGE_KEY));
  } catch {
    return null;
  }
}

function readQueryFlag() {
  try {
    const params = new URLSearchParams(globalThis.location?.search || '');
    return parseFlag(params.get('debug'));
  } catch {
    return null;
  }
}

function persistFlag(enabled) {
  try {
    localStorage.setItem(STORAGE_KEY, enabled ? '1' : '0');
  } catch {
    // Ignore storage restrictions.
  }
}

export function initDebugFromUrl() {
  if (_initialized) return _enabled;
  _initialized = true;

  const stored = readStoredFlag();
  if (stored !== null) _enabled = stored;

  const fromQuery = readQueryFlag();
  if (fromQuery !== null) {
    _enabled = fromQuery;
    persistFlag(_enabled);
  }

  if (_enabled) {
    console.info('[ps-debug] enabled');
  }
  return _enabled;
}

export function setDebugEnabled(enabled) {
  _initialized = true;
  _enabled = !!enabled;
  persistFlag(_enabled);
  console.info(`[ps-debug] ${_enabled ? 'enabled' : 'disabled'}`);
}

export function isDebugEnabled() {
  if (!_initialized) initDebugFromUrl();
  return _enabled;
}

function write(level, scope, message, data) {
  if (!isDebugEnabled()) return;
  const prefix = `[ps-debug:${scope}]`;
  const method = level === 'debug' ? 'log' : level;
  if (data === undefined) {
    console[method](prefix, message);
    return;
  }
  console[method](prefix, message, data);
}

export function debugLog(scope, message, data) {
  write('debug', scope, message, data);
}

export function debugWarn(scope, message, data) {
  write('warn', scope, message, data);
}

export function debugError(scope, message, data) {
  write('error', scope, message, data);
}
