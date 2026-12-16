import type { VoiceState } from '../../hooks/useVoice';

/** The detached window can receive an unfamiliar state from another version. */
export function voiceStateLabel(state: string): string {
  switch (state) {
    case 'connecting': return 'Connecting';
    case 'ready':
    case 'recording': return 'Listening';
    case 'processing': return 'Waiting for a reply';
    case 'playing': return 'Speaking';
    case 'error': return 'Voice unavailable';
    default: return 'Voice disconnected';
  }
}

/** Compact hands-free status without implying bare speech can open a gated turn. */
export function handsFreeStatusLabel(
  state: VoiceState,
  gatedWakePhrase?: string | null,
): string {
  if (state === 'ready') return gatedWakePhrase ? `Say “${gatedWakePhrase}”` : 'Hands-free';
  return voiceStateLabel(state);
}
