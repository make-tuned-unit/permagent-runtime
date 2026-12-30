/** What a check of a provider's key says to the person: the same sentences in
 *  the setup assistant and in Settings. */
import type { ProviderCheckResult } from '../../lib/api';

export type CheckTone = 'ok' | 'warn' | 'error';

/** The theme colour of each tone. */
export const TONE_COLOR = { ok: 'success', warn: 'warning', error: 'danger' } as const;

/** Strip the route's "Provider 'x' check failed: " prefix — the person already
 *  knows which provider they picked. */
export function friendlyCheckError(error: unknown): string {
  const message = error instanceof Error ? error.message : String(error);
  const text = message.replace(/^Provider '[^']*' check (?:failed|task failed):\s*/, '').trim() || message;
  return text.charAt(0).toUpperCase() + text.slice(1);
}

/** What went wrong, and what that means for what is stored. */
export function describeFailure(error: unknown, outcome: string): string {
  return `${friendlyCheckError(error).replace(/[.\s]+$/, '')}. ${outcome}`;
}

/** A new key or reference that did not pass, and so was not stored. */
export function describeRejection(error: unknown, hadKey: boolean): string {
  return describeFailure(error, hadKey ? 'Your saved key was not changed.' : 'Nothing was saved.');
}

/** What a finished check says, as one line. `saved`: it was stored just now;
 *  `keyless`: the provider needs no key. */
export function describeCheck(
  result: ProviderCheckResult | undefined,
  { saved = false, keyless = false } = {},
): { tone: 'ok' | 'warn'; text: string } {
  if (!result) {
    return { tone: 'warn', text: `${saved ? 'Saved. ' : ''}This version of the background service can't confirm keys live, so it will be tried on your first message.` };
  }
  if (result.live) return { tone: 'ok', text: `${keyless ? 'Connected' : 'Key works'} · ${result.model}` };
  const lead = saved ? "Saved, but it couldn't be confirmed live" : "Couldn't be confirmed live";
  return { tone: 'warn', text: `${lead}${result.note ? `: ${result.note}` : '.'} You can continue and it will be tried on your first message.` };
}
