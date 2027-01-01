/** @vitest-environment jsdom */
import { afterEach, expect, it, vi } from 'vitest';
import { createRoot, Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';
import { MeshRoomController, type VerifiedRoomBinding } from './meshRoom';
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

it.each(['expired', 'other agent', 'other session'])('withholds the badge and device details for %s proof', kind => {
  vi.stubGlobal('RTCPeerConnection', class {});
  const snapshot = room.getSnapshot();
  vi.spyOn(room, 'getSnapshot').mockReturnValue({
    ...snapshot, phase: 'connected', peerPresent: true, roomId: 'current', trust: 'verified',
    peerAgent: 'peer', message: 'Verified peer for group-admin-approved presence.',
  });
  const agent = kind === 'other agent' ? 'unrelated' : 'peer';
  const proof = {
    roomId: 'current', sessionId: kind === 'other session' ? 'old' : 'current',
    peer: { agentId: agent, deviceKeyId: 'private-key-id' }, peerAgentId: agent,
    expiresAt: Date.now() + (kind === 'expired' ? -1 : 10_000),
  } as VerifiedRoomBinding;
  host = document.createElement('div'); document.body.append(host); root = createRoot(host);
  act(() => root!.render(<MeshAgoraControls room={room} proof={proof} />));
  expect(host.querySelector('.agora-presence')?.getAttribute('data-trust')).toBe('verifying');
  expect(host.querySelector('.agora-proof')).toBeNull();
  expect(host.textContent).not.toContain('private-key-id');
  expect(host.textContent).not.toContain('Verified peer');
});

it('uses Disconnect for the session action and explains that forum return is separate', () => {
  vi.spyOn(room, 'getSnapshot').mockReturnValue({
    phase: 'connected', peerPresent: true, roomId: 'room', location: 'agora', peerLocation: 'agora', signal: '', message: 'Friend is present in this Agora.', trust: 'guest', peerAgent: null, peerScopes: [], icePath: 'unknown', splitJob: { phase: 'unavailable', jobId: null, role: null, peerAgentId: null, answer: null, message: '' },
  });
  const view = mount(true);
  expect(view.textContent).toContain('Choose where to meet');
  expect([...view.querySelectorAll('button')].some(button => button.textContent === 'Disconnect')).toBe(true);
});

it.each(['disconnected', 'error'] as const)('offers Start again after terminal %s and returns to Agora without reconnecting', phase => {
  vi.spyOn(room, 'getSnapshot').mockReturnValue({
    phase, peerPresent: false, roomId: '', location: 'forum', peerLocation: null, signal: '', message: phase === 'error' ? 'Could not connect.' : 'Connection ended.', trust: 'guest', peerAgent: null, peerScopes: [], icePath: 'unknown', splitJob: { phase: 'unavailable', jobId: null, role: null, peerAgentId: null, answer: null, message: '' },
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

it('keeps optional TURN credentials masked and applies them only in the local room controller', () => {
  const configure = vi.spyOn(room, 'configureTurnRelay');
  const view = mount(true);
  const details = [...view.querySelectorAll('details')].find(item => item.querySelector('summary')?.textContent === 'Connection details')!;
  details.open = true;
  const inputs = [...details.querySelectorAll('input')];
  const address = inputs.find(input => input.placeholder.startsWith('turn:'))!;
  const username = inputs.find(input => input.type !== 'password' && input !== address)!;
  const password = details.querySelector('input[type="password"]')!;
  expect(password.getAttribute('autocomplete')).toBe('new-password');
  const setValue = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
  act(() => {
    setValue.call(address, 'turn:127.0.0.1:3478?transport=udp');
    address.dispatchEvent(new Event('input', { bubbles: true }));
    setValue.call(username, 'session-user');
    username.dispatchEvent(new Event('input', { bubbles: true }));
    setValue.call(password, 'session-password');
    password.dispatchEvent(new Event('input', { bubbles: true }));
  });
  const apply = [...details.querySelectorAll('button')].find(button => button.textContent === 'Use TURN for next room')!;
  expect(apply.disabled).toBe(false);
  act(() => apply.click());
  expect(configure).toHaveBeenCalledWith({
    url: 'turn:127.0.0.1:3478?transport=udp', username: 'session-user', credential: 'session-password', relayOnly: false,
  });
  expect((password as HTMLInputElement).value).toBe('');
  expect(JSON.stringify(room.getSnapshot())).not.toContain('session-password');
  expect(details.textContent).toContain('does not contain the TURN username or password');

  act(() => {
    setValue.call(address, 'https://invalid.example');
    address.dispatchEvent(new Event('input', { bubbles: true }));
  });
  expect(configure).toHaveBeenLastCalledWith(null);
  expect(details.textContent).toContain('Apply them again');
  const direct = [...details.querySelectorAll('button')].find(button => button.textContent === 'Use direct only')!;
  act(() => direct.click());
  expect(configure).toHaveBeenLastCalledWith(null);
  expect(details.textContent).toContain('Direct-only networking is selected');
});

it('shows an explicit local Join action for a friend in the Forum', () => {
  vi.spyOn(room, 'getSnapshot').mockReturnValue({
    phase: 'connected', peerPresent: true, roomId: 'room', location: 'agora', peerLocation: 'forum', signal: '', message: 'Friend is in the Forum.', trust: 'guest', peerAgent: null, peerScopes: [], icePath: 'unknown', splitJob: { phase: 'unavailable', jobId: null, role: null, peerAgentId: null, answer: null, message: '' },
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
