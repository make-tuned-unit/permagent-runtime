/**
 * Speech accents for the orchestrator (design 2.6). The server's word timings
 * carry no stress field, so an accent is a heuristic over what the audio and
 * timings DO say: a word that is long for this segment, at least five letters,
 * and spoken loudly. Pure and deterministic, built once per segment (as
 * buildMouthTrack is), played back against the playback clock.
 *
 * Each accent STARTS `leadMs` before the word's onset so its peak lands on the
 * word, and is a short arm gesture on alternating arms plus a small head nod.
 */
import { activeSegment, type PlaybackSegment } from '../../../lib/voicePlaybackClock';
import { ACCENT } from './agentMotionTokens';

export interface Accent {
  /** Segment-relative ms at which the accent starts (word onset minus the lead). */
  startMs: number;
  /** Segment-relative onset of the accented word. */
  onsetMs: number;
  /** 0 = left arm, 1 = right arm. */
  arm: 0 | 1;
}

export function buildAccentTrack(seg: PlaybackSegment): Accent[] {
  const words = seg.words;
  if (!words.length) return [];
  const durations = words.map(w => w.endMs - w.startMs).sort((a, b) => a - b);
  const threshold = durations[Math.max(0, Math.ceil(durations.length * ACCENT.percentile) - 1)];
  const cap = Math.floor(seg.durationMs / ACCENT.perSpeechMs);
  const track: Accent[] = [];
  let lastOnset = -Infinity;
  for (const w of words) {
    if (track.length >= cap) break;
    if (w.endMs - w.startMs < threshold) continue;
    if (w.word.replace(/[^\p{L}]/gu, '').length < ACCENT.minLetters) continue;
    if (w.startMs - lastOnset < ACCENT.minGapMs) continue;
    if (peakEnergy(seg, w.startMs, w.endMs) < ACCENT.minPeak) continue;
    track.push({ startMs: w.startMs - ACCENT.leadMs, onsetMs: w.startMs, arm: (track.length % 2) as 0 | 1 });
    lastOnset = w.startMs;
  }
  return track;
}

function peakEnergy(seg: PlaybackSegment, fromMs: number, toMs: number): number {
  const env = seg.envelope, bin = seg.binMs;
  if (!env.length || bin <= 0) return 0;
  let peak = 0;
  for (let i = Math.max(0, Math.floor(fromMs / bin)); i <= Math.min(env.length - 1, Math.floor(toMs / bin)); i++) peak = Math.max(peak, env[i]);
  return Math.min(1, peak / seg.reference);
}

const smooth = (x: number) => { const t = Math.min(1, Math.max(0, x)); return t * t * (3 - 2 * t); };

export interface AccentSample { left: number; right: number; pitch: number }
/** Envelope 0..1 of the accents at segment time `tMs`: attack to a peak, then release. No allocation. */
export function accentAt(track: readonly Accent[], tMs: number, out: AccentSample): AccentSample {
  let left = 0, right = 0;
  for (const a of track) {
    const age = tMs - a.startMs;
    if (age < 0) break;
    if (age > ACCENT.attackMs + ACCENT.releaseMs) continue;
    const v = age < ACCENT.attackMs ? smooth(age / ACCENT.attackMs) : 1 - smooth((age - ACCENT.attackMs) / ACCENT.releaseMs);
    if (a.arm === 0) left = Math.max(left, v); else right = Math.max(right, v);
  }
  out.left = left * ACCENT.armX; out.right = right * ACCENT.armX; out.pitch = Math.max(left, right) * ACCENT.pitch;
  return out;
}

const cache = new WeakMap<PlaybackSegment, Accent[]>();
const NONE: AccentSample = { left: 0, right: 0, pitch: 0 };
/** Accent targets for the segment audible at `nowMs` (zeros when nothing is playing). */
export function sampleAccents(nowMs: number, out: AccentSample): AccentSample {
  const seg = activeSegment(nowMs);
  if (!seg) return Object.assign(out, NONE);
  let track = cache.get(seg);
  if (!track) { track = buildAccentTrack(seg); cache.set(seg, track); }
  return accentAt(track, nowMs - seg.startedAtMs, out);
}
