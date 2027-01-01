/**
 * @vitest-environment jsdom
 *
 * useDictation — a dictation is kept until its words are delivered. Faked only
 * at the edges: the microphone, Web Audio and the upload.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';

const { transcribeAudio } = vi.hoisted(() => ({ transcribeAudio: vi.fn() }));
vi.mock('../lib/api', () => ({ api: { transcribeAudio } }));
vi.mock('../lib/emitActivity', () => ({ emitActivity: vi.fn() }));

import { MAX_PART_BYTES, useDictation } from './useDictation';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const DEVICE_RATE = 48000;
/** A part limit small enough for a test: 1000 samples behind the WAV header. */
const SMALL_PART = 44 + 2 * 1000;

class FakeTrack { stopped = false; stop() { this.stopped = true; } }
let tracks: FakeTrack[] = [];
function newStream() {
  const track = new FakeTrack();
  tracks.push(track);
  return { getTracks: () => [track] };
}
const getUserMedia = vi.fn();

type FakeProcessor = { onaudioprocess: ((e: unknown) => void) | null; connect: () => void; disconnect: () => void };
let proc: FakeProcessor | null = null;
let refuseRate = false;

class FakeAudioContext {
  sampleRate: number;
  state = 'running';
  destination = {};
  constructor(options?: { sampleRate?: number }) {
    if (options?.sampleRate && refuseRate) throw new Error('rate not supported');
    this.sampleRate = options?.sampleRate ?? DEVICE_RATE;
  }
  createMediaStreamSource() { return { connect: () => {} }; }
  createScriptProcessor() {
    proc = { onaudioprocess: null, connect: () => {}, disconnect: () => {} };
    return proc;
  }
  close() { this.state = 'closed'; return Promise.resolve(); }
}

const onText = vi.fn();
let hook: ReturnType<typeof useDictation>;
let root: Root;
let mounted = false;

function Probe({ maxPartBytes }: { maxPartBytes?: number }) {
  hook = useDictation(onText, maxPartBytes);
  return null;
}

function mount(maxPartBytes?: number) {
  root = createRoot(document.createElement('div'));
  act(() => root.render(<Probe maxPartBytes={maxPartBytes} />));
  mounted = true;
}

function unmount() {
  if (mounted) act(() => root.unmount());
  mounted = false;
}

/** Run a hook action and let everything it queued finish. */
async function run(action: () => unknown) {
  await act(async () => {
    action();
    for (let turn = 0; turn < 5; turn += 1) await new Promise(r => setTimeout(r, 0));
  });
}

function speak(samples: number, level = 0.5) {
  act(() => proc!.onaudioprocess!({ inputBuffer: { getChannelData: () => new Float32Array(samples).fill(level) } }));
}

/** Record `samples` and stop, which sends them. */
async function dictate(samples = 100) {
  await run(() => hook.toggle());
  speak(samples);
  await run(() => hook.toggle());
}

const sent = (call: number) => transcribeAudio.mock.calls[call][0] as Blob;

function wavOf(blob: Blob): Promise<DataView> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(new DataView(reader.result as ArrayBuffer));
    reader.onerror = () => reject(reader.error);
    reader.readAsArrayBuffer(blob);
  });
}
const rateOf = async (blob: Blob) => (await wavOf(blob)).getUint32(24, true);
const levelOf = async (blob: Blob) => (await wavOf(blob)).getInt16(44, true) / 0x7fff;

beforeEach(() => {
  tracks = [];
  proc = null;
  refuseRate = false;
  onText.mockReset();
  transcribeAudio.mockReset();
  getUserMedia.mockReset().mockImplementation(async () => newStream());
  Object.defineProperty(navigator, 'mediaDevices', { value: { getUserMedia }, configurable: true });
  vi.stubGlobal('AudioContext', FakeAudioContext);
});

afterEach(() => {
  unmount();
  vi.unstubAllGlobals();
});

