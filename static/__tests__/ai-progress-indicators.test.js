import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';

// Mount a minimal DOM up front so module-level code in the imports doesn't trip.
function mountSharedDom() {
  document.body.innerHTML = `
    <div id="agent-statuses"></div>
    <pre id="reasoning-pre"></pre>
    <div id="transcript-tabs" class="hidden"></div>
    <div id="reasoning-card" class="hidden"></div>
    <div id="reasoning-diagnostics" class="hidden"></div>
    <span id="ai-dot" style="display:none"></span>
    <div id="actions-hint"></div>
    <div id="overview-card" class="hidden"><div id="overview-body"></div></div>
    <div id="results-card" class="hidden"></div>
  `;
}

mountSharedDom();

// Static imports — same pattern as simulation.test.js (post-DOM).
const uploadMod = await import('../upload.js');
const simMod = await import('../simulation.js');

// Both pages live in the same DOM in the real app. Mount only the elements the
// indicators read so each suite is self-contained.
function mountAnalyzerDom() {
  document.body.innerHTML = `
    <div class="upload-actions">
      <button id="upload-btn">Analyze & Continue →</button>
      <output id="upload-progress" class="ai-inline-progress" hidden>
        <span class="ai-inline-progress__bar" id="upload-progress-bar">
          <span class="ai-inline-progress__seg" data-phase="parser"></span>
          <span class="ai-inline-progress__seg" data-phase="actors"></span>
          <span class="ai-inline-progress__seg" data-phase="structure"></span>
          <span class="ai-inline-progress__seg" data-phase="flow"></span>
          <span class="ai-inline-progress__seg" data-phase="data"></span>
          <span class="ai-inline-progress__seg" data-phase="reporter"></span>
        </span>
        <span class="ai-inline-progress__text" id="upload-progress-text">0 / 6 done</span>
      </output>
    </div>
  `;
}

function mountAiDecideDom() {
  document.body.innerHTML = `
    <div class="actions-card">
      <button id="ai-btn">Let AI Decide</button>
      <output id="ai-decide-progress" class="ai-inline-progress" hidden>
        <span class="ai-inline-progress__spinner" id="ai-decide-progress-spinner"></span>
        <span class="ai-inline-progress__text" id="ai-decide-progress-text"></span>
      </output>
      <button id="sim-btn">Run</button>
      <span id="actions-hint"></span>
    </div>
  `;
}

function segByPhase(phase) {
  return document.querySelector(`.ai-inline-progress__seg[data-phase="${phase}"]`);
}

