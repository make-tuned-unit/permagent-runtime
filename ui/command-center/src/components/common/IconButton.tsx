/**
 * IconButton — a glyph-only button (Liquid Glass phase 2, step B1).
 *
 * Before this, icon buttons were `<Button variant="bare">` plus a per-site
 * `width`/`height` and `'--pa-btn-pad': '0'` — 104 of them, in a dozen
 * sizes, several with no accessible name at all. This is `Button` (so it
 * keeps hover, the springy press, pending/success/failure and the focus ring
 * from `.pa-btn`) with three things decided once:
 *
 *   - a SQUARE box from the control sizes (spec §2.2): small 20, medium 24,
 *     large 28 (the default 28x28 hit target, HIG Accessibility), and the
 *     toolbar button 32x28 (spec §6.4);
 *   - the corner by role: small/medium are rounded rectangles, large and
 *     toolbar are capsules (spec §2.3);
 *   - `label` is REQUIRED and becomes `aria-label`: a glyph is not a name.
 *
 * Resting ink is `textMuted`, coming up to `text` on hover over the neutral
 * fill ladder — the pattern most of the app's hand-rolled icon buttons were
 * reaching for with JS mouse handlers. `selected` is the toggle state
 * (`aria-pressed`) on the accent wash, in `accentText`.
 */

import { forwardRef } from 'react';
import type { CSSProperties, ReactNode } from 'react';
import { control, icon, metrics, shape } from '../../styles/tokens';
import type { ThemeColors } from '../../styles/tokens';
import { Button, type ButtonProps } from './Button';

export type IconButtonSize = 'small' | 'medium' | 'large' | 'toolbar';

/** Box (width x height), corner and glyph size per size. */
export const ICON_BUTTON: Record<IconButtonSize, { width: number; height: number; radius: number; glyph: number }> = {
  small: { width: control.small.height, height: control.small.height, radius: shape.controlSmall, glyph: icon.sm },
  medium: { width: control.medium.height, height: control.medium.height, radius: shape.control, glyph: icon.sm },
  large: { width: control.large.height, height: control.large.height, radius: shape.capsule, glyph: icon.md },
  toolbar: { ...metrics.toolbarButton, radius: shape.capsule, glyph: icon.md },
};

export interface IconButtonProps extends Omit<ButtonProps, 'children' | 'size' | 'variant' | 'aria-label'> {
  /** Accessible name. Required — there is no visible text to fall back on. */
  label: string;
  /** The glyph. Size it with `ICON_BUTTON[size].glyph` (or `icon.*`). */
  children: ReactNode;
  size?: IconButtonSize;
  /** Toggle state: reported as `aria-pressed`, drawn on the accent wash. */
  selected?: boolean;
}

function iconVars(colors: ThemeColors, selected: boolean | undefined): CSSProperties {
  return {
    '--pa-btn-fg': selected ? colors.accentText : colors.textMuted,
    '--pa-btn-fg-hover': selected ? colors.accentText : colors.text,
    '--pa-btn-bg': selected ? colors.cyanSoft : 'transparent',
    '--pa-btn-bg-hover': selected ? colors.cyanSoft : colors.fillHover,
    '--pa-btn-bg-active': colors.fillActive,
    '--pa-btn-border': 'transparent',
    '--pa-btn-border-hover': 'transparent',
  } as CSSProperties;
}

export const IconButton = forwardRef<HTMLButtonElement, IconButtonProps>(function IconButton(
  { label, children, size = 'large', selected, colors, style, ...rest },
  ref,
) {
  const box = ICON_BUTTON[size];
  return (
    <Button
      {...rest}
      ref={ref}
      colors={colors}
      variant="bare"
      aria-label={label}
      aria-pressed={selected === undefined ? undefined : selected}
      data-icon-size={size}
      style={{
        ...iconVars(colors, selected),
        '--pa-btn-pad': '0',
        '--pa-btn-radius': `${box.radius}px`,
        width: box.width,
        height: box.height,
        flex: 'none',
        ...style,
      } as CSSProperties}
    >
      {children}
    </Button>
  );
});
