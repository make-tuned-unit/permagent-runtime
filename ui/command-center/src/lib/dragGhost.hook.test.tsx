/**
 * @vitest-environment jsdom
 *
 * useGhostSettle: the glide runs on the release spring, lands, and a new press
 * (cancel) stops it and removes the lingering ghost.
 */
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

import { useGhostSettle, type Point } from './dragGhost';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let root: Root; let host: HTMLDivElement;
let api: ReturnType<typeof useGhostSettle>;
let frames: Array<(t: number) => void>; let now: number;

function Probe() { api = useGhostSettle(); return null; }
beforeEach(() => {
  frames = []; now = 0;
  vi.stubGlobal('requestAnimationFrame', (cb: (t: number) => void) => { frames.push(cb); return frames.length; });
  vi.stubGlobal('cancelAnimationFrame', () => { frames = []; });
  host = document.createElement('div'); root = createRoot(host);
  act(() => root.render(<Probe />));
});
afterEach(() => { act(() => root.unmount()); vi.unstubAllGlobals(); });
const frame = () => act(() => { const cbs = frames; frames = []; now += 16; cbs.forEach(cb => cb(now)); });
const from: Point = { x: 0, y: 0 }; const to: Point = { x: 100, y: 50 };

it('glides to the target then clears', () => {
  act(() => api.start(from, to, { x: 0, y: 0 }));
  expect(api.position).toEqual(from);
  frame(); frame();
  expect(api.position!.x).toBeGreaterThan(0);
  for (let i = 0; i < 300 && api.position; i += 1) frame();
  expect(api.position).toBeNull();
});

it('cancel (a new press) stops the glide and removes the ghost at once', () => {
  act(() => api.start(from, to, { x: 0, y: 0 }));
  frame();
  act(() => api.cancel());
  expect(api.position).toBeNull();
  frame(); frame();
  expect(api.position).toBeNull();
});
