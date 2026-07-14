import { describe, it, expect, beforeEach, vi } from 'vitest';
import { state } from '../state.js';
import { fitBpmnDiagram, renderBpmn, initBpmnViewerHandlers } from '../bpmn-viewer.js';

// Mock BpmnJS
const mockCanvas = {
  zoom: vi.fn(() => 1),
  scroll: vi.fn(),
  resized: vi.fn(),
  getActiveLayer: vi.fn(() => null),
  viewbox: vi.fn(),
};

const mockViewer = {
  get: vi.fn((name) => {
    if (name === 'canvas') return mockCanvas;
    if (name === 'zoomScroll') return { toggle: vi.fn() };
    if (name === 'moveCanvas') return { toggle: vi.fn() };
    return null;
  }),
  importXML: vi.fn().mockResolvedValue({}),
  clear: vi.fn(),
};

beforeEach(() => {
  state.bpmnViewer = null;
  state.currentBpmnXml = null;
  state.bpmnPointerId = null;
  state.bpmnPointerLastX = 0;
  state.bpmnPointerLastY = 0;
  state.bpmnFitTimer = null;

  document.body.innerHTML = `
    <div id="bpmn-card" class="hidden">
      <div id="bpmn-canvas" style="width:800px;height:600px"></div>
      <span id="bpmn-status">Upload BPMN XML to view the flow</span>
    </div>
    <div id="toast" class="hidden"></div>
  `;

  globalThis.BpmnJS = vi.fn(() => mockViewer);
  vi.restoreAllMocks();
  // Re-setup mocks after restoreAllMocks
  mockViewer.get = vi.fn((name) => {
    if (name === 'canvas') return mockCanvas;
    if (name === 'zoomScroll') return { toggle: vi.fn() };
    if (name === 'moveCanvas') return { toggle: vi.fn() };
    return null;
  });
  mockViewer.importXML = vi.fn().mockResolvedValue({});
  mockViewer.clear = vi.fn();
  mockCanvas.zoom = vi.fn(() => 1);
  mockCanvas.scroll = vi.fn();
  mockCanvas.resized = vi.fn();
  mockCanvas.getActiveLayer = vi.fn(() => null);
  mockCanvas.viewbox = vi.fn();
});

// ─── fitBpmnDiagram ──────────────────────────────────
describe('fitBpmnDiagram', () => {
  it('does nothing when no viewer', () => {
    expect(() => fitBpmnDiagram()).not.toThrow();
  });

  it('does nothing when no XML loaded', () => {
    state.bpmnViewer = mockViewer;
    expect(() => fitBpmnDiagram()).not.toThrow();
    expect(mockCanvas.resized).not.toHaveBeenCalled();
  });

  it('falls back to zoom fit-viewport when no active layer bbox', () => {
    state.bpmnViewer = mockViewer;
    state.currentBpmnXml = '<xml/>';
    fitBpmnDiagram();
    expect(mockCanvas.resized).toHaveBeenCalled();
    expect(mockCanvas.zoom).toHaveBeenCalledWith('fit-viewport');
  });

  it('uses bbox-based viewbox when active layer available', () => {
    state.bpmnViewer = mockViewer;
    state.currentBpmnXml = '<xml/>';
    mockCanvas.getActiveLayer = vi.fn(() => ({
      getBBox: () => ({ x: 0, y: 0, width: 400, height: 300 }),
    }));

    // Mock canvas element dimensions
    const canvasEl = document.getElementById('bpmn-canvas');
    Object.defineProperty(canvasEl, 'clientWidth', { value: 800, configurable: true });
    Object.defineProperty(canvasEl, 'clientHeight', { value: 600, configurable: true });

    fitBpmnDiagram();
    expect(mockCanvas.viewbox).toHaveBeenCalled();
  });
});

// ─── renderBpmn ──────────────────────────────────────
describe('renderBpmn', () => {
  it('resets when no xml', async () => {
    state.currentBpmnXml = '<old/>';
    state.bpmnViewer = mockViewer;
    await renderBpmn('');
    expect(state.currentBpmnXml).toBeNull();
    expect(document.getElementById('bpmn-card').classList.contains('hidden')).toBe(true);
    expect(document.getElementById('bpmn-status').textContent).toContain('Upload BPMN XML');
  });

  it('imports xml and shows card', async () => {
    await renderBpmn('<xml>valid</xml>');
    expect(state.currentBpmnXml).toBe('<xml>valid</xml>');
    expect(document.getElementById('bpmn-card').classList.contains('hidden')).toBe(false);
    expect(mockViewer.importXML).toHaveBeenCalledWith('<xml>valid</xml>');
    expect(state.bpmnViewer).toBe(mockViewer);
  });

  it('handles import error gracefully', async () => {
    mockViewer.importXML = vi.fn().mockRejectedValue(new Error('Bad XML'));
    await renderBpmn('<bad/>');
    const status = document.getElementById('bpmn-status');
    expect(status.textContent).toContain('Could not render');
  });

  it('handles missing BpmnJS gracefully', async () => {
    delete globalThis.BpmnJS;
    await renderBpmn('<xml>valid</xml>');
    expect(document.getElementById('bpmn-status').textContent).toContain('Could not render BPMN XML');
  });
});

// ─── initBpmnViewerHandlers ──────────────────────────
describe('initBpmnViewerHandlers', () => {
  it('sets up handlers without crashing', () => {
    expect(() => initBpmnViewerHandlers()).not.toThrow();
  });

  it('binds canvas interactions', () => {
    initBpmnViewerHandlers();
    const canvas = document.getElementById('bpmn-canvas');
    expect(canvas.dataset.boundInteractions).toBe('1');
  });

  it('does not crash when canvas is missing', () => {
    document.body.innerHTML = '';
    expect(() => initBpmnViewerHandlers()).not.toThrow();
  });

  it('does not re-bind interactions', () => {
    initBpmnViewerHandlers();
    initBpmnViewerHandlers();
    const canvas = document.getElementById('bpmn-canvas');
    expect(canvas.dataset.boundInteractions).toBe('1');
  });
});
