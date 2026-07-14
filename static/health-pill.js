// Header status pills for Chroma + Ollama. Imported once per page by
// main.js / settings.js / database.js. The page is responsible for
// providing the mount points:
//
//   <span class="health-pills" role="group" aria-label="Service status">
//     <span data-health-pill="chroma"></span>
//     <span data-health-pill="ollama"></span>
//   </span>
//
// initHealthPills() finds those hosts, paints initial state, and starts
// a visibility-aware 5s poll. DOM access is null-guarded so the module
// is importable in jsdom unit tests without the page markup.

const POLL_MS = 5000;
let _chromaTimer = null;
let _ollamaTimer = null;
let _chromaHost = null;
let _ollamaHost = null;
let _initialized = false;
// In-flight promise guards. If setInterval fires a new poll while the
// previous one is still resolving (slow network, stuck endpoint), the
// second caller awaits the same promise rather than starting a parallel
// fetch — same pattern database.js uses for /api/chroma/status.
let _chromaFetchPromise = null;
let _ollamaFetchPromise = null;

// ── Pure classifiers ────────────────────────────────────────────────────

export function classifyChromaStatus(resp) {
  if (!resp) return { level: 'err', label: 'Chroma' };
  if (!resp.heartbeat_ok) return { level: 'err', label: 'Chroma' };
  if (!resp.collections_ready) return { level: 'warn', label: 'Chroma' };
  return { level: 'ok', label: 'Chroma' };
}

export function classifyOllamaStatus(resp) {
  if (!resp) return { level: 'err', label: 'Ollama' };
  if (resp.overall_reachable) return { level: 'ok', label: 'Ollama' };
  if (resp.any_reachable) return { level: 'warn', label: 'Ollama' };
  return { level: 'err', label: 'Ollama' };
}

// ── Pure renderers ──────────────────────────────────────────────────────

const DOT_CLASS_BY_LEVEL = {
  ok: 'db-dot-ok',
  warn: 'db-dot-warn',
};

export function renderPill({ level, label }) {
  const cls = DOT_CLASS_BY_LEVEL[level] ?? 'db-dot-err';
  return `<span class="db-dot ${cls}" aria-hidden="true"></span>${escapeHtml(label)}`;
}

export function renderTooltipChroma(resp) {
  if (!resp) {
    return `<div class="health-pill__note">Could not reach /api/chroma/status.</div>`;
  }
  const rows = [
    ['URL', resp.chroma_url],
    ['Heartbeat', resp.heartbeat_ok ? 'OK' : 'unreachable'],
    ['Collections', resp.collections_ready ? 'ready' : 'not ready'],
  ];
  let html = `<dl class="health-pill__row">` +
    rows.map(([k, v]) =>
      `<dt>${escapeHtml(k)}</dt><dd>${escapeHtml(String(v ?? '–'))}</dd>`
    ).join('') +
    `</dl>`;
  if (Array.isArray(resp.notes)) {
    for (const n of resp.notes) {
      html += `<div class="health-pill__note">${escapeHtml(n)}</div>`;
    }
  }
  return html;
}

export function renderTooltipOllama(resp) {
  if (!resp) {
    return `<div class="health-pill__note">Could not reach /api/ollama/status.</div>`;
  }
  const urls = Array.isArray(resp.urls) ? resp.urls : [];
  let html = urls.map(u => {
    const status = u.reachable
      ? `<span class="db-dot db-dot-ok"></span>${escapeHtml(u.version || 'reachable')}`
      : `<span class="db-dot db-dot-err"></span>${escapeHtml(u.error || 'unreachable')}`;
    return `<dl class="health-pill__row">` +
      `<dt>${escapeHtml(u.role)}</dt>` +
      `<dd>${escapeHtml(u.url)}<br>${status}</dd>` +
      `</dl>`;
  }).join('');
  if (Array.isArray(resp.notes)) {
    for (const n of resp.notes) {
      html += `<div class="health-pill__note">${escapeHtml(n)}</div>`;
    }
  }
  return html || `<div class="health-pill__note">No Ollama URLs configured.</div>`;
}

// ── Helpers ─────────────────────────────────────────────────────────────

function escapeHtml(s) {
  return String(s).replaceAll(/[&<>"']/g, c => (
    { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]
  ));
}

async function fetchJson(url) {
  try {
    const r = await fetch(url);
    if (!r.ok) return null;
    return await r.json();
  } catch {
    return null;
  }
}

// ── DOM mounting / polling lifecycle ───────────────────────────────────

