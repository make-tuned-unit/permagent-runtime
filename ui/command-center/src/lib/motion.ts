/**
 * Motion utilities for the owner's ten rules (docs/design/MOTION_RULES_2026-11-18.md).
 * Pure where possible, so each is unit-tested without a browser: `motion.test.ts`.
 * The numbers live in `styles/tokens.ts`; the CSS half is the `MOTION RULES`
 * blocks of `index.css`.
 *
 *   rubberBand            rule 10 - resistance past the end of a range
 *   springStep / animateSpring  rule 9 - release carries the gesture's velocity
 *   useShake              rule 3  - one horizontal shake on a failed submit
 *   useDirection          rule 4  - forward/back from the previous index
 *   switchThemeInstantly  rule 7  - a theme flip lands on one frame
 *   createTooltipGroup    rule 8  - first tip waits, a neighbour shows at once
 */
import { useCallback, useRef } from 'react';
import type { RefObject } from 'react';

import { releaseSpring, rubberBandC, tooltipDelay, tooltipSkip } from '../styles/tokens';

// ── Rule 10: rubber band ─────────────────────────────────────────────────

/**
 * How far the content actually moves when the pointer is `overshoot` px past
 * the end of a range `dim` px long: `(1 - 1 / (overshoot * c / dim + 1)) * dim`.
 * Zero at zero, strictly increasing, and approaching `dim` (never reaching it)
 * however far you pull. Negative overshoot (past the start) mirrors.
 */
export function rubberBand(overshoot: number, dim: number, c: number = rubberBandC): number {
  if (!(dim > 0) || !Number.isFinite(overshoot) || overshoot === 0) return 0;
  const sign = overshoot < 0 ? -1 : 1;
  const o = Math.abs(overshoot);
  return sign * (1 - 1 / ((o * c) / dim + 1)) * dim;
}

/** Clamp a dragged position into [min, max], resisting past either end. */
export function rubberBandClamp(value: number, min: number, max: number, dim: number, c: number = rubberBandC): number {
  if (value < min) return min + rubberBand(value - min, dim, c);
  if (value > max) return max + rubberBand(value - max, dim, c);
  return value;
}

// ── Rule 9: velocity-seeded spring ───────────────────────────────────────

export interface SpringState { x: number; v: number }
export interface SpringOptions { stiffness?: number; damping?: number; mass?: number }

/** Internal fixed step (s). The integrator always advances in these, so the
 *  same inputs settle identically however the frames were timed. */
const SUBSTEP = 1 / 240;
/** At rest when within this of the target and slower than this (px, px/s). */
const REST_DISTANCE = 0.01;
const REST_SPEED = 0.01;

/**
 * Advance a damped spring by `dt` seconds (semi-implicit Euler in 1/240 s
 * substeps). `v` is px/s. When both distance and speed are under the rest
 * threshold the state snaps to the target with zero velocity.
 */
export function springStep(
  state: SpringState,
  target: number,
  dt: number,
  { stiffness = releaseSpring.stiffness, damping = releaseSpring.damping, mass = 1 }: SpringOptions = {},
): SpringState {
  let { x, v } = state;
  let left = Math.max(0, dt);
  while (left > 1e-9) {
    const h = Math.min(SUBSTEP, left);
    const a = (-stiffness * (x - target) - damping * v) / mass;
    v += a * h;
    x += v * h;
    left -= h;
  }
  if (Math.abs(x - target) < REST_DISTANCE && Math.abs(v) < REST_SPEED) return { x: target, v: 0 };
  return { x, v };
}

export interface SpringHandle { cancel: () => void }

/**
 * Animate `from` to `to` on the release spring, starting with `velocity`
 * (px/s, signed, taken from the gesture). `onFrame(x, done)` runs every frame
 * and once with `done = true` exactly at `to`. Cancel to take over (a new
 * touch); it never calls `onFrame` again after that. Settles in well under 2 s
 * for any sane velocity; a hard cap guarantees termination.
 */
export function animateSpring(
  from: number,
  to: number,
  velocity: number,
  onFrame: (x: number, done: boolean) => void,
  opts: SpringOptions = {},
): SpringHandle {
  // Reduced motion (either mechanism): no travel, land on the target at once.
  if (prefersReducedMotion()) {
    onFrame(to, true);
    return { cancel: () => {} };
  }
  let state: SpringState = { x: from, v: velocity };
  let cancelled = false;
  let raf = 0;
  let last: number | null = null;
  let elapsed = 0;
  const MAX_S = 4;
  const tick = (now: number) => {
    if (cancelled) return;
    // Clamp dt: a backgrounded tab must not teleport the spring.
    const dt = last == null ? 0 : Math.min((now - last) / 1000, 1 / 30);
    last = now;
    elapsed += dt;
    state = springStep(state, to, dt, opts);
    const done = (state.x === to && state.v === 0) || elapsed >= MAX_S;
    if (done) { onFrame(to, true); return; }
    onFrame(state.x, false);
    raf = requestAnimationFrame(tick);
  };
  raf = requestAnimationFrame(tick);
  return { cancel: () => { cancelled = true; cancelAnimationFrame(raf); } };
}

/** px/s from the last two pointer samples (0 when there is no usable pair). */
export function releaseVelocity(prev: { pos: number; t: number } | null, last: { pos: number; t: number }): number {
  if (!prev) return 0;
  const dt = (last.t - prev.t) / 1000;
  return dt > 0 ? (last.pos - prev.pos) / dt : 0;
}

// ── Reduced motion (both mechanisms) ─────────────────────────────────────

/** True when the OS asks for reduced motion or the in-app toggle is on. */
export function prefersReducedMotion(): boolean {
  if (typeof document !== 'undefined' && document.documentElement.getAttribute('data-reduce-motion') === 'true') return true;
  return typeof window !== 'undefined' && typeof window.matchMedia === 'function'
    && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
}

