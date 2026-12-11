/**
 * ToastCard — one transient toast, as its own floating glass control.
 *
 * Split out of `NotificationHost` so the spring-in/out and the auto-dismiss
 * timer can live where they belong: entirely local to the card, and testable
 * without dragging in the tray, the daemon event stream, or the other two
 * toasts stacked beside it.
 *
 * Follows the same shape as `common/Tooltip.tsx`'s `TooltipBubble` — the other
 * portalled floating-glass primitive in the app: mount in an "unentered" pose,
 * flip to entered on the next frame so the transition actually plays, and
 * respect Reduce Motion by skipping straight to the settled state. A toast
 * additionally owns a dismiss timer, because unlike a tooltip it disappears on
 * its own.
 *
 * D9 / spec §4.2: the snappy spring in (`duration.snappy`, its settle time),
 * `duration.exit` on ease-in out — or `duration.fast` under Reduce Motion. D4: concentric radius, the
 * outer glass step and nothing invented. Reduce Motion collapses the
 * transform to nothing and animates opacity alone — a fade, not a slide.
 */

import { useCallback, useEffect, useLayoutEffect, useRef, useState, type CSSProperties, type KeyboardEvent, type FocusEvent, type PointerEvent as ReactPointerEvent } from 'react';
import { concentric, duration, ease, enterScale, exitScale, font, radius, space, textSize, shape } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { animateSpring, releaseVelocity, rubberBand, type SpringHandle } from '../../lib/motion';
import { useGlass } from '../common/Glass';
import { Button } from '../common/Button';
import type { AppNotification } from '../../lib/notifications';

/** Horizontal drag distance (px) past which releasing counts as "swipe to
 *  dismiss" rather than an aborted drag that should spring back (R8 item 3). */
const SWIPE_DISMISS_PX = 80;
/** A flick faster than this (px/s) dismisses even a short swipe (rule 9). */
const FLICK_DISMISS_PX_S = 600;
/** ...but only after at least this much travel (px), so a drifting click is not a flick. */
const FLICK_MIN_TRAVEL_PX = 16;
/** Under this much pointer travel the gesture is a click, not a drag (px). */
const DRAG_SLOP_PX = 4;
/** The length rule 10's rubber band resists over when pulled the wrong way. */
const RESIST_DIM_PX = 300;

import { Tooltip } from '../common/Tooltip';
/** Outer radius is the floating-glass step (D4) — the same one Tooltip uses
 *  for its bubble. The dismiss button nests inside it: its own radius is
 *  derived, not chosen, from that outer step and its inset from the edge. */
// R1-D2: the popover corner (16, spec §2.3) — a toast is a small floating
// panel, often two lines, so not a capsule; was radius.glass (8).
const OUTER_R = shape.popover;
const DISMISS_INSET = space.sm; // 6 — top/right offset of the × button
const DISMISS_R = concentric(OUTER_R, DISMISS_INSET);
const DISMISS_SIZE = 18;
/** Right-edge clearance the title/body text needs to clear the × button. */
const DISMISS_CLEARANCE = DISMISS_INSET * 2 + DISMISS_SIZE;

export interface ToastCardProps {
  notification: AppNotification;
  /** How long the toast stays up before it starts leaving, in ms. */
  ttlMs: number;
  /** Called once the exit transition has finished — remove it from the list. */
  onDismiss: (id: string) => void;
  /** Called when the toast body itself is activated (click or Enter/Space). */
  onActivate: (n: AppNotification) => void | boolean;
}

