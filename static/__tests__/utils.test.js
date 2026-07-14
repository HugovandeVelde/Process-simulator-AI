import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { slugify, clamp, esc, fuzzyMatch, flashInput, show, hide, toast, md2html, cardIdFor, flashCard } from '../utils.js';

// ─── slugify ─────────────────────────────────────────
describe('slugify', () => {
  it('lowercases and replaces non-alnum with underscores', () => {
    expect(slugify('Order Pizza')).toBe('order_pizza');
  });
  it('strips leading/trailing underscores', () => {
    expect(slugify('--Hello World--')).toBe('hello_world');
  });
  it('handles empty string', () => {
    expect(slugify('')).toBe('');
  });
  it('collapses consecutive non-alnum chars', () => {
    expect(slugify('a & b --- c')).toBe('a_b_c');
  });
});

// ─── clamp ───────────────────────────────────────────
describe('clamp', () => {
  it('returns value when within range', () => {
    expect(clamp(5, 0, 10)).toBe(5);
  });
  it('clamps to min', () => {
    expect(clamp(-3, 0, 10)).toBe(0);
  });
  it('clamps to max', () => {
    expect(clamp(15, 0, 10)).toBe(10);
  });
  it('works when min equals max', () => {
    expect(clamp(5, 3, 3)).toBe(3);
  });
});

// ─── esc ─────────────────────────────────────────────
describe('esc', () => {
  it('escapes HTML special characters', () => {
    expect(esc('<b>"hello"</b> & done')).toBe(
      '&lt;b&gt;&quot;hello&quot;&lt;/b&gt; &amp; done',
    );
  });
  it('handles non-string input', () => {
    expect(esc(42)).toBe('42');
  });
  it('handles empty string', () => {
    expect(esc('')).toBe('');
  });
});

// ─── fuzzyMatch ──────────────────────────────────────
describe('fuzzyMatch', () => {
  it('matches exact same string', () => {
    expect(fuzzyMatch('hello', 'hello')).toBe(true);
  });
  it('matches case-insensitively', () => {
    expect(fuzzyMatch('Hello', 'hello')).toBe(true);
  });
  it('matches when one contains the other', () => {
    expect(fuzzyMatch('Order Pizza', 'pizza')).toBe(true);
  });
  it('returns false for unrelated strings', () => {
    expect(fuzzyMatch('hello', 'world')).toBe(false);
  });
  it('ignores non-alphanumeric characters', () => {
    expect(fuzzyMatch('order-pizza', 'orderpizza')).toBe(true);
  });
});

// ─── flashInput ──────────────────────────────────────
describe('flashInput', () => {
  it('adds and removes flash class', () => {
    vi.useFakeTimers();
    const el = document.createElement('input');
    flashInput(el);
    expect(el.classList.contains('flash')).toBe(true);
    vi.advanceTimersByTime(800);
    expect(el.classList.contains('flash')).toBe(false);
    vi.useRealTimers();
  });
});

// ─── show / hide ─────────────────────────────────────
describe('show / hide', () => {
  beforeEach(() => {
    const el = document.createElement('div');
    el.id = 'test-el';
    el.classList.add('hidden');
    document.body.appendChild(el);
  });

  it('show removes hidden class', () => {
    show('test-el');
    expect(document.getElementById('test-el').classList.contains('hidden')).toBe(false);
  });

  it('hide adds hidden class', () => {
    show('test-el'); // remove first
    hide('test-el');
    expect(document.getElementById('test-el').classList.contains('hidden')).toBe(true);
  });

  it('show does nothing for non-existent id', () => {
    expect(() => show('nope')).not.toThrow();
  });
});

