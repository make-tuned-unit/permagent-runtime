/**
 * @vitest-environment jsdom
 *
 * Regression tests for WebKit microphone `OverconstrainedError` ("Invalid
 * constraint"), hands-free activation failure cleanup, and entering text chat
 * mode from Floating Henry's chat pill button.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';
import {
  acquireVoiceMicStream,
  MIC_UNUSABLE_MESSAGE,
  NO_VOICE_MIC_MESSAGE,
  useVoice,
} from './useVoice';
import { FloatHenryHost } from '../components/voice/FloatHenryHost';
import { setFloatActive } from '../lib/floatHenryState';
import { requestFloatChat } from '../lib/voiceHandoff';
import { useCommandCenter } from '../lib/store';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

function makeOverconstrained(): Error {
  return Object.assign(new Error('Invalid constraint'), { name: 'OverconstrainedError' });
}

function makeFakeStream(): MediaStream {
  return {
    getTracks: () => [{ stop: vi.fn(), onended: null, onmute: null, onunmute: null, label: 'USB Mic', readyState: 'live' }],
  } as unknown as MediaStream;
}

describe('acquireVoiceMicStream WebKit constraint handling', () => {
  it('uses preferred VAD constraints on the first call when supported', async () => {
    const stream = makeFakeStream();
    const getUserMedia = vi.fn().mockResolvedValue(stream);
    const got = await acquireVoiceMicStream({ getUserMedia }, 16000);
    expect(got).toBe(stream);
    expect(getUserMedia).toHaveBeenCalledTimes(1);
    expect(getUserMedia).toHaveBeenCalledWith({
      audio: {
        sampleRate: 16000,
        channelCount: 1,
        echoCancellation: true,
        noiseSuppression: true,
        autoGainControl: false,
      },
    });
  });

  it('falls back to relaxed audio constraints when WebKit rejects 16 kHz sampleRate on a 48 kHz microphone', async () => {
    const stream = makeFakeStream();
    const getUserMedia = vi.fn()
      .mockRejectedValueOnce(makeOverconstrained())
      .mockResolvedValueOnce(stream);
    const enumerateDevices = vi.fn().mockResolvedValue([]);
    const got = await acquireVoiceMicStream({ getUserMedia, enumerateDevices }, 16000);
    expect(got).toBe(stream);
    expect(getUserMedia).toHaveBeenCalledTimes(2);
    expect(getUserMedia.mock.calls[1]![0]).toEqual({
      audio: { echoCancellation: true, noiseSuppression: true, autoGainControl: false },
    });
    // An empty pre-permission device list must never short-circuit the attempts.
    expect(enumerateDevices).not.toHaveBeenCalled();
  });

  it('tries every candidate before reporting a missing microphone, and words it from the device list', async () => {
    const getUserMedia = vi.fn().mockRejectedValue(makeOverconstrained());
    const enumerateDevices = vi.fn().mockResolvedValue([
      { kind: 'audiooutput', deviceId: 'speakers' } as MediaDeviceInfo,
    ]);
    await expect(acquireVoiceMicStream({ getUserMedia, enumerateDevices }, 16000)).rejects.toThrow(NO_VOICE_MIC_MESSAGE);
    expect(getUserMedia).toHaveBeenCalledTimes(4);
  });

  it('reports an unusable (not missing) microphone when an input exists but every candidate failed', async () => {
    const getUserMedia = vi.fn().mockRejectedValue(makeOverconstrained());
    const enumerateDevices = vi.fn().mockResolvedValue([{ kind: 'audioinput', deviceId: 'm' } as MediaDeviceInfo]);
    await expect(acquireVoiceMicStream({ getUserMedia, enumerateDevices }, 16000)).rejects.toThrow(MIC_UNUSABLE_MESSAGE);
  });

  it('keeps a permission denial as-is without trying further candidates', async () => {
    const denied = Object.assign(new Error('denied'), { name: 'NotAllowedError' });
    const getUserMedia = vi.fn().mockRejectedValue(denied);
    await expect(acquireVoiceMicStream({ getUserMedia }, 16000)).rejects.toBe(denied);
    expect(getUserMedia).toHaveBeenCalledTimes(1);
  });
});

describe('failed hands-free activation and floating Henry chat entry', () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    localStorage.clear();
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
    vi.restoreAllMocks();
    vi.useRealTimers();
    localStorage.clear();
  });

  it('clears handsFree when initial mic acquisition fails so Chat is not trapped behind VoiceOrb', async () => {
    Object.defineProperty(navigator, 'mediaDevices', {
      configurable: true,
      value: {
        getUserMedia: vi.fn().mockRejectedValue(makeOverconstrained()),
        enumerateDevices: vi.fn().mockResolvedValue([]),
      },
    });

    const hookRef: { current: ReturnType<typeof useVoice> | null } = { current: null };
    function Probe() {
      hookRef.current = useVoice({ sessionId: 'voice-home-test' });
      return null;
    }

    act(() => { root.render(<Probe />); });
    await act(async () => { await hookRef.current!.setHandsFree(true); });

    expect(hookRef.current!.state).toBe('error');
    expect(hookRef.current!.error).toBe(NO_VOICE_MIC_MESSAGE);
    expect(hookRef.current!.handsFree).toBe(false);
  });

  it('keeps the reason a failed activation gave, but a normal End clears any stale fault', async () => {
    Object.defineProperty(navigator, 'mediaDevices', {
      configurable: true,
      value: {
        getUserMedia: vi.fn().mockRejectedValue(Object.assign(new Error('denied'), { name: 'NotAllowedError' })),
        enumerateDevices: vi.fn().mockResolvedValue([]),
      },
    });
    const hookRef: { current: ReturnType<typeof useVoice> | null } = { current: null };
    function Probe() {
      hookRef.current = useVoice({ sessionId: 'voice-stale-error' });
      return null;
    }
    act(() => { root.render(<Probe />); });
    await act(async () => { await hookRef.current!.activate(); });
    expect(hookRef.current!.error).toMatch(/Mic permission denied/);
    await act(async () => { hookRef.current!.deactivate(); });
    expect(hookRef.current!.error).toBeNull();
  });

  it('a late cancel cleanup (keepError) does not erase a newer activation\'s error', async () => {
    Object.defineProperty(navigator, 'mediaDevices', {
      configurable: true,
      value: {
        getUserMedia: vi.fn().mockRejectedValue(Object.assign(new Error('denied'), { name: 'NotAllowedError' })),
        enumerateDevices: vi.fn().mockResolvedValue([]),
      },
    });
    const hookRef: { current: ReturnType<typeof useVoice> | null } = { current: null };
    function Probe() {
      hookRef.current = useVoice({ sessionId: 'voice-keep-error' });
      return null;
    }
    act(() => { root.render(<Probe />); });
    await act(async () => { await hookRef.current!.activate(); }); // push-to-talk failure
    expect(hookRef.current!.error).toMatch(/Mic permission denied/);
    await act(async () => { hookRef.current!.deactivate({ keepError: true }); });
    expect(hookRef.current!.error).toMatch(/Mic permission denied/);
  });

  it('a superseded setHandsFree(true) stays silent when cancelled and immediately re-entered', async () => {
    const stream = makeFakeStream();
    const releases: Array<(s: MediaStream) => void> = [];
    const getUserMedia = vi.fn().mockImplementation(() => new Promise<MediaStream>(res => { releases.push(res); }));
    const audioCtxCtor = vi.fn(() => { throw new Error('VAD monitor started'); });
    vi.stubGlobal('AudioContext', audioCtxCtor);
    Object.defineProperty(navigator, 'mediaDevices', {
      configurable: true,
      value: { getUserMedia, enumerateDevices: vi.fn().mockResolvedValue([]) },
    });
    const hookRef: { current: ReturnType<typeof useVoice> | null } = { current: null };
    function Probe() {
      hookRef.current = useVoice({ sessionId: 'voice-race-test' });
      return null;
    }
    act(() => { root.render(<Probe />); });
    let a!: Promise<void>;
    let b!: Promise<void>;
    await act(async () => {
      a = hookRef.current!.setHandsFree(true);
      await Promise.resolve();
      void hookRef.current!.setHandsFree(false);
      hookRef.current!.deactivate();
      b = hookRef.current!.setHandsFree(true);
      b.catch(() => undefined); // B may legitimately reject if its own VAD stub throws
      await Promise.resolve();
    });
    // The cancelled attempt's stream is stopped; B opened its own acquisition.
    expect(getUserMedia).toHaveBeenCalledTimes(2);
    // B's stream lands first, so a mic stream exists when stale A continues.
    // Old logic would then arm A's VAD monitor on B's stream before B is ready.
    await act(async () => { releases[1]!(makeFakeStream()); await Promise.resolve(); });
    // The AudioContext stub throws, so if stale A armed the monitor, A rejects.
    // (B may legitimately arm its own monitor once ready; that rejection is B's.)
    const bSettled = b.then(() => undefined, () => undefined);
    let aOutcome = 'pending';
    await act(async () => { releases[0]!(stream); aOutcome = await a.then(() => 'silent', e => String(e)); });
    expect(aOutcome).toBe('silent');
    await bSettled;
    expect(hookRef.current!.handsFree).toBe(true);
    vi.unstubAllGlobals();
  });

  it('resets handsFree when push-to-talk activation in flight fails', async () => {
    let fail: (e: Error) => void = () => {};
    const getUserMedia = vi.fn().mockImplementation(() => new Promise<MediaStream>((_, rej) => { fail = rej; }));
    Object.defineProperty(navigator, 'mediaDevices', {
      configurable: true,
      value: { getUserMedia, enumerateDevices: vi.fn().mockResolvedValue([]) },
    });
    const hookRef: { current: ReturnType<typeof useVoice> | null } = { current: null };
    function Probe() {
      hookRef.current = useVoice({ sessionId: 'voice-ptt-test' });
      return null;
    }
    act(() => { root.render(<Probe />); });
    let hf!: Promise<void>;
    await act(async () => {
      void hookRef.current!.activate();
      await Promise.resolve();
      hf = hookRef.current!.setHandsFree(true);
      await Promise.resolve();
    });
    // Joined the in-flight activation: no second getUserMedia.
    expect(getUserMedia).toHaveBeenCalledTimes(1);
    await act(async () => { fail(Object.assign(new Error('denied'), { name: 'NotAllowedError' })); await hf; });
    expect(hookRef.current!.handsFree).toBe(false);
  });

  async function floatChat(state: 'error' | 'ready') {
    vi.useFakeTimers();
    const exitVoice = vi.fn();
    const openChatDock = vi.fn();
    const prevOpenChatDock = useCommandCenter.getState().openChatDock;
    useCommandCenter.setState({
      voiceConversation: {
        state,
        getPlaybackAnalyser: () => null,
        getMicAnalyser: () => null,
        exit: exitVoice,
        wakeHint: null,
      },
      openChatDock,
    } as never);
    try {
      setFloatActive(true);
      act(() => { root.render(<FloatHenryHost />); });
      requestFloatChat();
      await act(async () => { vi.advanceTimersByTime(350); });
      expect(openChatDock).toHaveBeenCalledTimes(1);
      return exitVoice;
    } finally {
      setFloatActive(false);
      useCommandCenter.setState({ voiceConversation: null, openChatDock: prevOpenChatDock } as never);
    }
  }

  it('exits a FAULTED voiceConversation before opening ChatDock from Floating Henry', async () => {
    expect(await floatChat('error')).toHaveBeenCalledTimes(1);
  });

  it('does NOT end a healthy live voice session when Floating Henry opens chat', async () => {
    expect(await floatChat('ready')).not.toHaveBeenCalled();
  });
});
