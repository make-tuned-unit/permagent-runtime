/**
 * Rule 7: a theme flip lands on one frame. Dependency-free on purpose:
 * `styles/tokens.ts` (which `lib/motion.ts` imports) needs it for the OS
 * appearance flip, so it cannot live behind that import.
 */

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

