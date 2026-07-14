// ─────────────────────────────────────────────────────
// Shared test setup — jsdom environment mocks
// ─────────────────────────────────────────────────────
import { vi, beforeEach } from 'vitest';

// ── fetch ────────────────────────────────────────────
globalThis.fetch = vi.fn(() =>
  Promise.resolve({
    ok: true,
    status: 200,
    json: () => Promise.resolve({}),
    text: () => Promise.resolve(''),
    blob: () => Promise.resolve(new Blob()),
    body: null,
  }),
);

// ── navigator.clipboard ──────────────────────────────
Object.defineProperty(navigator, 'clipboard', {
  value: {
    writeText: vi.fn(() => Promise.resolve()),
    readText: vi.fn(() => Promise.resolve('')),
  },
  writable: true,
  configurable: true,
});

// ── navigator.sendBeacon ─────────────────────────────
navigator.sendBeacon = vi.fn(() => true);

// ── URL.createObjectURL / revokeObjectURL ────────────
URL.createObjectURL = vi.fn(() => 'blob:mock-url');
URL.revokeObjectURL = vi.fn();

// ── crypto.randomUUID ────────────────────────────────
if (!globalThis.crypto?.randomUUID) {
  let _counter = 0;
  globalThis.crypto = {
    ...globalThis.crypto,
    randomUUID: () => `test-uuid-${++_counter}`,
  };
}

// ── requestAnimationFrame ────────────────────────────
globalThis.requestAnimationFrame = vi.fn((cb) => {
  cb(performance.now());
  return 0;
});
globalThis.cancelAnimationFrame = vi.fn();

// ── ResizeObserver ───────────────────────────────────
globalThis.ResizeObserver = class {
  observe() { /* intentional no-op for jsdom mock */ }
  unobserve() { /* intentional no-op for jsdom mock */ }
  disconnect() { /* intentional no-op for jsdom mock */ }
};

// ── window.scrollTo (jsdom doesn't implement it) ─────
window.scrollTo = vi.fn();

// ── Toast container fixture ──────────────────────────
beforeEach(() => {
  // Ensure a toast element exists for utils.toast()
  if (!document.getElementById('toast')) {
    const toast = document.createElement('div');
    toast.id = 'toast';
    toast.classList.add('hidden');
    document.body.appendChild(toast);
  }
});
