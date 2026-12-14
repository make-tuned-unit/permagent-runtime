import { afterEach, describe, expect, it } from 'vitest';
import { isWorldSurfaceVisible, setWorldInstanceVisible } from './floatHenryState';

const mounted = new Set<symbol>();
function set(token: symbol, visible: boolean) {
  setWorldInstanceVisible(token, visible);
  if (visible) mounted.add(token); else mounted.delete(token);
}
afterEach(() => { for (const token of mounted) set(token, false); });

describe('actual visibility across mounted World panels', () => {
  it('keeps the visible World active when a hidden sibling mounts or cleans up', () => {
    const visibleWorld = Symbol('visible');
    const hiddenWorld = Symbol('hidden');
    set(visibleWorld, true);
    set(hiddenWorld, false);
    expect(isWorldSurfaceVisible()).toBe(true);
    set(hiddenWorld, false); // hidden instance cleanup cannot clear the visible one
    expect(isWorldSurfaceVisible()).toBe(true);
    set(visibleWorld, false);
    expect(isWorldSurfaceVisible()).toBe(false);
  });

  it('stays active through overlapping visible instances until the last cleanup', () => {
    const first = Symbol('first');
    const second = Symbol('second');
    set(first, true);
    set(second, true);
    set(first, false);
    expect(isWorldSurfaceVisible()).toBe(true);
    set(second, false);
    expect(isWorldSurfaceVisible()).toBe(false);
  });
});
