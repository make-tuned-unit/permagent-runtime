/**
 * Toggle — the app's one settings switch.
 *
 * Why it moved here from `settings/atoms.tsx`: the switch it used to be had a
 * track, a thumb and nothing else. A toggle bound to a server-persisted
 * setting is a promise-returning action wearing a switch's clothes, and the
 * old one could express neither half of that — no busy phase while the write
 * was in flight, and no failure path at all. So six call sites in Settings had
 * each hand-written their own optimistic flip and their own revert-on-catch
 * (`saveStrix` being the one that got it exactly right), and the call sites
 * that had not simply showed the new position regardless: the switch lied
 * about what the daemon had stored.
 *
 * Contract (U3 §1.2):
 *  - optimistic — the switch moves to the requested position immediately,
 *    because that is what the user asked for and the app expects it to happen;
 *  - pending — while the write is in flight the switch is busy, not
 *    unavailable (`cursor: progress`), and will not accept a second flip;
 *  - success — the optimistic position is handed back to `on`, so the daemon,
 *    not the switch's own optimism, has the last word;
 *  - failure — the switch returns to where it was and an adjacent message says
 *    what happened. A rejection, or a handler that resolves `false` (Button's
 *    own "it failed" signal), both count as failure;
 *  - disabled — dimmed and `not-allowed`, and `disabledReason` puts the reason
 *    on the control when the row does not already make it obvious.
 *
 * A handler that returns nothing is a purely local setting (a preference in
 * localStorage, a theme flag): there is nothing to await, so there is no
 * pending phase and nothing to revert.
 */

import { createContext, useCallback, useContext, useEffect, useId, useRef, useState } from 'react';
import type { CSSProperties } from 'react';
import { radius, space, textSize, transition } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Tooltip } from './Tooltip';

/** Visible label inherited from a containing settings row, including through
 * layout wrappers. A caller's explicit label always takes precedence. */
export const ToggleLabelContext = createContext<string | undefined>(undefined);

/** `false` means "it failed" — the same signal `Button` takes. */
export type ToggleOutcome = void | boolean;

export interface ToggleProps {
  on: boolean;
  onChange?: (next: boolean) => ToggleOutcome | Promise<ToggleOutcome>;
  disabled?: boolean;
  /** Why this switch cannot be pressed. Shown via the shared Tooltip; required
   *  reading whenever the disabling condition is not visible on the row. */
  disabledReason?: string;
  /** A message the caller owns, rendered where the switch puts its own — for
   *  the failures only the caller can name ("Saved, but could not re-read it"). */
  error?: string | null;
  /** Accessible name. Required outside a row that supplies ToggleLabelContext. */
  label?: string;
}

function isThenable(v: unknown): v is Promise<unknown> {
  return typeof (v as { then?: unknown } | null | undefined)?.then === 'function';
}

