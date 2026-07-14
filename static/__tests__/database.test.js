import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import {
  formatDate,
  pluralize,
  relativeTime,
  spanDays,
  attachRowToggle,
} from '../database.js';

// ─── formatDate ──────────────────────────────────────
describe('formatDate', () => {
  it('returns em-dash for empty/null/undefined', () => {
    expect(formatDate('')).toBe('–');
    expect(formatDate(null)).toBe('–');
    expect(formatDate(undefined)).toBe('–');
  });
  it('returns the input unchanged when it cannot be parsed as a date', () => {
    expect(formatDate('not-a-date')).toBe('not-a-date');
  });
  it('returns a non-empty formatted string for a valid iso timestamp', () => {
    const out = formatDate('2026-01-15T12:34:56Z');
    // Locale-sensitive, so assert structure rather than exact content: the
    // formatter should at minimum include the year.
    expect(typeof out).toBe('string');
    expect(out).toContain('2026');
  });
});

// ─── pluralize ───────────────────────────────────────
describe('pluralize', () => {
  it('uses the singular form only for exactly 1', () => {
    expect(pluralize(1, 'day')).toBe('1 day');
  });
  it('pluralizes 0 with the plural suffix', () => {
    expect(pluralize(0, 'day')).toBe('0 days');
  });
  it('pluralizes counts greater than 1', () => {
    expect(pluralize(2, 'day')).toBe('2 days');
    expect(pluralize(42, 'hour')).toBe('42 hours');
  });
});

// ─── relativeTime ────────────────────────────────────
describe('relativeTime', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-04-22T12:00:00Z'));
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it('returns empty string for falsy or unparseable input', () => {
    expect(relativeTime('')).toBe('');
    expect(relativeTime(null)).toBe('');
    expect(relativeTime('garbage')).toBe('');
  });
  it('returns "just now" for deltas under a minute', () => {
    expect(relativeTime('2026-04-22T11:59:30Z')).toBe('just now');
  });
  it('returns N minute(s) ago for minute-scale past deltas', () => {
    expect(relativeTime('2026-04-22T11:55:00Z')).toBe('5 minutes ago');
    expect(relativeTime('2026-04-22T11:59:00Z')).toBe('1 minute ago');
  });
  it('returns N hour(s)/day(s) ago for larger past deltas', () => {
    expect(relativeTime('2026-04-22T09:00:00Z')).toBe('3 hours ago');
    expect(relativeTime('2026-04-19T12:00:00Z')).toBe('3 days ago');
  });
  it('prefixes future deltas with "in " instead of suffixing "ago"', () => {
    expect(relativeTime('2026-04-22T12:10:00Z')).toBe('in 10 minutes');
    expect(relativeTime('2026-04-23T12:00:00Z')).toBe('in 1 day');
  });
});

// ─── spanDays ────────────────────────────────────────
describe('spanDays', () => {
  it('returns em-dash when either endpoint is missing or unparseable', () => {
    expect(spanDays('', '2026-01-02T00:00:00Z')).toBe('–');
    expect(spanDays('2026-01-01T00:00:00Z', '')).toBe('–');
    expect(spanDays('garbage', '2026-01-02T00:00:00Z')).toBe('–');
  });
  it('returns at least "1 day" even for sub-day ranges', () => {
    expect(spanDays('2026-01-01T00:00:00Z', '2026-01-01T06:00:00Z')).toBe('1 day');
  });
  it('returns a correctly pluralized day count', () => {
    expect(spanDays('2026-01-01T00:00:00Z', '2026-01-04T00:00:00Z')).toBe('3 days');
  });
});

// ─── attachRowToggle ─────────────────────────────────
describe('attachRowToggle', () => {
  let row;
  beforeEach(() => {
    row = document.createElement('tr');
  });

  it('initialises aria-expanded="false" and sets tabindex=0', () => {
    attachRowToggle(row);
    expect(row.getAttribute('aria-expanded')).toBe('false');
    expect(row.tabIndex).toBe(0);
  });
  it('flips is-open + aria-expanded on click', () => {
    attachRowToggle(row);
    row.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    expect(row.classList.contains('is-open')).toBe(true);
    expect(row.getAttribute('aria-expanded')).toBe('true');
    row.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    expect(row.classList.contains('is-open')).toBe(false);
    expect(row.getAttribute('aria-expanded')).toBe('false');
  });
  it('toggles on Enter and Space keys', () => {
    attachRowToggle(row);
    row.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter' }));
    expect(row.getAttribute('aria-expanded')).toBe('true');
    row.dispatchEvent(new KeyboardEvent('keydown', { key: ' ' }));
    expect(row.getAttribute('aria-expanded')).toBe('false');
  });
  it('does not toggle on unrelated keys', () => {
    attachRowToggle(row);
    row.dispatchEvent(new KeyboardEvent('keydown', { key: 'a' }));
    row.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab' }));
    expect(row.getAttribute('aria-expanded')).toBe('false');
    expect(row.classList.contains('is-open')).toBe(false);
  });
  it('preserves a caller-provided tabindex', () => {
    row.setAttribute('tabindex', '-1');
    attachRowToggle(row);
    expect(row.getAttribute('tabindex')).toBe('-1');
  });
});
