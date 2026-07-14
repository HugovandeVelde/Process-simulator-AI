import { describe, it, expect, beforeEach, vi } from 'vitest';
import { state } from '../state.js';
import { initFileUploadHandlers, doUpload, resetAnalysisPanel, copyAnalysis, downloadAnalysis, paintAnalysisBody, showAnalyzerProgress, hideAnalyzerProgress, updateAnalyzerProgress, finishAnalyzerProgress } from '../upload.js';

beforeEach(() => {
  state.sourceFile = null;
  state.model = null;
  state.lastAnalysisText = '';
  state.lastAnalysisFilename = '';
  state.taskCfg = {};
  state.resources = [];
  state.timetables = [];
  state.aiChosenKeys.clear();
  state.userOverriddenKeys.clear();
  state.aiValues = {};
  state.bpmnViewer = null;
  state.currentBpmnXml = null;

  document.body.innerHTML = `
    <div id="dz-source">
      <input id="inp-source" type="file">
      <span id="source-name" class="hidden"></span>
    </div>
    <button id="upload-btn" disabled>Analyze & Continue →</button>
    <div id="params-card" class="hidden"></div>
    <div id="actions-card" class="hidden"></div>
    <div id="reasoning-card" class="hidden"></div>
    <div id="agent-statuses"></div>
    <div id="transcript-tabs" class="hidden"></div>
    <pre id="reasoning-pre"></pre>
    <div id="reasoning-diagnostics" class="hidden"></div>
    <span id="ai-dot" style="display:none"></span>
    <div id="bpmn-card" class="hidden">
      <div id="bpmn-canvas"></div>
      <span id="bpmn-status"></span>
    </div>
    <div id="analysis-card" class="hidden"><div id="analysis-body"></div><div id="analysis-actions" class="hidden"></div></div>
    <div id="results-card" class="hidden"><div id="results-body"></div><div id="results-actions" class="hidden"></div></div>
    <div id="overview-card" class="hidden"><div id="overview-body"></div></div>
    <input id="gen-throughput" value="5">
    <table><tbody id="tt-tbody"></tbody></table>
    <table><tbody id="res-tbody"></tbody></table>
    <div id="process-objects-section" class="task-list"></div>
    <div id="toast" class="hidden"></div>
    <div id="resources-body"></div>
    <button id="res-toggle-btn"></button>
    <span id="resources-summary"></span>
  `;

  vi.restoreAllMocks();
  globalThis.fetch = vi.fn();
  navigator.clipboard.writeText.mockReset();
  navigator.clipboard.writeText.mockResolvedValue(undefined);
});

