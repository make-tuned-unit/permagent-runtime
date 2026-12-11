/**
 * Empty transcriptions get a text notice only after a measured voiced attempt.
 * Pure helpers so the policy is testable.
 */
export const EMPTY_TURN_TEXT = "I didn't catch that";
export const EMPTY_TURN_NOTICE_MS = 3000;

/** The notice for a `turn_outcome` frame, or null when none is owed. */
export function emptyTurnNotice(outcome: unknown, reason: unknown): string | null {
  if (outcome !== 'empty_stt') return null;
  // The daemon distinguishes silence/no frames from finite audio that simply
  // did not decode to words. Only the latter is a failed voiced attempt.
  if (reason === 'zero_pcm' || reason === 'near_silent_pcm' || reason === 'no_frames'
    || reason === 'short_capture' || reason === 'malformed_pcm') return null;
  return EMPTY_TURN_TEXT;
}

/** A failed attempt needs this much real voiced audio (mic above the keepalive floor). */
export const EMPTY_TURN_MIN_VOICED_MS = 600;
/** At most one notice per window. */
export const EMPTY_TURN_RATE_LIMIT_MS = 30_000;
/** Mic audio this soon after Henry stopped talking is probably his echo. */
export const EMPTY_TURN_ECHO_TAIL_MS = 1500;

export interface EmptyTurnFacts {
  /** Voiced ms actually measured in the capture (seed excluded). */
  voicedMs: number;
  /** The capture opened while Henry was speaking, via barge-in, or in his echo tail. */
  echoSuspect: boolean;
  /** Run-on and noise aborts describe room sound, not an intentional attempt. */
  endReason?: string | null;
}

/** Capture length is never evidence of speech, including deliberate tap turns. */
export function attemptVoicedMs(_trigger: string, measuredVoicedMs: number, _captureMs: number | null): number {
  return Number.isFinite(measuredVoicedMs) ? Math.max(0, measuredVoicedMs) : 0;
}

/** A sample frame counts only when both its level and spectral voice veto pass. */
export function isVoicedSampleFrame(rms: number, spectrumVoice: boolean, floor = 0.01): boolean {
  return Number.isFinite(rms) && rms > floor && spectrumVoice;
}

export interface VoicedPcmMeter {
  /** Add a PCM packet; returned milliseconds include all prior packets. */
  push(samples: ArrayLike<number>): number;
  /** Classify a final partial frame (at least 10ms) and seal this capture. */
  finish(): number;
  /** Current qualifying PCM duration, excluding any unclassified carry. */
  value(): number;
}

/**
 * Per-capture PCM meter. Carries fractional 20ms frames across packet
 * boundaries and combines sustained energy, spectral tilt and normalized
 * pitch-period autocorrelation. This is deliberately separate from the
 * endpointing/VAD counters and never uses elapsed wall-clock time.
 */
