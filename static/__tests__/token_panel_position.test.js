import { describe, it, expect, beforeEach } from 'vitest';
import { renderTokenUsagePanel, renderAgenticDecisionsPanel } from '../simulation.js';
import { state } from '../state.js';

// Reproduces the real results page DOM: results-card-content with results-body
// (holding rendered markdown) followed by results-actions. Regression guard for
// the "panel renders at the top" bug — it must always end up the LAST child,
// i.e. below the markdown results and the agentic-decisions panel.
const REAL_DOM = `
  <div id="results-card-content">
    <div class="results-body" id="results-body">
      <details class="results-section"><summary>Simulation Runs</summary><table></table></details>
    </div>
    <div class="results-actions" id="results-actions"></div>
  </div>`;

function agenticPayload() {
  return {
    llm_decision_count: 2, llm_latency_ms_total: 100, mode_b_count: 2, mode_a_count: 0,
    model_used: 'gemma4:e4b', resolved_agentic_mode: 'think_on',
    decision_traces_truncated: false, decision_traces_dropped: 0, decision_traces: [],
    sim_input_tokens_total: 1903, sim_output_tokens_total: 402,
    sim_input_tokens_per_run_median: 140, sim_output_tokens_per_run_median: 32,
  };
}

describe('token panel position', () => {
  beforeEach(() => {
    document.body.innerHTML = REAL_DOM;
    state.tokenUsage = {
      analysis: { inputTokens: 10, outputTokens: 5 },
      params: { inputTokens: 38112, outputTokens: 13852 },
      simulator: { inputTokens: 1903, outputTokens: 402, inputMedianPerRun: 140, outputMedianPerRun: 32 },
    };
  });

  it('is the last child of #results-card-content, below the markdown body', () => {
    // Mirror the agentic-event render order (decisions panel) followed by the
    // completion render of the token panel.
    renderAgenticDecisionsPanel(agenticPayload());
    renderTokenUsagePanel();

    const content = document.getElementById('results-card-content');
    const order = [...content.children].map(c => c.id || c.className);
    expect(order).toEqual([
      'results-body',
      'results-actions',
      'agentic-decisions-panel',
      'token-usage-panel',
    ]);
    expect(content.lastElementChild.id).toBe('token-usage-panel');
  });

  it('stays last even when re-rendered (idempotent, no duplicate, still below body)', () => {
    renderTokenUsagePanel();
    renderAgenticDecisionsPanel(agenticPayload());
    renderTokenUsagePanel(); // re-render after the agentic panel appears

    const content = document.getElementById('results-card-content');
    expect(content.querySelectorAll('#token-usage-panel').length).toBe(1);
    expect(content.lastElementChild.id).toBe('token-usage-panel');
  });
});
