// Page-level tests for database.js: exercises the rendering, fetch
// orchestration, and lifecycle code that the helper-only test file
// (database.test.js) intentionally leaves alone. Each test re-imports the
// module so we can vary the fetch mock and DOM per scenario.

import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';

// Mirrors database.html — every id the module's `el` map looks up at top
// level must exist before import, otherwise el.* is null and the DOM-mutating
// helpers throw NPEs as soon as init() runs.
const DATABASE_HTML = `
  <div class="db-hero" id="db-hero">
    <div><span id="hero-events">–</span></div>
    <div><span id="hero-prefs">–</span></div>
    <div><span id="hero-corrections">–</span></div>
    <div><span id="hero-recent">–</span></div>
    <div id="hero-status">–</div>
  </div>
  <div id="db-chroma">Loading…</div>
  <div id="db-insights">Loading…</div>
  <div id="db-chart-daily">Loading…</div>
  <div id="db-chart-top-entities">Loading…</div>
  <div id="db-chart-field-kinds">Loading…</div>
  <span id="db-prefs-count">?</span>
  <div id="db-prefs">Loading…</div>
  <span id="db-events-count">?</span>
  <button id="db-events-show-all" type="button">Show all</button>
  <div id="db-events">Loading…</div>
  <button id="db-clear-btn" type="button" disabled>Clear database</button>
  <span id="db-clear-status"></span>
  <div id="toast" class="hidden"></div>
`;

const okJson = (body) => Promise.resolve({
  ok: true,
  status: 200,
  json: () => Promise.resolve(body),
  text: () => Promise.resolve(JSON.stringify(body)),
});
const failJson = (status, message) => Promise.resolve({
  ok: false,
  status,
  json: () => Promise.resolve({ message }),
  text: () => Promise.resolve(message),
});

const samplePrefRow = {
  entity_name: 'Underwriter',
  entity_type: 'Role',
  field_kind: 'capacity',
  correction_count: 7,
  preferred_value: '4 cases/day',
  last_seen_at: '2026-04-20T10:00:00Z',
  match_key: 'underwriter::capacity',
  process_title: 'Mortgage approval',
  scope: 'process',
  scope_confidence: 0.82,
  avg_confidence: 0.91,
  variance_score: 0.05,
  retrieval_count: 12,
  source_process_titles: ['Mortgage approval', 'Loan onboarding'],
};
const samplePrefRow2 = {
  entity_name: 'Reviewer',
  entity_type: 'Role',
  field_kind: 'duration',
  correction_count: 3,
  preferred_value: null,
  last_seen_at: null,
  match_key: 'reviewer::duration',
  process_title: null,
  scope: 'global',
  scope_confidence: null,
  avg_confidence: null,
  variance_score: null,
  retrieval_count: 4,
  source_process_titles: [],
};

// One event in the last week, one ~2 days ago, and one with a missing
// timestamp — exercises the activity bucket filler, the "recent (7d)" hero
// counter, and the "null timestamps sort last" branch in loadEvents().
const sampleEvents = [
  {
    timestamp: '2026-04-29T08:00:00Z',
    process_title: 'Mortgage approval',
    entity_name: 'Underwriter',
    entity_type: 'Role',
    field_kind: 'capacity',
    field_label: 'Capacity',
    ai_value: '3 cases/day',
    user_value: '4 cases/day',
    reasoning: 'Underwriter handles roughly four mortgages per day in practice.',
    change_kind: 'increase',
    change_magnitude: 0.33,
    confidence: 0.9,
    model_name: 'llama3',
    field_key: 'capacity::cases-per-day',
    match_key: 'underwriter::capacity',
    idempotency_key: 'idem-1',
    event_id: 'evt-1',
  },
  {
    timestamp: '2026-04-28T08:00:00Z',
    process_title: null,
    entity_name: null,
    entity_type: null,
    field_kind: null,
    field_label: null,
    ai_value: null,
    user_value: null,
    reasoning: null,
    change_kind: null,
    change_magnitude: null,
    confidence: null,
    model_name: null,
    field_key: 'k2',
    match_key: 'm2',
    idempotency_key: 'idem-2',
    event_id: 'evt-2',
  },
  {
    timestamp: null,  // hits the (!a.timestamp && !b.timestamp) sort branch
    process_title: 'Loan onboarding',
    entity_name: 'Reviewer',
    entity_type: 'Role',
    field_kind: 'duration',
    ai_value: '15 min',
    user_value: '20 min',
    reasoning: 'Stretch in observed data.',
    change_kind: 'increase',
    change_magnitude: 0.5,
    confidence: 0.7,
    model_name: 'llama3',
    field_key: 'k3',
    match_key: 'm3',
    idempotency_key: 'idem-3',
    event_id: 'evt-3',
  },
];

