import { describe, expect, it } from 'vitest';
import {
  EMPTY_TURN_RATE_LIMIT_MS,
  EMPTY_TURN_TEXT,
  emptyTurnNotice,
  attemptVoicedMs,
  createVoicedPcmMeter,
  isEchoSuspect,
  isVoicedSampleFrame,
  shouldShowEmptyNotice,
} from './voiceEmptyTurn';
import * as mod from './voiceEmptyTurn';

describe('empty STT notice', () => {
  it('shows a notice for empty_stt, none for short/busy', () => {
    expect(emptyTurnNotice('empty_stt', 'finite_signal_no_words')).toBe(EMPTY_TURN_TEXT);
    expect(emptyTurnNotice('capture_rejected_short', 'short_capture')).toBeNull();
    expect(emptyTurnNotice('stt_busy', 'stt_busy')).toBeNull();
  });
  it('honors daemon evidence that an empty capture was silent or malformed', () => {
    for (const reason of ['zero_pcm', 'near_silent_pcm', 'no_frames', 'short_capture', 'malformed_pcm']) {
      expect(emptyTurnNotice('empty_stt', reason)).toBeNull();
    }
    expect(emptyTurnNotice('empty_stt', 'finite_signal_no_words')).toBe(EMPTY_TURN_TEXT);
  });
  it('never speaks from the client: no OS speech voice remains', () => {
    expect('speakShort' in mod).toBe(false);
    expect('emptyTurnIsSpoken' in mod).toBe(false);
  });
});

describe('real failed attempt gate', () => {
  const real = { voicedMs: 900, echoSuspect: false };
  it('noise and blips do not trigger', () => {
    expect(shouldShowEmptyNotice({ voicedMs: 0, echoSuspect: false }, null, 1000)).toBe(false);
    expect(shouldShowEmptyNotice({ voicedMs: 599, echoSuspect: false }, null, 1000)).toBe(false);
    expect(shouldShowEmptyNotice({ voicedMs: NaN, echoSuspect: false }, null, 1000)).toBe(false);
  });
  it('run-on and noise-aborted captures do not trigger even when VAD accumulated speech', () => {
    expect(shouldShowEmptyNotice({ voicedMs: 5000, echoSuspect: false, endReason: 'max_turn' }, null, 1000)).toBe(false);
    expect(shouldShowEmptyNotice({ voicedMs: 5000, echoSuspect: false, endReason: 'noise_abort' }, null, 1000)).toBe(false);
    expect(shouldShowEmptyNotice({ voicedMs: 900, echoSuspect: false, endReason: 'silence' }, null, 1000)).toBe(true);
  });
  it("Henry's echo does not trigger", () => {
    expect(shouldShowEmptyNotice({ voicedMs: 3000, echoSuspect: true }, null, 1000)).toBe(false);
    expect(isEchoSuspect('vad', 'playing', 0, 10_000)).toBe(true);
    expect(isEchoSuspect('barge', 'ready', 0, 100_000)).toBe(true);
    expect(isEchoSuspect('vad', 'ready', 9_000, 10_000)).toBe(true);
    expect(isEchoSuspect('vad', 'ready', 0, 100_000)).toBe(false);
  });
  it('a real empty attempt triggers once, then the 30 s limit holds', () => {
    expect(shouldShowEmptyNotice(real, null, 100_000)).toBe(true);
    expect(shouldShowEmptyNotice(real, 100_000, 100_000 + EMPTY_TURN_RATE_LIMIT_MS - 1)).toBe(false);
    expect(shouldShowEmptyNotice(real, 100_000, 100_000 + EMPTY_TURN_RATE_LIMIT_MS)).toBe(true);
  });
});

describe('tap capture is not voiced duration', () => {
  it.each([0, 599, 600])('uses measured speech (%i ms), regardless of capture length', (voicedMs) => {
    for (const captureMs of [null, 600, 30_000]) {
      const measured = attemptVoicedMs('user_tap', voicedMs, captureMs);
      expect(measured).toBe(voicedMs);
      expect(shouldShowEmptyNotice({ voicedMs: measured, echoSuspect: false }, null, 100_000))
        .toBe(voicedMs >= 600);
    }
  });
  it('requires an empty transcript outcome', () => {
    expect(emptyTurnNotice('capture_rejected_malformed', 'invalid_pcm')).toBeNull();
    expect(emptyTurnNotice('success', null)).toBeNull();
  });
});

describe('sample-based voiced-duration measurement used by tap and VAD captures', () => {
  const harmonicSignal = (sampleRate: number, length: number, offset: number) => {
    const pcm = new Float32Array(length);
    for (let i = 0; i < length; i++) {
      const t = (offset + i) / sampleRate;
      pcm[i] = 0.035 * Math.sin(2 * Math.PI * 200 * t) + 0.015 * Math.sin(2 * Math.PI * 400 * t);
    }
    return pcm;
  };
  const meterForChunks = (sampleRate: number, pcm: Float32Array, chunks: number[]) => {
    const meter = createVoicedPcmMeter(sampleRate, 0.01);
    let offset = 0;
    let index = 0;
    while (offset < pcm.length) {
      const size = chunks[index++ % chunks.length];
      meter.push(pcm.subarray(offset, Math.min(pcm.length, offset + size)));
      offset += size;
    }
    meter.finish();
    return meter.value();
  };

  it('rejects clicks, silence, and deterministic broadband noise', () => {
    const meter = createVoicedPcmMeter(16_000, 0.01);
    for (const offset of [20, 1600, 4000]) {
      const packet = new Float32Array(4096);
      packet[offset] = packet[offset + 1] = packet[offset + 2] = 0.8;
      meter.push(packet);
    }
    meter.push(new Float32Array(4096));
    expect(meter.finish()).toBe(0);

    // Reviewer reproduction: LCG seed 12345, 8 x 4096 at 16kHz.
    let state = 12345;
    const noiseMeter = createVoicedPcmMeter(16_000, 0.01);
    for (let packet = 0; packet < 8; packet++) {
      const noise = new Float32Array(4096);
      for (let i = 0; i < noise.length; i++) {
        state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
        noise[i] = 0.12 * (state / 0x1_0000_0000 - 0.5);
      }
      noiseMeter.push(noise);
    }
    expect(noiseMeter.finish()).toBe(0);
  });

  it.each([16_000, 48_000])('counts exactly 599/600ms harmonic voice at %iHz independent of packetization', (sampleRate) => {
    for (const durationMs of [599, 600]) {
      const pcm = harmonicSignal(sampleRate, sampleRate * durationMs / 1000, 0);
      const regular = meterForChunks(sampleRate, pcm, [4096]);
      const fragmented = meterForChunks(sampleRate, pcm, [137, 997, 2048, 61]);
      expect(regular).toBeCloseTo(durationMs, 5);
      expect(fragmented).toBeCloseTo(durationMs, 5);
      expect(shouldShowEmptyNotice({ voicedMs: fragmented, echoSuspect: false }, null, 1000)).toBe(durationMs >= 600);
    }
    expect(isVoicedSampleFrame(Number.NaN, true, 0.01)).toBe(false);
  });

  it('does not carry partial audio between captures', () => {
    const first = createVoicedPcmMeter(16_000, 0.01);
    first.push(harmonicSignal(16_000, 160, 0));
    expect(first.finish()).toBe(10);
    const next = createVoicedPcmMeter(16_000, 0.01);
    next.push(new Float32Array(160));
    expect(next.finish()).toBe(0);
  });
});