describe('initFileUploadHandlers', () => {
  it('sets up drop zone handlers without crashing', () => {
    expect(() => initFileUploadHandlers()).not.toThrow();
  });

  it('rejects unsupported source files from input change', () => {
    initFileUploadHandlers();
    const inp = document.getElementById('inp-source');
    const file = new File(['binary'], 'briefing.docx');
    Object.defineProperty(inp, 'files', { value: [file], configurable: true });
    inp.dispatchEvent(new Event('change'));

    expect(state.sourceFile).toBeNull();
    expect(document.getElementById('upload-btn').disabled).toBe(true);
    expect(document.getElementById('toast').textContent).toContain('Unsupported file type');
  });

  it('reports files without extensions and ignores empty picker/drop events', () => {
    initFileUploadHandlers();
    const inp = document.getElementById('inp-source');
    Object.defineProperty(inp, 'files', { value: [], configurable: true });
    inp.dispatchEvent(new Event('change'));
    expect(state.sourceFile).toBeNull();

    const file = new File(['text'], 'README');
    Object.defineProperty(inp, 'files', { value: [file], configurable: true });
    inp.dispatchEvent(new Event('change'));
    expect(document.getElementById('toast').textContent).toContain('File has no extension');

    const dz = document.getElementById('dz-source');
    const dropEvent = new Event('drop', { bubbles: true });
    dropEvent.preventDefault = vi.fn();
    Object.defineProperty(dropEvent, 'dataTransfer', { value: { files: [] } });
    dz.dispatchEvent(dropEvent);
    expect(state.sourceFile).toBeNull();
  });

  it('accepts md file from input change', () => {
    initFileUploadHandlers();
    const inp = document.getElementById('inp-source');
    const file = new File(['test'], 'process.md', { type: 'text/markdown' });
    Object.defineProperty(inp, 'files', { value: [file], configurable: true });
    inp.dispatchEvent(new Event('change'));

    expect(state.sourceFile).toBe(file);
    expect(document.getElementById('source-name').textContent).toContain('process.md');
    expect(document.getElementById('upload-btn').disabled).toBe(false);
  });

  it('handles drop event on md zone', () => {
    initFileUploadHandlers();
    const dz = document.getElementById('dz-source');
    const file = new File(['test'], 'process.md');

    // Simulate dragover
    const dragEvent = new Event('dragover', { bubbles: true });
    dragEvent.preventDefault = vi.fn();
    Object.defineProperty(dragEvent, 'dataTransfer', { value: { files: [file] } });
    dz.dispatchEvent(dragEvent);
    expect(dz.classList.contains('dragging')).toBe(true);

    // Simulate drop
    const dropEvent = new Event('drop', { bubbles: true });
    dropEvent.preventDefault = vi.fn();
    Object.defineProperty(dropEvent, 'dataTransfer', { value: { files: [file] } });
    dz.dispatchEvent(dropEvent);
    expect(state.sourceFile).toBe(file);
    expect(dz.classList.contains('dragging')).toBe(false);
  });

  it('handles dragleave', () => {
    initFileUploadHandlers();
    const dz = document.getElementById('dz-source');

    const dragEvent = new Event('dragover');
    dragEvent.preventDefault = vi.fn();
    dz.dispatchEvent(dragEvent);
    expect(dz.classList.contains('dragging')).toBe(true);

    dz.dispatchEvent(new Event('dragleave'));
    expect(dz.classList.contains('dragging')).toBe(false);
  });
});