const healthyChromaStatus = {
  heartbeat_ok: true,
  collections_ready: true,
  chroma_url: 'http://localhost:8080',
  tenant: 'default_tenant',
  database: 'default_database',
  embedding_model: 'qwen3-embedding:4b',
  embedding_native_dim: 2560,
  embedding_target_dim: 384,
  events_collection: 'ps_events',
  preferences_collection: 'ps_preferences',
  failed_embeddings_since_start: 0,
};

// Fresh fetch mock per test — the database module caches an in-flight
// status promise across imports, so previous-test handlers must not leak.
function installFetch(handler) {
  globalThis.fetch = vi.fn((url, options) => {
    const result = handler(url, options);
    if (!result) throw new Error(`Unmocked database fetch: ${url}`);
    return result;
  });
}

beforeEach(() => {
  vi.resetModules();
  // Database module installs intervals + visibility + beforeunload listeners
  // on each import. Reset both DOM and timers so they don't accumulate.
  document.body.innerHTML = DATABASE_HTML;
  vi.useFakeTimers();
  // Pin the system clock so the "last 7 days" / "last 30 days" windows that
  // database.js computes from `Date.now()` always include the 2026-04-2x
  // fixture timestamps. Without this pin the tests are wall-clock-dependent
  // and would silently start failing on 2026-05-07+.
  vi.setSystemTime(new Date('2026-04-30T12:00:00.000Z'));
});

afterEach(() => {
  // Trigger the module's beforeunload cleanup so its setInterval handle is
  // cleared. Without this, fake-timer mode complains about pending timers.
  window.dispatchEvent(new Event('beforeunload'));
  vi.useRealTimers();
  vi.restoreAllMocks();
});

// ─────────────────────────────────────────────────────────────────────────
// Happy path: full init renders every section
// ─────────────────────────────────────────────────────────────────────────
describe('database page · happy path', () => {
  beforeEach(() => {
    installFetch((url) => {
      if (url === '/api/chroma/status')        return okJson(healthyChromaStatus);
      if (url === '/api/learnings/preferences') return okJson({ count: 2, rows: [samplePrefRow, samplePrefRow2] });
      if (url === '/api/learnings/events')      return okJson({ count: sampleEvents.length, rows: sampleEvents });
      return null;
    });
  });

  it('renders hero counters, ChromaDB connected status, and insights from real data', async () => {
    await import('../database.js');

    await vi.waitFor(() => {
      if (document.getElementById('hero-events').textContent === '–') {
        throw new Error('hero counts not yet rendered');
      }
    });

    expect(document.getElementById('hero-events').textContent).toBe('3');
    expect(document.getElementById('hero-prefs').textContent).toBe('2');
    // Sum of correction_count across the two prefs (7 + 3).
    expect(document.getElementById('hero-corrections').textContent).toBe('10');
    expect(document.getElementById('db-prefs-count').textContent).toBe('2');
    expect(document.getElementById('db-events-count').textContent).toBe('3');

    // Connected dot + label shows up in the hero status pill.
    const heroStatus = document.getElementById('hero-status');
    expect(heroStatus.querySelector('.db-dot-ok')).not.toBeNull();
    expect(heroStatus.textContent).toContain('Connected');

    // Chroma card lists the URL and tenant/database.
    const chromaCard = document.getElementById('db-chroma');
    expect(chromaCard.textContent).toContain('http://localhost:8080');
    expect(chromaCard.textContent).toContain('default_tenant');
    expect(chromaCard.textContent).toContain('default_database');
    // Embedding dims branch with native_dim → target_dim.
    expect(chromaCard.textContent).toContain('2560 → 384');

    // Insights derive most-corrected entity + most-common field kind.
    const insights = document.getElementById('db-insights');
    expect(insights.textContent).toContain('Underwriter');
    expect(insights.textContent).toContain('capacity');
  });

  it('renders the daily chart, top-entities chart, and field-kind chart', async () => {
    await import('../database.js');

    await vi.waitFor(() => {
      if (!document.querySelector('#db-chart-daily svg')) {
        throw new Error('daily chart svg not yet rendered');
      }
    });

    const dailySvg = document.querySelector('#db-chart-daily svg');
    expect(dailySvg.getAttribute('role')).toBe('img');
    // At least one bar (we have ≥1 event in the last 30 days).
    expect(dailySvg.querySelectorAll('rect.bar').length).toBeGreaterThan(0);

    const topEntities = document.getElementById('db-chart-top-entities');
    expect(topEntities.querySelectorAll('.db-hbar-row').length).toBe(2);
    expect(topEntities.textContent).toContain('Underwriter');

    const fieldKinds = document.getElementById('db-chart-field-kinds');
    expect(fieldKinds.querySelectorAll('.db-hbar-row').length).toBe(2);
    expect(fieldKinds.textContent).toContain('capacity');
  });

  it('renders both expandable tables — preferences first, then events', async () => {
    await import('../database.js');

    await vi.waitFor(() => {
      if (!document.querySelector('#db-prefs table')) {
        throw new Error('prefs table not yet rendered');
      }
    });

    const prefsTable = document.querySelector('#db-prefs table');
    const prefsRows = prefsTable.querySelectorAll('tr.db-row');
    expect(prefsRows.length).toBe(2);
    expect(prefsRows[0].textContent).toContain('Underwriter');
    // Each row has a toggle wired up: Enter/Space/click toggles is-open.
    prefsRows[0].dispatchEvent(new MouseEvent('click', { bubbles: true }));
    expect(prefsRows[0].classList.contains('is-open')).toBe(true);

    const eventsTable = document.querySelector('#db-events table');
    const eventsRows = eventsTable.querySelectorAll('tr.db-row');
    expect(eventsRows.length).toBe(3);
    // Event with null fields uses the "(unnamed)" / "(n/a)" / "∅" placeholders.
    expect(eventsTable.textContent).toContain('(unnamed)');
    expect(eventsTable.textContent).toContain('(n/a)');
    expect(eventsTable.textContent).toContain('∅');
  });
});

