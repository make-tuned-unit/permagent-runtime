/**
 * RailActivePill: the sliding indicator behind the active rail item.
 *
 * One element, the size of the rail, clipped with `clip-path: inset(... round
 * R)` to the active row. When the active row changes, the clip animates so the
 * pill STRETCHES toward the new row and then settles: the leading edge goes
 * first (~0.35 s) and the trailing edge catches up (~0.55 s). Done with one
 * Web Animations keyframe track (no library): at offset 0.35/0.55 the leading
 * edge has reached the target while the trailing edge has not left, then both
 * are home at 1. The two segments use the token springs (snappy then smooth;
 * a bezier where `linear()` is unsupported). Only `clip-path` animates, a
 * compositor-friendly property, and never layout.
 *
 * Reduce Motion: the clip is set instantly. The first placement never animates.
 *
 * The active row is whichever `.pa-rail-row` carries `aria-current="page"`, so
 * the pill follows any row (workspace, History, Settings) with no wiring. The
 * row's own selected fill is hidden under `html.native-vibrancy` and the pill
 * provides it (index.css); in a browser the pill is `display: none` and the row
 * keeps its own fill, as before.
 */
import { useEffect, useRef } from 'react';
import type { RefObject } from 'react';
import { SPRING_LINEAR, ease, shape } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';

export interface PillRect { top: number; left: number; width: number; height: number }

/** The leading edge arrives at 0.35 s, the trailing edge at 0.55 s (owner's reel direction). */
export const PILL_LEAD_MS = 350;
export const PILL_TRAIL_MS = 550;

const inset = (r: PillRect, w: number, h: number, radius: number) =>
  `inset(${r.top}px ${w - (r.left + r.width)}px ${h - (r.top + r.height)}px ${r.left}px round ${radius}px)`;

/** The three-key track: from, "leading edge home", to. Pure, so it is unit-tested. */
export function pillKeyframes(
  from: PillRect, to: PillRect, railW: number, railH: number, radius: number,
  curves: { lead: string; trail: string },
): Keyframe[] {
  const down = to.top >= from.top;
  // Moving down the bottom edge leads; moving up the top edge leads.
  const mid: PillRect = down
    ? { top: from.top, left: to.left, width: to.width, height: to.top + to.height - from.top }
    : { top: to.top, left: to.left, width: to.width, height: from.top + from.height - to.top };
  return [
    { clipPath: inset(from, railW, railH, radius), offset: 0, easing: curves.lead },
    { clipPath: inset(mid, railW, railH, radius), offset: PILL_LEAD_MS / PILL_TRAIL_MS, easing: curves.trail },
    { clipPath: inset(to, railW, railH, radius), offset: 1 },
  ];
}

function curves(): { lead: string; trail: string } {
  const spring = typeof CSS !== 'undefined' && CSS.supports?.('animation-timing-function', 'linear(0, 1)');
  return spring ? { lead: SPRING_LINEAR.snappy, trail: SPRING_LINEAR.smooth } : { lead: ease.out, trail: ease.out };
}

export function RailActivePill({ railRef }: { railRef: RefObject<HTMLElement> }) {
  const { colors, reduceMotion } = useTheme();
  const elRef = useRef<HTMLDivElement>(null);
  const prev = useRef<PillRect | null>(null);
  const motion = useRef(reduceMotion);
  motion.current = reduceMotion;

  // useEffect, not useLayoutEffect: the rail root's ref is attached AFTER this child's
  // layout effects run, so a layout effect would see a null ref and never retry.
  useEffect(() => {
    const rail = railRef.current; const el = elRef.current;
    if (!rail || !el) return;
    const place = (animate: boolean) => {
      const row = rail.querySelector<HTMLElement>('.pa-rail-row[aria-current="page"]');
      if (!row) { el.style.opacity = '0'; prev.current = null; return; }
      const rr = rail.getBoundingClientRect(); const b = row.getBoundingClientRect();
      const to: PillRect = { top: b.top - rr.top, left: b.left - rr.left, width: b.width, height: b.height };
      const from = prev.current;
      el.style.opacity = '1';
      const end = inset(to, rr.width, rr.height, shape.selection);
      if (animate && from && !motion.current && (from.top !== to.top || from.left !== to.left || from.width !== to.width)
        && typeof el.animate === 'function') {
        el.animate(pillKeyframes(from, to, rr.width, rr.height, shape.selection, curves()), { duration: PILL_TRAIL_MS, fill: 'none' });
      }
      el.style.clipPath = end; // the resting state (also what a finished animation lands on)
      prev.current = to;
    };
    place(false);
    const mo = new MutationObserver(() => place(true));
    // childList too: workspaces arrive after mount, and a row appearing already active is not an attribute change.
    mo.observe(rail, { subtree: true, childList: true, attributes: true, attributeFilter: ['aria-current'] });
    const ro = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(() => place(false));
    ro?.observe(rail);
    return () => { mo.disconnect(); ro?.disconnect(); };
  }, [railRef]);

  return (
    <div
      ref={elRef}
      aria-hidden
      className="pa-rail-pill"
      style={{ position: 'absolute', inset: 0, pointerEvents: 'none', background: colors.cyanSoft, opacity: 0 }}
    />
  );
}
