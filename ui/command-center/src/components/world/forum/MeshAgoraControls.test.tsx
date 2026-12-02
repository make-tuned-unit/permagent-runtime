/** @vitest-environment jsdom */
import { afterEach, expect, it, vi } from 'vitest';
import { createRoot, Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';
import { MeshRoomController } from './meshRoom';
import { MeshAgoraControls } from './MeshAgoraControls';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let root: Root | undefined;
let host: HTMLDivElement | undefined;
let room = new MeshRoomController();

function mount(visible: boolean, controller = room, callbacks: { onEnterForum?: () => void; onReturnToAgora?: () => void } = {}) {
  host = document.createElement('div'); document.body.append(host);
  root = createRoot(host);
  act(() => root!.render(<MeshAgoraControls room={controller} visible={visible} {...callbacks} />));
  return host;
}

afterEach(() => {
  if (root) act(() => root!.unmount());
  host?.remove(); root = undefined; host = undefined;
  vi.restoreAllMocks(); vi.unstubAllGlobals(); room = new MeshRoomController();
});

it('closes the session as soon as the host hides the Agora controls', () => {
  const leave = vi.spyOn(room, 'leave').mockImplementation(() => {});
  const view = mount(true);
  expect(view.textContent).toContain('Meet a friend');
  act(() => root!.render(<MeshAgoraControls room={room} visible={false} />));
  expect(leave).toHaveBeenCalled();
});

it('uses Disconnect for the session action and explains that forum return is separate', () => {
  vi.spyOn(room, 'getSnapshot').mockReturnValue({
    phase: 'connected', peerPresent: true, roomId: 'room', location: 'agora', peerLocation: 'agora', signal: '', message: 'Friend is present in this Agora.', trust: 'guest', peerAgent: null, peerScopes: [],
  });
  const view = mount(true);
  expect(view.textContent).toContain('Choose where to meet');
  expect([...view.querySelectorAll('button')].some(button => button.textContent === 'Disconnect')).toBe(true);
});

it.each(['disconnected', 'error'] as const)('offers Start again after terminal %s and returns to Agora without reconnecting', phase => {
  vi.spyOn(room, 'getSnapshot').mockReturnValue({
    phase, peerPresent: false, roomId: '', location: 'forum', peerLocation: null, signal: '', message: phase === 'error' ? 'Could not connect.' : 'Connection ended.', trust: 'guest', peerAgent: null, peerScopes: [],
  });
  const leave = vi.spyOn(room, 'leave').mockImplementation(() => {});
  const onReturnToAgora = vi.fn();
  const view = mount(true, room, { onReturnToAgora });
  const action = [...view.querySelectorAll('button')].find(button => button.textContent === 'Start again');
  expect(action).toBeTruthy();
  expect([...view.querySelectorAll('button')].some(button => button.textContent === 'Disconnect')).toBe(false);
  act(() => action!.click());
  expect(leave).toHaveBeenCalledTimes(1);
  expect(onReturnToAgora).toHaveBeenCalledTimes(1);
});

it('associates unique labels with fields in two simultaneously mounted controls', () => {
  vi.stubGlobal('RTCPeerConnection', class {});
  vi.stubGlobal('crypto', { randomUUID: () => 'test-id' });
  const first = new MeshRoomController(); const second = new MeshRoomController();
  host = document.createElement('div'); document.body.append(host); root = createRoot(host);
  act(() => root!.render(<>
    <MeshAgoraControls room={first} />
    <MeshAgoraControls room={second} />
  </>));
  const joinActions = [...host.querySelectorAll('button')].filter(button => button.textContent === 'Join with a code');
  expect(joinActions).toHaveLength(2);
  act(() => joinActions.forEach(button => button.click()));
  const fields = [...host.querySelectorAll('textarea.forum-mesh-code')];
  expect(fields).toHaveLength(2);
  expect(new Set(fields.map(field => field.id)).size).toBe(2);
  for (const field of fields) {
    expect([...host.querySelectorAll('label')].find(label => label.htmlFor === field.id)).toBeTruthy();
  }
});

it('shows an explicit local Join action for a friend in the Forum', () => {
  vi.spyOn(room, 'getSnapshot').mockReturnValue({
    phase: 'connected', peerPresent: true, roomId: 'room', location: 'agora', peerLocation: 'forum', signal: '', message: 'Friend is in the Forum.', trust: 'guest', peerAgent: null, peerScopes: [],
  });
  const setLocation = vi.spyOn(room, 'setLocation');
  const onEnterForum = vi.fn();
  const view = mount(true, room, { onEnterForum });
  const action = [...view.querySelectorAll('button')].find(button => button.textContent === 'Join friend in the Forum');
  expect(action).toBeTruthy();
  act(() => action!.click());
  expect(setLocation).toHaveBeenCalledWith('forum');
  expect(onEnterForum).toHaveBeenCalledTimes(1);
  expect(view.querySelector('[role="status"]')?.textContent).toBe('Friend is in the Forum (unverified guest)');
  expect([...view.querySelectorAll('p')].some(paragraph => paragraph.textContent === 'Friend is in the Forum.')).toBe(false);
});
