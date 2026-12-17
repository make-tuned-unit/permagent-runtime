// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  consumeVoiceEnd,
  consumeVoiceStart,
  consumeFloatClose,
  consumeFloatReady,
  handleVoiceEndCommand,
  publishLiveConversation,
  readLiveConversation,
  requestVoiceEnd,
  requestFloatClose,
  requestFloatReady,
  shouldHonorVoiceEnd,
  voiceFeedIsActive,
} from './voiceHandoff';

describe('voice handoff for floating controls', () => {
  afterEach(() => {
    localStorage.clear();
    history.replaceState({}, '', '/');
  });

  it('publishes a live feed for active tap recording as well as hands-free states', () => {
    expect(voiceFeedIsActive('voice-session', 'recording')).toBe(true);
    expect(voiceFeedIsActive('voice-session', 'processing')).toBe(true);
    expect(voiceFeedIsActive('voice-session', 'playing')).toBe(true);
    expect(voiceFeedIsActive('voice-session', 'ready')).toBe(true);
    expect(voiceFeedIsActive('voice-session', 'idle')).toBe(false);
    expect(voiceFeedIsActive(null, 'recording')).toBe(false);
    expect(voiceFeedIsActive('voice-session', 'error', true)).toBe(true);
  });

  it('signals close independently of voice, once, and ignores a stale request', () => {
    requestFloatClose();
    expect(consumeFloatClose()).toBe(true);
    expect(consumeFloatClose()).toBe(false);
    expect(consumeVoiceEnd()).toBe(false);
    expect(consumeVoiceStart()).toBe(false);
    localStorage.setItem('permagent-float-close', String(Date.now() - 60_000));
    expect(consumeFloatClose()).toBe(false);
  });

  it('accepts only a current native-widget readiness token once', () => {
    requestFloatReady('open-1');
    expect(consumeFloatReady('other-open')).toBe(false);
    expect(consumeFloatReady('open-1')).toBe(true);
    expect(consumeFloatReady('open-1')).toBe(false);
  });

  it('keeps tap-ready invisible to existing hands-free readers but exposes it in the float view', () => {
    publishLiveConversation('recording', 0.2, 'tap');
    expect(readLiveConversation()).toBeNull();
    expect(readLiveConversation('float')).toMatchObject({ state: 'recording', mode: 'tap' });
    history.replaceState({}, '', '/?view=float');
    expect(readLiveConversation()).toMatchObject({ state: 'recording', mode: 'tap' });

    publishLiveConversation('playing', 0.4, 'handsfree');
    history.replaceState({}, '', '/');
    expect(readLiveConversation()).toMatchObject({ state: 'playing', mode: 'handsfree' });
  });

  it('consumes End from the float and deactivates tap recording without hands-free mode', () => {
    const actions = { setHandsFree: vi.fn(), deactivate: vi.fn() };
    requestVoiceEnd();
    expect(handleVoiceEndCommand('voice-session', 'recording', false, actions)).toBe(true);
    expect(actions.deactivate).toHaveBeenCalledOnce();
    expect(actions.setHandsFree).toHaveBeenCalledWith(false);
    expect(shouldHonorVoiceEnd('voice-session', 'recording')).toBe(true);
    expect(shouldHonorVoiceEnd('voice-session', 'idle')).toBe(false);
    expect(consumeVoiceEnd()).toBe(false);
  });

  it('turns hands-free off before deactivation when End arrives in that mode', () => {
    const actions = { setHandsFree: vi.fn(), deactivate: vi.fn() };
    requestVoiceEnd();
    expect(handleVoiceEndCommand('voice-session', 'ready', true, actions)).toBe(true);
    expect(actions.setHandsFree).toHaveBeenCalledWith(false);
    expect(actions.deactivate).toHaveBeenCalledOnce();
  });

  it('still lets End close a hands-free session whose mic entered error', () => {
    const actions = { setHandsFree: vi.fn(), deactivate: vi.fn() };
    requestVoiceEnd();
    expect(handleVoiceEndCommand('voice-session', 'error', true, actions)).toBe(true);
    expect(actions.setHandsFree).toHaveBeenCalledWith(false);
    expect(actions.deactivate).toHaveBeenCalledOnce();
  });
});
