/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import { PerspectiveCamera, Scene } from 'three';
const three = vi.hoisted(() => ({ state: null as any }));
vi.mock('@react-three/fiber', () => ({ useThree: (pick: (s: any) => unknown) => pick(three.state) }));
import { ForumProgramGate, programGateOf } from './ForumProgramGate';
import { installShadowGovernor, invalidateShadows } from './ShadowGovernorEffect';
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

// The mounted component, as the app uses it: it mounts at stage 1, the governor installs later, and the component
// then goes inactive and even unmounts (leaving the World). None of that may take the governor's wrapper with it.
it('mounting, deactivating and unmounting the gate component never drops the shadow governor', () => {
  const scene = new Scene(), camera = new PerspectiveCamera();
  const gl: any = { info: { programs: [{ isReady: () => true }] }, extensions: { has: () => true }, compile() {},
    shadowMap: { autoUpdate: true, needsUpdate: false }, domElement: document.createElement('canvas'), render() {} };
  three.state = { gl, scene, camera, get: () => three.state };
  const host = document.createElement('div'); const root = createRoot(host);
  act(() => root.render(<ForumProgramGate active />));
  const remove = installShadowGovernor(gl, scene, camera);
  gl.render(scene, camera);
  const refreshes = () => { gl.shadowMap.needsUpdate = false; invalidateShadows(); gl.render(scene, camera); return gl.shadowMap.needsUpdate; };
  act(() => root.render(<ForumProgramGate active={false} />)); // the reveal
  expect(refreshes()).toBe(true);
  act(() => root.unmount());
  expect(refreshes()).toBe(true);
  expect(programGateOf(gl)?.active).toBe(false);
  remove();
});