export function Toggle({ on, onChange, disabled = false, disabledReason, label, error }: ToggleProps) {
  const { colors } = useTheme();
  const rowLabel = useContext(ToggleLabelContext);
  /** The position the user asked for, held only until the write settles. */
  const [desired, setDesired] = useState<boolean | null>(null);
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const live = useRef(true);

  useEffect(() => {
    live.current = true;
    return () => { live.current = false; };
  }, []);

  const flip = useCallback(() => {
    if (disabled || busy || !onChange) return;
    const next = !(desired ?? on);
    setFailure(null);
    const result = onChange(next);
    if (!isThenable(result)) {
      // Local setting: `on` has already changed under us, or it hasn't and the
      // caller meant it not to. Either way there is nothing in flight.
      if (result === false) setFailure("Couldn't save that setting.");
      return;
    }
    setDesired(next);
    setBusy(true);
    void result.then(
      (value) => {
        if (!live.current) return;
        setBusy(false);
        setDesired(null);
        if (value === false) setFailure("Couldn't save that setting.");
      },
      (err: unknown) => {
        if (!live.current) return;
        setBusy(false);
        setDesired(null);
        setFailure(`Couldn't save: ${err instanceof Error ? err.message : String(err)}`);
      },
    );
  }, [disabled, busy, onChange, desired, on]);

  const shown = desired ?? on;
  const message = error ?? failure;
  const messageId = useId();

  const switchEl = (
    <button
      type="button"
      role="switch"
      aria-checked={shown}
      aria-label={label ?? rowLabel}
      aria-describedby={message ? messageId : undefined}
      aria-invalid={message ? true : undefined}
      aria-busy={busy || undefined}
      data-pending={busy ? 'true' : undefined}
      disabled={disabled}
      onClick={flip}
      className="pa-toggle"
      style={{
        width: 36, height: 22, borderRadius: radius.pill, padding: space.xxs,
        // Through a custom property, not `background`: an inline background
        // would beat the stylesheet :hover, so the switch had no hover.
        '--pa-toggle-bg': shown ? colors.cyan : colors.surfaceHi,
        '--pa-toggle-hover': colors.fillHover,
        border: 'none',
        cursor: disabled ? 'not-allowed' : busy ? 'progress' : 'pointer',
        position: 'relative',
        opacity: disabled ? 0.55 : 1,
        // B10: colour on the hover timing (was a literal 160ms); the neon
        // glow on the ON state is gone (anti-slop item 8: no glow as depth).
        // A hairline keeps the OFF track visible against its surface.
        transition: transition('hover', 'background-color', 'box-shadow'),
        boxShadow: shown ? 'none' : `inset 0 0 0 1px ${colors.border}`,
      } as CSSProperties}
    >
      {/* The thumb carries the busy phase rather than a badge beside the
          track: the switch is 36px wide, and anything alongside it would
          move the row. Reuses the app's one spin keyframe, so it rides the
          global prefers-reduced-motion guard. */}
      <div
        className="pa-toggle__knob"
        style={{
          // B10: the knob is the theme's on-accent white with a contact
          // shadow (was a '#fff' literal), and it travels on the snappy spring
          // at its own settle time (spec §4.2 "Toggle knob: --spring-snappy";
          // was 180ms on a hand-typed bouncy bezier).
          width: 18, height: 18, borderRadius: '50%', background: colors.textOnAccent,
          boxShadow: colors.cardShadow,
          // Travel stays an inline transform; the press lift (scale 1.15 —
          // spec §4.2) is the independent CSS `scale` property in
          // .pa-toggle__knob, which composes with it.
          transform: shown ? 'translateX(14px)' : 'translateX(0)',
          transition: transition('release', 'transform', 'scale'),
          display: 'flex', alignItems: 'center', justifyContent: 'center',
        } as CSSProperties}
      >
        {busy && (
          <span
            className="pa-spin"
            aria-hidden="true"
            style={{
              width: 10, height: 10, borderRadius: '50%',
              border: `1.5px solid ${shown ? colors.cyan : colors.textMuted}`,
              borderTopColor: 'transparent',
            } as CSSProperties}
          />
        )}
      </div>
    </button>
  );

  return (
    <span style={{ display: 'inline-flex', flexDirection: 'column', alignItems: 'flex-start', gap: space.sm }}>
      {disabled && disabledReason ? (
        // Disabled buttons are not focusable and often skip pointer events;
        // wrap so the reason stays reachable from keyboard and hover.
        <Tooltip content={disabledReason}>
          <span tabIndex={0} style={{ display: 'inline-flex', borderRadius: radius.pill }}>
            {switchEl}
          </span>
        </Tooltip>
      ) : switchEl}
      {message && (
        // Announced when it appears, and tied to the switch it is about.
        <span id={messageId} role="alert" style={{ fontSize: textSize.caption, color: colors.danger, lineHeight: 1.4, maxWidth: 420 }}>
          {message}
        </span>
      )}
    </span>
  );
}
