import { describe, it, expect, beforeEach } from 'vitest';
import { renderTokenUsagePanel } from '../simulation.js';
import { state } from '../state.js';

const BASE_DOM = '<div id="results-card-content"><div id="results-body"></div></div>';

describe('token usage panel', () => {
  beforeEach(() => {
    document.body.innerHTML = BASE_DOM;
    state.tokenUsage = { analysis: null, params: null, simulator: null };
  });

  it('renders all four phase rows with formatted counts when every phase ran', () => {
    state.tokenUsage = {
      analysis: { inputTokens: 1200, outputTokens: 800 },
      params: { inputTokens: 3400, outputTokens: 2100 },
      simulator: {
        inputTokens: 50000,
        outputTokens: 12000,
        inputMedianPerRun: 500,
        outputMedianPerRun: 120,
      },
    };
    renderTokenUsagePanel();
    const panel = document.getElementById('token-usage-panel');
    expect(panel).not.toBeNull();

    const rows = panel.querySelectorAll('tbody tr');
    expect(rows.length).toBe(4);
    // Thousands separators applied.
    expect(panel.textContent).toContain('1,200');
    expect(panel.textContent).toContain('50,000');
    // Per-run median row present.
    expect(panel.textContent).toContain('median per run');
    expect(panel.textContent).toContain('500');
  });

  it('shows an em dash for phases that did not run', () => {
    state.tokenUsage = {
      analysis: { inputTokens: 10, outputTokens: 5 },
      params: null,
      simulator: null,
    };
    renderTokenUsagePanel();
    const panel = document.getElementById('token-usage-panel');
    const paramRow = [...panel.querySelectorAll('tbody tr')]
      .find(tr => tr.textContent.includes('Parameter generation'));
    expect(paramRow.textContent).toContain('—');
  });

  it('is idempotent — a second call replaces the prior panel', () => {
    state.tokenUsage.analysis = { inputTokens: 1, outputTokens: 1 };
    renderTokenUsagePanel();
    renderTokenUsagePanel();
    expect(document.querySelectorAll('#token-usage-panel').length).toBe(1);
  });

  it('treats a missing tokenUsage object defensively (renders em dashes, no throw)', () => {
    delete state.tokenUsage;
    expect(() => renderTokenUsagePanel()).not.toThrow();
    const panel = document.getElementById('token-usage-panel');
    expect(panel.querySelectorAll('tbody tr').length).toBe(4);
    // Restore for later tests.
    state.tokenUsage = { analysis: null, params: null, simulator: null };
  });
});
