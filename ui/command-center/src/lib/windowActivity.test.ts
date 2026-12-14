/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from 'vitest';
import { readWindowActive, subscribeWindowActivity } from './windowActivity';

const setVisibility = (v: 'visible' | 'hidden') => {
  Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => v });
  document.dispatchEvent(new Event('visibilitychange'));
};
afterEach(() => { setVisibility('visible'); delete document.documentElement.dataset.inactive; });

describe('windowActivity', () => {
  it('is active when visible and key', () => {
    expect(readWindowActive()).toBe(true);
  });
  it('a hidden document is inactive, and subscribers hear it once per change', () => {
    const l = vi.fn();
    const off = subscribeWindowActivity(l);
    setVisibility('hidden');
    setVisibility('hidden');
    expect(l).toHaveBeenCalledTimes(1);
    expect(l).toHaveBeenLastCalledWith(false);
    setVisibility('visible');
    expect(l).toHaveBeenLastCalledWith(true);
    off();
  });
  it('follows the window-focus attribute', async () => {
    const l = vi.fn();
    const off = subscribeWindowActivity(l);
    document.documentElement.dataset.inactive = 'true';
    await Promise.resolve();
    expect(readWindowActive()).toBe(false);
    expect(l).toHaveBeenLastCalledWith(false);
    off();
  });
  it('stops observing with the last subscriber (nothing runs while no one listens)', () => {
    const l = vi.fn();
    subscribeWindowActivity(l)();
    setVisibility('hidden');
    expect(l).not.toHaveBeenCalled();
  });
});
