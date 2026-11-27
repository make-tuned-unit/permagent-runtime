/**
 * Empty transcriptions get a text notice only after a measured voiced attempt.
 * Pure helpers so the policy is testable.
 */
export const EMPTY_TURN_TEXT = "I didn't catch that";
export const EMPTY_TURN_NOTICE_MS = 3000;

/** The notice for a `turn_outcome` frame, or null when none is owed. */
export function emptyTurnNotice(outcome: unknown, reason: unknown): string | null {
  if (outcome === 'empty_stt') return EMPTY_TURN_TEXT;
  void reason;
  return null;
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
}

/** Capture length is never evidence of speech, including deliberate tap turns. */
export function attemptVoicedMs(_trigger: string, measuredVoicedMs: number, _captureMs: number | null): number {
  return Number.isFinite(measuredVoicedMs) ? Math.max(0, measuredVoicedMs) : 0;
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
  if (!(facts.voicedMs >= EMPTY_TURN_MIN_VOICED_MS)) return false;
  if (lastShownAt !== null && now - lastShownAt < EMPTY_TURN_RATE_LIMIT_MS) return false;
  return true;
}