export function createVoicedPcmMeter(sampleRate: number, floor = 0.01): VoicedPcmMeter {
  const frameSize = Math.max(1, Math.round(sampleRate * 0.02));
  const minimumFinalSize = Math.max(1, Math.round(sampleRate * 0.01));
  let carry = new Float32Array(0);
  let voicedMs = 0;
  let sealed = false;

  const isVoicedFrame = (frame: Float32Array): boolean => {
    const n = frame.length;
    if (n < minimumFinalSize) return false;
    let mean = 0;
    let squares = 0;
    let active = 0;
    for (const sample of frame) {
      if (!Number.isFinite(sample)) return false;
      mean += sample;
      squares += sample * sample;
      if (Math.abs(sample) > floor) active++;
    }
    mean /= n;
    const rms = Math.sqrt(squares / n);
    if (!isVoicedSampleFrame(rms, true, floor) || active / n < 0.35) return false;
    const windowed = new Float64Array(n);
    const windowScale = 2 * Math.PI / Math.max(1, n - 1);
    for (let i = 0; i < n; i++) {
      windowed[i] = (frame[i] - mean) * (0.5 - 0.5 * Math.cos(windowScale * i));
    }

    // Local Goertzel energy estimates provide a low/high spectral tilt. Keep
    // enough bins to avoid making the decision from one conveniently placed
    // tone, and scale bins by physical frequency for 16/48kHz devices.
    const lowHz = [100, 200, 300, 500, 800, 1200].filter(hz => hz < sampleRate * 0.45);
    const highHz = [3000, 4000, 5000, 6000].filter(hz => hz < sampleRate * 0.45);
    if (lowHz.length < 3 || highHz.length < 2) return false;
    const powerAt = (hz: number): number => {
      const coefficient = 2 * Math.cos(2 * Math.PI * hz / sampleRate);
      let s1 = 0;
      let s2 = 0;
      for (let i = 0; i < n; i++) {
        const s0 = windowed[i] + coefficient * s1 - s2;
        s2 = s1;
        s1 = s0;
      }
      return Math.max(0, s1 * s1 + s2 * s2 - coefficient * s1 * s2);
    };
    const averagePower = (bins: number[]) => bins.reduce((sum, hz) => sum + powerAt(hz), 0) / bins.length;
    const lowPower = averagePower(lowHz);
    const highPower = averagePower(highHz);
    if (!(lowPower > 1e-12 && lowPower >= highPower * 1.08)) return false;

    // Normalized autocorrelation at 75–400 Hz rejects stationary broadband
    // noise, whose low/high energy ratio can wander above one by chance.
    const stride = Math.max(1, Math.round(sampleRate / 8000));
    const down = new Float64Array(Math.ceil(n / stride));
    let downMean = 0;
    for (let i = 0, j = 0; i < n; i += stride, j++) {
      down[j] = frame[i] - mean;
      downMean += down[j];
    }
    downMean /= down.length;
    for (let i = 0; i < down.length; i++) down[i] -= downMean;
    const minLag = Math.max(2, Math.round(8000 / 400));
    const maxLag = Math.min(Math.floor(8000 / 75), Math.floor(down.length * 0.65));
    let periodicity = 0;
    for (let lag = minLag; lag <= maxLag; lag++) {
      let cross = 0;
      let left = 0;
      let right = 0;
      for (let i = 0; i + lag < down.length; i++) {
        const a = down[i];
        const b = down[i + lag];
        cross += a * b;
        left += a * a;
        right += b * b;
      }
      const denom = Math.sqrt(left * right);
      if (denom > 1e-12) periodicity = Math.max(periodicity, cross / denom);
    }
    return periodicity >= 0.55;
  };

  const consume = (frame: Float32Array) => {
    if (isVoicedFrame(frame)) voicedMs += frame.length / sampleRate * 1000;
  };
  return {
    push(samples) {
      if (sealed || !Number.isFinite(sampleRate) || sampleRate <= 0 || !samples.length) return voicedMs;
      const joined = new Float32Array(carry.length + samples.length);
      joined.set(carry);
      for (let i = 0; i < samples.length; i++) joined[carry.length + i] = samples[i];
      let offset = 0;
      while (offset + frameSize <= joined.length) {
        consume(joined.subarray(offset, offset + frameSize));
        offset += frameSize;
      }
      carry = joined.slice(offset);
      return voicedMs;
    },
    finish() {
      if (sealed) return voicedMs;
      sealed = true;
      if (carry.length >= minimumFinalSize) consume(carry);
      carry = new Float32Array(0);
      return voicedMs;
    },
    value: () => voicedMs,
  };
}

export function isEchoSuspect(
  trigger: string,
  state: string,
  lastPlayingAt: number,
  now: number,
): boolean {
  return trigger === 'barge' || state === 'playing' || now - lastPlayingAt < EMPTY_TURN_ECHO_TAIL_MS;
}

/**
 * Whether an empty transcript is a REAL failed attempt worth telling the owner
 * about: enough voiced audio, not Henry's echo, not inside the rate limit.
 * Text only. The hub already speaks a policy-gated recovery in Henry's own
 * Kokoro voice, so the client never speaks (no OS `speechSynthesis` voice).
 */
export function shouldShowEmptyNotice(
  facts: EmptyTurnFacts,
  lastShownAt: number | null,
  now: number,
): boolean {
  if (facts.echoSuspect) return false;
  if (facts.endReason === 'max_turn' || facts.endReason === 'noise_abort') return false;
  if (!(facts.voicedMs >= EMPTY_TURN_MIN_VOICED_MS)) return false;
  if (lastShownAt !== null && now - lastShownAt < EMPTY_TURN_RATE_LIMIT_MS) return false;
  return true;
}