describe('doUpload', () => {
  it('handles successful upload', async () => {
    state.sourceFile = new File(['# Test'], 'test.md');

    globalThis.fetch = vi.fn().mockResolvedValue({
      ok: true,
      json: () => Promise.resolve({
        title: 'Test Process',
        tasks: [{ name: 'Step 1', element_type: 'Task' }],
        participants: [],
        pools_and_lanes: [],
      }),
    });

    await doUpload();

    expect(state.model).not.toBeNull();
    expect(state.model.title).toBe('Test Process');
    expect(state.timetables[0].name).toBe('Standard Hours');
    const btn = document.getElementById('upload-btn');
    expect(btn.textContent).toContain('Ready');
  });

  it('initializes resources from participants', async () => {
    state.sourceFile = new File(['# Test'], 'test.md');

    globalThis.fetch = vi.fn().mockResolvedValue({
      ok: true,
      json: () => Promise.resolve({
        title: 'Pizza Process',
        tasks: [{ name: 'Order' }, { name: 'Bake' }],
        participants: ['Chef', 'Waiter'],
        pools_and_lanes: [],
      }),
    });

    await doUpload();

    expect(state.resources.length).toBe(2);
    expect(state.resources[0].name).toBe('Chef');
    expect(state.resources[1].name).toBe('Waiter');
  });

  it('seeds taskCfg for all tasks', async () => {
    state.sourceFile = new File(['# Test'], 'test.md');

    globalThis.fetch = vi.fn().mockResolvedValue({
      ok: true,
      json: () => Promise.resolve({
        title: 'Process',
        tasks: [{ name: 'A' }, { name: 'B' }, { name: 'C' }],
        participants: ['Worker'],
        pools_and_lanes: [],
      }),
    });

    await doUpload();

    const slugs = Object.keys(state.taskCfg);
    expect(slugs.length).toBe(3);
  });

  it('renders analyser markdown into the analysis card for diagram uploads', async () => {
    state.sourceFile = new File(['<definitions />'], 'diagram.bpmn', { type: 'text/xml' });

    const encoder = new TextEncoder();
    const analysisResult = {
      markdown: '# Analysis\n\nGenerated report',
      model: {
        title: 'Diagram Process',
        tasks: [{ name: 'Step 1', element_type: 'Task' }],
        participants: [],
        pools_and_lanes: [],
        raw_xml: '',
      },
    };

    globalThis.fetch = vi.fn().mockResolvedValue({
      ok: true,
      body: new ReadableStream({
        start(controller) {
          controller.enqueue(
            encoder.encode(`event: analysis_result\ndata: ${JSON.stringify(analysisResult)}\n\n`)
          );
          controller.close();
        },
      }),
    });

    await doUpload();

    expect(state.lastAnalysisText).toContain('Generated report');
    expect(state.lastResultsText).toBe('');
    expect(document.getElementById('analysis-card').classList.contains('hidden')).toBe(false);
    expect(document.getElementById('analysis-actions').classList.contains('hidden')).toBe(false);
    expect(document.getElementById('results-card').classList.contains('hidden')).toBe(true);
  });

  it('deduplicates XML tasks when AI names have trailing parenthesised suffixes', async () => {
    state.sourceFile = new File(['# Test'], 'test.md');
    const bpmnXml = `<?xml version="1.0" encoding="UTF-8"?>
<definitions xmlns="http://www.omg.org/spec/BPMN/20100524/MODEL">
  <process id="p1">
    <userTask id="t1" name="Take Order"/>
    <userTask id="t2" name="Deliver Order"/>
  </process>
</definitions>`;

    globalThis.fetch = vi.fn().mockResolvedValue({
      ok: true,
      json: () => Promise.resolve({
        title: 'Order Process',
        tasks: [
          { name: 'Take Order (task)', element_type: 'userTask' },
          { name: 'Deliver Order (task)', element_type: 'userTask' },
        ],
        participants: [],
        pools_and_lanes: [],
        raw_xml: bpmnXml,
      }),
    });

    globalThis.BpmnJS = vi.fn(() => ({
      get: () => ({ toggle: vi.fn() }),
      importXML: vi.fn().mockResolvedValue({}),
      clear: vi.fn(),
    }));

    await doUpload();

    expect(state.model.tasks.length).toBe(2);
    expect(state.model.tasks.map(t => t.name)).toEqual(['Take Order', 'Deliver Order']);
  });



  it('uses expected_actor_names as the canonical resource list when present', async () => {
    state.sourceFile = new File(['# Test'], 'test.md');
    globalThis.fetch = vi.fn().mockResolvedValue({
      ok: true,
      json: () => Promise.resolve({
        title: 'Canonical Actors',
        tasks: [{ name: 'A' }],
        participants: ['Ignored Participant'],
        pools_and_lanes: ['Ignored Lane'],
        expected_actor_names: ['Canonical Worker'],
      }),
    });

    await doUpload();

    expect(state.resources.map(r => r.name)).toEqual(['Canonical Worker']);
  });

  it('filters parent pools from actor heuristics and keeps under-word suffixes intact', async () => {
    state.sourceFile = new File(['# Test'], 'test.md');
    globalThis.fetch = vi.fn().mockResolvedValue({
      ok: true,
      json: () => Promise.resolve({
        title: 'Pool Actors',
        tasks: [{ name: 'A' }],
        participants: ['Shop', 'External'],
        pools_and_lanes: ['Lane: Kitchen (under Shop)', 'Role: Runner (underShop)'],
      }),
    });

    await doUpload();

    expect(state.resources.map(r => r.name)).toEqual(['External', 'Kitchen', 'Runner (underShop)']);
  });

  it('handles upload failure', async () => {
    state.sourceFile = new File(['# Test'], 'test.md');

    globalThis.fetch = vi.fn().mockResolvedValue({
      ok: false,
      status: 500,
      text: () => Promise.resolve('Server error'),
    });

    await doUpload();

    const btn = document.getElementById('upload-btn');
    expect(btn.textContent).toContain('Analyze');
    expect(btn.disabled).toBe(false);
  });

  it('returns early when no source file is selected', async () => {
    await doUpload();

    expect(globalThis.fetch).not.toHaveBeenCalled();
    expect(document.getElementById('upload-btn').disabled).toBe(true);
  });

  it('rejects unsupported source files before calling the server', async () => {
    state.sourceFile = new File(['data'], 'notes.txt');

    await doUpload();

    expect(globalThis.fetch).not.toHaveBeenCalled();
    expect(document.getElementById('toast').textContent).toContain('Unsupported file type');
  });

  it('shows the markdown 413 upload message', async () => {
    state.sourceFile = new File(['# Large'], 'large.md');
    globalThis.fetch = vi.fn().mockResolvedValue({
      ok: false,
      status: 413,
      text: () => Promise.resolve('ignored'),
    });

    await doUpload();

    expect(document.getElementById('toast').textContent).toContain('File too large');
    expect(document.getElementById('upload-btn').disabled).toBe(false);
  });



  it('falls back to the markdown HTTP status when the error body is blank', async () => {
    state.sourceFile = new File(['# Test'], 'blank.md');
    globalThis.fetch = vi.fn().mockResolvedValue({
      ok: false,
      status: 400,
      text: () => Promise.resolve('   '),
    });

    await doUpload();

    expect(document.getElementById('toast').textContent).toContain('HTTP 400');
  });

  it('handles diagram analysis responses that omit a process model', async () => {
    state.sourceFile = new File(['<definitions />'], 'diagram.bpmn', { type: 'text/xml' });
    const encoder = new TextEncoder();
    globalThis.fetch = vi.fn().mockResolvedValue({
      ok: true,
      body: new ReadableStream({
        start(controller) {
          controller.enqueue(encoder.encode('event: analysis_result\ndata: {"markdown":"# Report"}\n\n'));
          controller.close();
        },
      }),
    });

    await doUpload();

    expect(document.getElementById('toast').textContent).toContain('without a process model');
    expect(document.getElementById('upload-btn').disabled).toBe(false);
  });

  it('uses BPMN lanes to assign uploaded tasks to generated resources', async () => {
    state.sourceFile = new File(['# Test'], 'test.md');
    const bpmnXml = `<?xml version="1.0" encoding="UTF-8"?>
<definitions xmlns="http://www.omg.org/spec/BPMN/20100524/MODEL">
  <collaboration id="c1">
    <participant id="pool_1" name="Shop" processRef="p1" />
  </collaboration>
  <process id="p1">
    <laneSet>
      <lane id="lane_1" name="Lane: Kitchen (under Shop)">
        <flowNodeRef>t1</flowNodeRef>
      </lane>
    </laneSet>
    <userTask id="t1" name="Cook" />
  </process>
</definitions>`;

    globalThis.fetch = vi.fn().mockResolvedValue({
      ok: true,
      json: () => Promise.resolve({
        title: 'Kitchen Process',
        tasks: [{ name: 'Cook (userTask)', element_type: 'userTask' }],
        participants: ['Shop'],
        pools_and_lanes: [],
        raw_xml: bpmnXml,
      }),
    });
    const canvas = {
      resized: vi.fn(),
      getActiveLayer: () => ({ getBBox: () => ({ x: 0, y: 0, width: 100, height: 50 }) }),
      viewbox: vi.fn(),
      zoom: vi.fn(),
      scroll: vi.fn(),
    };
    globalThis.BpmnJS = vi.fn(() => ({
      get: (name) => (name === 'canvas' ? canvas : { toggle: vi.fn() }),
      importXML: vi.fn().mockResolvedValue({}),
      clear: vi.fn(),
    }));

    await doUpload();

    expect(state.resources.map(r => r.name)).toEqual(['Kitchen']);
    expect(state.model.tasks.map(t => t.name)).toEqual(['Cook']);
    expect(state.taskCfg.cook.resource).toBe('Kitchen');
  });





  it('shows the diagram 413 upload message', async () => {
    state.sourceFile = new File(['<definitions />'], 'large.bpmn', { type: 'text/xml' });
    globalThis.fetch = vi.fn().mockResolvedValue({
      ok: false,
      status: 413,
      text: () => Promise.resolve('ignored'),
    });

    await doUpload();

    expect(document.getElementById('toast').textContent).toContain('File too large');
  });

  it('surfaces diagram server messages and HTTP fallbacks', async () => {
    state.sourceFile = new File(['<definitions />'], 'broken.bpmn', { type: 'text/xml' });
    globalThis.fetch = vi.fn().mockResolvedValue({
      ok: false,
      status: 422,
      text: () => Promise.resolve('Bad diagram'),
    });

    await doUpload();
    expect(document.getElementById('toast').textContent).toContain('Bad diagram');

    state.sourceFile = new File(['<definitions />'], 'closed.bpmn', { type: 'text/xml' });
    globalThis.fetch = vi.fn().mockResolvedValue({
      ok: false,
      status: 500,
      text: () => Promise.reject(new Error('closed')),
    });

    await doUpload();
    expect(document.getElementById('toast').textContent).toContain('HTTP 500');
  });

  it('marks analyzer progress failed when the SSE stream throws', async () => {
    document.body.insertAdjacentHTML('beforeend', `
      <div id="upload-progress" hidden>
        <span class="ai-inline-progress__seg" data-phase="parser"></span>
        <span class="ai-inline-progress__seg" data-phase="actors"></span>
        <span class="ai-inline-progress__seg" data-phase="structure"></span>
        <span class="ai-inline-progress__seg" data-phase="flow"></span>
        <span class="ai-inline-progress__seg" data-phase="data"></span>
        <span class="ai-inline-progress__seg" data-phase="reporter"></span>
        <span id="upload-progress-text"></span>
      </div>
    `);
    state.sourceFile = new File(['<definitions />'], 'bad-stream.bpmn', { type: 'text/xml' });
    const encoder = new TextEncoder();
    globalThis.fetch = vi.fn().mockResolvedValue({
      ok: true,
      body: new ReadableStream({
        start(controller) {
          controller.enqueue(encoder.encode('event: analysis_result\ndata: not-json\n\n'));
          controller.close();
        },
      }),
    });

    await doUpload();

    expect(document.getElementById('toast').textContent).toContain('Unexpected token');
    expect(document.querySelector('.ai-inline-progress__seg--error')).toBeTruthy();
  });

  it('handles network error', async () => {
    state.sourceFile = new File(['# Test'], 'test.md');

    globalThis.fetch = vi.fn().mockRejectedValue(new Error('Network failure'));

    await doUpload();

    const btn = document.getElementById('upload-btn');
    expect(btn.disabled).toBe(false);
  });
});