export function ToastCard({ notification, ttlMs, onDismiss, onActivate }: ToastCardProps) {
  const { colors, reduceMotion } = useTheme();
  const glass = useGlass('glass');

  const [entered, setEntered] = useState(reduceMotion);
  const [leaving, setLeaving] = useState(false);
  const [dragX, setDragX] = useState(0);
  const dragStartX = useRef<number | null>(null);
  // Rule 9/10: the last two pointer samples give the release velocity; a
  // release below the threshold springs back carrying it, and a pull toward
  // the wrong side resists instead of hard-stopping at 0.
  const lastSample = useRef<{ pos: number; t: number } | null>(null);
  const prevSample = useRef<{ pos: number; t: number } | null>(null);
  const spring = useRef<SpringHandle | null>(null);
  const [springing, setSpringing] = useState(false);
  // The largest |dx| of the current gesture: click vs drag is decided from the
  // gesture, never from dragX (which a spring-back keeps non-zero).
  const maxTravel = useRef(0);
  useEffect(() => () => spring.current?.cancel(), []);

  // Timer bookkeeping lives in refs, not state — pausing/resuming on hover
  // must never itself trigger a render (that would restart the spring-in).
  const remaining = useRef(ttlMs);
  const startedAt = useRef(0);
  const timer = useRef<ReturnType<typeof setTimeout>>();
  const leavingRef = useRef(false);

  const beginLeave = useCallback(() => {
    if (leavingRef.current) return; // already on the way out
    leavingRef.current = true;
    clearTimeout(timer.current);
    setLeaving(true);
    notification.onDismiss?.();
    // Reduce Motion still gets an exit — just the fast, fade-only one — so
    // the toast is never yanked off screen with no transition at all.
    // B9 (spec §4.2): toasts leave faster than they arrive, on an ease-in.
    const exitMs = reduceMotion ? duration.fast : duration.exit;
    setTimeout(() => onDismiss(notification.id), exitMs);
  }, [notification.id, notification.onDismiss, onDismiss, reduceMotion]);

  const arm = useCallback(() => {
    startedAt.current = Date.now();
    timer.current = setTimeout(beginLeave, Math.max(0, notification.expiresAt !== undefined ? notification.expiresAt - Date.now() : remaining.current));
  }, [beginLeave, notification.expiresAt]);

  const pause = useCallback(() => {
    if (leavingRef.current || notification.expiresAt !== undefined) return;
    clearTimeout(timer.current);
    remaining.current = Math.max(0, remaining.current - (Date.now() - startedAt.current));
  }, [notification.expiresAt]);

  const resume = useCallback(() => {
    if (leavingRef.current || notification.expiresAt !== undefined) return;
    arm();
  }, [arm, notification.expiresAt]);

  // Spring-in: mount closed, flip open on the next frame. Reduce Motion opens
  // immediately (no frame to flip on, nothing to animate toward).
  useLayoutEffect(() => {
    if (reduceMotion) { setEntered(true); return; }
    const raf = requestAnimationFrame(() => setEntered(true));
    return () => cancelAnimationFrame(raf);
  }, [reduceMotion]);

  // The dismiss timer. Armed once on mount; torn down on unmount so a toast
  // that gets yanked out of the list some other way never fires late.
  useEffect(() => {
    arm();
    return () => clearTimeout(timer.current);
    // `arm` closes over `beginLeave`, which closes over stable-enough deps;
    // re-arming on every render would reset the countdown on unrelated state
    // changes (e.g. a theme flip), which is not what "hover pauses" means.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.key === 'Escape') {
      e.stopPropagation();
      beginLeave();
    }
  };

  // Focus-within acts like hover-within for the pause: a keyboard user
  // tabbed onto the toast (or its dismiss button) must not have it vanish
  // out from under them mid-navigation. `relatedTarget` tells blur whether
  // focus is still inside this card (moving from the body to the × button)
  // or has actually left it.
  const onBlur = (e: FocusEvent<HTMLDivElement>) => {
    if (e.currentTarget.contains(e.relatedTarget as Node | null)) return;
    resume();
  };

  // Swipe-to-dismiss (R8 item 3), pointer events so it works with mouse and
  // touch alike. A drag under the threshold springs back on release rather
  // than dismissing — an aborted swipe must not read as a successful one.
  const onPointerDown = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (leavingRef.current) return;
    pause();
    spring.current?.cancel();
    setSpringing(false);
    dragStartX.current = e.clientX;
    maxTravel.current = 0;
    lastSample.current = { pos: e.clientX, t: e.timeStamp };
    prevSample.current = null;
  };
  const onPointerMove = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (dragStartX.current == null) return;
    const dx = e.clientX - dragStartX.current;
    maxTravel.current = Math.max(maxTravel.current, Math.abs(dx));
    prevSample.current = lastSample.current;
    lastSample.current = { pos: e.clientX, t: e.timeStamp };
    setDragX(dx < 0 ? rubberBand(dx, RESIST_DIM_PX) : dx);
  };
  const endDrag = (e?: ReactPointerEvent<HTMLDivElement>) => {
    if (dragStartX.current == null) return;
    dragStartX.current = null;
    // A click with a slip: reset at once so the click that follows activates.
    if (maxTravel.current < DRAG_SLOP_PX) { setDragX(0); resume(); return; }
    const v = lastSample.current ? releaseVelocity(prevSample.current, lastSample.current, e?.timeStamp) : 0;
    if (dragX > SWIPE_DISMISS_PX || (dragX >= FLICK_MIN_TRAVEL_PX && v > FLICK_DISMISS_PX_S)) {
      beginLeave();
    } else if (reduceMotion || dragX === 0) {
      setDragX(0);
      resume();
    } else {
      setSpringing(true);
      spring.current = animateSpring(dragX, 0, v, (x, done) => {
        setDragX(x);
        if (done) { setSpringing(false); resume(); }
      });
    }
  };

  const dragging = dragStartX.current != null || springing;
  const transform = reduceMotion
    ? undefined
    : dragging
      ? `translateX(${dragX}px)`
      : entered && !leaving
        ? 'translateY(0) scale(1)'
        : leaving
          ? `translateY(-4px) scale(${exitScale})`
          : `translateY(8px) scale(${enterScale})`;

  const opacity = dragging
    ? Math.max(0.15, 1 - Math.abs(dragX) / 240)
    : entered && !leaving ? 1 : 0;

  // B9: the exit is `exit` (150ms) on ease-in, not the entrance spring; under
  // Reduce Motion a plain 120ms fade. (Was snappy/snappy, and smooth at 120ms
  // under Reduce Motion — a spring run far short of its settle time.)
  const exitDuration = reduceMotion ? duration.fast : duration.exit;
  const exitEase = reduceMotion ? ease.out : ease.in;
  const activeDuration = leaving ? exitDuration : duration.snappy;
  const activeEase = leaving ? exitEase : ease.snappy;

  const transition = dragging
    ? 'none'
    : reduceMotion
      ? `opacity ${activeDuration}ms ${activeEase}`
      : [`opacity ${activeDuration}ms ${activeEase}`, `transform ${activeDuration}ms ${activeEase}`].join(', ');

  const tone = notification.tone ?? 'neutral';
  const toneColor = tone === 'success' ? colors.success : tone === 'danger' ? colors.danger : colors.cyan;

  return (
    <div
      role="status"
      aria-live="polite"
      onMouseEnter={pause}
      onMouseLeave={resume}
      onFocus={pause}
      onBlur={onBlur}
      onKeyDown={onKeyDown}
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={e => endDrag(e)}
      onPointerCancel={e => endDrag(e)}
      style={{
        position: 'relative',
        pointerEvents: leaving ? 'none' : 'auto',
        width: 300,
        opacity,
        transform,
        transition,
      }}
    >
      {/* Same reasoning as the tray row: the toast IS the button, a stacked
          title + body block, and centring it would be wrong. An `action`
          (R8's Undo slot) can't nest a real `<button>` inside another one
          (invalid DOM, and two activation targets fighting for the same
          click) — so it renders as a SIBLING row, its own outer corner
          absorbed into the card below via a shared background instead. */}
      <div
        style={{
          ...glass,
          border: `1px solid ${tone === 'neutral' ? 'transparent' : toneColor}`, borderRadius: OUTER_R,
          // L5: the glass tier's own rim + panel shadow — not a second,
          // floating shadow stacked under it.
          boxShadow: glass.boxShadow,
          overflow: 'hidden',
        }}
      >
        <button
          onClick={e => {
            // The click that follows a drag is swallowed once; the gesture is then
            // forgotten. A keyboard activation (detail 0) is never part of a drag.
            const wasDrag = maxTravel.current >= DRAG_SLOP_PX && e.detail !== 0;
            maxTravel.current = 0;
            if (wasDrag) return;
            if (onActivate(notification) !== false) beginLeave();
          }}
          style={{
            textAlign: 'left', cursor: 'pointer', width: '100%',
            background: 'transparent', border: 'none',
            padding: `${space.lg}px ${DISMISS_CLEARANCE}px ${notification.action ? 0 : space.lg}px ${space.xl}px`,
            color: colors.text,
          } as CSSProperties}
        >
          {/* R1-H2: the title is text (a raw tone colour as text failed AA —
              neutral cyan on silver 2.17:1); the tone is the dot beside it. */}
          <div style={{ display: 'flex', alignItems: 'center', gap: space.sm, fontFamily: font.body, fontSize: textSize.caption, fontWeight: 600, color: colors.text }}>
            {tone !== 'neutral' && (
              <span aria-hidden="true" style={{ width: 6, height: 6, borderRadius: radius.pill, background: toneColor, flexShrink: 0 }} />
            )}
            {notification.title}
          </div>
          {notification.body && (
            <div style={{ fontSize: textSize.micro, color: colors.textMutedOnGlass, marginTop: space.xxs }}>
              {notification.body}
            </div>
          )}
        </button>
        {notification.action && (
          <div style={{ padding: `0 ${DISMISS_CLEARANCE}px ${space.lg}px ${space.xl}px` }}>
            <Button size="legacy"
              colors={colors}
              variant="ghostOn"
              onClick={(e) => { e.stopPropagation(); if (!leavingRef.current && (notification.expiresAt === undefined || Date.now() < notification.expiresAt)) notification.action!.onAction(); beginLeave(); }}
              style={{ '--pa-btn-pad': '3px 10px' } as CSSProperties}
            >
              {notification.action.label}
            </Button>
          </div>
        )}
      </div>
      <Tooltip content="Dismiss">
        <Button size="legacy"
          colors={colors}
          variant="bare"
          onClick={(e) => { e.stopPropagation(); beginLeave(); }}
          aria-label="Dismiss notification"
          style={{
            '--pa-btn-fg': colors.textDim,
            '--pa-btn-fg-hover': colors.text,
            '--pa-btn-pad': '0',
            '--pa-btn-radius': `${DISMISS_R}px`,
            position: 'absolute', top: DISMISS_INSET, right: DISMISS_INSET, width: DISMISS_SIZE, height: DISMISS_SIZE,
            fontSize: textSize.small, lineHeight: 1,
          } as CSSProperties}
        >
          ×
        </Button>
      </Tooltip>
    </div>
  );
}
