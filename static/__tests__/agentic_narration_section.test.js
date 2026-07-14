import { describe, it, expect, beforeEach } from 'vitest';
import { renderAgenticNarration } from '../simulation.js';

const BASE_DOM = '<div id="results-card-content"><div id="results-body"></div></div>';

describe('agentic narration section', () => {
  beforeEach(() => {
    document.body.innerHTML = BASE_DOM;
  });

  it('renders the narration text and disclaimer when payload has narration_text', () => {
    renderAgenticNarration({ narration_text: 'The contract review loop fired 3 times.' });
    const section = document.getElementById('agentic-narration-section');
    expect(section).not.toBeNull();
    expect(section.textContent).toContain('The contract review loop fired 3 times.');
    expect(section.textContent).toContain('LLM-generated narration');
  });

  it('renders nothing when narration_text is absent', () => {
    renderAgenticNarration({});
    expect(document.getElementById('agentic-narration-section')).toBeNull();
  });

  it('renders nothing when narration_text is empty string', () => {
    renderAgenticNarration({ narration_text: '' });
    expect(document.getElementById('agentic-narration-section')).toBeNull();
  });

  it('renders nothing when payload is null/undefined', () => {
    renderAgenticNarration(null);
    expect(document.getElementById('agentic-narration-section')).toBeNull();
    renderAgenticNarration(undefined);
    expect(document.getElementById('agentic-narration-section')).toBeNull();
  });

  it('appends the narration AFTER the run results (results-body), not above them', () => {
    renderAgenticNarration({ narration_text: 'summary' });
    const resultsBody = document.getElementById('results-body');
    const section = document.getElementById('agentic-narration-section');
    // results-body must come first; narration follows it in the card.
    expect(resultsBody.nextElementSibling).toBe(section);
    const children = [...document.getElementById('results-card-content').children].map(c => c.id);
    expect(children.indexOf('results-body')).toBeLessThan(children.indexOf('agentic-narration-section'));
  });

  it('replaces a prior narration section on re-render', () => {
    renderAgenticNarration({ narration_text: 'first' });
    renderAgenticNarration({ narration_text: 'second' });
    const sections = document.querySelectorAll('#agentic-narration-section');
    expect(sections.length).toBe(1);
    expect(sections[0].textContent).toContain('second');
    expect(sections[0].textContent).not.toContain('first');
  });
});
