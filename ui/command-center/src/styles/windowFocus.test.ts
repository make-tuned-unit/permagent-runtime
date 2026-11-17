/**
 * @vitest-environment jsdom
 *
 * X3: <html data-inactive> follows window focus, blur and visibility.
 */
import { afterEach, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { initWindowFocusBridge } from './windowFocus';

const attr = () => document.documentElement.dataset.inactive;
let stop: (() => void) | null = null;
afterEach(() => { stop?.(); stop = null; vi.restoreAllMocks(); });

it('marks the window inactive on blur and active again on focus', () => {
  vi.spyOn(document, 'hasFocus').mockReturnValue(true);
  stop = initWindowFocusBridge();
  expect(attr()).toBe('false');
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
