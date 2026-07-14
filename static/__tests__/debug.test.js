import { describe, it, expect, vi, beforeEach } from 'vitest';

// debug.js has module-level state, so we re-import fresh each test suite
let debugMod;

beforeEach(async () => {
  vi.resetModules();
  // Clear localStorage
  localStorage.clear();
  // Clear URL search params
  Object.defineProperty(globalThis, 'location', {
    value: { search: '' },
    writable: true,
    configurable: true,
  });
  debugMod = await import('../debug.js');
});

describe('parseFlag via initDebugFromUrl', () => {
  it('returns false by default (no stored, no query)', () => {
    expect(debugMod.initDebugFromUrl()).toBe(false);
  });

  it('reads "1" from localStorage as true', async () => {
    localStorage.setItem('ps_debug', '1');
    vi.resetModules();
    debugMod = await import('../debug.js');
    expect(debugMod.initDebugFromUrl()).toBe(true);
  });

  it('reads "true" from localStorage as true', async () => {
    localStorage.setItem('ps_debug', 'true');
    vi.resetModules();
    debugMod = await import('../debug.js');
    expect(debugMod.initDebugFromUrl()).toBe(true);
  });

  it('reads "0" from localStorage as false', async () => {
    localStorage.setItem('ps_debug', '0');
    vi.resetModules();
    debugMod = await import('../debug.js');
    expect(debugMod.initDebugFromUrl()).toBe(false);
  });

  it('reads debug=1 from query string', async () => {
    globalThis.location = { search: '?debug=1' };
    vi.resetModules();
    debugMod = await import('../debug.js');
    expect(debugMod.initDebugFromUrl()).toBe(true);
    // should also persist
    expect(localStorage.getItem('ps_debug')).toBe('1');
  });

  it('query param overrides stored value', async () => {
    localStorage.setItem('ps_debug', '1');
    globalThis.location = { search: '?debug=0' };
    vi.resetModules();
    debugMod = await import('../debug.js');
    expect(debugMod.initDebugFromUrl()).toBe(false);
  });

  it('initDebugFromUrl is idempotent', () => {
    const first = debugMod.initDebugFromUrl();
    const second = debugMod.initDebugFromUrl();
    expect(first).toBe(second);
  });
});

describe('setDebugEnabled', () => {
  it('enables debug and persists', () => {
    debugMod.setDebugEnabled(true);
    expect(debugMod.isDebugEnabled()).toBe(true);
    expect(localStorage.getItem('ps_debug')).toBe('1');
  });

  it('disables debug and persists', () => {
    debugMod.setDebugEnabled(true);
    debugMod.setDebugEnabled(false);
    expect(debugMod.isDebugEnabled()).toBe(false);
    expect(localStorage.getItem('ps_debug')).toBe('0');
  });
});

describe('isDebugEnabled', () => {
  it('auto-initializes if not yet called', () => {
    // No prior init call — should auto-init and return false
    expect(debugMod.isDebugEnabled()).toBe(false);
  });
});

describe('debugLog / debugWarn / debugError', () => {
  it('does not log when debug is disabled', () => {
    const spy = vi.spyOn(console, 'log').mockImplementation(() => {});
    debugMod.debugLog('test', 'hello');
    expect(spy).not.toHaveBeenCalled();
    spy.mockRestore();
  });

  it('logs when debug is enabled', () => {
    debugMod.setDebugEnabled(true);
    const spy = vi.spyOn(console, 'log').mockImplementation(() => {});
    debugMod.debugLog('test', 'hello');
    expect(spy).toHaveBeenCalledWith('[ps-debug:test]', 'hello');
    spy.mockRestore();
  });

  it('logs with data parameter', () => {
    debugMod.setDebugEnabled(true);
    const spy = vi.spyOn(console, 'log').mockImplementation(() => {});
    debugMod.debugLog('test', 'hello', { foo: 1 });
    expect(spy).toHaveBeenCalledWith('[ps-debug:test]', 'hello', { foo: 1 });
    spy.mockRestore();
  });

  it('debugWarn uses console.warn', () => {
    debugMod.setDebugEnabled(true);
    const spy = vi.spyOn(console, 'warn').mockImplementation(() => {});
    debugMod.debugWarn('test', 'warning');
    expect(spy).toHaveBeenCalledWith('[ps-debug:test]', 'warning');
    spy.mockRestore();
  });

  it('debugError uses console.error', () => {
    debugMod.setDebugEnabled(true);
    const spy = vi.spyOn(console, 'error').mockImplementation(() => {});
    debugMod.debugError('test', 'error');
    expect(spy).toHaveBeenCalledWith('[ps-debug:test]', 'error');
    spy.mockRestore();
  });
});
