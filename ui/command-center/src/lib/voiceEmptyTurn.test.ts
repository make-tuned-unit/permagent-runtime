import { describe, expect, it } from 'vitest';
import { emptyTurnIsSpoken, emptyTurnNotice, EMPTY_TURN_TEXT } from './voiceEmptyTurn';

describe('empty STT turns are never silent', () => {
  it('shows a notice for empty_stt', () => {
    expect(emptyTurnNotice('empty_stt', 'finite_signal_no_words')).toBe(EMPTY_TURN_TEXT);
    expect(emptyTurnNotice('empty_stt', 'near_silent_pcm')).toBe(EMPTY_TURN_TEXT);
  });
  it('speaks it only when words were likely lost', () => {
    expect(emptyTurnIsSpoken('empty_stt', 'finite_signal_no_words')).toBe(true);
    expect(emptyTurnIsSpoken('empty_stt', 'near_silent_pcm')).toBe(false);
  });
  it('owes nothing for a short capture or busy STT', () => {
    expect(emptyTurnNotice('capture_rejected_short', 'short_capture')).toBeNull();
    expect(emptyTurnNotice('stt_busy', 'stt_busy')).toBeNull();
  });
});