// ─── toast ───────────────────────────────────────────
describe('toast', () => {
  it('shows message and hides after duration', () => {
    vi.useFakeTimers();
    toast('Hello', 1000);
    const el = document.getElementById('toast');
    expect(el.textContent).toBe('Hello');
    expect(el.classList.contains('hidden')).toBe(false);
    vi.advanceTimersByTime(1000);
    expect(el.classList.contains('hidden')).toBe(true);
    vi.useRealTimers();
  });

  it('resets timer on rapid calls', () => {
    vi.useFakeTimers();
    toast('First', 1000);
    toast('Second', 1000);
    const el = document.getElementById('toast');
    expect(el.textContent).toBe('Second');
    vi.advanceTimersByTime(1000);
    expect(el.classList.contains('hidden')).toBe(true);
    vi.useRealTimers();
  });
});

// ─── md2html ─────────────────────────────────────────
describe('md2html', () => {
  it('converts headings', () => {
    expect(md2html('# Title')).toContain('<h1>Title</h1>');
    expect(md2html('## Sub')).toContain('<h2>Sub</h2>');
    expect(md2html('### H3')).toContain('<h3>H3</h3>');
    expect(md2html('#### H4')).toContain('<h4>H4</h4>');
  });

  it('converts bold and italic inline', () => {
    const result = md2html('**bold** and *italic*');
    expect(result).toContain('<strong>bold</strong>');
    expect(result).toContain('<em>italic</em>');
  });

  it('converts inline code', () => {
    expect(md2html('use `code` here')).toContain('<code>code</code>');
  });

  it('converts tables', () => {
    const md = '| A | B |\n|---|---|\n| 1 | 2 |';
    const html = md2html(md);
    expect(html).toContain('<table>');
    expect(html).toContain('<td>A</td>');
    expect(html).toContain('<td>1</td>');
    expect(html).toContain('</table>');
  });

  it('converts list items', () => {
    const html = md2html('- item1\n- item2');
    expect(html).toContain('<ul>');
    expect(html).toContain('<li>item1</li>');
    expect(html).toContain('<li>item2</li>');
    expect(html).toContain('</ul>');
  });

  it('converts horizontal rules', () => {
    expect(md2html('---')).toContain('<hr>');
  });

  it('converts empty lines to br', () => {
    expect(md2html('')).toContain('<br>');
  });

  it('wraps plain text in p tags', () => {
    expect(md2html('plain text')).toContain('<p>plain text</p>');
  });

  it('escapes HTML in content', () => {
    expect(md2html('<script>alert(1)</script>')).not.toContain('<script>');
  });

  it('handles * list marker same as -', () => {
    const html = md2html('* item');
    expect(html).toContain('<li>item</li>');
  });
});

// ─── cardIdFor ───────────────────────────────────────
describe('cardIdFor', () => {
  it('produces task IDs from a slug', () => {
    expect(cardIdFor('task', 'submit-form')).toBe('task:submit-form');
  });
  it('produces gateway IDs from a gateway_id', () => {
    expect(cardIdFor('gateway', 'Gateway_0xy3z')).toBe('gateway:Gateway_0xy3z');
  });
});

// ─── flashCard ───────────────────────────────────────
describe('flashCard', () => {
  afterEach(() => { document.body.innerHTML = ''; });

  it('adds the flash-card class then removes after ~800ms', async () => {
    vi.useFakeTimers();
    const el = document.createElement('div');
    document.body.appendChild(el);
    flashCard(el);
    expect(el.classList.contains('flash-card')).toBe(true);
    vi.advanceTimersByTime(800);
    expect(el.classList.contains('flash-card')).toBe(false);
    vi.useRealTimers();
  });
  it('safely no-ops on null', () => {
    expect(() => flashCard(null)).not.toThrow();
  });
  it('restarts the animation when called twice in succession', () => {
    vi.useFakeTimers();
    const el = document.createElement('div');
    document.body.appendChild(el);
    flashCard(el);
    vi.advanceTimersByTime(400);
    flashCard(el);
    expect(el.classList.contains('flash-card')).toBe(true);
    vi.advanceTimersByTime(400);
    expect(el.classList.contains('flash-card')).toBe(true);
    vi.advanceTimersByTime(400);
    expect(el.classList.contains('flash-card')).toBe(false);
    vi.useRealTimers();
  });
});
