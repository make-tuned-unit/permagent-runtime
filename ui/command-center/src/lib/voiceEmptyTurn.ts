/**
 * An empty or failed transcription is never silent: the owner sees and hears a
 * short "I didn't catch that". Pure helpers so the policy is testable.
 */
export const EMPTY_TURN_TEXT = "I didn't catch that";
export const EMPTY_TURN_NOTICE_MS = 3000;

/** The notice for a `turn_outcome` frame, or null when none is owed. */
export function emptyTurnNotice(outcome: unknown, reason: unknown): string | null {
  if (outcome === 'empty_stt') return EMPTY_TURN_TEXT;
  // A capture too short to be speech is a tap or a click, not a lost sentence.
  if (outcome === 'capture_rejected_malformed') return EMPTY_TURN_TEXT;
  void reason;
  return null;
}

/** Whether the notice is also spoken: only when words were likely lost. */
export function emptyTurnIsSpoken(outcome: unknown, reason: unknown): boolean {
  return outcome === 'empty_stt' && reason === 'finite_signal_no_words';
}

export function speakShort(text: string): void {
  try {
    if (typeof window === 'undefined' || !('speechSynthesis' in window)) return;
    const u = new SpeechSynthesisUtterance(text);
    u.rate = 1.1;
    window.speechSynthesis.speak(u);
  } catch {
    /* visible notice still shows */
  }
}
