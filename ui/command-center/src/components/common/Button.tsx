/**
 * Button — the app's one button primitive.
 *
 * Why it exists: buttons were styled with inline `CSSProperties` objects, and
 * an inline style cannot express `:hover` or `:active` at all. Pressing one
 * looked identical to not pressing one, and a disabled button looked identical
 * to an enabled one. The states live in `.pa-btn` (see index.css); this
 * component only feeds it per-theme colors through CSS custom properties, so
 * the look is unchanged and the feedback is new.
 *
 * Feedback contract:
 *  - hover / :active pressed — CSS, no JS.
 *  - pending — when `onClick` returns a promise the button spins for the round
 *    trip on its own; a form submit (where the work is on `onSubmit`) passes
 *    `pending` in instead. Either way the pending phase is held visible for at
 *    least `minPendingMs` (700ms), so a round trip that lands in 20ms still
 *    reads as an action rather than as a click that did nothing.
 *  - success — a brief tick, but ONLY when the promise resolves to something
 *    other than `false`. Callers whose helper swallows its own errors (finance's
 *    `mutate`) resolve `false` on failure so a failed action never ticks.
 *  - failure — a short shake plus a danger tint (R8), when the promise
 *    REJECTS (as opposed to resolving `false`). The two are deliberately
 *    different signals: `resolve(false)` is a caller that already decided how
 *    to tell the user their action failed (or decided it doesn't need
 *    telling) and asked only for the tick to be withheld; an uncaught
 *    rejection is a caller that has NOT handled it, so this surfaces it —
 *    on the control itself, and via a toast (`onError`/`onErrorFeedback` opt
 *    out) — rather than swallowing it silently, which is what happened
 *    before this.
 *  - disabled — dimmed and `not-allowed`, so "you can't press this" is visible.
 *
 * Motion reuses the app's `pa-spin` keyframe and rides the global
 * `prefers-reduced-motion` guard at the bottom of index.css.
 *
 * Per-instance look is set through the `--pa-btn-*` custom properties rather
 * than through inline `color`/`background`, because an inline declaration wins
 * over the `:hover` rule and would silently kill the hover state again:
 * `--pa-btn-bg`, `-fg`, `-border`, their `-hover` counterparts (`-fg-hover`
 * included), `-bg-active`, `-pad`, `-radius`, `-weight`, `-success`.
 *
 * There is deliberately no `--pa-btn-shadow`. Fourteen call sites put a
 * `boxShadow` in their style object and thirteen of them are correct as they
 * are: the shadow is driven by React state the CSS cannot see (`open`,
 * `active`, `focusLens === l`, a `working` status), so an inline declaration is
 * the right tool and nothing is being lost. The one that wanted a shadow
 * that changes on :hover — `wizard/atoms.tsx`'s `PrimaryButton`, with a hover
 * flag driving a purple glow — lost that glow in C8 (no glow as depth,
 * A7/D13), and its hover flag with it. If a real hover shadow is ever needed,
 * add `--pa-btn-shadow` next to `--pa-btn-bg-hover` in `.pa-btn` rather than a
 * hover flag.
 */

import { forwardRef, useCallback, useEffect, useRef, useState } from 'react';
import type { ButtonHTMLAttributes, CSSProperties, MouseEvent, ReactNode } from 'react';
import { control, DEFAULT_CONTROL_SIZE, radius } from '../../styles/tokens';
import type { ControlSize, ThemeColors } from '../../styles/tokens';
import { toast } from '../../lib/notifications';

/** ghost = hairline, ghostOn = hairline in accent (a selected filter),
 *  primary = flat accent fill, bare = no chrome (icon-ish affordances). */
export type ButtonVariant = 'ghost' | 'ghostOn' | 'primary' | 'bare';

/** How long the success tick stays up. Long enough to read, short enough not
 *  to be mistaken for a new resting state. */
export const SUCCESS_FLASH_MS = 900;

/** How long the failure shake/tint stays up. Shorter than the success flash —
 *  the shake itself (320ms, index.css `pa-btn-shake`) already carries most of
 *  the "this failed" read; the tint just needs to outlast it slightly. */
export const FAILURE_FLASH_MS = 600;

