/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
const made = vi.hoisted(() => ({ meshes: [] as any[], disposed: 0 }));
vi.mock('three', async original => {
  const real = await original<typeof import('three')>();
  class InstancedMesh extends real.InstancedMesh {
    constructor(...args: ConstructorParameters<typeof real.InstancedMesh>) { super(...args); made.meshes.push(this); }
    dispose() { made.disposed++; }
  }
  return { ...real, InstancedMesh };
});
vi.mock('@react-three/fiber', () => ({ useFrame: () => {} }));
import { GardenFerns } from './GardenFerns';
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

// react-three-fiber overwrites `dispose` on a primitive mounted with dispose={null}; the cleanup must still release the batch.
it('releases the fern batch on unmount even though the renderer nulled its dispose', () => {
  vi.spyOn(console, 'error').mockImplementation(() => {});
  const host = document.createElement('div'); const root = createRoot(host);
  act(() => root.render(<GardenFerns placements={[{ asset: 'fern', position: [4, .3, -3], scale: .7, heading: .64, supportY: .41 }]} />));
  expect(made.meshes).toHaveLength(1);
  made.meshes[0].dispose = null;
  expect(() => act(() => root.unmount())).not.toThrow();
  expect(made.disposed).toBe(1);
});
