// Tests for health-pill.js. The pure-logic suite (classifiers + renderers)
// is the bulk. A single DOM-level test verifies the mount + first-paint
// path for the failure case — the signal users rely on most.

import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import {
  classifyChromaStatus,
  classifyOllamaStatus,
  renderPill,
  renderTooltipChroma,
  renderTooltipOllama,
} from '../health-pill.js';

describe('classifyChromaStatus', () => {
  it('ok when heartbeat_ok and collections_ready', () => {
    expect(classifyChromaStatus({ heartbeat_ok: true, collections_ready: true }))
      .toEqual({ level: 'ok', label: 'Chroma' });
  });

  it('warn when heartbeat ok but collections not ready', () => {
    expect(classifyChromaStatus({ heartbeat_ok: true, collections_ready: false }).level)
      .toBe('warn');
  });

  it('err when heartbeat_ok is false (Chroma unreachable)', () => {
    expect(classifyChromaStatus({ heartbeat_ok: false, collections_ready: false }).level)
      .toBe('err');
  });

  it('err when fetch failed (null response from /api/chroma/status)', () => {
    expect(classifyChromaStatus(null).level).toBe('err');
  });
});

describe('classifyOllamaStatus', () => {
  it('ok when overall_reachable (all URLs healthy)', () => {
    expect(classifyOllamaStatus({
      overall_reachable: true,
      any_reachable: true,
      urls: [{ reachable: true, role: 'default' }],
    }).level).toBe('ok');
  });

  it('warn when only some URLs reachable (Mode B down, default up)', () => {
    expect(classifyOllamaStatus({
      overall_reachable: false,
      any_reachable: true,
      urls: [
        { reachable: true, role: 'default' },
        { reachable: false, role: 'mode_b' },
      ],
    }).level).toBe('warn');
  });

  it('err when no URLs reachable (Ollama completely down)', () => {
    expect(classifyOllamaStatus({
      overall_reachable: false,
      any_reachable: false,
      urls: [{ reachable: false, role: 'default' }],
    }).level).toBe('err');
  });

  it('err when fetch failed (null response from /api/ollama/status)', () => {
    expect(classifyOllamaStatus(null).level).toBe('err');
  });
});

describe('renderPill', () => {
  it('emits the matching dot class for each level', () => {
    expect(renderPill({ level: 'ok', label: 'Chroma' })).toContain('db-dot-ok');
    expect(renderPill({ level: 'warn', label: 'Ollama' })).toContain('db-dot-warn');
    expect(renderPill({ level: 'err', label: 'Chroma' })).toContain('db-dot-err');
  });

  it('includes the human-readable label', () => {
    expect(renderPill({ level: 'ok', label: 'Chroma' })).toContain('Chroma');
    expect(renderPill({ level: 'warn', label: 'Ollama' })).toContain('Ollama');
  });

  it('escapes HTML in the label (defense in depth)', () => {
    const html = renderPill({ level: 'ok', label: '<script>x</script>' });
    expect(html).not.toContain('<script>x');
    expect(html).toContain('&lt;script&gt;');
  });
});

describe('renderTooltipChroma', () => {
  it('lists URL + heartbeat + collections rows', () => {
    const html = renderTooltipChroma({
      chroma_url: 'http://localhost:8080',
      heartbeat_ok: true,
      collections_ready: true,
      notes: [],
    });
    expect(html).toContain('http://localhost:8080');
    expect(html).toContain('OK');
    expect(html).toContain('ready');
  });

  it('shows "unreachable" when heartbeat fails', () => {
    const html = renderTooltipChroma({
      chroma_url: 'http://localhost:8080',
      heartbeat_ok: false,
      collections_ready: false,
      notes: ['connection refused'],
    });
    expect(html).toContain('unreachable');
    expect(html).toContain('connection refused');
  });

  it('emits a fallback note when the response is null', () => {
    const html = renderTooltipChroma(null);
    expect(html).toContain('Could not reach');
    expect(html).toContain('/api/chroma/status');
  });
});

describe('renderTooltipOllama', () => {
  it('lists every URL with role + reachability', () => {
    const html = renderTooltipOllama({
      urls: [
        { url: 'http://localhost:11434', role: 'default', reachable: true, version: '0.1.0' },
        { url: 'http://localhost:11435', role: 'mode_b', reachable: false, error: 'connection refused' },
      ],
      notes: ['Degraded: mode_b unreachable.'],
    });
    expect(html).toContain('default');
    expect(html).toContain('mode_b');
    expect(html).toContain('http://localhost:11434');
    expect(html).toContain('http://localhost:11435');
    expect(html).toContain('0.1.0');
    expect(html).toContain('connection refused');
    expect(html).toContain('Degraded');
  });

  it('escapes HTML in URL and error fields (XSS defense for env-controlled strings)', () => {
    const html = renderTooltipOllama({
      urls: [{
        url: '<script>x</script>',
        role: 'default',
        reachable: false,
        error: '<b>bad</b>',
      }],
      notes: [],
    });
    expect(html).not.toContain('<script>x');
    expect(html).not.toContain('<b>bad</b>');
    expect(html).toContain('&lt;script&gt;');
    expect(html).toContain('&lt;b&gt;');
  });

  it('emits a fallback note when the response is null', () => {
    const html = renderTooltipOllama(null);
    expect(html).toContain('Could not reach');
    expect(html).toContain('/api/ollama/status');
  });

  it('emits "No Ollama URLs configured" when urls is empty', () => {
    const html = renderTooltipOllama({ urls: [], notes: [] });
    expect(html).toContain('No Ollama URLs configured');
  });
});

describe('initHealthPills (DOM mount + first paint)', () => {
  // Each test re-imports the module via vi.resetModules() so the module-
  // level _initialized guard + cached timers don't leak between tests.

  beforeEach(() => {
    document.body.innerHTML = `
      <span data-health-pill="chroma"></span>
      <span data-health-pill="ollama"></span>
    `;
    vi.resetModules();
  });

  afterEach(() => {
    // Trigger the module's beforeunload handler so its setInterval
    // timers are cleared. Otherwise the timers (from the previous
    // module instance, since vi.resetModules() rotates imports but
    // not pending setIntervals) outlive the test and can keep the
    // Vitest worker alive or surface as "open handle" warnings.
    window.dispatchEvent(new Event('beforeunload'));
    document.body.innerHTML = '';
    vi.restoreAllMocks();
  });

  it('paints db-dot-err when /api/chroma/status fetch fails', async () => {
    // Configure the existing setup.js mock rather than re-assigning
    // globalThis.fetch. Direct assignment would leak to later test files
    // in the same worker; mockImplementation pairs with the
    // restoreAllMocks() in afterEach so the shared mock is reset cleanly.
    globalThis.fetch.mockImplementation((url) => {
      if (url.includes('/api/chroma/status')) return Promise.reject(new Error('network'));
      // /api/ollama/status — return a healthy response so we isolate the chroma path
      return Promise.resolve({
        ok: true,
        status: 200,
        json: () => Promise.resolve({
          overall_reachable: true, any_reachable: true, urls: [], notes: [],
        }),
      });
    });

    const { initHealthPills } = await import('../health-pill.js');
    initHealthPills();
    // First poll fires synchronously inside init; let its promise resolve.
    await new Promise(r => setTimeout(r, 0));
    await new Promise(r => setTimeout(r, 0));

    const host = document.querySelector('[data-health-pill="chroma"]');
    expect(host.querySelector('.db-dot-err')).not.toBeNull();
    expect(host.querySelector('.db-dot-ok')).toBeNull();
  });
});
