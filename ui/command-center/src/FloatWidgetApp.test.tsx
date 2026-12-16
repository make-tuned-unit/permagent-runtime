// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import FloatWidgetApp from './FloatWidgetApp';
import * as handoff from './lib/voiceHandoff';

vi.mock('@react-three/fiber', () => ({ Canvas: () => <div data-canvas /> }));
vi.mock('@react-three/drei', () => ({}));
vi.mock('./components/world/forum/forumGltf', () => ({}));
vi.mock('./components/world/forum/heroRobot', () => ({}));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({
  onMoved: async () => () => {}, onScaleChanged: async () => () => {},
}) }));

it('reads tap and hands-free voice on show, suspends reads while hidden and stops on close', async () => {
  vi.useFakeTimers();
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const live = vi.spyOn(handoff, 'readLiveConversation');
  const error = vi.spyOn(handoff, 'readFloatVoiceError');
  const visible = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  const host = document.createElement('div');
  const root = createRoot(host);
  const ring = () => host.querySelector('.float-voice')?.getAttribute('data-ring');
  const change = (state: DocumentVisibilityState) => act(() => {
    visible.mockReturnValue(state);
    document.dispatchEvent(new Event('visibilitychange'));
  });
  try {
    handoff.publishLiveConversation('recording', 0.2, 'tap');
    await act(async () => { root.render(<FloatWidgetApp />); });
    expect(ring()).toBe('listening');
    expect(host.querySelector('[data-canvas]')).toBeTruthy();
    act(() => { vi.advanceTimersByTime(300); });
    expect(live).toHaveBeenCalledTimes(3);
    change('hidden');
    expect(host.querySelector('[data-canvas]')).toBeNull();
    act(() => { vi.advanceTimersByTime(30_000); });
    expect(live).toHaveBeenCalledTimes(3);
    expect(error).toHaveBeenCalledTimes(3);
    handoff.publishLiveConversation('playing', 0.4);
    change('visible');
    expect(ring()).toBe('speaking');
    expect(live).toHaveBeenCalledTimes(4);
    act(() => root.render(null));
    act(() => { vi.advanceTimersByTime(5000); });
    expect(live).toHaveBeenCalledTimes(4);
  } finally {
    act(() => root.unmount());
    handoff.clearLiveConversation();
    vi.restoreAllMocks();
    vi.useRealTimers();
    vi.unstubAllGlobals();
  }
});