/** How long a pending phase stays visible at minimum, even when the work
 *  finishes sooner. Ported from Automate's local `Btn`, which is where this
 *  floor was first written and proved: below roughly this, a spinner that
 *  appears and vanishes inside a frame or two is indistinguishable from
 *  nothing having happened, so a fast success reads as a dead button. */
export const MIN_PENDING_MS = 700;

export interface ButtonProps
  extends Omit<ButtonHTMLAttributes<HTMLButtonElement>, 'onClick' | 'style'> {
  colors: ThemeColors;
  variant?: ButtonVariant;
  /** Force the in-flight state. For form submits, where the work runs in
   *  `onSubmit` and the click handler can't be awaited. */
  pending?: boolean;
  /** Force the success tick (tests, or externally-owned confirmation). */
  success?: boolean;
  /** Returning a promise opts this button into pending + success automatically.
   *  Resolving `false` means "it failed" — no tick. */
  onClick?: (e: MouseEvent<HTMLButtonElement>) => unknown;
  /** Opt out of the tick for actions where confirmation is noise. */
  flashSuccess?: boolean;
  /** Opt out of the shake/tint AND the toast on a rejected promise — for a
   *  caller that already shows its own inline error and would otherwise show
   *  the failure twice. Pending/success behaviour is unaffected. */
  onErrorFeedback?: boolean;
  /** Called with the rejection reason instead of (or in addition to) the
   *  default toast. Return `false` to suppress the default toast for this
   *  rejection while still keeping the on-button shake. */
  onError?: (error: unknown) => void | false;
  /** Minimum time the pending phase stays visible. `0` opts out — only for
   *  controls where a held spinner would itself be the wrong signal. */
  minPendingMs?: number;
  /**
   * The control size (C3; tokens.ts `control`, AppKit's scale): mini 16
   * (glyph-only — never with a text label), small 20 (11px label), regular
   * 24 (13px label), large 28 and extraLarge 36 (capsules, 13px label).
   *
   * Omitted, a Button is REGULAR — the default voice of a Mac control
   * (validation report T8). `'legacy'` is the old unsized box (11px label,
   * 6px 10px pad, about 28px tall) that the existing call sites were written
   * against: C3 marked every one of them `size="legacy"` so that making
   * regular the default changed no pixel. It is a migration marker, frozen by
   * an exact, only-decreasing budget (styles/bypassBudget.test.ts
   * `legacyButton`), not a size to choose. A caller `style` still wins over
   * the size, so a migration must drop its literal `--pa-btn-pad` /
   * `--pa-btn-radius` when it moves to a real size.
   */
  size?: ButtonSize;
  /**
   * M6: `'none'` gives this control NO extended hit area even when its box is
   * under 24px — for a destructive control beside a safe one (a click in the
   * gap must never reach it) and for controls inside a scroller, where the
   * invisible area would add scrollable overflow. Default `'auto'`.
   */
  hitArea?: 'auto' | 'none';
  style?: CSSProperties;
  children?: ReactNode;
}

type Vars = CSSProperties & Record<`--${string}`, string | number>;

/** A control size, or the pre-C3 unsized box (see `ButtonProps.size`). */
export type ButtonSize = ControlSize | 'legacy';

