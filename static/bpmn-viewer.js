import { state } from './state.js?v=token-usage-1';
import { clamp, show, hide, toast } from './utils.js?v=token-usage-1';

// ─────────────────────────────────────────────────────
// BPMN viewer
// ─────────────────────────────────────────────────────
function ensureBpmnViewer() {
  if (state.bpmnViewer) return state.bpmnViewer;
  if (typeof globalThis.BpmnJS !== 'function') {
    throw new TypeError('BPMN viewer library failed to load');
  }
  const viewer = new globalThis.BpmnJS({ container: '#bpmn-canvas' });
  try {
    const zoomScroll = viewer.get('zoomScroll');
    if (zoomScroll && typeof zoomScroll.toggle === 'function') {
      zoomScroll.toggle(false);
    }
  } catch (error_) { console.debug('expected', error_); }

  try {
    const moveCanvas = viewer.get('moveCanvas');
    if (moveCanvas && typeof moveCanvas.toggle === 'function') {
      moveCanvas.toggle(false);
    }
  } catch (error_) { console.debug('expected', error_); }

  state.bpmnViewer = viewer;
  return viewer;
}

function setupBpmnResizeHandling() {
  const canvasEl = document.getElementById('bpmn-canvas');
  if (!canvasEl || typeof ResizeObserver === 'undefined') return;
  const observer = new ResizeObserver(() => {
    if (!state.currentBpmnXml) return;
    fitBpmnDiagram();
  });
  observer.observe(canvasEl);
}

function setupBpmnInteractions() {
  const canvasEl = document.getElementById('bpmn-canvas');
  if (!canvasEl || canvasEl.dataset.boundInteractions === '1') return;

  canvasEl.dataset.boundInteractions = '1';
  canvasEl.style.cursor = 'grab';

  canvasEl.addEventListener('wheel', onBpmnWheel, { passive: false });
  canvasEl.addEventListener('pointerdown', onBpmnPointerDown, true);
  globalThis.addEventListener('pointermove', onBpmnPointerMove, true);
  globalThis.addEventListener('pointerup', onBpmnPointerUp, true);
  globalThis.addEventListener('pointercancel', onBpmnPointerUp, true);
}

function onBpmnWheel(event) {
  if (!state.bpmnViewer || !state.currentBpmnXml) return;
  event.preventDefault();

  const canvas = state.bpmnViewer.get('canvas');
  const canvasEl = document.getElementById('bpmn-canvas');
  if (!canvas || !canvasEl) return;

  if (event.ctrlKey || event.metaKey) {
    const rect = canvasEl.getBoundingClientRect();
    const pivot = { x: event.clientX - rect.left, y: event.clientY - rect.top };
    const direction = event.deltaY < 0 ? 1.08 : 0.92;
    const nextZoom = clamp(canvas.zoom() * direction, 0.05, 8);
    canvas.zoom(nextZoom, pivot);
  } else {
    canvas.scroll({ dx: -event.deltaX, dy: -event.deltaY });
  }
}

function onBpmnPointerDown(event) {
  if (!state.bpmnViewer || !state.currentBpmnXml || event.button !== 0) return;
  const canvasEl = document.getElementById('bpmn-canvas');
  if (!canvasEl?.contains(event.target)) return;

  state.bpmnPointerId = event.pointerId;
  state.bpmnPointerLastX = event.clientX;
  state.bpmnPointerLastY = event.clientY;
  canvasEl.style.cursor = 'grabbing';
  try { canvasEl.setPointerCapture(event.pointerId); } catch (error_) { console.debug('expected', error_); }
  event.preventDefault();
}

function onBpmnPointerMove(event) {
  if (!state.bpmnViewer || !state.currentBpmnXml || state.bpmnPointerId !== event.pointerId) return;
  const canvas = state.bpmnViewer.get('canvas');
  if (!canvas) return;

  const dx = event.clientX - state.bpmnPointerLastX;
  const dy = event.clientY - state.bpmnPointerLastY;
  state.bpmnPointerLastX = event.clientX;
  state.bpmnPointerLastY = event.clientY;
  canvas.scroll({ dx, dy });
  event.preventDefault();
}

function onBpmnPointerUp(event) {
  if (state.bpmnPointerId === null) return;
  if (event && state.bpmnPointerId !== event.pointerId) return;
  state.bpmnPointerId = null;
  const canvasEl = document.getElementById('bpmn-canvas');
  if (canvasEl) canvasEl.style.cursor = 'grab';
}

export function resetBpmnView() {
  state.currentBpmnXml = null;
  onBpmnPointerUp();
  const statusEl = document.getElementById('bpmn-status');
  if (statusEl) statusEl.textContent = 'Upload BPMN XML to view the flow';
  hide('bpmn-card');
  const canvasEl = document.getElementById('bpmn-canvas');
  if (canvasEl && state.bpmnViewer) {
    try { state.bpmnViewer.clear(); } catch (error_) { console.debug('expected', error_); }
  }
}

export function fitBpmnDiagram() {
  if (!state.bpmnViewer || !state.currentBpmnXml) return;
  try {
    const canvas = state.bpmnViewer.get('canvas');
    const canvasEl = document.getElementById('bpmn-canvas');
    if (!canvas || !canvasEl) return;

    canvas.resized();
    const activeLayer =
      typeof canvas.getActiveLayer === 'function' ? canvas.getActiveLayer() : null;

    if (typeof activeLayer?.getBBox === 'function') {
      const bbox = activeLayer.getBBox();
      if (bbox && bbox.width > 0 && bbox.height > 0) {
        const pad = 48;
        const scaleX = (canvasEl.clientWidth - pad * 2) / bbox.width;
        const scaleY = (canvasEl.clientHeight - pad * 2) / bbox.height;
        const scale = Math.min(scaleX, scaleY);

        if (Number.isFinite(scale) && scale > 0) {
          const viewWidth = canvasEl.clientWidth / scale;
          const viewHeight = canvasEl.clientHeight / scale;
          const x = bbox.x - (viewWidth - bbox.width) / 2;
          const y = bbox.y - (viewHeight - bbox.height) / 2;
          canvas.viewbox({ x, y, width: viewWidth, height: viewHeight });
          return;
        }
      }
    }

    canvas.zoom('fit-viewport');
  } catch (error_) { console.debug('expected', error_); }
}

export async function renderBpmn(xmlString) {
  if (!xmlString?.trim()) {
    resetBpmnView();
    return;
  }

  state.currentBpmnXml = xmlString;
  const statusEl = document.getElementById('bpmn-status');

  try {
    const viewer = ensureBpmnViewer();
    await viewer.importXML(xmlString);
    if (statusEl) statusEl.textContent = 'Showing uploaded BPMN flow · Ctrl+scroll to zoom, scroll or drag to pan';
    show('bpmn-card');
    requestAnimationFrame(() => fitBpmnDiagram());
    setTimeout(() => fitBpmnDiagram(), 120);
  } catch (err) {
    if (state.bpmnViewer) {
      try { state.bpmnViewer.clear(); } catch (error_) { console.debug('expected', error_); }
    }
    if (statusEl) statusEl.textContent = `Could not render BPMN XML: ${err.message}`;
    show('bpmn-card');
    toast('❌ BPMN render failed: ' + err.message, 5000);
  }
}

export function initBpmnViewerHandlers() {
  setupBpmnResizeHandling();
  setupBpmnInteractions();
  globalThis.addEventListener('resize', () => {
    if (!state.currentBpmnXml) return;
    clearTimeout(state.bpmnFitTimer);
    state.bpmnFitTimer = setTimeout(() => fitBpmnDiagram(), 100);
  });
}
