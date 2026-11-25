/**
 * useSurfaceMotion: how a container receives a signal (live containers,
 * 2026-11-24).
 *
 * Data flows one way:
 *
 *   confirmed data -> `feedActivity()` -> the pure reducer (lib/surfaceActivity)
 *     -> transitions -> the coordinator (admission control, lib/motionCoordinator)
 *     -> the subscribed container -> `data-signal` on its element -> a finite
 *        CSS animation (styles/surfaceMotion.css) -> `done()`.
 *
 * React never renders an animation frame: the hook writes attributes on the
 * element and the browser runs the keyframes. A container whose CSS did not
 * start an animation (jsdom, a missing stylesheet) is released at once, so a
 * slot can never leak. `reduceMotion` and `reduceTransparency` change WHICH
 * recipe plays (`data-signal-mode`, `data-signal-optical`), decided by the
 * coordinator, not by the stylesheet.
 *
 * The activity state lives at module level on purpose: a container that
 * remounts (a route change and back) does not get a fresh baseline, so
 * nothing it already showed is announced again.
 */
import { useCallback, useEffect, useRef } from 'react';
import { getReduceMotion, getReduceTransparency } from '../../styles/tokens';
import { MotionCoordinator } from '../../lib/motionCoordinator';
import { subscribeWindowActivity } from '../../lib/windowActivity';
import {
  initialActivityState, reduceActivity, resetSource,
  type ActivitySnapshot, type ActivitySource, type ActivityState, type ActivityTransition,
} from '../../lib/surfaceActivity';

export const motionCoordinator = new MotionCoordinator({
  reduceMotion: getReduceMotion,
  reduceTransparency: getReduceTransparency,
});

/** Recipe a transition plays as, with its admission weight. Null: the state changes, nothing animates. */
export function signalFor(t: ActivityTransition): { kind: string; priority: number; elements: number; key?: string } | null {
  switch (t.type) {
    case 'start':
      return t.source === 'decisions'
        ? { kind: 'arrive', priority: 3, elements: 2, key: `arrive:${t.id}@${t.revision}` }
        : { kind: 'start', priority: 1, elements: 2, key: `start:${t.source}:${t.id}@${t.revision}` };
    case 'advance': return { kind: 'advance', priority: 1, elements: 1 };
    case 'stale': return { kind: 'stale', priority: 2, elements: 1 };
    case 'recovered': return { kind: 'recovered', priority: 2, elements: 1 };
    case 'stop': return { kind: 'stop', priority: 2, elements: 1 };
    case 'change': return null;
  }
}

export interface SurfaceSubscription {
  /** Which transitions this container shows. */
  accepts: (t: ActivityTransition) => boolean;
  /** The element carrying `data-signal` (null before mount). */
  element: () => HTMLElement | null;
  /** The transition was admitted and is playing. */
  onSignal?: (kind: string, t: ActivityTransition) => void;
  /** The transition was not admitted (cooldown, capacity, paused, duplicate): update quietly. */
  onQuiet?: (t: ActivityTransition, reason: string) => void;
}

const surfaces = new Map<string, SurfaceSubscription>();
let activity: ActivityState = initialActivityState;
let detach: (() => void) | null = null;

function attachGlobals() {
  if (detach || typeof document === 'undefined') return;
  const stopWindow = subscribeWindowActivity(active => motionCoordinator.setPaused(!active));
  motionCoordinator.setPaused(document.visibilityState === 'hidden' || document.documentElement.dataset.inactive === 'true');
  const preempt = () => motionCoordinator.preempt();
  document.addEventListener('pointerdown', preempt, { capture: true, passive: true });
  document.addEventListener('keydown', preempt, { capture: true, passive: true });
  detach = () => {
    stopWindow();
    document.removeEventListener('pointerdown', preempt, { capture: true });
    document.removeEventListener('keydown', preempt, { capture: true });
    detach = null;
  };
}

/** Subscribe one container. Returns the unsubscribe. */
export function subscribeSurface(surfaceId: string, sub: SurfaceSubscription): () => void {
  surfaces.set(surfaceId, sub);
  attachGlobals();
  return () => {
    if (surfaces.get(surfaceId) === sub) surfaces.delete(surfaceId);
    if (surfaces.size === 0) detach?.();
  };
}

