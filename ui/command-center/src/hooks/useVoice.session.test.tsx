/**
 * @vitest-environment jsdom
 *
 * useVoice — session rebinding (bug-sweep wave 2, HIGH).
 *
 * The voice socket bakes `session_id` into its URL at connect time. The old
 * session-change effect reconnected only in processing/playing/error — in
 * 'ready' (mic active, idle between turns) the old socket survived a
 * conversation switch, so the next push-to-talk landed the utterance in the
 * PREVIOUS session. These tests lock down:
 *   - 'ready'-state rebind (the exact case that was broken): old socket
 *     closed, new socket URL carries the new session id;
 *   - mid-recording switch: the in-flight utterance is DROPPED (no 'stop' is
 *     ever sent to the old session) with a console-visible notice;
 *   - mid-connect switch: the stale connect is superseded (epoch guard) — no
 *     socket bound to the old session survives;
 *   - idle no-op: with voice off, a session switch opens nothing.
 */

import { describe, it, expect, vi, beforeEach, afterEach, type MockInstance } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

const { loadDaemonToken } = vi.hoisted(() => ({
  loadDaemonToken: vi.fn(() => Promise.resolve('tok-test')),
}));

vi.mock('../lib/api', () => ({
  getApiBaseUrl: () => 'http://127.0.0.1:3001',
  loadDaemonToken,
}));

// Imported AFTER the mock is registered (vi.mock is hoisted above imports).
import { useVoice } from './useVoice';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

// ── WebSocket mock ──────────────────────────────────────────────────────────

class MockWebSocket {
  static CONNECTING = 0;
  static OPEN = 1;
  static CLOSING = 2;
  static CLOSED = 3;
  static instances: MockWebSocket[] = [];

  url: string;
  binaryType = 'blob';
  // The hook never uses onopen — it waits for the server 'ready' JSON frame —
  // so the mock is born OPEN and readiness is simulated via serverReady().
  readyState = MockWebSocket.OPEN;
  closed = false;
  sent: unknown[] = [];
  onmessage: ((ev: { data: unknown }) => void) | null = null;
  onerror: (() => void) | null = null;
  onclose: ((ev: { code: number; reason: string; wasClean: boolean }) => void) | null = null;

  constructor(url: string) {
    this.url = url;
    MockWebSocket.instances.push(this);
  }

  send(data: unknown) {
    this.sent.push(data);
  }

  close() {
    this.closed = true;
    this.readyState = MockWebSocket.CLOSED;
  }

  /** Simulate the daemon's `{"type":"ready"}` frame. */
  serverReady() {
    this.onmessage?.({ data: JSON.stringify({ type: 'ready' }) });
  }

  /** JSON frames sent by the client (start/stop control messages). */
  jsonSent(): Array<Record<string, unknown> & { type: string }> {
    return this.sent
      .filter((d): d is string => typeof d === 'string')
      .map(d => JSON.parse(d) as Record<string, unknown> & { type: string });
  }
}

// ── Audio mocks (mic + AudioContext) ────────────────────────────────────────

const createdProcessors: Array<{ disconnect: ReturnType<typeof vi.fn> }> = [];

class MockAudioContext {
  state = 'running';
  destination = {};
  createMediaStreamSource() {
    return { connect: vi.fn() };
  }
  createScriptProcessor() {
    const proc = { connect: vi.fn(), disconnect: vi.fn(), onaudioprocess: null };
    createdProcessors.push(proc);
    return proc;
  }
  createAnalyser() {
    return { connect: vi.fn(), fftSize: 0, smoothingTimeConstant: 0 };
  }
  close() {
    this.state = 'closed';
    return Promise.resolve();
  }
}

const micTrack = { stop: vi.fn() };
const micStream = { getTracks: () => [micTrack] };

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

// ── Hook host ───────────────────────────────────────────────────────────────

type VoiceApi = ReturnType<typeof useVoice>;
const hook: { current: VoiceApi | null } = { current: null };

function Host({ sessionId }: { sessionId?: string }) {
  hook.current = useVoice({ sessionId });
  return null;
}

let container: HTMLDivElement;
let root: Root;
let warnSpy: MockInstance;

function render(sessionId?: string) {
  act(() => root.render(<Host sessionId={sessionId} />));
}

/** Flush pending microtasks + effects (the connect path awaits the token). */
async function flush() {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
  });
}

