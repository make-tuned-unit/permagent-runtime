/**
 * @vitest-environment jsdom
 *
 * X3: <html data-inactive> follows window focus, blur and visibility.
 */
import { afterEach, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

// The Tauri window API, for the native branch (R2-M1). Only reached when
// window.__TAURI_INTERNALS__ exists, which only the native-branch test sets.
const native = vi.hoisted(() => ({
  focusCb: null as ((e: { payload: boolean }) => void) | null,
  focused: true,
  unlisten: vi.fn(),
}));
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({
    onFocusChanged: (cb: (e: { payload: boolean }) => void) => { native.focusCb = cb; return Promise.resolve(native.unlisten); },
    isFocused: () => Promise.resolve(native.focused),
  }),
}));

import { initWindowFocusBridge } from './windowFocus';

const attr = () => document.documentElement.dataset.inactive;
let stop: (() => void) | null = null;
afterEach(() => { stop?.(); stop = null; vi.restoreAllMocks(); });

it('marks the window inactive on blur and active again on focus', () => {
  const hasFocus = vi.spyOn(document, 'hasFocus').mockReturnValue(true);
  stop = initWindowFocusBridge();
  expect(attr()).toBe('false');
  // A real window blur: the document no longer has focus anywhere in it.
  hasFocus.mockReturnValue(false);
  window.dispatchEvent(new Event('blur'));
  expect(attr()).toBe('true');
  window.dispatchEvent(new Event('focus'));
  expect(attr()).toBe('false');
});

it('treats a hidden document as inactive', () => {
  vi.spyOn(document, 'hasFocus').mockReturnValue(true);
  const vis = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('hidden');
  stop = initWindowFocusBridge();
  expect(attr()).toBe('true');
  vis.mockReturnValue('visible');
  document.dispatchEvent(new Event('visibilitychange'));
  expect(attr()).toBe('false');
});

it('is idempotent, and its cleanup removes every listener', () => {
  vi.spyOn(document, 'hasFocus').mockReturnValue(true);
  const add = vi.spyOn(window, 'addEventListener');
  const remove = vi.spyOn(window, 'removeEventListener');
  const docRemove = vi.spyOn(document, 'removeEventListener');
  stop = initWindowFocusBridge();
  expect(initWindowFocusBridge()).toBe(stop);
  expect(add.mock.calls.filter(([t]) => t === 'focus' || t === 'blur')).toHaveLength(2);
  stop();
  stop = null;
  expect(remove.mock.calls.map(([t]) => t).sort()).toEqual(['blur', 'focus']);
  expect(docRemove.mock.calls.map(([t]) => t)).toContain('visibilitychange');
  // After cleanup a blur no longer reaches the attribute.
  document.documentElement.dataset.inactive = 'false';
  window.dispatchEvent(new Event('blur'));
  expect(attr()).toBe('false');
});

it('is started with the window in App and ChatApp', () => {
  for (const f of ['App.tsx', 'ChatApp.tsx']) {
    expect(readFileSync(resolve(process.cwd(), 'src', f), 'utf8')).toMatch(/initWindowFocusBridge\(\)/);
  }
});

it('stays active when the blur only moved focus into an iframe (R2-M1)', () => {
  const hasFocus = vi.spyOn(document, 'hasFocus').mockReturnValue(true);
  stop = initWindowFocusBridge();
  // Focus went into a nested browsing context: the document still has focus.
  window.dispatchEvent(new Event('blur'));
  expect(attr()).toBe('false');
  // ...or the frame is the active element even where hasFocus() says no.
  hasFocus.mockReturnValue(false);
  const frame = document.createElement('iframe');
  document.body.appendChild(frame);
  vi.spyOn(document, 'activeElement', 'get').mockReturnValue(frame);
  window.dispatchEvent(new Event('blur'));
  expect(attr()).toBe('false');
  frame.remove();
});

it('under Tauri: seeds from isFocused(), follows the native signal, ignores DOM blur (R2-M1)', async () => {
  vi.spyOn(document, 'hasFocus').mockReturnValue(true);
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
  native.focusCb = null;
  native.focused = false; // the window started unfocused
  try {
    stop = initWindowFocusBridge();
    expect(attr()).toBe('false'); // DOM said focused, before the native answer
    await vi.waitFor(() => expect(native.focusCb).toBeTypeOf('function'));
    await vi.waitFor(() => expect(attr()).toBe('true')); // seeded from isFocused()
    native.focusCb!({ payload: true });
    expect(attr()).toBe('false');
    // Focus moving into the in-app browser's child webview blurs the DOM
    // while the window is still key: ignored.
    window.dispatchEvent(new Event('blur'));
    expect(attr()).toBe('false');
    native.focusCb!({ payload: false });
    expect(attr()).toBe('true');
    stop();
    stop = null;
    expect(native.unlisten).toHaveBeenCalled();
  } finally {
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
  }
});
