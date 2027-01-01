import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { surfaceMotion } from '../../styles/tokens';

/** How long a released answer carries its entrance class. */
const RELEASE_MS = surfaceMotion.attentionEnter + 150;

/** Rows whose withheld prose has just been let out (the turn ended). They get
 *  the row entrance on the very render that shows them: the answer arrives in
 *  one piece with a subtle entrance, never a frame at full strength first.
 *
 *  Derived during render from the previous render's held ids, so there is no
 *  effect-then-state lag; the class stays for the entrance and then comes off. */
export function useReleasedIds(held: ReadonlySet<string>): ReadonlySet<string> {
  const previous = useRef(held);
  const expiry = useRef(new Map<string, number>());
  const [, tick] = useState(0);
  const now = Date.now();
  if (previous.current !== held) {
    for (const id of previous.current) if (!held.has(id)) expiry.current.set(id, now + RELEASE_MS);
  }
  useLayoutEffect(() => { previous.current = held; });
  const live = [...expiry.current].filter(([, until]) => until > now).map(([id]) => id);
  const key = live.join('\u0001');
  const released = useMemo(() => new Set(live), [key]); // eslint-disable-line react-hooks/exhaustive-deps
  useEffect(() => {
    if (live.length === 0) { expiry.current.clear(); return; }
    const timer = setTimeout(() => tick(n => n + 1), RELEASE_MS + 20);
    return () => clearTimeout(timer);
  }, [key]); // eslint-disable-line react-hooks/exhaustive-deps
  return released;
}