function variantVars(variant: ButtonVariant, colors: ThemeColors): Vars {
  const common: Vars = {
    '--pa-btn-radius': `${radius.sm}px`,
    '--pa-btn-success': colors.success,
  };
  switch (variant) {
    case 'primary':
      return {
        ...common,
        '--pa-btn-bg': colors.cyan,
        '--pa-btn-fg': colors.textOnCyan,
        '--pa-btn-border': 'transparent',
        '--pa-btn-bg-hover': colors.cyan,
        '--pa-btn-border-hover': 'transparent',
        '--pa-btn-bg-active': colors.cyan,
        '--pa-btn-pad': '7px 12px',
        '--pa-btn-weight': 600,
      };
    case 'ghostOn':
      return {
        ...common,
        '--pa-btn-bg': 'transparent',
        // A8/B1: the label is TEXT, so it takes accentText (cyan is 2.17:1 on
        // silver); the hairline stays the accent fill colour.
        '--pa-btn-fg': colors.accentText,
        '--pa-btn-border': colors.cyan,
        '--pa-btn-bg-hover': colors.cyanSoft,
        '--pa-btn-border-hover': colors.cyan,
        '--pa-btn-bg-active': colors.cyanGlow,
        '--pa-btn-pad': '6px 10px',
      };
    case 'bare':
      return {
        ...common,
        '--pa-btn-bg': 'transparent',
        '--pa-btn-fg': colors.text,
        '--pa-btn-border': 'transparent',
        '--pa-btn-bg-hover': colors.surfaceHi,
        '--pa-btn-border-hover': 'transparent',
        '--pa-btn-bg-active': colors.surface,
        '--pa-btn-pad': '2px 5px',
      };
    case 'ghost':
    default:
      return {
        ...common,
        '--pa-btn-bg': 'transparent',
        '--pa-btn-fg': colors.text,
        '--pa-btn-border': colors.border,
        '--pa-btn-bg-hover': colors.surfaceHi,
        '--pa-btn-border-hover': colors.borderHi,
        '--pa-btn-bg-active': colors.surface,
        '--pa-btn-pad': '6px 10px',
      };
  }
}

/**
 * C3: a legacy-box button whose label sits on (almost) no vertical padding —
 * an inline text link, about 16-22px tall — is marked so index.css extends
 * its hit area to 24px (WCAG 2.5.8). Only those: a legacy button whose box is
 * already 24px, or that sets its own height, is left alone.
 */
export function needsHitArea(size: ButtonSize, vars: Record<string, unknown>): boolean {
  if (size !== 'legacy') return false;
  const height = vars.height;
  if (typeof height === 'number' && height >= 24) return false;
  if (typeof height === 'string' && /^\d+px$/.test(height) && parseFloat(height) >= 24) return false;
  const pad = String(vars['--pa-btn-pad'] ?? '6px 10px').trim().split(/\s+/)[0];
  const vertical = parseFloat(pad);
  return Number.isFinite(vertical) && vertical <= 3;
}

/** The size half of the look: geometry only, colours stay with the variant.
 *  `legacy` (and nothing) adds nothing: the `.pa-btn` defaults are that box. */
export function sizeVars(size: ButtonSize | undefined): Vars {
  if (!size || size === 'legacy') return {};
  const c = control[size];
  return {
    '--pa-btn-pad': `0 ${c.padX}px`,
    '--pa-btn-radius': `${c.radius}px`,
    height: c.height,
    ...(c.fontSize === null ? {} : { fontSize: c.fontSize }),
  };
}

function isThenable(v: unknown): v is Promise<unknown> {
  return typeof (v as { then?: unknown } | null | undefined)?.then === 'function';
}