describe('analysis helpers', () => {
  it('paints and resets the analysis panel', () => {
    paintAnalysisBody('# Report\n\nBody');
    expect(document.getElementById('analysis-card').classList.contains('hidden')).toBe(false);
    expect(document.getElementById('analysis-actions').classList.contains('hidden')).toBe(false);
    expect(document.getElementById('analysis-body').textContent).toContain('Report');

    resetAnalysisPanel();
    expect(state.lastAnalysisText).toBe('');
    expect(document.getElementById('analysis-body').innerHTML).toBe('');
    expect(document.getElementById('analysis-card').classList.contains('hidden')).toBe(true);
  });

  it('copies analysis text and reports clipboard failures', async () => {
    state.lastAnalysisText = 'Report text';
    copyAnalysis();
    await Promise.resolve();
    expect(navigator.clipboard.writeText).toHaveBeenCalledWith('Report text');
    expect(document.getElementById('toast').textContent).toContain('copied');

    navigator.clipboard.writeText.mockRejectedValueOnce(new Error('denied'));
    copyAnalysis();
    await Promise.resolve();
    expect(document.getElementById('toast').textContent).toContain('Could not copy');
  });

  it('shows a toast when analysis copy/download are requested before analysis exists', () => {
    copyAnalysis();
    expect(document.getElementById('toast').textContent).toContain('No analysis report yet');
    downloadAnalysis();
    expect(document.getElementById('toast').textContent).toContain('No analysis report yet');
  });

  it('downloads analysis text with the saved analysis filename', () => {
    state.lastAnalysisText = '# Report';
    state.lastAnalysisFilename = 'process-analysis.md';
    const anchor = { href: '', download: '', click: vi.fn() };
    const originalCreateElement = document.createElement.bind(document);
    vi.spyOn(document, 'createElement').mockImplementation((tag) => {
      if (tag === 'a') return anchor;
      return originalCreateElement(tag);
    });

    downloadAnalysis();

    expect(anchor.href).toBe('blob:mock-url');
    expect(anchor.download).toBe('process-analysis.md');
    expect(anchor.click).toHaveBeenCalled();
    expect(URL.revokeObjectURL).toHaveBeenCalledWith('blob:mock-url');
  });
});


