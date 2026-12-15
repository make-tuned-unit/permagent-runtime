// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import * as handoff from '../../lib/voiceHandoff';

it('starts hands-free and sends one End from the detached mic, without running a local waveform', async () => {
  const path = location.href;
  history.replaceState(null, '', '?view=chat');
  const host = document.createElement('div');
  const root = createRoot(host);
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  try {
    const { VoiceButton } = await import('./VoiceButton');
    const start = vi.spyOn(handoff, 'requestVoiceStart').mockImplementation(() => {});
    const end = vi.spyOn(handoff, 'requestVoiceEnd').mockImplementation(() => {});
    vi.useFakeTimers();
    const frames = vi.spyOn(window, 'requestAnimationFrame');
    act(() => root.render(<VoiceButton />));
    const mic = () => host.querySelector('button')!;
    expect(mic().getAttribute('aria-label')).toBe('Start hands-free voice chat');
    act(() => mic().click());
    expect(start).toHaveBeenCalledOnce();
    handoff.publishLiveConversation('playing', 0.5);
    act(() => { vi.advanceTimersByTime(200); });
    expect(mic().getAttribute('aria-label')).toBe('End voice chat');
    expect(frames).not.toHaveBeenCalled();
    act(() => mic().click());
    expect(end).toHaveBeenCalledOnce();
    // A vanished owner must not leave the mic stuck in the active state.
    act(() => { vi.advanceTimersByTime(2200); });
    expect(mic().getAttribute('aria-label')).toBe('Start hands-free voice chat');
  } finally {
    act(() => root.unmount());
    handoff.clearLiveConversation();
    vi.restoreAllMocks();
    vi.useRealTimers();
    vi.unstubAllGlobals();
    history.replaceState(null, '', path);
  }
});