function mountPill(host, label) {
  // Panel is a SIBLING of the button (not a descendant) so the markup is
  // valid HTML: <button> only allows phrasing content, but the panel
  // contains <dl> rows. aria-controls links the button → panel for the
  // standard disclosure-widget pattern.
  const panelId = `health-pill-panel-${label.toLowerCase()}`;
  host.innerHTML = `
    <button type="button" class="health-pill" aria-expanded="false" aria-controls="${panelId}" aria-label="${escapeHtml(label)} status">
      <span class="health-pill__face"><span class="db-dot db-dot-warn" aria-hidden="true"></span>${escapeHtml(label)}</span>
    </button>
    <div class="health-pill__panel" id="${panelId}" hidden role="dialog" aria-label="${escapeHtml(label)} details"></div>`;
  const btn = host.querySelector('.health-pill');
  const panel = host.querySelector('.health-pill__panel');
  if (!btn || !panel) return;
  // No need for a click-inside-panel guard or a Text-node coercion: with
  // the panel as a sibling, panel clicks never reach the button handler.
  // The document-level closePanelsOutsideClick still skips this host
  // (host.contains panel) so panel clicks don't close it either.
  btn.addEventListener('click', () => {
    const expanded = btn.getAttribute('aria-expanded') === 'true';
    btn.setAttribute('aria-expanded', String(!expanded));
    if (expanded) panel.setAttribute('hidden', '');
    else panel.removeAttribute('hidden');
  });
}

/// Single document-level outside-click handler shared across all pills.
/// Closes every pill panel whose host doesn't contain the click target.
function closePanelsOutsideClick(e) {
  for (const host of [_chromaHost, _ollamaHost]) {
    if (!host || host.contains(e.target)) continue;
    const btn = host.querySelector('.health-pill');
    if (!btn) continue;
    btn.setAttribute('aria-expanded', 'false');
    // The panel is a SIBLING of the button (disclosure-widget pattern),
    // so it's queried from the host, not from inside the button.
    const panel = host.querySelector('.health-pill__panel');
    if (panel) panel.setAttribute('hidden', '');
  }
}

function paint(host, classification, tooltipHtml) {
  if (!host) return;
  const face = host.querySelector('.health-pill__face');
  if (face) face.innerHTML = renderPill(classification);
  const panel = host.querySelector('.health-pill__panel');
  if (panel) panel.innerHTML = tooltipHtml;
}

function pollChroma() {
  if (_chromaFetchPromise) return _chromaFetchPromise;
  _chromaFetchPromise = (async () => {
    try {
      if (!_chromaHost) return;
      const resp = await fetchJson('/api/chroma/status');
      paint(_chromaHost, classifyChromaStatus(resp), renderTooltipChroma(resp));
    } finally {
      _chromaFetchPromise = null;
    }
  })();
  return _chromaFetchPromise;
}

function pollOllama() {
  if (_ollamaFetchPromise) return _ollamaFetchPromise;
  _ollamaFetchPromise = (async () => {
    try {
      if (!_ollamaHost) return;
      const resp = await fetchJson('/api/ollama/status');
      paint(_ollamaHost, classifyOllamaStatus(resp), renderTooltipOllama(resp));
    } finally {
      _ollamaFetchPromise = null;
    }
  })();
  return _ollamaFetchPromise;
}

export function initHealthPills() {
  // Idempotency guard: every entry-point JS file (main.js, settings.js,
  // database.js) calls initHealthPills() on its own page. If a hot-reload
  // tool or future SPA-style router ever calls it a second time, we'd
  // otherwise double the document-level click + visibility listeners
  // registered below.
  if (_initialized) return;

  _chromaHost = document.querySelector('[data-health-pill="chroma"]');
  _ollamaHost = document.querySelector('[data-health-pill="ollama"]');

  // No-op gracefully when neither host exists yet (helper-test imports,
  // or callers that run before the header markup is mounted). Leave
  // _initialized = false so a later call after the DOM is ready can
  // still wire up the pills.
  if (!_chromaHost && !_ollamaHost) return;
  _initialized = true;

  if (_chromaHost) mountPill(_chromaHost, 'Chroma');
  if (_ollamaHost) mountPill(_ollamaHost, 'Ollama');

  // Single document-level outside-click handler shared by every pill.
  // Cheaper than one listener per pill and naturally handles the
  // cross-pill case (clicking pill A closes pill B's panel).
  document.addEventListener('click', closePanelsOutsideClick);

  // Start polling only when the tab is currently visible. Background-tab
  // page loads (Ctrl+click, reload-while-elsewhere) used to leak a
  // 5s-interval here because visibilitychange only fires on state CHANGE,
  // never on already-hidden state. The visibilitychange handler below
  // kicks off the first poll on the first hidden→visible transition.
  if (!document.hidden) {
    if (_chromaHost) {
      pollChroma();
      _chromaTimer = setInterval(pollChroma, POLL_MS);
    }
    if (_ollamaHost) {
      pollOllama();
      _ollamaTimer = setInterval(pollOllama, POLL_MS);
    }
  }

  document.addEventListener('visibilitychange', () => {
    if (document.hidden) {
      if (_chromaTimer) { clearInterval(_chromaTimer); _chromaTimer = null; }
      if (_ollamaTimer) { clearInterval(_ollamaTimer); _ollamaTimer = null; }
    } else {
      if (_chromaHost && !_chromaTimer) {
        pollChroma();
        _chromaTimer = setInterval(pollChroma, POLL_MS);
      }
      if (_ollamaHost && !_ollamaTimer) {
        pollOllama();
        _ollamaTimer = setInterval(pollOllama, POLL_MS);
      }
    }
  });

  window.addEventListener('beforeunload', () => {
    if (_chromaTimer) clearInterval(_chromaTimer);
    if (_ollamaTimer) clearInterval(_ollamaTimer);
  });
}
