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
import { useEffect, useLayoutEffect, useRef, useState } from 'react';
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

/**
 * Measure the sparkline element's real CSS pixel width so the SVG `viewBox` maps
 * 1:1 to screen pixels without `preserveAspectRatio="none"` or
 * `vectorEffect="non-scaling-stroke"`.
 *
 * In WebKit (WKWebView / Safari), combining `preserveAspectRatio="none"` +
 * `vectorEffect="non-scaling-stroke"` + `pathLength={1}` normalizes the dash
 * length in pre-transform user units while stroking in post-transform screen
 * pixels, cutting the stroke short on wide cards and squashing end-cap circles
 * into ovals. Drawing at measured CSS pixel width fixes both.
 */
export function useSparkWidth<T extends Element = SVGSVGElement>(fallback = 240, active = true) {
  const ref = useRef<T | null>(null);
  const [width, setWidth] = useState(fallback);
  // Layout effect: the first real measurement lands before paint, so the marks
  // never show one frame at the fallback width and then snap.
  useLayoutEffect(() => {
    if (!active) return;
    const node = ref.current;
    if (!node) return;
    const read = (rectWidth?: number) => {
      const measured = rectWidth && rectWidth > 0
        ? rectWidth
        : (node as unknown as HTMLElement).clientWidth || node.getBoundingClientRect().width;
      if (measured > 0) setWidth(Math.round(measured));
    };
    read();
    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver((entries) => {
      read(entries[0]?.contentRect.width);
    });
    observer.observe(node);
    return () => observer.disconnect();
  }, [active]);
  return { ref, width };
}

/**
 * True once the initial draw-in animation has finished (or immediately when the
 * sparkline mounted already drawn / under Reduce Motion). Once settled, callers
 * drop `strokeDasharray` so the rendered polyline is a solid, unclipped stroke.
 */
export function useDrawSettled(on: boolean, reduceMotion: boolean): boolean {
  const [settled, setSettled] = useState(() => on || reduceMotion);
  useEffect(() => {
    if (settled) return;
    if (!on) return;
    if (reduceMotion) { setSettled(true); return; }
    const timer = setTimeout(() => setSettled(true), duration.smooth * 2 + 40);
    return () => clearTimeout(timer);
  }, [on, reduceMotion, settled]);
  return settled;
}
