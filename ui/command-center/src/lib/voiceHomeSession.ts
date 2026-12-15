// The voice-home session: the single persistent, non-coding conversation every
// voice surface (World, Orb, phone, watch) speaks into. Voice must never ride
// whatever chat session is sticky in the dock — that was how a spoken question
// landed in an Auto-mode coding coordinator (V-10).
//
// Resolution: ask the daemon (`GET /api/voice/home-session`). If the daemon
// can't answer, fall back to a fresh PLAIN chat session (never a coding one),
// remembered locally so the fallback is stable until the daemon answers again.

import { api } from './api';

const FALLBACK_KEY = 'permagent-voice-fallback-session-id';

let cached: string | null = null;
let inflight: Promise<string> | null = null;
let cacheRevision = 0;
// Only retain deletion ids for the duration of a pending home lookup.
let removedDuringLookup: Set<string> | null = null;

function readFallback(): string | null {
  try { return localStorage.getItem(FALLBACK_KEY); } catch { return null; }
}
function writeFallback(id: string | null): void {
  try {
    if (id) localStorage.setItem(FALLBACK_KEY, id);
    else localStorage.removeItem(FALLBACK_KEY);
  } catch { /* storage unavailable: the in-memory cache still holds */ }
}

async function resolveOnce(revision: number): Promise<string> {
  try {
    const home = await api.getVoiceHomeSession();
    if (home?.session_id) {
      if (revision === cacheRevision) writeFallback(null);
      return home.session_id;
    }
  } catch { /* fall through to the plain-chat fallback */ }
  const remembered = readFallback();
  if (remembered) return remembered;
  const fresh = await api.createSession();
  if (revision === cacheRevision) writeFallback(fresh.id);
  return fresh.id;
}

/** Resolve (and cache) the voice-home session id. Rejects only if both the
 *  daemon route and the fresh-chat fallback fail; callers retry later. */
export function resolveVoiceHomeSession(): Promise<string> {
  if (cached) return Promise.resolve(cached);
  if (!inflight) {
    const revision = cacheRevision;
    const removed = new Set<string>();
    removedDuringLookup = removed;
    const pending = resolveOnce(revision).then(id => {
      if (removed.has(id)) {
        if (readFallback() === id) writeFallback(null);
        throw new Error('The voice conversation was deleted during setup.');
      }
      // A resolver can finish after an explicit suite-wide session selection.
      // Return its original result to the caller (which may need origin evidence),
      // but never let it repopulate the shared cache or fallback storage.
      if (revision === cacheRevision) cached = id;
      return id;
    });
    let tracked: Promise<string>;
    tracked = pending.finally(() => {
      if (inflight === tracked) {
        inflight = null;
        removedDuringLookup = null;
      }
    });
    inflight = tracked;
  }
  return inflight;
}

/** Forget the cache (a deleted voice session, or tests). */
export function resetVoiceHomeSession(): void {
  ++cacheRevision;
  cached = null;
  inflight = null;
  removedDuringLookup = null;
}

/** A confirmed removal can arrive via both HTTP and the multi-device event stream.
 * Clear a remembered offline fallback even when a different home is in use. */
export function forgetVoiceSession(id: string): boolean {
  removedDuringLookup?.add(id);
  if (readFallback() === id) writeFallback(null);
  if (cached !== id) return false;
  resetVoiceHomeSession();
  return true;
}

/** The suite-wide current chat session (voice follows it too). Same resolver:
 *  daemon first, fresh plain chat as the fallback. */
export const resolveCurrentChatSession = resolveVoiceHomeSession;

/** A `current_chat_session_changed` frame (or a local change) updates the cache
 *  so the next resolve returns the new id without a round trip. */
export function setCachedCurrentChatSession(id: string): void {
  ++cacheRevision;
  cached = id;
}
