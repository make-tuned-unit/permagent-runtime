/**
 * Grow's shared control looks, as `--pa-btn-*` custom properties.
 *
 * Split out of GrowView.tsx (R9) so every module in this directory reaches for
 * the same six, rather than each growing its own copy of the chip.
 *
 * C6: the looks carry COLOURS only. The box — height, horizontal pad, corner
 * and label size — is the caller's `size` on the Button (medium for all three
 * framed looks: their 4–6px vertical pads are the medium control by the C2
 * mapping). The tab's radius is still DERIVED from the strip that holds it —
 * see `segmentedTab`.
 */

import type { CSSProperties } from 'react';
import { font } from '../../styles/tokens';
import type { ThemeColors } from '../../styles/tokens';

/* Grow's two recurring button looks, as `--pa-btn-*` custom properties rather
   than inline `background`/`color`/`border`: an inline declaration outranks
   `.pa-btn:hover`, which is exactly the state this view was missing. `ghost`
   already carries the hairline's resting colors, so the plain chip only names
   its face; callers pass size="regular". */
export const growChip = (): CSSProperties => ({
  fontFamily: font.body,
} as CSSProperties);

/** The accent action — cyan type on a cyan wash, the "do the thing" control. */
export const growAccent = (colors: ThemeColors): CSSProperties => ({
  '--pa-btn-fg': colors.accentText,
  '--pa-btn-bg': colors.cyanSoft,
  '--pa-btn-border': colors.borderHi,
  '--pa-btn-bg-hover': colors.cyanGlow,
  '--pa-btn-border-hover': colors.cyan,
  fontFamily: font.body,
} as CSSProperties);

/* The segmented control moved to `components/common/segmented.ts` when History
   needed the same look; re-exported so Grow's own imports keep working. */
export { SEGMENT_STRIP_RADIUS, SEGMENT_STRIP_PAD, segmentedTab } from '../common/segmented';

/** The small filled control the action cards and the verify rail both use. */
export const growSmall = (colors: ThemeColors): CSSProperties => ({
  '--pa-btn-bg': colors.fillSubtle,
  '--pa-btn-fg': colors.text,
  '--pa-btn-border': colors.border,
  '--pa-btn-bg-hover': colors.fillHover,
  '--pa-btn-border-hover': colors.borderHi,
  fontFamily: font.body,
} as CSSProperties);

/** An underlined text link. Cyan on hover: this view already spells "a link"
 *  in cyan (site ↗ / repo ↗ / open project ↗), and these had no hover at all. */
export const growLink = (colors: ThemeColors): CSSProperties => ({
  '--pa-btn-fg': colors.text,
  '--pa-btn-fg-hover': colors.accentText,
  '--pa-btn-bg-hover': 'transparent',
  '--pa-btn-pad': '0',
  fontFamily: font.body,
  textDecoration: 'underline',
} as CSSProperties);

/** A text affordance with no chrome — `bare`, muted, coming up to full on
 *  hover. Padding stays at zero because preflight gave these none. */
export const growBare = (colors: ThemeColors): CSSProperties => ({
  '--pa-btn-fg': colors.textMuted,
  '--pa-btn-fg-hover': colors.text,
  '--pa-btn-bg-hover': 'transparent',
  '--pa-btn-pad': '0',
  fontFamily: font.body,
} as CSSProperties);
