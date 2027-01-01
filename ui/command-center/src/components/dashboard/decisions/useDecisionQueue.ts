import { useCallback, useMemo, useState } from 'react';
import type { Decision } from './types';

/** D1 presentation order only; never changes server ranking or answers. */
export function useDecisionQueue({ decisions, focusedId: initialId = null }: {
  decisions: Decision[];
  focusedId?: string | null;
}) {
  const [deferred, setDeferred] = useState<Set<string>>(() => new Set());
  // "Later" lasts until anything new arrives (Linear's snooze-until-activity):
  // a decision id this queue has never seen clears every deferral.
  const [seen, setSeen] = useState<Set<string>>(() => new Set(decisions.map(d => d.id)));
  const fresh = decisions.filter(d => !seen.has(d.id));
  if (fresh.length > 0) {
    setSeen(new Set([...seen, ...fresh.map(d => d.id)]));
    if (deferred.size > 0) setDeferred(new Set());
  }
  const ordered = useMemo(() => {
    const deferredOrder = new Map<string, number>();
    let order = 0;
    for (const id of deferred) deferredOrder.set(id, order++);
    const createdAt = new Map<string, number>();
    for (const d of decisions) createdAt.set(d.id, Date.parse(d.created_at) || 0);
    return [...decisions].sort((a, b) => {
      const aDef = deferredOrder.get(a.id);
      const bDef = deferredOrder.get(b.id);
      if (aDef !== undefined && bDef !== undefined) return aDef - bDef;
      const tail = Number(aDef !== undefined) - Number(bDef !== undefined);
      const time = (createdAt.get(a.id) ?? 0) - (createdAt.get(b.id) ?? 0);
      return tail || b.tier - a.tier || time || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0);
    });
  }, [decisions, deferred]);
  const ids = useMemo(() => ordered.map(d => d.id), [ordered]);
  const [state, setState] = useState<{ ids: string[]; id: string | null }>(() => ({
    ids, id: initialId && ids.includes(initialId) ? initialId : ids[0] ?? null,
  }));
  let focusedId = state.id;
  if (state.ids.join('\0') !== ids.join('\0')) {
    if (focusedId && !ids.includes(focusedId)) {
      const index = state.ids.indexOf(focusedId);
      focusedId = state.ids.slice(index + 1).find(id => ids.includes(id))
        ?? state.ids.slice(0, index).reverse().find(id => ids.includes(id)) ?? null;
    } else if (!focusedId && state.ids.length === 0) {
      focusedId = ids[0] ?? null;
    }
    setState({ ids, id: focusedId });
  }
  const index = focusedId ? ids.indexOf(focusedId) : -1;
  const focus = useCallback((id: string) => {
    if (ids.includes(id)) setState({ ids, id });
  }, [ids]);
  const next = useCallback(() => {
    if (index >= 0 && index + 1 < ids.length) focus(ids[index + 1]);
  }, [index, ids, focus]);
  const prev = useCallback(() => {
    if (index > 0) focus(ids[index - 1]);
  }, [index, ids, focus]);
  const later = useCallback(() => {
    if (!focusedId) return;
    const id = focusedId;
    setDeferred(previous => new Set([...previous].filter(candidate => candidate !== id).concat(id)));
    const nextId = ids[index + 1] ?? ids.find(candidate => candidate !== id);
    if (nextId) focus(nextId);
  }, [focusedId, ids, index, focus]);
  const position = useMemo(
    () => (index < 0 ? null : { index, total: ids.length }),
    [index, ids.length],
  );
  return useMemo(() => ({
    ordered, focusedId, position, deferred, focus, next, prev, later,
  }), [ordered, focusedId, position, deferred, focus, next, prev, later]);
}
