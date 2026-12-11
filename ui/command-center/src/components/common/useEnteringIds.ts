/**
 * useEnteringIds: which rows are NEW to a list and should enter once (live
 * containers, Phase 3, 2026-11-24).
 *
 * The first confirmed list of a scope is a silent baseline: opening the tab,
 * remounting it, or an identical poll never animates a row. A row id that was
 * not in the baseline or any later list enters once (`pa-row-in` on the row),
 * and is remembered for the window so it never enters again (the class
 * is removed once the entrance has played). At most
 * `surfaceMotion.maxAnimatedElements` rows animate at once; the rest simply
 * appear. Reduce Motion is a CSS fade; a hidden window animates nothing.
 *
 * `ids === null` means "not loaded": it changes nothing (a failed refresh is
 * not news and does not reset the baseline).
 */
import { useEffect, useState } from 'react';
import { surfaceMotion } from '../../styles/tokens';
import { readWindowActive } from '../../lib/windowActivity';

const SEEN_MAX = 500;
const scopes = new Map<string, { seeded: boolean; seen: Set<string> }>();

/** Test hook: a fresh window. */
export function resetEnteringIds() { scopes.clear(); }

export function useEnteringIds(scope: string, ids: readonly string[] | null): ReadonlySet<string> {
  const [entering, setEntering] = useState<ReadonlySet<string>>(() => new Set());
  const key = ids ? ids.join('\u0001') : null;
  useEffect(() => {
    if (ids === null) return;
    let s = scopes.get(scope);
    if (!s) { s = { seeded: false, seen: new Set() }; scopes.set(scope, s); }
    const fresh = ids.filter(id => !s!.seen.has(id));
    for (const id of fresh) s.seen.add(id);
    if (s.seen.size > SEEN_MAX) s.seen = new Set([...s.seen].slice(-SEEN_MAX));
    if (!s.seeded) { s.seeded = true; return; }
    if (fresh.length === 0 || !readWindowActive()) return;
    const play = fresh.slice(0, surfaceMotion.maxAnimatedElements);
    setEntering(prev => new Set([...prev, ...play]));
    // Played once: the class comes off, so a row that is hidden and shown again
    // (a tab switch) or re-rendered never replays it.
    setTimeout(() => setEntering(prev => { const n = new Set(prev); for (const id of play) n.delete(id); return n; }), surfaceMotion.attentionEnter + 150);
  }, [scope, key]); // eslint-disable-line react-hooks/exhaustive-deps
  return entering;
}