/** Test hook: a fresh window. */
export function resetSurfaceActivity() {
  activity = initialActivityState;
}

/** A source whose scope changed (another chat opened): its next snapshot is a silent baseline. */
export function resetActivitySource(source: ActivitySource) {
  activity = resetSource(activity, source);
}

/**
 * Feed one confirmed snapshot. Returns the transitions it produced (the same
 * ones just delivered to containers), so a caller can also derive state from them.
 */
export function feedActivity(snap: ActivitySnapshot): ActivityTransition[] {
  const { state, transitions } = reduceActivity(activity, snap);
  activity = state;
  for (const t of transitions) deliver(t);
  return transitions;
}

function deliver(t: ActivityTransition) {
  const sig = signalFor(t);
  for (const [surfaceId, sub] of surfaces) {
    if (!sub.accepts(t)) continue;
    if (!sig) { sub.onQuiet?.(t, 'no-signal'); continue; }
    const el = sub.element();
    if (!el) { sub.onQuiet?.(t, 'unmounted'); continue; }
    const result = motionCoordinator.admit({
      surfaceId, kind: sig.kind, key: sig.key, priority: sig.priority, elements: sig.elements,
      cancel: () => clear(el),
    });
    if (!result.admitted) { sub.onQuiet?.(t, result.reason); continue; }
    play(el, sig.kind, result.mode, result.optical, result.done);
    sub.onSignal?.(sig.kind, t);
  }
}

function clear(el: HTMLElement) {
  delete el.dataset.signal;
  delete el.dataset.signalMode;
  delete el.dataset.signalOptical;
}

/** Put the recipe on the element and release the slot when its animations end. */
function play(el: HTMLElement, kind: string, mode: 'full' | 'reduced', optical: boolean, done: () => void) {
  clear(el);
  el.dataset.signal = kind;
  el.dataset.signalMode = mode;
  el.dataset.signalOptical = optical ? 'true' : 'false';
  el.dataset.signalLast = kind;
  let released = false;
  const release = () => {
    if (released) return;
    released = true;
    if (el.dataset.signal === kind) clear(el);
    done();
  };
  // Reading the animations flushes style, so the keyframes have started. Only
  // THIS layer's animations (the `pa-sig-*` recipes) hold the slot: an infinite
  // animation elsewhere in the subtree (a pending spinner on a control inside
  // the surface) never finishes and would leak the slot for good. A fallback
  // timer of about twice the longest recipe frees it regardless, and is cleared
  // the moment the recipe ends, so nothing is left pending afterwards.
  const mine = typeof el.getAnimations === 'function'
    ? el.getAnimations({ subtree: true }).filter(a => (a as CSSAnimation).animationName?.startsWith('pa-sig-'))
    : [];
  if (mine.length === 0) { release(); return; }
  const fallback = setTimeout(release, SIGNAL_FALLBACK_MS);
  void Promise.allSettled(mine.map(a => a.finished)).then(() => { clearTimeout(fallback); release(); });
}

/** Twice the longest recipe (`duration.smooth` 400 ms, the strip), rounded up. */
export const SIGNAL_FALLBACK_MS = 1600;

/** Register a container. Returns a ref callback for its element. */
export function useSurfaceMotion(
  surfaceId: string,
  accepts: (t: ActivityTransition) => boolean,
  handlers: Pick<SurfaceSubscription, 'onSignal' | 'onQuiet'> = {},
): (el: HTMLElement | null) => void {
  const elRef = useRef<HTMLElement | null>(null);
  const acceptsRef = useRef(accepts);
  acceptsRef.current = accepts;
  const handlersRef = useRef(handlers);
  handlersRef.current = handlers;
  useEffect(() => subscribeSurface(surfaceId, {
    accepts: t => acceptsRef.current(t),
    element: () => elRef.current,
    onSignal: (k, t) => handlersRef.current.onSignal?.(k, t),
    onQuiet: (t, r) => handlersRef.current.onQuiet?.(t, r),
  }), [surfaceId]);
  return useCallback((el: HTMLElement | null) => { elRef.current = el; }, []);
}

/**
 * Feed a source from component state. Pass a STABLE snapshot (memoised on the
 * data), so an identical poll does not even reach the reducer.
 */
export function useFeedActivity(snap: ActivitySnapshot | null) {
  useEffect(() => { if (snap) feedActivity(snap); }, [snap]);
}