describe('analyzer progress helpers', () => {
  beforeEach(() => {
    document.body.insertAdjacentHTML('beforeend', `
      <div id="upload-progress" hidden>
        <span class="ai-inline-progress__seg" data-phase="parser"></span>
        <span class="ai-inline-progress__seg" data-phase="actors"></span>
        <span class="ai-inline-progress__seg" data-phase="structure"></span>
        <span class="ai-inline-progress__seg" data-phase="flow"></span>
        <span class="ai-inline-progress__seg" data-phase="data"></span>
        <span class="ai-inline-progress__seg" data-phase="reporter"></span>
        <span id="upload-progress-text"></span>
      </div>
    `);
  });

  it('tracks done and error phases while ignoring malformed events', () => {
    showAnalyzerProgress();
    expect(document.getElementById('upload-progress').hidden).toBe(false);
    expect(document.getElementById('upload-progress-text').textContent).toBe('0 / 6 done');

    updateAnalyzerProgress('{');
    updateAnalyzerProgress(null);
    updateAnalyzerProgress({ phase: 'unknown', status: 'done' });
    updateAnalyzerProgress({ phase: 'parser', status: 'working' });
    expect(document.querySelectorAll('.ai-inline-progress__seg--done')).toHaveLength(0);

    updateAnalyzerProgress(JSON.stringify({ phase: 'parser', status: 'done' }));
    expect(document.querySelector('[data-phase="parser"]').classList.contains('ai-inline-progress__seg--done')).toBe(true);

    updateAnalyzerProgress({ phase: 'actors', status: 'error' });
    updateAnalyzerProgress({ phase: 'structure', status: 'done' });
    expect(document.querySelector('[data-phase="actors"]').classList.contains('ai-inline-progress__seg--error')).toBe(true);
    expect(document.querySelector('[data-phase="structure"]').classList.contains('ai-inline-progress__seg--done')).toBe(false);

    finishAnalyzerProgress({ success: false });
    expect(document.getElementById('upload-progress').hidden).toBe(false);
    hideAnalyzerProgress();
    expect(document.getElementById('upload-progress').hidden).toBe(true);
  });

  it('completes all phases and clears replacement hide timers on success', () => {
    vi.useFakeTimers();
    showAnalyzerProgress();

    finishAnalyzerProgress({ success: true });
    finishAnalyzerProgress({ success: true });

    expect(document.getElementById('upload-progress-text').textContent).toBe('✓ 6 / 6 done');
    vi.runOnlyPendingTimers();
    expect(document.getElementById('upload-progress').hidden).toBe(true);
    vi.useRealTimers();
  });

  it('no-ops cleanly when the progress root is absent', () => {
    document.getElementById('upload-progress').remove();
    expect(() => {
      showAnalyzerProgress();
      updateAnalyzerProgress({ phase: 'parser', status: 'done' });
      finishAnalyzerProgress({ success: true });
      hideAnalyzerProgress();
    }).not.toThrow();
  });
});
