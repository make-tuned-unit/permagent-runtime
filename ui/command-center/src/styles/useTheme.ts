import { useContext, useState, useEffect } from 'react';
import { OnGlassContext } from './onGlass';
import {
  getTheme, getThemePref, getThemeGradient, getThemedColors, getOnGlassColors, getThemedGlass, onThemeChange,
  getMobiusGlow, getIdleAnim,
  getDensity, getReduceMotion, getReduceTransparency, getIncreaseContrast, getTextScale,
} from './tokens';
import type { ThemeId, ThemeColors, ThemeGlass, GlassSurface, IdleAnim, UIDensity } from './tokens';

export function useTheme() {
  const [, setTick] = useState(0);
  useEffect(() => onThemeChange(() => setTick(t => t + 1)), []);
  const onGlass = useContext(OnGlassContext);
  // Most rows only use colors. Read storage-backed preferences on demand.
  // The window-wide CSS attributes are maintained once in tokens.ts.
  return {
    theme: getTheme(),
    themePref: getThemePref(),
    gradient: getThemeGradient(),
    // On glass the secondary inks are the on-glass ones (styles/onGlass.ts).
    colors: onGlass ? getOnGlassColors() : getThemedColors(),
    // The two glass surfaces for the active theme. Prefer the `<Glass>`
    // primitive or `glassSurface()` over spreading these by hand — they are
    // exposed for the cases that genuinely need the raw values.
    glass: getThemedGlass(),
    get reduceTransparency() { return getReduceTransparency(); },
    // Increase Contrast (A9): colours and glass already arrive in their
    // high-contrast form; this is for the few surfaces that draw differently.
    increaseContrast: getIncreaseContrast(),
    get mobiusGlow() { return getMobiusGlow(); },
    get idleAnim() { return getIdleAnim(); },
    get density() { return getDensity(); },
    /** Text size, 1 (100%) to 2 (200%) — C7. */
    textScale: getTextScale(),
    get reduceMotion() { return getReduceMotion(); },
  };
}

export type { ThemeId, ThemeColors, ThemeGlass, GlassSurface, IdleAnim, UIDensity };