// ─────────────────────────────────────────────────────────────────────────
// Show-all toggle on the events table
// ─────────────────────────────────────────────────────────────────────────
describe('database page · show all events toggle', () => {
  it('flips the button label and shows every row when more than 50 events exist', async () => {
    const manyEvents = Array.from({ length: 60 }, (_, i) => ({
      timestamp: `2026-04-${String((i % 28) + 1).padStart(2, '0')}T08:00:00Z`,
      process_title: `Process ${i}`,
      entity_name: `Entity ${i}`,
      entity_type: 'Role',
      field_kind: 'capacity',
      ai_value: 'a',
      user_value: 'b',
      reasoning: 'r',
      field_key: `fk-${i}`,
      match_key: `mk-${i}`,
      idempotency_key: `idem-${i}`,
      event_id: `evt-${i}`,
    }));
    installFetch((url) => {
      if (url === '/api/chroma/status')         return okJson(healthyChromaStatus);
      if (url === '/api/learnings/preferences')  return okJson({ count: 0, rows: [] });
      if (url === '/api/learnings/events')       return okJson({ count: manyEvents.length, rows: manyEvents });
      return null;
    });

    await import('../database.js');
    await vi.waitFor(() => {
      if (!document.querySelector('#db-events table')) {
        throw new Error('events table not yet rendered');
      }
    });

    const showAll = document.getElementById('db-events-show-all');
    expect(showAll.disabled).toBe(false);
    expect(showAll.textContent).toBe('Show all');
    expect(document.querySelectorAll('#db-events tr.db-row').length).toBe(50);

    showAll.click();
    expect(showAll.textContent).toBe('Show recent 50');
    expect(document.querySelectorAll('#db-events tr.db-row').length).toBe(60);
  });
});

// ─────────────────────────────────────────────────────────────────────────
// Empty-data branches
// ─────────────────────────────────────────────────────────────────────────
describe('database page · empty data', () => {
  beforeEach(() => {
    installFetch((url) => {
      if (url === '/api/chroma/status')         return okJson({ ...healthyChromaStatus, embedding_native_dim: null });
      if (url === '/api/learnings/preferences')  return okJson({ count: 0, rows: [] });
      if (url === '/api/learnings/events')       return okJson({ count: 0, rows: [] });
      return null;
    });
  });

  it('shows the empty-data placeholder for insights, charts, and tables', async () => {
    await import('../database.js');

    await vi.waitFor(() => {
      const insights = document.getElementById('db-insights').textContent;
      if (!insights || insights === 'Loading…') throw new Error('insights not yet rendered');
    });

    expect(document.getElementById('db-insights').textContent).toContain('No data available yet');
    expect(document.getElementById('db-chart-daily').textContent).toContain('No events in the last 30 days');
    expect(document.getElementById('db-chart-top-entities').textContent).toContain('No preferences stored yet');
    expect(document.getElementById('db-chart-field-kinds').textContent).toContain('No preferences stored yet');
    expect(document.getElementById('db-prefs').textContent).toContain('No preferences stored yet');
    expect(document.getElementById('db-events').textContent).toContain('No events recorded yet');
    // Embedding-dim renderer with null native_dim should fall back to just the target dim.
    expect(document.getElementById('db-chroma').textContent).toContain('384');
  });
});