/** Activate voice and drive the socket to 'ready'. Returns that socket. */
async function activateTo(sessionId: string): Promise<MockWebSocket> {
  render(sessionId);
  act(() => { void hook.current!.activate(); });
  await flush();
  expect(MockWebSocket.instances.length).toBe(1);
  const ws = MockWebSocket.instances[0];
  act(() => ws.serverReady());
  await flush();
  expect(hook.current!.state).toBe('ready');
  return ws;
}

beforeEach(() => {
  MockWebSocket.instances = [];
  hook.current = null;
  loadDaemonToken.mockImplementation(() => Promise.resolve('tok-test'));
  vi.stubGlobal('WebSocket', MockWebSocket);
  vi.stubGlobal('AudioContext', MockAudioContext);
  Object.defineProperty(navigator, 'mediaDevices', {
    configurable: true,
    value: { getUserMedia: vi.fn(() => Promise.resolve(micStream)) },
  });
  warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});
  vi.spyOn(console, 'log').mockImplementation(() => {});
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe('useVoice — session rebinding', () => {
  it('releases a pending start when the voice home is removed before socket readiness', async () => {
    render('removed');
    let activation!: Promise<void>;
    act(() => { activation = hook.current!.activate(); });
    await flush();
    const ws = MockWebSocket.instances[0];
    expect(ws.closed).toBe(false);
    act(() => root.render(null));
    await activation;
    expect(ws.closed).toBe(true);
    ws.serverReady();
    expect(ws.jsonSent()).toEqual([]);
  });

  it('stops a late mic stream from Start A without replacing Start B’s stream', async () => {
    const first = deferred<MediaStream>();
    const second = deferred<MediaStream>();
    const trackA = { stop: vi.fn() };
    const trackB = { stop: vi.fn() };
    const streamA = { getTracks: () => [trackA] } as unknown as MediaStream;
    const streamB = { getTracks: () => [trackB] } as unknown as MediaStream;
    const getUserMedia = vi.fn().mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise);
    Object.defineProperty(navigator, 'mediaDevices', { configurable: true, value: { getUserMedia } });
    render('session-A');

    let activationA!: Promise<void>;
    act(() => { activationA = hook.current!.activate(); });
    act(() => hook.current!.deactivate());
    let activationB!: Promise<void>;
    act(() => { activationB = hook.current!.activate(); });
    expect(getUserMedia).toHaveBeenCalledTimes(2);

    second.resolve(streamB);
    await flush();
    expect(MockWebSocket.instances).toHaveLength(1);
    act(() => MockWebSocket.instances[0].serverReady());
    await flush();
    await act(async () => { await activationB; });
    expect(hook.current!.state).toBe('ready');

    first.resolve(streamA);
    await act(async () => { await activationA; });
    expect(trackA.stop).toHaveBeenCalledOnce();
    expect(trackB.stop).not.toHaveBeenCalled();
    act(() => hook.current!.deactivate());
    expect(trackB.stop).toHaveBeenCalledOnce();
  });

  it('ignores a late microphone failure from Start A after Start B is ready', async () => {
    const first = deferred<MediaStream>();
    const second = deferred<MediaStream>();
    const trackB = { stop: vi.fn() };
    const streamB = { getTracks: () => [trackB] } as unknown as MediaStream;
    const getUserMedia = vi.fn().mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise);
    Object.defineProperty(navigator, 'mediaDevices', { configurable: true, value: { getUserMedia } });
    render('session-B');

    let activationA!: Promise<void>;
    act(() => { activationA = hook.current!.activate(); });
    act(() => hook.current!.deactivate());
    let activationB!: Promise<void>;
    act(() => { activationB = hook.current!.activate(); });
    second.resolve(streamB);
    await flush();
    act(() => MockWebSocket.instances[0].serverReady());
    await flush();
    await act(async () => { await activationB; });
    expect(hook.current!.state).toBe('ready');

    first.reject(new Error('NotAllowedError: stale mic request'));
    await act(async () => { await activationA; });
    expect(hook.current!.state).toBe('ready');
    expect(hook.current!.error).toBeNull();
    expect(trackB.stop).not.toHaveBeenCalled();
  });

  it("sends hello immediately after server ready with null hardware fields", async () => {
    const ws = await activateTo('session-A');
    const hello = ws.jsonSent().find(
      (m): m is Record<string, unknown> & {
        type: 'hello';
        protocol_version: number;
        client: string;
        capture_sample_rate: null;
        capture_channels: null;
        io_buffer_duration_ms: null;
      } => m.type === 'hello',
    );
    expect(hello).toBeDefined();
    if (!hello) throw new Error('missing hello frame');
    expect(hello.protocol_version).toBe(1);
    expect(hello.client).toBe('desktop_voice');
    expect(hello.capture_sample_rate).toBeNull();
    expect(hello.capture_channels).toBeNull();
    expect(hello.io_buffer_duration_ms).toBeNull();
  });

  it('sends V2 start/stop envelope for user-tap turns (with explicit null VAD fields)', async () => {
    const ws = await activateTo('session-A');

    act(() => hook.current!.startRecording());
    act(() => hook.current!.stopRecording());

    const start = ws.jsonSent().find(
      (m): m is Record<string, unknown> & {
        type: 'start';
        turn_id: string;
        trigger: 'user_tap' | 'unknown';
        audio_revision: number;
      } => m.type === 'start',
    );
    expect(start).toBeDefined();
    if (!start) throw new Error('missing start frame');
    expect(start.turn_id).toMatch(/^web-\d+$/);
    expect(start.trigger).toBe('user_tap');
    expect(start.audio_revision).toBe(1);

    const stop = ws.jsonSent().find(
      (m): m is Record<string, unknown> & {
        type: 'stop';
        turn_id: string;
        trigger: 'user_tap' | 'unknown';
        audio_revision: number;
        end_reason: string;
        capture_duration_ms: number;
        vad_noise_floor_rms: null;
        vad_onset_rms: null;
        vad_keepalive_rms: null;
        vad_committed: null;
        vad_voiced_ms: null;
        vad_trailing_silence_ms: null;
        vad_silence_window_ms: null;
        vad_max_turn_ms: null;
        vad_max_keepalive_gap_ms: null;
      } => m.type === 'stop',
    );
    expect(stop).toBeDefined();
    if (!stop) throw new Error('missing stop frame');
    expect(stop.turn_id).toBe(start.turn_id);
    expect(stop.trigger).toBe('user_tap');
    expect(stop.audio_revision).toBe(1);
    expect(stop.end_reason).toBe('user_tap');
    expect(stop.capture_duration_ms).toBeGreaterThanOrEqual(0);
    expect(stop.vad_noise_floor_rms).toBeNull();
    expect(stop.vad_onset_rms).toBeNull();
    expect(stop.vad_keepalive_rms).toBeNull();
    expect(stop.vad_committed).toBeNull();
    expect(stop.vad_voiced_ms).toBeNull();
    expect(stop.vad_trailing_silence_ms).toBeNull();
    expect(stop.vad_silence_window_ms).toBeNull();
    expect(stop.vad_max_turn_ms).toBeNull();
    expect(stop.vad_max_keepalive_gap_ms).toBeNull();
    expect(Object.prototype.hasOwnProperty.call(stop, 'dropped_input_samples')).toBe(false);
  });

  it('sends exactly one wake_start while hands-free activation awaits acknowledgement', async () => {
    render('session-A');
    act(() => { void hook.current!.setHandsFree(true); });
    await flush();

    const ws = MockWebSocket.instances[0];
    act(() => ws.serverReady());
    await flush();

    expect(ws.jsonSent().filter(m => m.type === 'wake_start')).toHaveLength(1);
    expect(hook.current!.handsFree).toBe(true);
  });

  it("rebinds the socket in 'ready' state: old socket closed, new URL carries the new session id (the broken case)", async () => {
    const ws1 = await activateTo('session-A');
    expect(ws1.url).toContain('session_id=session-A');

    render('session-B');
    await flush();

    // Old socket must be gone — it would have routed the next utterance to A.
    expect(ws1.closed).toBe(true);
    expect(MockWebSocket.instances.length).toBe(2);
    const ws2 = MockWebSocket.instances[1];
    expect(ws2.url).toContain('session_id=session-B');
    expect(ws2.url).not.toContain('session-A');

    // And the reconnect completes back to a usable 'ready'.
    act(() => ws2.serverReady());
    await flush();
    expect(hook.current!.state).toBe('ready');
  });

  it('tears the capture down when the server ends it, so processors never stack', async () => {
    // Live 2026-10-15: after the server hit its 15 s cap (error + idle) the
    // processor kept streaming, each new VAD start added another, and every
    // capture hit the cap sooner (7.5 s, 5.0 s, ... 1.3 s).
    const ws = await activateTo('session-A');
    createdProcessors.length = 0;
    act(() => hook.current!.startRecording('vad'));
    expect(hook.current!.state).toBe('recording');
    const first = createdProcessors[createdProcessors.length - 1];
    act(() => {
      ws.onmessage?.({ data: JSON.stringify({ type: 'error', message: 'This recording is too long.' }) });
      ws.onmessage?.({ data: JSON.stringify({ type: 'idle' }) });
    });
    await flush();
    expect(first.disconnect).toHaveBeenCalled();
    expect(hook.current!.state).toBe('ready');
    act(() => hook.current!.startRecording('vad'));
    const recordingProcessors = createdProcessors.filter(p => !p.disconnect.mock.calls.length);
    expect(recordingProcessors.length).toBeLessThanOrEqual(1);
  });

  it('does not reset a fresh recording when the previous error recovery timer fires', async () => {
    vi.useFakeTimers();
    const ws = await activateTo('session-A');
    act(() => {
      ws.onmessage?.({ data: JSON.stringify({ type: 'error', message: 'Recording failed' }) });
      ws.onmessage?.({ data: JSON.stringify({ type: 'idle' }) });
      hook.current!.startRecording();
    });
    expect(hook.current!.state).toBe('recording');
    act(() => { vi.advanceTimersByTime(2100); });
    expect(hook.current!.state).toBe('recording');
  });

  it('never reconnects a previous session over the new socket after a dropped connection', async () => {
    vi.useFakeTimers();
    const first = await activateTo('session-A');
    act(() => { first.onclose?.({ code: 1006, reason: 'Lost connection', wasClean: false }); });
    render('session-B');
    await flush();
    const second = MockWebSocket.instances[1];
    act(() => { second.serverReady(); });
    await flush();
    act(() => { vi.advanceTimersByTime(2100); });
    await flush();
    expect(second.closed).toBe(false);
    expect(MockWebSocket.instances).toHaveLength(2);
    expect(second.url).toContain('session_id=session-B');
  });

  it('drops an in-flight recording on session switch — never sends stop to the old session', async () => {
    const ws1 = await activateTo('session-A');

    act(() => hook.current!.startRecording());
    expect(hook.current!.state).toBe('recording');
    expect(ws1.jsonSent().some(m => m.type === 'start')).toBe(true);

    render('session-B');
    await flush();

    // The utterance was dropped, not committed: no 'stop' ever reached ws1,
    // so the daemon never runs the half-captured turn against session A.
    expect(ws1.jsonSent().some(m => m.type === 'stop')).toBe(false);
    expect(ws1.closed).toBe(true);
    expect(warnSpy).toHaveBeenCalledWith(expect.stringContaining('session changed mid-recording'));

    const ws2 = MockWebSocket.instances[1];
    expect(ws2.url).toContain('session_id=session-B');
  });

  it('supersedes a connect still in flight to the old session (epoch guard)', async () => {
    // Hold every connect at the token await so the switch happens mid-connect.
    const gates: Array<(t: string) => void> = [];
    loadDaemonToken.mockImplementation(
      () => new Promise<string>(res => { gates.push(res); }),
    );

    render('session-A');
    act(() => { void hook.current!.activate(); });
    await flush();
    // Suspended before socket creation — nothing constructed yet.
    expect(MockWebSocket.instances.length).toBe(0);
    expect(hook.current!.state).toBe('connecting');

    render('session-B');
    await flush();
    // Release both held connects; the stale session-A one must abort.
    act(() => gates.forEach(g => g('tok-test')));
    await flush();

    const urls = MockWebSocket.instances.map(w => w.url);
    expect(urls.some(u => u.includes('session_id=session-A'))).toBe(false);
    const open = MockWebSocket.instances.filter(w => !w.closed);
    expect(open.length).toBe(1);
    expect(open[0].url).toContain('session_id=session-B');

    act(() => open[0].serverReady());
    await flush();
    expect(hook.current!.state).toBe('ready');
  });

  it('is a no-op while voice is off — a session switch opens no socket', async () => {
    render('session-A');
    await flush();
    render('session-B');
    await flush();
    expect(MockWebSocket.instances.length).toBe(0);
    expect(hook.current!.state).toBe('idle');
  });
});
