/**
 * Drag-ghost motion for the two pointer-driven boards (kanban card drag,
 * dashboard card reorder): motion rules 6, 9 and 10.
 *
 *   ghostPosition       where the ghost's top-left sits for a pointer position:
 *                       transform-ready, and it resists (rubber band) past the
 *                       edge of the window instead of leaving it
 *   createVelocityTracker  pointer samples -> release velocity (px/s, per axis)
 *   useGhostSettle      after the drop the ghost glides to where the card lands,
 *                       on the release spring seeded with that velocity
 *
 * None of it touches drop logic: the callers decide what a drop DOES exactly as
 * before; this only moves a decorative element.
 */
import { useCallback, useEffect, useRef, useState } from 'react';

import { animateSpring, releaseVelocity, rubberBandClamp, type SpringHandle } from './motion';

export interface Point { x: number; y: number }
export interface Size { w: number; h: number }

/**
 * Top-left of the ghost for `pointer` (+ `offset` from pointer to top-left),
 * kept inside `bounds` with a rubber band: inside, exactly the raw position;
 * outside, it moves less than the pointer does (`rubberBand`, dim = ghost size).
 */
export function ghostPosition(pointer: Point, offset: Point, size: Size, bounds: Size): Point {
  return {
    x: rubberBandClamp(pointer.x + offset.x, 0, Math.max(0, bounds.w - size.w), Math.max(1, size.w)),
    y: rubberBandClamp(pointer.y + offset.y, 0, Math.max(0, bounds.h - size.h), Math.max(1, size.h)),
  };
}

export interface VelocityTracker {
  push: (p: Point, t: number) => void;
  /** px/s per axis; zero when the pointer had stopped before `now` (default: the clock). */
  velocity: (now?: number) => Point;
  reset: () => void;
}

export function createVelocityTracker(): VelocityTracker {
  let prev: { p: Point; t: number } | null = null;
  let last: { p: Point; t: number } | null = null;
  return {
    push(p, t) { prev = last; last = { p, t }; },
    velocity(now = typeof performance !== 'undefined' ? performance.now() : undefined) {
      if (!prev || !last) return { x: 0, y: 0 };
      return {
        x: releaseVelocity({ pos: prev.p.x, t: prev.t }, { pos: last.p.x, t: last.t }, now),
        y: releaseVelocity({ pos: prev.p.y, t: prev.t }, { pos: last.p.y, t: last.t }, now),
      };
    },
    reset() { prev = null; last = null; },
  };
}

/**
 * A ghost that outlives the drag by one spring: `start(from, to, velocity)`
 * animates both axes and `position` is the current top-left (null when idle).
 * Instant (no ghost) under reduced motion, which `animateSpring` already honours.
 */
export function useGhostSettle(): { position: Point | null; start: (from: Point, to: Point, v: Point) => void; cancel: () => void } {
  const [position, setPosition] = useState<Point | null>(null);
  const handles = useRef<SpringHandle[]>([]);
  const cancel = useCallback(() => { handles.current.forEach(h => h.cancel()); handles.current = []; }, []);
  useEffect(() => cancel, [cancel]);
  const start = useCallback((from: Point, to: Point, v: Point) => {
    cancel();
    const cur = { ...from };
    let done = 0;
    const finish = () => { if (++done === 2) { handles.current = []; setPosition(null); } };
    setPosition(from);
    handles.current = [
      animateSpring(from.x, to.x, v.x, (x, d) => { cur.x = x; if (d) finish(); else setPosition({ ...cur }); }),
      animateSpring(from.y, to.y, v.y, (y, d) => { cur.y = y; if (d) finish(); else setPosition({ ...cur }); }),
    ];
  }, [cancel]);
  /** A new press takes over: stop the glide and drop the lingering ghost. */
  const stop = useCallback(() => { cancel(); setPosition(null); }, [cancel]);
  return { position, start, cancel: stop };
}
