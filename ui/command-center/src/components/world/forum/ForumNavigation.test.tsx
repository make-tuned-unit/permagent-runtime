/** @vitest-environment jsdom */
import { afterEach, expect, it, vi } from 'vitest';
import { createRoot } from 'react-dom/client';
import { act } from 'react-dom/test-utils';
import { ensureMotion } from '../agents/motion';
import { ensureForumMotion } from './ForumInhabitants';
import { DISTRICTS } from './districts';
import { FORUM_VISTA, FORUM_BASE_FOV } from './vistaCamera';
import { agentFocusCamera } from './agentFocusCamera';
const scene = vi.hoisted(() => ({
  // Enough of a PerspectiveCamera for the field-of-view switch: the vista and
  // the district focuses no longer share one lens.
  camera: { position: { set: vi.fn() }, isPerspectiveCamera: true, fov: 48, updateProjectionMatrix: vi.fn() },
  controls: { target: { set: vi.fn() }, update: vi.fn() },
}));
vi.mock('@react-three/fiber', () => ({ useThree: (select: (state: unknown) => unknown) => select({ camera: scene.camera }) }));
vi.mock('@react-three/drei', async () => {
  const React = await import('react');
  return {
    Html: () => null,
    OrbitControls: React.forwardRef((_, ref) => {
      React.useImperativeHandle(ref, () => scene.controls);
      return null;
    }),
  };
});
import { ForumNavigation } from './ForumNavigation';
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
afterEach(() => { vi.clearAllMocks(); scene.camera.fov = FORUM_BASE_FOV; });
it('finds the sovereign at its current walking position again on a repeated request', () => {
  const host = document.createElement('div');
  const root = createRoot(host);
  const live = ensureMotion('henry', { x: 0, y: 0, z: 0 });
  Object.assign(live, { x: 99, y: 0, z: 99 });
  const m = ensureForumMotion('henry', { x: 0, y: 0, z: 0 });
  Object.assign(m, { x: 5, y: 0, z: 3, heading: Math.PI / 2 });
  act(() => root.render(<ForumNavigation district={DISTRICTS[0]} focusAgent={{ id: 'henry', revision: 1 }} />));
  const first = agentFocusCamera([5, 0, 3], Math.PI / 2, 3.5, 1.2, Math.sqrt(74));
  expect(scene.camera.position.set).toHaveBeenLastCalledWith(...first.position);
  expect(scene.controls.target.set).toHaveBeenLastCalledWith(...first.target);
  Object.assign(live, { x: -99, y: 0, z: -99 });
  Object.assign(m, { x: -2, y: 4.32, z: 8, heading: -Math.PI / 2 });
  act(() => root.render(<ForumNavigation district={DISTRICTS[0]} focusAgent={{ id: 'henry', revision: 2 }} />));
  const second = agentFocusCamera([-2, 4.32, 8], -Math.PI / 2, 3.5, 1.2, Math.sqrt(74));
  expect(scene.camera.position.set).toHaveBeenLastCalledWith(...second.position);
  expect(scene.controls.target.set).toHaveBeenLastCalledWith(...second.target);
  act(() => root.unmount());
});

it('opens the commons on the wide vista, and gives every other district back the narrow lens', () => {
  const host = document.createElement('div');
  const root = createRoot(host);
  act(() => root.render(<ForumNavigation district={DISTRICTS[0]} focusAgent={null} />));
  expect(DISTRICTS[0].id).toBe('commons');
  expect(scene.camera.position.set).toHaveBeenLastCalledWith(...FORUM_VISTA.position);
  expect(scene.controls.target.set).toHaveBeenLastCalledWith(...FORUM_VISTA.target);
  expect(scene.camera.fov).toBe(FORUM_VISTA.fov);
  expect(scene.controls.update).toHaveBeenCalled();

  const gallery = DISTRICTS.find(d => d.id === 'gallery')!;
  act(() => root.render(<ForumNavigation district={gallery} focusAgent={null} />));
  expect(scene.camera.fov).toBe(FORUM_BASE_FOV);
  expect(scene.camera.position.set).toHaveBeenLastCalledWith(gallery.position[0] + 13, gallery.position[1] + 12, gallery.position[2] + 16);
  act(() => root.unmount());
});

it('drops back to the narrow lens to find a person, so a portrait is not shot on a landscape field', () => {
  const host = document.createElement('div');
  const root = createRoot(host);
  const person = ensureForumMotion('librarian', { x: 0, y: 0, z: 0 });
  Object.assign(person, { x: 4, y: 0, z: -6, heading: 0 });
  act(() => root.render(<ForumNavigation district={DISTRICTS[0]} focusAgent={{ id: 'librarian', revision: 1 }} />));
  expect(scene.camera.fov).toBe(FORUM_BASE_FOV);
  expect(scene.camera.position.set).toHaveBeenLastCalledWith(...agentFocusCamera([4, 0, -6], 0, 3.5, 1.2, Math.sqrt(74)).position);
  act(() => root.unmount());
});