// ─────────────────────────────────────────────────────────────────────────
// Failure branches: status null, prefs HTTP error, events HTTP error
// ─────────────────────────────────────────────────────────────────────────
describe('database page · fetch failures', () => {
  it('shows an Offline status pill and error banners when every endpoint fails', async () => {
    installFetch((url) => {
      if (url === '/api/chroma/status')         return Promise.reject(new Error('chroma down'));
      if (url === '/api/learnings/preferences')  return failJson(500, 'prefs broken');
      if (url === '/api/learnings/events')       return failJson(503, 'events broken');
      return null;
    });

    await import('../database.js');

    await vi.waitFor(() => {
      const heroStatus = document.getElementById('hero-status').textContent;
      if (!heroStatus.includes('Offline')) throw new Error('hero status not yet Offline');
    });

    expect(document.getElementById('hero-status').textContent).toContain('Offline');
    expect(document.getElementById('db-chroma').textContent).toContain('ChromaDB status could not be loaded.');
    expect(document.getElementById('db-prefs').textContent).toContain('prefs broken');
    expect(document.getElementById('db-events').textContent).toContain('events broken');

    // Clear button stays disabled when the ChromaDB status is null.
    expect(document.getElementById('db-clear-btn').disabled).toBe(true);
    // Show all button is disabled when events fail to load.
    expect(document.getElementById('db-events-show-all').disabled).toBe(true);
  });

  it('shows a network error banner on prefs/events when fetch itself rejects', async () => {
    installFetch((url) => {
      if (url === '/api/chroma/status')         return okJson(healthyChromaStatus);
      if (url === '/api/learnings/preferences')  return Promise.reject(new Error('prefs net error'));
      if (url === '/api/learnings/events')       return Promise.reject(new Error('events net error'));
      return null;
    });

    await import('../database.js');

    await vi.waitFor(() => {
      const text = document.getElementById('db-prefs').textContent;
      if (!text.includes('prefs net error')) throw new Error('prefs banner not yet rendered');
    });
    expect(document.getElementById('db-events').textContent).toContain('events net error');
  });

  it('shows a Degraded pill when chroma heartbeat is up but collections are not ready', async () => {
    installFetch((url) => {
      if (url === '/api/chroma/status')         return okJson({ ...healthyChromaStatus, collections_ready: false });
      if (url === '/api/learnings/preferences')  return okJson({ count: 0, rows: [] });
      if (url === '/api/learnings/events')       return okJson({ count: 0, rows: [] });
      return null;
    });

    await import('../database.js');

    await vi.waitFor(() => {
      const text = document.getElementById('hero-status').textContent;
      if (!text.includes('Degraded')) throw new Error('hero status not yet Degraded');
    });
    expect(document.getElementById('hero-status').querySelector('.db-dot-warn')).not.toBeNull();
    // Clear button must stay disabled in the degraded state.
    expect(document.getElementById('db-clear-btn').disabled).toBe(true);
  });
});