// ─── Analyzer progress bar ────────────────────────────────
describe('updateAnalyzerProgress (analyzer indicator)', () => {
  const mod = uploadMod;

  beforeEach(() => {
    vi.useFakeTimers();
    mountAnalyzerDom();
    // Reset module-level state by hiding then showing.
    mod.hideAnalyzerProgress();
    mod.showAnalyzerProgress();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it('lights up segments regardless of arrival order', () => {
    // Steps 2-5 run in parallel; events can interleave.
    const order = ['parser', 'flow', 'actors', 'data', 'structure', 'reporter'];
    for (const phase of order) {
      mod.updateAnalyzerProgress(JSON.stringify({
        agent: phase, phase, status: 'done', message: `${phase} done`,
      }));
    }
    for (const phase of ['parser', 'actors', 'structure', 'flow', 'data', 'reporter']) {
      expect(segByPhase(phase).classList.contains('ai-inline-progress__seg--done')).toBe(true);
    }
    expect(document.getElementById('upload-progress-text').textContent).toBe('✓ 6 / 6 done');
  });

  it('counter is monotonic and ignores duplicate done events', () => {
    mod.updateAnalyzerProgress(JSON.stringify({ phase: 'parser', status: 'done' }));
    mod.updateAnalyzerProgress(JSON.stringify({ phase: 'parser', status: 'done' }));
    mod.updateAnalyzerProgress(JSON.stringify({ phase: 'actors', status: 'done' }));
    expect(document.getElementById('upload-progress-text').textContent).toBe('2 / 6 done');
  });

  it('working events do not advance the counter', () => {
    mod.updateAnalyzerProgress(JSON.stringify({ phase: 'parser', status: 'working' }));
    mod.updateAnalyzerProgress(JSON.stringify({ phase: 'actors', status: 'working' }));
    expect(document.getElementById('upload-progress-text').textContent).toBe('0 / 6 done');
    expect(segByPhase('parser').classList.contains('ai-inline-progress__seg--done')).toBe(false);
  });

  it('error event freezes the counter and marks the in-flight segment', () => {
    mod.updateAnalyzerProgress(JSON.stringify({ phase: 'parser', status: 'done' }));
    mod.updateAnalyzerProgress(JSON.stringify({ phase: 'actors', status: 'done' }));
    mod.updateAnalyzerProgress(JSON.stringify({ phase: 'structure', status: 'error' }));

    // Counter frozen at 2.
    expect(document.getElementById('upload-progress-text').textContent).toBe('2 / 6 done');
    // The first not-done segment in declaration order gets the error class.
    expect(segByPhase('structure').classList.contains('ai-inline-progress__seg--error')).toBe(true);
    expect(segByPhase('parser').classList.contains('ai-inline-progress__seg--done')).toBe(true);

    // Subsequent done events after error do NOT advance (counter frozen).
    mod.updateAnalyzerProgress(JSON.stringify({ phase: 'flow', status: 'done' }));
    expect(document.getElementById('upload-progress-text').textContent).toBe('2 / 6 done');

    // Indicator stays visible.
    expect(document.getElementById('upload-progress').hidden).toBe(false);
  });

  it('finishAnalyzerProgress shows ✓ 6/6 and hides after delay', () => {
    mod.updateAnalyzerProgress(JSON.stringify({ phase: 'parser', status: 'done' }));
    mod.finishAnalyzerProgress({ success: true });
    expect(document.getElementById('upload-progress-text').textContent).toBe('✓ 6 / 6 done');
    expect(document.getElementById('upload-progress').hidden).toBe(false);
    vi.advanceTimersByTime(1600);
    expect(document.getElementById('upload-progress').hidden).toBe(true);
  });

  it('hideAnalyzerProgress reverts to hidden state', () => {
    mod.updateAnalyzerProgress(JSON.stringify({ phase: 'parser', status: 'done' }));
    mod.hideAnalyzerProgress();
    expect(document.getElementById('upload-progress').hidden).toBe(true);
  });

  it('ignores malformed JSON without throwing', () => {
    expect(() => mod.updateAnalyzerProgress('not json')).not.toThrow();
    expect(() => mod.updateAnalyzerProgress(null)).not.toThrow();
  });

  it('ignores unknown phase keys', () => {
    mod.updateAnalyzerProgress(JSON.stringify({ phase: 'unknown_phase', status: 'done' }));
    expect(document.getElementById('upload-progress-text').textContent).toBe('0 / 6 done');
  });

  it('finishAnalyzerProgress({success:false}) marks errored when no agent_status:error arrived', () => {
    // Simulate a few done events, then a failure that bypassed the SSE error
    // path (e.g., HTTP 500 before any agent fired, or stream abort).
    mod.updateAnalyzerProgress(JSON.stringify({ phase: 'parser', status: 'done' }));
    mod.updateAnalyzerProgress(JSON.stringify({ phase: 'actors', status: 'done' }));
    mod.finishAnalyzerProgress({ success: false });

    const segs = document.querySelectorAll('#upload-progress .ai-inline-progress__seg');
    // First two are done, the third (structure) is the first not-done — error class lands there.
    expect(segs[0].classList.contains('ai-inline-progress__seg--done')).toBe(true);
    expect(segs[1].classList.contains('ai-inline-progress__seg--done')).toBe(true);
    expect(segs[2].classList.contains('ai-inline-progress__seg--error')).toBe(true);
    // Counter frozen, indicator stays visible.
    expect(document.getElementById('upload-progress-text').textContent).toBe('2 / 6 done');
    expect(document.getElementById('upload-progress').hidden).toBe(false);
  });
});

// ─── AI Decide spinner ────────────────────────────────────
describe('updateAiDecideSpinner (AI Decide indicator)', () => {
  const mod = simMod;

  beforeEach(() => {
    vi.useFakeTimers();
    mountAiDecideDom();
    // Ensure indicator state is reset between tests.
    mod.hideAiDecideProgress();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it('does nothing when the indicator is hidden (no active run)', () => {
    // Hidden by default.
    mod.updateAiDecideSpinner({ phase: 'generator_initial', status: 'working', message: 'X' });
    expect(document.getElementById('ai-decide-progress-text').textContent).toBe('');
  });

  it('working event shows spinner and renders the message text', () => {
    mod.showAiDecideProgress();
    mod.updateAiDecideSpinner({
      phase: 'validator',
      status: 'working',
      message: 'Validator is reviewing the initial draft…',
    });
    const root = document.getElementById('ai-decide-progress');
    const spinner = document.getElementById('ai-decide-progress-spinner');
    const textEl = document.getElementById('ai-decide-progress-text');
    expect(root.hidden).toBe(false);
    expect(spinner.classList.contains('is-stopped')).toBe(false);
    expect(spinner.classList.contains('is-error')).toBe(false);
    expect(textEl.textContent).toBe('Validator is reviewing the initial draft…');
  });

  it('done event keeps spinner running and updates text (terminal is params_json)', () => {
    mod.showAiDecideProgress();
    mod.updateAiDecideSpinner({
      phase: 'generator_initial',
      status: 'working',
      message: 'Generator is drafting…',
    });
    mod.updateAiDecideSpinner({
      phase: 'generator_initial',
      status: 'done',
      message: 'Generator finished the initial draft.',
    });
    const spinner = document.getElementById('ai-decide-progress-spinner');
    const textEl = document.getElementById('ai-decide-progress-text');
    // Spinner is NOT stopped on phase done — only on terminal params_json.
    expect(spinner.classList.contains('is-stopped')).toBe(false);
    expect(textEl.textContent).toBe('Generator finished the initial draft.');
  });

  it('error event stops spinner with error class and shows message; stays visible', () => {
    mod.showAiDecideProgress();
    mod.updateAiDecideSpinner({
      phase: 'validator',
      status: 'error',
      message: 'Ollama unreachable',
    });
    const root = document.getElementById('ai-decide-progress');
    const spinner = document.getElementById('ai-decide-progress-spinner');
    const textEl = document.getElementById('ai-decide-progress-text');
    expect(spinner.classList.contains('is-error')).toBe(true);
    expect(textEl.textContent).toBe('Ollama unreachable');
    expect(root.hidden).toBe(false);
  });

  it('finishAiDecideProgress on success stops spinner, shows ✓ Done, then hides', () => {
    mod.showAiDecideProgress();
    mod.finishAiDecideProgress({ success: true });
    const spinner = document.getElementById('ai-decide-progress-spinner');
    const textEl = document.getElementById('ai-decide-progress-text');
    expect(spinner.classList.contains('is-stopped')).toBe(true);
    expect(textEl.textContent).toBe('✓ Done');
    expect(document.getElementById('ai-decide-progress').hidden).toBe(false);
    vi.advanceTimersByTime(1600);
    expect(document.getElementById('ai-decide-progress').hidden).toBe(true);
  });

  it('finishAiDecideProgress on failure stays visible with the error message and red spinner', () => {
    mod.showAiDecideProgress();
    mod.finishAiDecideProgress({ success: false, message: 'Connection refused' });
    const spinner = document.getElementById('ai-decide-progress-spinner');
    // Failure must paint the .is-error class (red, animation:none) so the
    // spinner is visually distinguishable from a green ✓ success — NOT
    // .is-stopped which uses --accent (green).
    expect(spinner.classList.contains('is-error')).toBe(true);
    expect(spinner.classList.contains('is-stopped')).toBe(false);
    expect(document.getElementById('ai-decide-progress-text').textContent).toBe('Connection refused');
    vi.advanceTimersByTime(2000);
    expect(document.getElementById('ai-decide-progress').hidden).toBe(false);
  });

  it('consumeAgentStatus drives the inline spinner via the existing dispatch path', () => {
    // Ensure the drawer chips DOM nodes exist so consumeAgentStatus does not bail.
    document.body.insertAdjacentHTML('beforeend', `
      <div id="agent-statuses"></div>
      <pre id="reasoning-pre"></pre>
      <div id="transcript-tabs" class="hidden"></div>
    `);
    mod.showAiDecideProgress();
    const event = JSON.stringify({
      agent: 'validator',
      label: 'Validator',
      phase: 'validator',
      status: 'working',
      cycle: 1,
      message: 'Validator is checking coverage and repairing gaps.',
    });
    mod.consumeAgentStatus(event);
    expect(document.getElementById('ai-decide-progress-text').textContent)
      .toBe('Validator is checking coverage and repairing gaps.');
  });

  it('ignores analyzer agents so an analyzer run cannot clobber a stuck AI Decide error', () => {
    document.body.insertAdjacentHTML('beforeend', `
      <div id="agent-statuses"></div>
      <pre id="reasoning-pre"></pre>
      <div id="transcript-tabs" class="hidden"></div>
    `);
    mod.showAiDecideProgress();
    // Simulate an AI Decide error that intentionally stays visible per spec.
    mod.updateAiDecideSpinner({
      agent: 'validator',
      phase: 'validator',
      status: 'error',
      message: 'Ollama unreachable',
    });
    expect(document.getElementById('ai-decide-progress-text').textContent)
      .toBe('Ollama unreachable');

    // User navigates to page 1 and runs the analyzer; the shared
    // consumeAgentStatus dispatches analyzer events through here too.
    const analyzerEvent = JSON.stringify({
      agent: 'parser',
      phase: 'parser',
      status: 'working',
      cycle: 0,
      message: 'Parser is parsing.',
    });
    mod.consumeAgentStatus(analyzerEvent);

    // The error message must still be visible — analyzer events must not
    // overwrite the AI Decide indicator.
    expect(document.getElementById('ai-decide-progress-text').textContent)
      .toBe('Ollama unreachable');
  });
});
