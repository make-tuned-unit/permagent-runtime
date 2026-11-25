/**
 * The shared half of the draw-in sparkline: path math and the draw-once hook.
 *
 * The `<svg>` itself stays in each hero (FinanceHero, GrowHero) because the
 * one-icon-system gate counts svg-owning files (oneIconSystem.test.ts); what
 * they used to duplicate lives here: the points of a series inside its box, and
 * "draw in once per id per session, never on a refetch or a tab switch, and not
 * at all under Reduce Motion". Draw with `pathLength={1}`,
 * `strokeDasharray={1}` and `strokeDashoffset={on ? 0 : 1}`, transitioning with
 * `drawTransition()` (stroke-dashoffset only: transform-free).
 */
import { useEffect, useRef, useState } from 'react';
import { duration, ease } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';

const DEFAULT_PAD = 3;

/** Points of a series inside a `w` x `h` box, oldest first; [] under two values. */
export function sparkPoints(series: readonly number[], w: number, h: number, pad = DEFAULT_PAD): { x: number; y: number }[] {
  if (series.length < 2) return [];
  const min = Math.min(...series);
  const max = Math.max(...series);
  const span = max - min || 1;
  const last = series.length - 1;
  return series.map((v, i) => ({
    x: pad + (i / last) * (w - pad * 2),
    y: pad + (h - pad * 2) - ((v - min) / span) * (h - pad * 2),
  }));
}

/** The `points` attribute of the line, and of the closed area under it. */
export function sparkPaths(series: readonly number[], w: number, h: number, pad = DEFAULT_PAD) {
  const pts = sparkPoints(series, w, h, pad);
  if (pts.length === 0) return null;
  const line = pts.map(p => `${p.x.toFixed(1)},${p.y.toFixed(1)}`).join(' ');
  return { pts, line, area: `${pad},${h - pad} ${line} ${w - pad},${h - pad}`, end: pts[pts.length - 1] };
}

const drawn = new Set<string>();

/** True once the line should be drawn: at once if it already played this
 *  session or Reduce Motion is on, else on the next frame after mount. */
export function useDrawIn(id: string, ready: boolean): boolean {
  const { reduceMotion } = useTheme();
  const [on, setOn] = useState(() => reduceMotion || drawn.has(id));
  const armed = useRef(false);
  useEffect(() => {
    if (on || armed.current || !ready) return;
    armed.current = true;
    // Marked drawn only when the frame actually runs, and disarmed on cleanup:
    // a cancelled frame (StrictMode's effect re-run, an id change within the
    // frame) must leave the line able to arm again, not invisible for good.
    const raf = requestAnimationFrame(() => { drawn.add(id); setOn(true); });
    return () => { cancelAnimationFrame(raf); armed.current = false; };
  }, [on, id, ready]);
  return on;
}

/** The transition for the dashoffset and the area fade; none under Reduce Motion. */
export function drawTransition(reduceMotion: boolean, property = 'stroke-dashoffset'): string | undefined {
  return reduceMotion ? undefined : `${property} ${duration.smooth * 2}ms ${ease.out}`;
}
