/**
 * Which decision the Home hero is showing right now (live containers, 2026-11-24).
 *
 * The hero tells ONE decision's story in full; "Waiting for you" lists the rest.
 * The two are separate cards in a movable grid, so the hero publishes the id it
 * leads with here and the card leaves that one out of its tiles (a decision is
 * never shown twice on one screen). Nothing published means nothing excluded:
 * a card with no hero above it lists every decision.
 */
import { useEffect, useSyncExternalStore } from 'react';

let current: string | null = null;
const listeners = new Set<() => void>();

function set(id: string | null) {
  if (current === id) return;
  current = id;
  for (const l of [...listeners]) l();
}

const subscribe = (l: () => void) => { listeners.add(l); return () => { listeners.delete(l); }; };

/** The decision id the hero leads with, or null. */
export function useHeroDecisionId(): string | null {
  return useSyncExternalStore(subscribe, () => current, () => null);
}

/** Called by the hero's owner: publishes while mounted, clears on unmount. */
export function usePublishHeroDecision(id: string | null): void {
  useEffect(() => {
    set(id);
    return () => { if (current === id) set(null); };
  }, [id]);
}

/** Test hook. */
export function resetHeroDecision() { set(null); }
