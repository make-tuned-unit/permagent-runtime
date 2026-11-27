import { describe, expect, it } from 'vitest';
import {
  EMPTY_TURN_RATE_LIMIT_MS,
  EMPTY_TURN_TEXT,
  emptyTurnNotice,
  attemptVoicedMs,
  isEchoSuspect,
  shouldShowEmptyNotice,
} from './voiceEmptyTurn';
import * as mod from './voiceEmptyTurn';

describe('empty STT notice', () => {
  it('shows a notice for empty_stt, none for short/busy', () => {
    expect(emptyTurnNotice('empty_stt', 'finite_signal_no_words')).toBe(EMPTY_TURN_TEXT);
    expect(emptyTurnNotice('capture_rejected_short', 'short_capture')).toBeNull();
    expect(emptyTurnNotice('stt_busy', 'stt_busy')).toBeNull();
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
