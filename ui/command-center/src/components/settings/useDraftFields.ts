import { useState } from 'react';

/** Keep user edits over refreshed values. A save confirms only the fields and
 * values that were actually submitted, even if the user has kept typing. */
export function useDraftFields<T extends object>(base: T) {
  const [edits, setEdits] = useState<Partial<T>>({});
  const values = { ...base, ...edits };
  const dirty = Object.keys(edits).length > 0;
  const change = (patch: Partial<T>) => setEdits(previous => ({ ...previous, ...patch }));
  const saved = () => setEdits(current => {
    const next = { ...current };
    for (const key of Object.keys(edits) as (keyof T)[]) {
      if (Object.is(current[key], edits[key])) delete next[key];
    }
    return next;
  });
  return { values, change, dirty, saved };
}
