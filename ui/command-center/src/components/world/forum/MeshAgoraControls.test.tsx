/** @vitest-environment jsdom */
import { afterEach, expect, it, vi } from 'vitest';
import { createRoot, Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';
import { meshRoom } from './meshRoom';
import { MeshAgoraControls } from './MeshAgoraControls';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let root: Root | undefined;
let host: HTMLDivElement | undefined;

function mount(visible: boolean) {
  host = document.createElement('div'); document.body.append(host);
  root = createRoot(host);
  act(() => root!.render(<MeshAgoraControls visible={visible} />));
  return host;
}

afterEach(() => {
  if (root) act(() => root!.unmount());
  host?.remove(); root = undefined; host = undefined;
  vi.restoreAllMocks();
});

it('closes the session as soon as the host hides the Agora controls', () => {
  const leave = vi.spyOn(meshRoom, 'leave').mockImplementation(() => {});
  const view = mount(true);
  expect(view.textContent).toContain('Meet a friend');
  act(() => root!.render(<MeshAgoraControls visible={false} />));
  expect(leave).toHaveBeenCalled();
});

it('uses Disconnect for the session action and explains that forum return is separate', () => {
  vi.spyOn(meshRoom, 'getSnapshot').mockReturnValue({
    phase: 'connected', peerPresent: true, roomId: 'room', signal: '', message: 'Friend is present in this Agora.',
  });
  const view = mount(true);
  expect(view.textContent).toContain('Leaving Agora closes the connection.');
  expect(view.querySelector('button')?.textContent).toBe('Disconnect');
});