describe('what is sent', () => {
  it('records at 16 kHz', async () => {
    transcribeAudio.mockResolvedValue({ text: 'hello' });
    mount();
    await dictate();
    expect(await rateOf(sent(0))).toBe(16000);
    expect(onText).toHaveBeenCalledExactlyOnceWith('hello');
    expect(hook.state).toBe('idle');
  });

  it("says the device's real rate when 16 kHz is refused", async () => {
    refuseRate = true;
    transcribeAudio.mockResolvedValue({ text: 'hello' });
    mount();
    await dictate();
    expect(await rateOf(sent(0))).toBe(DEVICE_RATE);
  });

  it('sends a clip over the limit in parts, and joins the words in order', async () => {
    transcribeAudio
      .mockResolvedValueOnce({ text: ' one ' })
      .mockResolvedValueOnce({ text: 'two' })
      .mockResolvedValueOnce({ text: 'three' });
    mount(SMALL_PART);
    await run(() => hook.toggle());
    speak(1000, 0.1);
    speak(1000, 0.2);
    speak(500, 0.3);
    await run(() => hook.toggle());

    expect(transcribeAudio).toHaveBeenCalledTimes(3);
    expect([0, 1, 2].map(i => sent(i).size)).toEqual([SMALL_PART, SMALL_PART, 44 + 2 * 500]);
    expect(await levelOf(sent(0))).toBeCloseTo(0.1, 3);
    expect(await levelOf(sent(1))).toBeCloseTo(0.2, 3);
    expect(await levelOf(sent(2))).toBeCloseTo(0.3, 3);
    expect(onText).toHaveBeenCalledExactlyOnceWith('one two three');
  });

  it("keeps every part below the daemon's 25 MiB", () => {
    expect(MAX_PART_BYTES).toBeLessThan(25 * 1024 * 1024);
  });
});

describe('a failed upload', () => {
  it('keeps the audio, and retry delivers the words once', async () => {
    transcribeAudio.mockRejectedValueOnce(new Error('Load failed')).mockResolvedValue({ text: 'hello' });
    mount();
    await dictate();
    expect(hook.state).toBe('unsent');
    expect(hook.error).toBe('Load failed');
    expect(onText).not.toHaveBeenCalled();

    // A double click arrives before the hook has rendered again.
    await run(() => { void hook.retry(); void hook.retry(); });
    expect(transcribeAudio).toHaveBeenCalledTimes(2);
    expect(sent(1)).toBe(sent(0));
    expect(onText).toHaveBeenCalledExactlyOnceWith('hello');
    expect(hook.state).toBe('idle');
    expect(hook.error).toBeNull();
  });

  it('sends only the part that failed again', async () => {
    transcribeAudio
      .mockResolvedValueOnce({ text: 'one' })
      .mockRejectedValueOnce(new Error('Load failed'))
      .mockResolvedValueOnce({ text: 'two' })
      .mockResolvedValueOnce({ text: 'three' });
    mount(SMALL_PART);
    await dictate(2500);
    expect(hook.state).toBe('unsent');
    expect(transcribeAudio).toHaveBeenCalledTimes(2);

    await run(() => hook.retry());
    expect(transcribeAudio).toHaveBeenCalledTimes(4);
    expect(sent(2)).toBe(sent(1));
    expect(onText).toHaveBeenCalledExactlyOnceWith('one two three');
  });

  it('keeps a recording in which nothing was understood', async () => {
    transcribeAudio.mockResolvedValueOnce({ text: '  ' }).mockResolvedValueOnce({ text: 'hello' });
    mount();
    await dictate();
    expect(hook.state).toBe('unsent');
    expect(hook.error).toBe("Didn't catch anything");

    await run(() => hook.retry());
    expect(onText).toHaveBeenCalledExactlyOnceWith('hello');
  });

  it('is not replaced by a second start', async () => {
    transcribeAudio.mockRejectedValueOnce(new Error('Load failed')).mockResolvedValue({ text: 'first' });
    mount();
    await dictate();
    await run(() => hook.toggle());
    expect(getUserMedia).toHaveBeenCalledTimes(1);
    expect(hook.state).toBe('unsent');

    await run(() => hook.retry());
    expect(onText).toHaveBeenCalledExactlyOnceWith('first');
  });

  it('is dropped by discard, and the next recording starts clean', async () => {
    transcribeAudio.mockRejectedValueOnce(new Error('Load failed')).mockResolvedValue({ text: 'second' });
    mount();
    await dictate();
    await run(() => hook.discard());
    expect(hook.state).toBe('idle');
    expect(hook.error).toBeNull();
    await run(() => hook.retry());
    expect(transcribeAudio).toHaveBeenCalledTimes(1);

    await dictate();
    expect(onText).toHaveBeenCalledExactlyOnceWith('second');
  });
});

describe('unmounting', () => {
  it('releases the microphone', async () => {
    mount();
    await run(() => hook.toggle());
    expect(tracks.map(t => t.stopped)).toEqual([false]);
    unmount();
    expect(tracks.map(t => t.stopped)).toEqual([true]);
  });

  it('releases a microphone that is granted afterwards', async () => {
    let grant!: () => void;
    getUserMedia.mockImplementation(() => new Promise(resolve => { grant = () => resolve(newStream()); }));
    mount();
    await run(() => hook.toggle());
    unmount();
    await run(() => grant());
    expect(tracks.map(t => t.stopped)).toEqual([true]);
  });
});
