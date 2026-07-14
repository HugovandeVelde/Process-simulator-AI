import { describe, it, expect, beforeEach, vi } from 'vitest';

// Minimal DOM mirroring the structural pieces the paging + drawer code touches.
// Other modules' DOM is omitted on purpose — null-safe lookups in main.js cover those.
function buildDom() {
  document.body.innerHTML = `
    <main class="paged-layout">
      <div class="page-viewport">
        <div class="page-track" id="page-track" data-current="1">
          <section class="page" data-page="1"></section>
          <section class="page" data-page="2"></section>
          <section class="page" data-page="3"></section>
        </div>
      </div>
      <nav class="page-nav" id="page-nav">
        <button id="page-prev" disabled>Back</button>
        <span class="page-dot is-active" data-page="1"></span>
        <span class="page-dot" data-page="2"></span>
        <span class="page-dot" data-page="3"></span>
        <button id="page-next">Next</button>
      </nav>
    </main>
    <aside class="ai-drawer" data-state="collapsed" id="ai-drawer">
      <button id="ai-drawer-toggle" aria-expanded="false" title="Show AI activity">⟨</button>
      <div id="agent-statuses"></div>
      <div id="ai-drawer-panel"></div>
    </aside>

    <!-- Stubs the rest of main.js's reset path looks up, so we don't crash. -->
    <button id="upload-btn" disabled></button>
    <input id="inp-source">
    <span id="source-name" class="hidden"></span>
    <div id="dz-source"></div>
    <input id="gen-runs" value="10"><input id="gen-throughput" value="5">
    <div id="overview-body"></div>
    <table><tbody id="tt-tbody"></tbody></table>
    <table><tbody id="res-tbody"></tbody></table>
    <div id="process-objects-section" class="task-list"></div>
    <div id="upload-card" class="card"><button class="card-hd" aria-controls="upload-card-content"></button><div id="upload-card-content"></div></div>
    <div id="analysis-card" class="card hidden"><button class="card-hd" aria-controls="analysis-card-content"></button><div id="analysis-card-content"></div></div>
    <div id="bpmn-card" class="card hidden"><button class="card-hd" aria-controls="bpmn-card-content"></button><div id="bpmn-card-content"></div></div>
    <div id="params-card" class="card hidden"><button class="card-hd" aria-controls="params-card-content"></button><div id="params-card-content"></div></div>
    <div id="overview-card" class="card hidden"><button class="card-hd" aria-controls="overview-card-content"></button><div id="overview-card-content"></div></div>
    <div id="actions-card" class="hidden"></div>
    <div id="reasoning-card" class="card hidden"><button class="stream-label" aria-controls="reasoning-card-content"></button><div id="reasoning-card-content"></div></div>
    <div id="results-card" class="card hidden"><button class="stream-label" aria-controls="results-card-content"></button><div id="results-card-content"></div></div>
    <select id="model-picker-select"></select>
    <span id="model-picker-status" class="hidden"></span>
  `;
}

beforeEach(() => {
  buildDom();
  globalThis.BpmnJS = undefined;
});

