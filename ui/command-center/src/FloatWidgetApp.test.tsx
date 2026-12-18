// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import FloatWidgetApp from './FloatWidgetApp';
import * as handoff from './lib/voiceHandoff';

const handlers = vi.hoisted(() => new Map<string, () => void>());

vi.mock('@react-three/fiber', () => ({ Canvas: () => <div data-canvas /> }));
vi.mock('@react-three/drei', () => ({}));
vi.mock('./components/world/forum/forumGltf', () => ({}));
vi.mock('./components/world/forum/heroRobot', () => ({}));
vi.mock('@tauri-apps/api/event', () => ({
  listen: async (name: string, cb: () => void) => {
    handlers.set(name, cb);
    return () => { handlers.delete(name); };
  },
}));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({
  onMoved: async () => () => {}, onScaleChanged: async () => () => {},
}) }));

it('reads tap and hands-free voice on show, suspends reads while hidden and stops on close', async () => {
  vi.useFakeTimers();
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  handlers.clear();
  const live = vi.spyOn(handoff, 'readLiveConversation');
  const error = vi.spyOn(handoff, 'readFloatVoiceError');
  const host = document.createElement('div');
  const root = createRoot(host);
  const ring = () => host.querySelector('.float-voice')?.getAttribute('data-ring');
  const emit = (name: string) => act(() => { handlers.get(name)?.(); });
  try {
    handoff.publishLiveConversation('recording', 0.2, 'tap');
    await act(async () => {
      root.render(<FloatWidgetApp />);
      await vi.advanceTimersByTimeAsync(50);
    });
    expect(ring()).toBe('idle');
    expect(live).toHaveBeenCalledTimes(0);
    emit('henry-float-enter');
    expect(ring()).toBe('listening');
    expect(host.querySelector('[data-canvas]')).toBeTruthy();
    const onShow = live.mock.calls.length;
    expect(onShow).toBeGreaterThanOrEqual(1);
    act(() => { vi.advanceTimersByTime(300); });
    expect(live).toHaveBeenCalledTimes(onShow + 2);
    emit('henry-float-exit');
    // The canvas stays mounted (frameloop="never") so reopening never reloads the 3D avatar.
    expect(host.querySelector('[data-canvas]')).toBeTruthy();
    act(() => { vi.advanceTimersByTime(30_000); });
    expect(live).toHaveBeenCalledTimes(onShow + 2);
    expect(error).toHaveBeenCalledTimes(onShow + 2);
    handoff.publishLiveConversation('playing', 0.4);
    emit('henry-float-enter');
    expect(ring()).toBe('speaking');
    expect(live).toHaveBeenCalledTimes(onShow + 3);
    act(() => root.render(null));
    act(() => { vi.advanceTimersByTime(5000); });
    expect(live).toHaveBeenCalledTimes(onShow + 3);
  } finally {
    act(() => root.unmount());
    handoff.clearLiveConversation();
    vi.restoreAllMocks();
    vi.useRealTimers();
    vi.unstubAllGlobals();
  }
});
