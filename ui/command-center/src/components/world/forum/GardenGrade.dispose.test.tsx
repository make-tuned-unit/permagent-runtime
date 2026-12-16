/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
const made = vi.hoisted(() => ({ effects: [] as any[], disposed: 0 }));
vi.mock('postprocessing', async original => {
  const real = await original<typeof import('postprocessing')>();
  class Effect extends real.Effect { constructor(...args: ConstructorParameters<typeof real.Effect>) { super(...args); made.effects.push(this); } dispose() { made.disposed++; } }
  return { ...real, Effect };
});
import { GardenGrade } from './GardenGrade';
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

// Switching day and night rebuilt the grade and its cleanup threw "dispose is null" in the app, because react-three-fiber
// overwrites `dispose` on a primitive that is mounted with dispose={null}. The World then showed "could not start".
it('releases the grade when day turns to night even though the renderer nulled its dispose', () => {
  vi.spyOn(console, 'error').mockImplementation(() => {});
  const host = document.createElement('div'); const root = createRoot(host);
  act(() => root.render(<GardenGrade night={false} />));
  for (const effect of made.effects) effect.dispose = null; // what react-three-fiber does
  expect(() => act(() => root.render(<GardenGrade night />))).not.toThrow();
  expect(() => act(() => root.unmount())).not.toThrow();
  expect(made.disposed).toBe(2); // both grades were really released, not just skipped without error
});