// ─────────────────────────────────────────────────────────────────────────
// Clear button: confirms, in-flight, success, error
// ─────────────────────────────────────────────────────────────────────────
describe('database page · clear button', () => {
  beforeEach(() => {
    installFetch((url, options) => {
      if (url === '/api/chroma/status')         return okJson(healthyChromaStatus);
      if (url === '/api/learnings/preferences')  return okJson({ count: 1, rows: [samplePrefRow] });
      if (url === '/api/learnings/events')       return okJson({ count: 1, rows: [sampleEvents[0]] });
      if (url === '/api/chroma/clear' && options?.method === 'POST') {
        return okJson({ events_deleted: 1, preferences_deleted: 1 });
      }
      return null;
    });
  });

  it('does nothing if the user cancels the first confirmation dialog', async () => {
    globalThis.confirm = vi.fn(() => false);
    await import('../database.js');
    await vi.waitFor(() => {
      if (document.getElementById('db-clear-btn').disabled) {
        throw new Error('clear button not yet enabled');
      }
    });

    document.getElementById('db-clear-btn').click();

    expect(globalThis.confirm).toHaveBeenCalledTimes(1);
    // /api/chroma/clear must never have been hit.
    expect(globalThis.fetch.mock.calls.find(([url]) => url === '/api/chroma/clear')).toBeUndefined();
  });

  it('clears the database and reports the deletion counts when both confirmations pass', async () => {
    globalThis.confirm = vi.fn(() => true);
    await import('../database.js');
    await vi.waitFor(() => {
      if (document.getElementById('db-clear-btn').disabled) {
        throw new Error('clear button not yet enabled');
      }
    });

    document.getElementById('db-clear-btn').click();

    await vi.waitFor(() => {
      const text = document.getElementById('db-clear-status').textContent;
      if (!text || text === 'Clearing…') throw new Error('clear status not yet finalized');
    });
    expect(document.getElementById('db-clear-status').textContent)
      .toBe('Cleared 1 event and 1 preference.');
  });

  it('shows an error message when /api/chroma/clear returns an HTTP error', async () => {
    globalThis.confirm = vi.fn(() => true);
    installFetch((url, options) => {
      if (url === '/api/chroma/status')         return okJson(healthyChromaStatus);
      if (url === '/api/learnings/preferences')  return okJson({ count: 0, rows: [] });
      if (url === '/api/learnings/events')       return okJson({ count: 0, rows: [] });
      if (url === '/api/chroma/clear' && options?.method === 'POST') {
        return failJson(500, 'cannot clear');
      }
      return null;
    });
    await import('../database.js');
    await vi.waitFor(() => {
      if (document.getElementById('db-clear-btn').disabled) {
        throw new Error('clear button not yet enabled');
      }
    });

    document.getElementById('db-clear-btn').click();

    await vi.waitFor(() => {
      const text = document.getElementById('db-clear-status').textContent;
      if (!text || !text.includes('Error')) throw new Error('clear error not yet displayed');
    });
    expect(document.getElementById('db-clear-status').textContent).toContain('cannot clear');
  });

  it('shows a network error message when fetch itself throws during clear', async () => {
    globalThis.confirm = vi.fn(() => true);
    installFetch((url, options) => {
      if (url === '/api/chroma/status')         return okJson(healthyChromaStatus);
      if (url === '/api/learnings/preferences')  return okJson({ count: 0, rows: [] });
      if (url === '/api/learnings/events')       return okJson({ count: 0, rows: [] });
      if (url === '/api/chroma/clear' && options?.method === 'POST') {
        return Promise.reject(new Error('socket reset'));
      }
      return null;
    });
    await import('../database.js');
    await vi.waitFor(() => {
      if (document.getElementById('db-clear-btn').disabled) {
        throw new Error('clear button not yet enabled');
      }
    });

    document.getElementById('db-clear-btn').click();

    await vi.waitFor(() => {
      const text = document.getElementById('db-clear-status').textContent;
      if (!text || !text.startsWith('Failed:')) throw new Error('failure status not yet displayed');
    });
    expect(document.getElementById('db-clear-status').textContent).toContain('socket reset');
  });
});

// ─────────────────────────────────────────────────────────────────────────
// Visibility / lifecycle hooks
// ─────────────────────────────────────────────────────────────────────────
describe('database page · visibility lifecycle', () => {
  it('refetches status when the tab returns to visible', async () => {
    installFetch((url) => {
      if (url === '/api/chroma/status')         return okJson(healthyChromaStatus);
      if (url === '/api/learnings/preferences')  return okJson({ count: 0, rows: [] });
      if (url === '/api/learnings/events')       return okJson({ count: 0, rows: [] });
      return null;
    });

    await import('../database.js');
    await vi.waitFor(() => {
      const text = document.getElementById('hero-status').textContent;
      if (!text.includes('Connected')) throw new Error('initial status not yet rendered');
    });

    const beforeCount = globalThis.fetch.mock.calls.filter(([url]) => url === '/api/chroma/status').length;

    // Hide → no immediate fetch.
    Object.defineProperty(document, 'hidden', { value: true, configurable: true });
    document.dispatchEvent(new Event('visibilitychange'));
    expect(
      globalThis.fetch.mock.calls.filter(([url]) => url === '/api/chroma/status').length,
    ).toBe(beforeCount);

    // Reveal → one immediate fetch + interval restart.
    Object.defineProperty(document, 'hidden', { value: false, configurable: true });
    document.dispatchEvent(new Event('visibilitychange'));
    await vi.waitFor(() => {
      const after = globalThis.fetch.mock.calls.filter(([url]) => url === '/api/chroma/status').length;
      if (after <= beforeCount) throw new Error('status not refetched after visibilitychange');
    });
  });
});
