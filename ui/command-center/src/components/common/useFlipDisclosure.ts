/**
 * useFlipDisclosure: open content in place WITHOUT animating height (live
 * containers, Phase 3, 2026-11-24; motion rule 5 as the owner's playbook
 * reads it: measure the final layout, then FLIP the neighbours).
 *
 *   1. `run(update)` records where every `[data-flip]` element inside the root sits,
 *   2. commits the update synchronously, so the DOM is already in its FINAL layout
 *      (the revealed content is mounted at full size at once),
 *   3. measures again and animates each element that moved from its old place to
 *      the new by `transform` only (Y, 462 ms, the snappy spring), and fades the
 *      revealed content (`[data-flip-reveal]`) in over 250 ms.
 *
 * No height, no scale, no clipping: text is never stretched or cut mid-reveal.
 * Reduce Motion, a hidden window and an engine without WAAPI commit the final
 * layout at once. At most `maxAnimatedElements` moved elements animate.
 */
import { useCallback, useRef } from 'react';
import { flushSync } from 'react-dom';
import { duration, ease, getReduceMotion, surfaceMotion } from '../../styles/tokens';

/** WAAPI does not resolve `var()` in an easing: read the spring's resolved value. */
function spring(): string {
  try { return getComputedStyle(document.documentElement).getPropertyValue('--pa-ease-snappy').trim() || 'cubic-bezier(0.34, 1.4, 0.64, 1)'; } catch { return 'cubic-bezier(0.34, 1.4, 0.64, 1)'; }
}
import { readWindowActive } from '../../lib/windowActivity';

export function useFlipDisclosure<T extends HTMLElement = HTMLElement>() {
  const rootRef = useRef<T | null>(null);
  const run = useCallback((update: () => void) => {
    const root = rootRef.current;
    const animate = !!root && !getReduceMotion() && readWindowActive() && typeof root.animate === 'function';
    const before = new Map<Element, number>();
    if (animate) for (const el of root!.querySelectorAll('[data-flip]')) before.set(el, el.getBoundingClientRect().top);
    flushSync(update);
    if (!animate) return;
    const easing = spring();
    let moved = 0;
    for (const el of root!.querySelectorAll<HTMLElement>('[data-flip]')) {
      const was = before.get(el);
      if (was === undefined) continue;
      const dy = was - el.getBoundingClientRect().top;
      if (Math.abs(dy) < 1 || moved >= surfaceMotion.maxAnimatedElements) continue;
      moved += 1;
      el.animate([{ transform: `translateY(${dy}px)` }, { transform: 'translateY(0)' }], { duration: duration.snappy, easing, fill: 'backwards' });
    }
    for (const el of root!.querySelectorAll<HTMLElement>('[data-flip-reveal]')) {
      if (before.has(el)) continue;
      el.animate([{ opacity: 0 }, { opacity: 1 }], { duration: surfaceMotion.attentionEnter, easing: ease.out, fill: 'backwards' });
    }
  }, []);
  return { rootRef, run };
}