export const Button = forwardRef<HTMLButtonElement, ButtonProps>(function Button({
  colors,
  variant = 'ghost',
  pending,
  success,
  onClick,
  flashSuccess = true,
  onErrorFeedback,
  onError,
  minPendingMs = MIN_PENDING_MS,
  size = DEFAULT_CONTROL_SIZE,
  hitArea = 'auto',
  style,
  children,
  className,
  disabled,
  ...rest
}, ref) {
  const [selfPending, setSelfPending] = useState(false);
  const [selfSuccess, setSelfSuccess] = useState(false);
  const [selfFailure, setSelfFailure] = useState(false);
  /** The tail of the floor after a caller-driven `pending` has already gone. */
  const [floorHeld, setFloorHeld] = useState(false);
  const live = useRef(true);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const floorTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const propPendingSince = useRef<number | null>(null);

  useEffect(() => {
    // StrictMode replays setup after cleanup without recreating this ref.
    // Restore liveness so a completed action can release its pending state.
    live.current = true;
    return () => {
      live.current = false;
      if (timer.current) clearTimeout(timer.current);
      if (floorTimer.current) clearTimeout(floorTimer.current);
    };
  }, []);

  const propPending = Boolean(pending ?? false);

  // Caller-driven pending gets the same floor as the self-driven one: a form
  // whose submit resolves in 30ms must not flash its button and look inert.
  useEffect(() => {
    if (minPendingMs <= 0) return;
    if (propPending) {
      if (floorTimer.current) clearTimeout(floorTimer.current);
      setFloorHeld(false);
      if (propPendingSince.current === null) propPendingSince.current = Date.now();
      return;
    }
    if (propPendingSince.current === null) return;
    const remaining = minPendingMs - (Date.now() - propPendingSince.current);
    propPendingSince.current = null;
    if (remaining <= 0) return;
    setFloorHeld(true);
    if (floorTimer.current) clearTimeout(floorTimer.current);
    floorTimer.current = setTimeout(() => {
      if (live.current) setFloorHeld(false);
    }, remaining);
  }, [propPending, minPendingMs]);

  const handle = useCallback((e: MouseEvent<HTMLButtonElement>) => {
    if (!onClick) return;
    const result = onClick(e);
    if (!isThenable(result)) return;
    setSelfPending(true);
    // Settle first so a rejection is held for the floor too — a failure that
    // flickers past is as unreadable as a success that does.
    const settled = result.then(
      (value) => ({ ok: true, value, error: undefined } as const),
      (error: unknown) => ({ ok: false, value: undefined, error } as const),
    );
    const floor = minPendingMs > 0
      ? new Promise<void>((r) => { setTimeout(r, minPendingMs); })
      : Promise.resolve();
    void Promise.all([settled, floor]).then(([outcome]) => {
      if (!live.current) return;
      setSelfPending(false);
      if (!outcome.ok) {
        // An uncaught rejection, as opposed to a caller resolving `false` (its
        // own "it failed" signal, handled below) — surface it: a shake on the
        // control, and by default a toast, since nothing else has told the
        // user this failed. See the class doc for why the two are not the
        // same signal.
        if (onErrorFeedback === false) return;
        // Clear any orphaned success flag from a prior outcome whose own
        // reset timer this cancels below — otherwise it resurfaces (as a
        // permanent tick) once THIS flash ends, since nothing else resets it.
        setSelfSuccess(false);
        setSelfFailure(true);
        if (timer.current) clearTimeout(timer.current);
        timer.current = setTimeout(() => {
          if (live.current) setSelfFailure(false);
        }, FAILURE_FLASH_MS);
        const suppressed = onError?.(outcome.error) === false;
        if (!suppressed) {
          const message = outcome.error instanceof Error ? outcome.error.message : undefined;
          // `force: true` — the direct consequence of the user's own click a
          // moment ago is not the ambient chatter the "System messages"
          // toggle exists to silence (coordinator ruling 2026-09-25).
          toast('Action failed', message, undefined, { tone: 'danger', force: true });
        }
        return;
      }
      // `false` is the caller's "it failed" signal — never tick on a failure.
      if (!flashSuccess || outcome.value === false) return;
      // Symmetric with the failure branch above: clear any orphaned failure
      // flag left behind by a prior outcome whose reset timer this cancels.
      setSelfFailure(false);
      setSelfSuccess(true);
      if (timer.current) clearTimeout(timer.current);
      timer.current = setTimeout(() => {
        if (live.current) setSelfSuccess(false);
      }, SUCCESS_FLASH_MS);
    });
  }, [onClick, flashSuccess, minPendingMs, onErrorFeedback, onError]);

  const isPending = propPending || selfPending || floorHeld;
  const isSuccess = !isPending && (Boolean(success ?? false) || selfSuccess);
  const isFailure = !isPending && !isSuccess && selfFailure;
  const dataState = isSuccess ? 'success' : isFailure ? 'failure' : undefined;
  const merged = { ...variantVars(variant, colors), ...sizeVars(size), ...style };

  return (
    <button
      {...rest}
      ref={ref}
      className={['pa-btn', `pa-btn--${variant}`, className].filter(Boolean).join(' ')}
      style={merged}
      data-size={size}
      data-hit={hitArea === 'none' ? 'none' : needsHitArea(size, merged as Record<string, unknown>) ? 'extend' : undefined}
      disabled={disabled || isPending}
      aria-busy={isPending || undefined}
      data-pending={isPending ? 'true' : undefined}
      data-state={dataState}
      onClick={onClick ? handle : undefined}
    >
      {isPending && <span className="pa-btn__spinner pa-spin" aria-hidden="true" />}
      {isSuccess && <span className="pa-btn__tick" aria-hidden="true">✓</span>}
      <span className="pa-btn__label">{children}</span>
    </button>
  );
});
