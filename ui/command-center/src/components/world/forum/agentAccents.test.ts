import { describe, expect, it } from 'vitest';
import { ENVELOPE_BIN_MS, type PlaybackSegment, type WordSpan } from '../../../lib/voicePlaybackClock';
import { ACCENT } from './agentMotionTokens';
import { accentAt, buildAccentTrack, type AccentSample } from './agentAccents';

/** A segment of `words` (word, start, end) with envelope 1.0 inside loud words and 0.1 elsewhere. */
function segment(words: [string, number, number][], loud: (w: string) => boolean = () => true, durationMs = 8000): PlaybackSegment {
  const spans: WordSpan[] = words.map(([word, startMs, endMs]) => ({ word, startMs, endMs }));
  const env = new Float32Array(Math.ceil(durationMs / ENVELOPE_BIN_MS)).fill(0.1);
  for (const w of spans) if (loud(w.word)) for (let i = Math.floor(w.startMs / ENVELOPE_BIN_MS); i < Math.ceil(w.endMs / ENVELOPE_BIN_MS); i++) env[i] = 1;
  return { segmentId: 1, startedAtMs: 0, durationMs, text: '', words: spans, envelope: env, binMs: ENVELOPE_BIN_MS, reference: 1 };
}
const WORDS: [string, number, number][] = [
  ['Hello', 0, 450], ['there', 500, 700], ['today', 800, 1300], ['we', 1350, 1450], ['should', 1500, 1900],
  ['consider', 2000, 2700], ['the', 2750, 2850], ['important', 3000, 3800], ['question', 3900, 4600], ['again', 4700, 5000],
];

describe('speech accents', () => {
  it('is deterministic and picks only long, >=5-letter, loud words', () => {
    const seg = segment(WORDS);
    const a = buildAccentTrack(seg), b = buildAccentTrack(seg);
    expect(a).toEqual(b);
    const onsets = a.map(x => x.onsetMs);
    expect(onsets.length).toBeGreaterThan(0);
    for (const o of onsets) { const w = WORDS.find(x => x[1] === o)!; expect(w[0].length).toBeGreaterThanOrEqual(ACCENT.minLetters); }
    expect(onsets).not.toContain(500); // "there": 5 letters but short
  });
  it('skips words that are not loud', () => {
    expect(buildAccentTrack(segment(WORDS, () => false))).toEqual([]);
  });
  it('keeps >=1.2 s between accents and at most one per 2 s of speech', () => {
    const track = buildAccentTrack(segment(WORDS));
    for (let i = 1; i < track.length; i++) expect(track[i].onsetMs - track[i - 1].onsetMs).toBeGreaterThanOrEqual(ACCENT.minGapMs);
    expect(track.length).toBeLessThanOrEqual(Math.floor(8000 / ACCENT.perSpeechMs));
    expect(buildAccentTrack(segment(WORDS, () => true, 1900))).toEqual([]);
  });
  it('starts each accent 120 ms before the word, alternating arms, and peaks on the word', () => {
    const track = buildAccentTrack(segment(WORDS)); expect(track.length).toBeGreaterThan(1);
    for (const [i, a] of track.entries()) { expect(a.startMs).toBe(a.onsetMs - 120); expect(a.arm).toBe(i % 2); }
    const out: AccentSample = { left: 0, right: 0, pitch: 0 }, a = track[0], side = a.arm === 0 ? 'left' : 'right';
    accentAt(track, a.startMs - 1, out); expect(out[side]).toBeCloseTo(0, 9);
    accentAt(track, a.startMs + ACCENT.attackMs, out); expect(out[side]).toBeCloseTo(ACCENT.armX, 6); expect(out.pitch).toBeCloseTo(ACCENT.pitch, 6);
    expect(a.startMs + ACCENT.attackMs).toBeGreaterThan(a.onsetMs - 40); expect(a.startMs + ACCENT.attackMs).toBeLessThanOrEqual(a.onsetMs);
    accentAt(track, a.startMs + ACCENT.attackMs + ACCENT.releaseMs + 1, out); expect(out[side]).toBeCloseTo(0, 9);
  });
  it('has no accents for a segment without word timings', () => {
    const seg = segment([]); expect(buildAccentTrack(seg)).toEqual([]);
  });
});