describe('paged layout', () => {
  it('goToPage(2) slides track, leaves Next enabled (page 3 still ahead), enables Back, and flips active dot', async () => {
    vi.resetModules();
    await import('../main.js');

    globalThis.goToPage(2);

    expect(document.getElementById('page-track').dataset.current).toBe('2');
    expect(document.getElementById('page-prev').disabled).toBe(false);
    // With 3 pages, page 2 is no longer the terminal page.
    expect(document.getElementById('page-next').disabled).toBe(false);

    const dots = document.querySelectorAll('.page-dot');
    expect(dots[0].classList.contains('is-active')).toBe(false);
    expect(dots[1].classList.contains('is-active')).toBe(true);
    expect(dots[2].classList.contains('is-active')).toBe(false);
  });

  it('goToPage(3) marks the terminal page — Next disabled, last dot active', async () => {
    vi.resetModules();
    await import('../main.js');

    globalThis.goToPage(3);

    expect(document.getElementById('page-track').dataset.current).toBe('3');
    expect(document.getElementById('page-prev').disabled).toBe(false);
    expect(document.getElementById('page-next').disabled).toBe(true);
    const dots = document.querySelectorAll('.page-dot');
    expect(dots[2].classList.contains('is-active')).toBe(true);
  });

  it('goToPage clamps below 1 and above TOTAL_PAGES', async () => {
    vi.resetModules();
    await import('../main.js');

    globalThis.goToPage(99);
    expect(document.getElementById('page-track').dataset.current).toBe('3');

    globalThis.goToPage(-5);
    expect(document.getElementById('page-track').dataset.current).toBe('1');
    expect(document.getElementById('page-prev').disabled).toBe(true);
    expect(document.getElementById('page-next').disabled).toBe(false);
  });

  it('nextPage / prevPage walk one step and respect clamps', async () => {
    vi.resetModules();
    await import('../main.js');

    globalThis.nextPage();
    expect(document.getElementById('page-track').dataset.current).toBe('2');

    globalThis.nextPage();
    expect(document.getElementById('page-track').dataset.current).toBe('3');

    // Already on last page; nextPage() should be a no-op state-wise.
    globalThis.nextPage();
    expect(document.getElementById('page-track').dataset.current).toBe('3');

    globalThis.prevPage();
    expect(document.getElementById('page-track').dataset.current).toBe('2');
    globalThis.prevPage();
    expect(document.getElementById('page-track').dataset.current).toBe('1');

    // Already on first page; prevPage() should stay put.
    globalThis.prevPage();
    expect(document.getElementById('page-track').dataset.current).toBe('1');
  });
});

describe('AI drawer', () => {
  it('toggleAiDrawer flips data-state, aria-expanded, aria-label, and panel inert', async () => {
    vi.resetModules();
    await import('../main.js');

    const drawer = document.getElementById('ai-drawer');
    const toggle = document.getElementById('ai-drawer-toggle');
    const panel = document.getElementById('ai-drawer-panel');

    expect(drawer.dataset.state).toBe('collapsed');
    expect(toggle.getAttribute('aria-expanded')).toBe('false');

    globalThis.toggleAiDrawer();
    expect(drawer.dataset.state).toBe('open');
    expect(toggle.getAttribute('aria-expanded')).toBe('true');
    expect(toggle.textContent).toBe('⟩');
    // Accessible name follows the title attribute as drawer state flips, so
    // screen readers don't keep saying "Show AI activity" while it's already open.
    expect(toggle.getAttribute('aria-label')).toBe('Hide AI activity');
    // Panel is in the tab + accessibility tree only while the drawer is open.
    expect(panel.hasAttribute('inert')).toBe(false);

    globalThis.toggleAiDrawer();
    expect(drawer.dataset.state).toBe('collapsed');
    expect(toggle.getAttribute('aria-expanded')).toBe('false');
    expect(toggle.textContent).toBe('⟨');
    expect(toggle.getAttribute('aria-label')).toBe('Show AI activity');
    // Panel goes back to inert while collapsed — keyboard users can't tab into
    // a slid-off-screen subtree.
    expect(panel.hasAttribute('inert')).toBe(true);
  });

  it('closeAiDrawer forces collapsed state', async () => {
    vi.resetModules();
    await import('../main.js');

    globalThis.toggleAiDrawer(); // open
    expect(document.getElementById('ai-drawer').dataset.state).toBe('open');

    globalThis.closeAiDrawer();
    expect(document.getElementById('ai-drawer').dataset.state).toBe('collapsed');
  });
});

describe('reset returns to page 1 with drawer closed', () => {
  it('resetSimulatorApp puts user on page 1 and closes the drawer', async () => {
    vi.resetModules();
    await import('../main.js');

    // Move to page 2 and open the drawer.
    globalThis.goToPage(2);
    globalThis.toggleAiDrawer();
    expect(document.getElementById('page-track').dataset.current).toBe('2');
    expect(document.getElementById('ai-drawer').dataset.state).toBe('open');

    globalThis.confirm = vi.fn(() => true);
    globalThis.resetSimulatorApp();

    expect(document.getElementById('page-track').dataset.current).toBe('1');
    expect(document.getElementById('ai-drawer').dataset.state).toBe('collapsed');
  });
});