// ── Rule 1: origin at the trigger ────────────────────────────────────────

/**
 * A `transform-origin` for `panel` that sits at the centre of `trigger`, in the
 * panel's own coordinates, clamped into the panel. Null when either box is
 * empty (not laid out), so the caller keeps its default.
 */
export function originFromTrigger(
  trigger: { left: number; top: number; width: number; height: number },
  panel: { left: number; top: number; width: number; height: number },
): string | null {
  if (!(panel.width > 0) || !(panel.height > 0) || !(trigger.width > 0) || !(trigger.height > 0)) return null;
  const x = Math.min(Math.max(trigger.left + trigger.width / 2 - panel.left, 0), panel.width);
  const y = Math.min(Math.max(trigger.top + trigger.height / 2 - panel.top, 0), panel.height);
  return `${Math.round(x)}px ${Math.round(y)}px`;
}

// ── Rule 3: shake ────────────────────────────────────────────────────────

/** Restart `.pa-shake` on an element exactly once; dropped under reduced motion. */
export function shakeElement(el: HTMLElement | null): void {
  if (!el || prefersReducedMotion()) return;
  el.classList.remove('pa-shake');
  // Force a reflow so re-adding the class restarts the keyframe.
  void el.offsetWidth;
  el.classList.add('pa-shake');
  const done = () => { el.classList.remove('pa-shake'); el.removeEventListener('animationend', done); };
  el.addEventListener('animationend', done);
}

/** A ref for the element to shake and a `shake()` that plays it once. */
export function useShake<T extends HTMLElement = HTMLElement>(): { ref: RefObject<T>; shake: () => void } {
  const ref = useRef<T>(null);
  const shake = useCallback(() => shakeElement(ref.current), []);
  return { ref, shake };
}

// ── Rule 4: direction ────────────────────────────────────────────────────

export type SlideDirection = 'forward' | 'back';

/** Pure form: which way is `to` from `from` (equal keeps `fallback`). */
export function directionBetween(from: number, to: number, fallback: SlideDirection = 'forward'): SlideDirection {
  return to > from ? 'forward' : to < from ? 'back' : fallback;
}

/**
 * 'forward' when `index` rose since the previous render, 'back' when it fell;
 * unchanged while it stays put. The direction is held in a ref so a re-render
 * for another reason does not flip it. Pair with `slideClass()`.
 */
export function useDirection(index: number): SlideDirection {
  const prev = useRef(index);
  const dir = useRef<SlideDirection>('forward');
  if (index !== prev.current) {
    dir.current = directionBetween(prev.current, index, dir.current);
    prev.current = index;
  }
  return dir.current;
}

/** The class that slides a newly mounted view in from the direction of travel. */
export function slideClass(direction: SlideDirection): string {
  return direction === 'back' ? 'pa-slide-back' : 'pa-slide-fwd';
}

// ── Rule 7: theme flip on one frame ──────────────────────────────────────

export const NO_TRANSITIONS_CLASS = 'pa-no-transitions';

/**
 * Run `apply` (which changes the theme) with every transition disabled, force
 * the new styles to compute, and give transitions back on the next frame. No
 * element fades from the old palette to the new one at its own pace.
 */
export function switchThemeInstantly(apply: () => void): void {
  if (typeof document === 'undefined') { apply(); return; }
  const root = document.documentElement;
  root.classList.add(NO_TRANSITIONS_CLASS);
  try {
    apply();
    // Reading a layout property flushes style so the flip is committed while
    // transitions are still off.
    void root.offsetHeight;
  } finally {
    // Reflow AGAIN before giving transitions back: in a React handler the
    // re-render that writes the new colours commits after this function
    // returns, so the style pass that sees them must happen while the class
    // is still on.
    const remove = () => { void root.offsetHeight; root.classList.remove(NO_TRANSITIONS_CLASS); };
    if (typeof requestAnimationFrame === 'function') requestAnimationFrame(remove);
    else setTimeout(remove, 0);
  }
}

// ── Rule 8: tooltip group ────────────────────────────────────────────────

export interface TooltipGroup {
  /**
   * Ask to show a tooltip. Calls `show(instant)` once: at once with
   * `instant = true` (no animation) when one was visible or hidden within the
   * skip window, else after the delay with `instant = false`. Returns a cancel.
   * `immediate` (keyboard focus) always shows at once but still animates.
   */
  schedule: (show: (instant: boolean) => void, opts?: { immediate?: boolean; delay?: number }) => () => void;
  /** A tooltip went away (leave, blur, Escape, scroll). Starts the skip window. */
  notifyHidden: (at?: number) => void;
  /** Inside the skip window: the next tip shows at once. */
  isWarm: (now?: number) => boolean;
  reset: () => void;
}

export function createTooltipGroup(delay: number = tooltipDelay, skip: number = tooltipSkip): TooltipGroup {
  let lastHiddenAt = Number.NEGATIVE_INFINITY;
  const isWarm = (now: number = Date.now()) => now - lastHiddenAt < skip;
  return {
    schedule(show, opts = {}) {
      if (opts.immediate) { show(false); return () => {}; }
      if (isWarm()) { show(true); return () => {}; }
      const t = setTimeout(() => show(false), opts.delay ?? delay);
      return () => clearTimeout(t);
    },
    notifyHidden(at = Date.now()) { lastHiddenAt = at; },
    isWarm,
    reset() { lastHiddenAt = Number.NEGATIVE_INFINITY; },
  };
}

/** The page-wide group every Tooltip (and the sidebar controller) shares. */
export const tooltipGroup: TooltipGroup = createTooltipGroup();
