import { state } from './state.js?v=token-usage-1';
import { toast } from './utils.js?v=token-usage-1';

function els() {
  return {
    select: document.getElementById('model-picker-select'),
    status: document.getElementById('model-picker-status'),
  };
}

function setCurrentModel(model) {
  state.currentModel = model || null;
}

function parseJsonMaybe(raw) {
  if (!raw) return null;
  try {
    return JSON.parse(raw);
  } catch {
    return null;
  }
}

function modelOptions() {
  const current = state.currentModel;
  const installed = state.availableModels || [];
  if (!current || installed.includes(current)) return installed;
  return [current, ...installed];
}

function renderPicker() {
  const { select, status } = els();
  if (!select) return;

  select.disabled = state.modelPickerLoading;
  select.innerHTML = '';

  if (state.modelPickerLoading) {
    const opt = document.createElement('option');
    opt.textContent = 'Loading models…';
    opt.disabled = true;
    opt.selected = true;
    select.appendChild(opt);
    if (status) status.classList.add('hidden');
    return;
  }

  if (status) {
    if (state.modelPickerError) {
      status.textContent = state.modelPickerError;
      status.classList.remove('hidden');
    } else {
      status.textContent = '';
      status.classList.add('hidden');
    }
  }

  const options = modelOptions();
  if (options.length === 0) {
    const opt = document.createElement('option');
    opt.textContent = 'No Ollama models found';
    opt.disabled = true;
    opt.selected = true;
    select.appendChild(opt);
    return;
  }

  for (const model of options) {
    const isInstalled = state.availableModels.includes(model);
    const opt = document.createElement('option');
    opt.value = model;
    opt.textContent = isInstalled ? model : `${model} (unavailable)`;
    opt.disabled = !isInstalled;
    opt.selected = model === state.currentModel;
    select.appendChild(opt);
  }
}

async function loadCurrentModel() {
  try {
    const resp = await fetch('/api/config');
    if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
    const payload = await resp.json();
    setCurrentModel(payload?.model || null);
    state.currentEmbeddingModel = payload?.embedding_model || null;
  } catch (error) {
    console.warn('Failed to load model name:', error);
    setCurrentModel(null);
  } finally {
    renderPicker();
  }
}

export async function refreshModelList() {
  state.modelPickerLoading = true;
  state.modelPickerError = '';
  renderPicker();

  try {
    const resp = await fetch('/api/ollama/models');
    const raw = await resp.text();
    const payload = parseJsonMaybe(raw);
    if (!resp.ok) {
      throw new Error(payload?.error || payload?.message || raw || `HTTP ${resp.status}`);
    }
    state.availableModels = Array.isArray(payload?.inference_models) ? payload.inference_models : [];
    state.availableEmbeddingModels = Array.isArray(payload?.embedding_models) ? payload.embedding_models : [];
    setCurrentModel(payload?.current_model || state.currentModel);
    state.currentEmbeddingModel = payload?.current_embedding_model ?? state.currentEmbeddingModel;
    state.modelPickerError = '';
  } catch (error) {
    console.warn('Failed to load Ollama models:', error);
    state.modelPickerError = error.message || 'Failed to load installed models.';
  } finally {
    state.modelPickerLoading = false;
    renderPicker();
  }
}

export async function applyModelSelection(model) {
  if (!model || model === state.currentModel) return;

  state.modelPickerLoading = true;
  state.modelPickerError = '';
  renderPicker();

  try {
    const resp = await fetch('/api/config/model', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ model }),
    });
    const raw = await resp.text();
    const payload = parseJsonMaybe(raw);
    if (!resp.ok) {
      throw new Error(payload?.error || payload?.message || raw || `HTTP ${resp.status}`);
    }
    setCurrentModel(payload?.model || model);
    toast(`Using model ${state.currentModel}`);
  } catch (error) {
    console.warn('Failed to update model:', error);
    state.modelPickerError = error.message || 'Failed to update the active model.';
  } finally {
    state.modelPickerLoading = false;
    renderPicker();
  }
}

async function onSelectChange(event) {
  await applyModelSelection(event.target.value);
}

export function initModelPicker() {
  const { select } = els();
  if (!select) return;

  select.addEventListener('change', onSelectChange);
  renderPicker();
  void loadCurrentModel();
  void refreshModelList();
}
