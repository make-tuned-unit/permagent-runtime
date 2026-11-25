/** @vitest-environment jsdom */
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

import { StrictMode } from 'react';
import { drawTransition, sparkPaths, sparkPoints, useDrawIn } from './sparkline';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let container: HTMLDivElement;
let root: Root;
beforeEach(() => {
  vi.useFakeTimers();
  container = document.createElement('div'); document.body.appendChild(container); root = createRoot(container);
});
afterEach(() => { act(() => root.unmount()); container.remove(); vi.useRealTimers(); });

it('plots nothing under two values and stays inside the box otherwise', () => {
  expect(sparkPoints([], 240, 64)).toEqual([]);
  expect(sparkPoints([3], 240, 64)).toEqual([]);
  const p = sparkPoints([1, 5, 3], 240, 64, 3);
  expect(p[0].x).toBe(3);
  expect(p[2].x).toBe(237);
  for (const q of p) { expect(q.y).toBeGreaterThanOrEqual(3); expect(q.y).toBeLessThanOrEqual(61); }
  expect(sparkPoints([2, 2, 2], 240, 64).every(q => Number.isFinite(q.y))).toBe(true);
  expect(sparkPaths([1], 10, 10)).toBeNull();
  const paths = sparkPaths([1, 2], 10, 10, 1)!;
  expect(paths.area.startsWith('1,9 ')).toBe(true);
  expect(paths.area.endsWith(' 9,9')).toBe(true);
});

function Probe({ id }: { id: string }) {
  const on = useDrawIn(id, true);
  return <i data-on={String(on)} />;
}
const on = () => container.querySelector('i')!.getAttribute('data-on');

it('draws in on the frame after first mount, and instantly for an id that already played', () => {
  vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => setTimeout(() => cb(0), 0));
  vi.stubGlobal('cancelAnimationFrame', (h: number) => clearTimeout(h));
  act(() => { root.render(<Probe id="spark-test-a" />); });
  expect(on()).toBe('false');
  act(() => { vi.advanceTimersByTime(20); });
  expect(on()).toBe('true');
  // A second mount of the same id (a tab switch or a refetch) never replays.
  act(() => { root.unmount(); });
  root = createRoot(container);
  act(() => { root.render(<Probe id="spark-test-a" />); });
  expect(on()).toBe('true');
  vi.unstubAllGlobals();
});

it('still draws when the first frame is cancelled and the effect re-runs (StrictMode)', () => {
  vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => setTimeout(() => cb(0), 0));
  vi.stubGlobal('cancelAnimationFrame', (h: number) => clearTimeout(h));
  act(() => { root.render(<StrictMode><Probe id="spark-test-strict" /></StrictMode>); });
  expect(on()).toBe('false');
  act(() => { vi.advanceTimersByTime(20); });
  expect(on()).toBe('true');
  vi.unstubAllGlobals();
});

it('has no transition under Reduce Motion', () => {
  expect(drawTransition(true)).toBeUndefined();
  expect(drawTransition(false)).toContain('stroke-dashoffset');
});
