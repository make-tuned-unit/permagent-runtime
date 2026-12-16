/**
 * @vitest-environment jsdom
 *
 * V-10 / D1: the voice engine is bound to the dedicated voice-home session,
 * never to the chat dock's session (which may be a coding coordinator).
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

const useVoiceMock = vi.hoisted(() => vi.fn());
const resolveMock = vi.hoisted(() => vi.fn());

vi.mock('../../hooks/useVoice', () => ({ useVoice: useVoiceMock }));
vi.mock('../../lib/voiceHomeSession', () => ({
  resolveVoiceHomeSession: resolveMock,
  resolveCurrentChatSession: resolveMock,
  forgetVoiceSession: () => false,
  setCachedCurrentChatSession: () => undefined,
}));

import { VoiceHost } from './VoiceHost';
import { useCommandCenter } from '../../lib/store';
import { requestVoiceEnd, requestVoiceStart } from '../../lib/voiceHandoff';

const realSwitchToSession = useCommandCenter.getState().switchToSession;

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const lastOpts = () => useVoiceMock.mock.calls[useVoiceMock.mock.calls.length - 1][0];

function engineStub(handsFree = false) {
  return {
    state: 'idle', error: null, activate: vi.fn(), deactivate: vi.fn(),
    startRecording: vi.fn(), stopRecording: vi.fn(), interrupt: vi.fn(),
    getAnalyser: vi.fn(), getMicAnalyser: vi.fn(), handsFree,
    setHandsFree: vi.fn(async (_on: boolean) => {}),
    wakeWord: { active: false, gated: false, phrase: null },
  };
}

describe('VoiceHost session binding', () => {
  let root: Root;
  let host: HTMLDivElement;
  beforeEach(() => {
    host = document.createElement('div');
    document.body.appendChild(host);
    root = createRoot(host);
    useVoiceMock.mockReset();
    useVoiceMock.mockImplementation(() => engineStub());
    resolveMock.mockReset();
    useCommandCenter.setState({ chatSessionId: 'coding-session-7', voiceEngine: null, voiceHomeRevision: 0, currentChatSessionId: null, pendingFollowSessionId: null, switchToSession: vi.fn(async () => {}) } as never);
  });
  afterEach(() => {
    act(() => root.unmount());
    host.remove();
  });

  it('passes the voice-home id, not the dock chat session, and publishes the engine only once resolved', async () => {
    let resolve!: (id: string) => void;
    resolveMock.mockReturnValue(new Promise<string>(r => { resolve = r; }));
    await act(async () => { root.render(<VoiceHost />); });

    // Unresolved: no session id handed to the engine, engine not published.
    expect(lastOpts().sessionId).toBeUndefined();
    expect(useCommandCenter.getState().voiceEngine).toBeNull();

    await act(async () => { resolve('voice-home-1'); });
    expect(lastOpts().sessionId).toBe('voice-home-1');
    expect(useCommandCenter.getState().voiceEngine).not.toBeNull();
    for (const [opts] of useVoiceMock.mock.calls) {
      expect(opts.sessionId).not.toBe('coding-session-7');
    }
  });

  it('retries when resolution fails', async () => {
    vi.useFakeTimers();
    try {
      resolveMock.mockRejectedValueOnce(new Error('down')).mockResolvedValue('voice-home-2');
      await act(async () => { root.render(<VoiceHost />); });
      expect(useCommandCenter.getState().voiceEngine).toBeNull();
      await act(async () => { await vi.advanceTimersByTimeAsync(5100); });
      expect(lastOpts().sessionId).toBe('voice-home-2');
    } finally {
      vi.useRealTimers();
    }
  });

  it('does not start the microphone on mount, and honors an explicit start after session resolution', async () => {
    vi.useFakeTimers();
    try {
      let resolve!: (id: string) => void;
      resolveMock.mockReturnValue(new Promise<string>(r => { resolve = r; }));
      const engine = engineStub();
      useVoiceMock.mockReturnValue(engine);
      await act(async () => { root.render(<VoiceHost />); });
      await act(async () => { await vi.advanceTimersByTimeAsync(800); });
      expect(engine.setHandsFree).not.toHaveBeenCalledWith(true);

      requestVoiceStart();
      await act(async () => { await vi.advanceTimersByTimeAsync(450); });
      expect(engine.setHandsFree).not.toHaveBeenCalledWith(true);
      await act(async () => { resolve('voice-home-cold'); });
      await act(async () => { await vi.advanceTimersByTimeAsync(450); });
      expect(engine.setHandsFree).toHaveBeenCalledWith(true);
    } finally {
      vi.useRealTimers();
    }
  });

  it('cancels a queued cold start when End arrives before the session resolves', async () => {
    vi.useFakeTimers();
    try {
      let resolve!: (id: string) => void;
      resolveMock.mockReturnValue(new Promise<string>(r => { resolve = r; }));
      const engine = engineStub();
      useVoiceMock.mockReturnValue(engine);
      await act(async () => { root.render(<VoiceHost />); });
      requestVoiceStart();
      await act(async () => { await vi.advanceTimersByTimeAsync(450); });
      requestVoiceEnd();
      await act(async () => { await vi.advanceTimersByTimeAsync(450); });
      await act(async () => { resolve('voice-home-cancelled'); });
      await act(async () => { await vi.advanceTimersByTimeAsync(450); });
      expect(engine.setHandsFree).not.toHaveBeenCalledWith(true);
    } finally {
      vi.useRealTimers();
    }
  });

  it('reasserts End after an explicit start finishes async activation', async () => {
    vi.useFakeTimers();
    try {
      resolveMock.mockResolvedValue('voice-home-in-flight');
      let finishStart!: () => void;
      const engine = engineStub();
      engine.setHandsFree = vi.fn(async on => {
        if (on) await new Promise<void>(resolve => { finishStart = resolve; });
      });
      useVoiceMock.mockReturnValue(engine);
      await act(async () => { root.render(<VoiceHost />); });
      await act(async () => { await Promise.resolve(); });
      requestVoiceStart();
      await act(async () => { await vi.advanceTimersByTimeAsync(450); });
      expect(engine.setHandsFree).toHaveBeenCalledWith(true);

      requestVoiceEnd();
      await act(async () => { await vi.advanceTimersByTimeAsync(450); });
      expect(engine.setHandsFree).toHaveBeenCalledWith(false);
      finishStart();
      await act(async () => { await Promise.resolve(); await Promise.resolve(); });
      expect(engine.deactivate).toHaveBeenCalled();
      // The late cleanup must not erase an error a newer activation raised.
      expect(engine.deactivate).toHaveBeenCalledWith({ keepError: true });
    } finally {
      vi.useRealTimers();
    }
  });

  it('does not let stale Start A stop Start B or clear B’s in-progress guard', async () => {
    vi.useFakeTimers();
    try {
      resolveMock.mockResolvedValue('voice-home-overlap');
      const finishes: Array<() => void> = [];
      const engine = engineStub();
      engine.setHandsFree = vi.fn(async on => {
        if (on) await new Promise<void>(resolve => finishes.push(resolve));
      });
      useVoiceMock.mockReturnValue(engine);
      await act(async () => { root.render(<VoiceHost />); });
      await act(async () => { await vi.advanceTimersByTimeAsync(0); });

      requestVoiceStart(); // Start A
      await act(async () => { await vi.advanceTimersByTimeAsync(450); });
      expect(engine.setHandsFree).toHaveBeenCalledTimes(1);
      requestVoiceEnd(); // End A
      await act(async () => { await vi.advanceTimersByTimeAsync(450); });
      requestVoiceStart(); // Start B, while A's activate() is still pending
      await act(async () => { await vi.advanceTimersByTimeAsync(450); });
      expect(engine.setHandsFree.mock.calls.filter(([on]) => on)).toHaveLength(2);

      finishes[0](); // A settles after B has started
      await act(async () => { await Promise.resolve(); await Promise.resolve(); });
      expect(engine.deactivate).toHaveBeenCalledOnce(); // End A only
      expect(engine.setHandsFree.mock.calls.filter(([on]) => on === false)).toHaveLength(1);

      requestVoiceStart(); // A settling must not clear B's guard and permit another start
      await act(async () => { await vi.advanceTimersByTimeAsync(450); });
      expect(engine.setHandsFree.mock.calls.filter(([on]) => on)).toHaveLength(2);
      finishes[1]();
      await act(async () => { await Promise.resolve(); await Promise.resolve(); });
    } finally {
      vi.useRealTimers();
    }
  });

  it('orb exit() during a pending start clears the guard: a fresh Start runs, and stale A never stops B', async () => {
    vi.useFakeTimers();
    try {
      resolveMock.mockResolvedValue('voice-home-exit');
      let hf = false;
      const finishes: Array<() => void> = [];
      const engine = engineStub();
      engine.setHandsFree = vi.fn(async (on: boolean) => {
        hf = on;
        if (on) await new Promise<void>(resolve => finishes.push(resolve));
      });
      useVoiceMock.mockImplementation(() => ({ ...engine, handsFree: hf }));
      await act(async () => { root.render(<VoiceHost />); });
      await act(async () => { await vi.advanceTimersByTimeAsync(0); });

      requestVoiceStart(); // Start A, activation still pending
      await act(async () => { await vi.advanceTimersByTimeAsync(450); });
      expect(engine.setHandsFree).toHaveBeenCalledTimes(1);
      await act(async () => { root.render(<VoiceHost />); }); // handsFree is now published
      const published = useCommandCenter.getState().voiceConversation;
      expect(published).not.toBeNull();

      await act(async () => { published!.exit(); });
      expect(engine.deactivate).toHaveBeenCalledOnce();
      await act(async () => { root.render(<VoiceHost />); });

      requestVoiceStart(); // Start B: must not be blocked by A's stale in-progress flag
      await act(async () => { await vi.advanceTimersByTimeAsync(450); });
      expect(engine.setHandsFree.mock.calls.filter(([on]) => on)).toHaveLength(2);

      finishes[0](); // A settles late: it must not end B
      await act(async () => { await Promise.resolve(); await Promise.resolve(); });
      expect(engine.deactivate).toHaveBeenCalledOnce();
      finishes[1]();
      await act(async () => { await Promise.resolve(); await Promise.resolve(); });
    } finally {
      vi.useRealTimers();
    }
  });

  it('the dock adopts the current chat on first sight, and follows later changes', async () => {
    resolveMock.mockResolvedValue('current-1');
    const switchToSession = vi.fn(async () => {});
    useCommandCenter.setState({
      switchToSession, currentChatSessionId: null, pendingFollowSessionId: null, isStreaming: false,
    } as never);
    await act(async () => { root.render(<VoiceHost />); });
    expect(switchToSession).toHaveBeenCalledWith('current-1');

    // Another surface starts a new chat: engine rebinds and the dock follows.
    useCommandCenter.setState({ chatSessionId: 'current-1' });
    await act(async () => { useCommandCenter.getState().applyCurrentChatSession('current-2'); });
    expect(lastOpts().sessionId).toBe('current-2');
    expect(switchToSession).toHaveBeenLastCalledWith('current-2');
  });

  it('does not apply an initial voice-home read over a local session selected while it was pending', async () => {
    let resolve!: (id: string) => void;
    resolveMock.mockReturnValue(new Promise<string>(done => { resolve = done; }));
    useCommandCenter.setState({
      chatSessionId: null,
      currentChatSessionId: null,
      pendingFollowSessionId: null,
      switchToSession: realSwitchToSession,
      loadSessionMessages: vi.fn(async () => {}),
      connectSession: vi.fn(),
      disconnectSession: vi.fn(),
    } as never);
    await act(async () => { root.render(<VoiceHost />); });
    await act(async () => { await useCommandCenter.getState().switchToSession('local-B'); });
    await act(async () => { resolve('voice-home-A'); });

    expect(useCommandCenter.getState().chatSessionId).toBe('local-B');
    expect(useCommandCenter.getState().currentChatSessionId).toBeNull();
    expect(useCommandCenter.getState().pendingFollowSessionId).toBeNull();
    // The voice engine still uses its dedicated home identity.
    expect(lastOpts().sessionId).toBe('voice-home-A');
  });

  it('withdraws voice controls until a new home resolves after deletion, without switching a different chat', async () => {
    const follow = vi.fn(async () => {});
    useCommandCenter.setState({ switchToSession: follow, currentChatSessionId: 'deleted' });
    let resolve!: (id: string) => void;
    resolveMock.mockResolvedValueOnce('deleted').mockReturnValueOnce(new Promise<string>(done => { resolve = done; }));
    await act(async () => { root.render(<VoiceHost />); });
    expect(lastOpts().sessionId).toBe('deleted');
    await act(async () => { useCommandCenter.getState().forgetDeletedVoiceSession('deleted'); });
    expect(useCommandCenter.getState().voiceEngine).toBeNull();
    await act(async () => { resolve('replacement'); });
    expect(lastOpts().sessionId).toBe('replacement');
    expect(useCommandCenter.getState().chatSessionId).toBe('coding-session-7');
    expect(follow).not.toHaveBeenCalled();
  });

  it('defers a change while a voice turn is in flight, then applies it', async () => {
    resolveMock.mockResolvedValue('current-1');
    const switchToSession = vi.fn(async () => {});
    useCommandCenter.setState({
      switchToSession, chatSessionId: 'current-1', currentChatSessionId: null, pendingFollowSessionId: null,
    } as never);
    let busy = true;
    useVoiceMock.mockImplementation(() => ({ ...engineStub(), state: busy ? 'processing' : 'ready' }));
    await act(async () => { root.render(<VoiceHost />); });
    await act(async () => { useCommandCenter.getState().applyCurrentChatSession('current-2'); });
    // Mid-turn: still bound to the old session, dock not switched.
    expect(lastOpts().sessionId).toBe('current-1');
    expect(switchToSession).not.toHaveBeenCalled();
    busy = false;
    await act(async () => { root.render(<VoiceHost key="again" />); });
    await act(async () => { await Promise.resolve(); });
    expect(lastOpts().sessionId).toBe('current-2');
  });
});
