/**
 * `<details>` height animation for engines without `::details-content`
 * (motion rule 5). Where the CSS path exists (index.css, `interpolate-size` +
 * `::details-content`) this installs nothing. Elsewhere, ONE document-level
 * listener animates every `<details>` open and closed with the Web Animations
 * API on the element's own height, so none of the call sites change.
 *
 * Open: the browser opens it as usual; a frame later its new height is known
 * and it animates from the closed height. Close: the click is held, the height
 * animates down to the summary, then `open` is removed. Reduced motion (either
 * mechanism), a missing WAAPI, or a re-entrant click all fall back to the
 * browser's instant toggle.
 */
import { duration } from '../styles/tokens';
import { prefersReducedMotion } from './motion';

export function detailsCssAnimates(): boolean {
  return typeof CSS !== 'undefined' && typeof CSS.supports === 'function'
    && CSS.supports('selector(::details-content)') && CSS.supports('interpolate-size: allow-keywords');
}

/** Easing for WAAPI: the CSS variable is not usable there, so the bezier twin. */
const EASING = 'cubic-bezier(0.22, 1, 0.36, 1)';

const running = new WeakSet<HTMLDetailsElement>();

function animateHeight(el: HTMLDetailsElement, from: number, to: number, done?: () => void) {
  if (typeof el.animate !== 'function' || from === to) { done?.(); return; }
  running.add(el);
  const prevOverflow = el.style.overflow;
  el.style.overflow = 'hidden';
  const anim = el.animate([{ height: `${from}px` }, { height: `${to}px` }], { duration: duration.smooth, easing: EASING });
  const finish = () => { el.style.overflow = prevOverflow; running.delete(el); done?.(); };
  anim.onfinish = finish;
  anim.oncancel = finish;
}

export function installDetailsFallback(root: Document = document): () => void {
  if (detailsCssAnimates()) return () => {};
  const onClick = (e: Event) => {
    const summary = (e.target as Element | null)?.closest?.('summary');
    const details = summary?.parentElement;
    if (!summary || !(details instanceof HTMLDetailsElement)) return;
    if (prefersReducedMotion() || running.has(details) || typeof details.animate !== 'function') return;
    const from = details.offsetHeight;
    if (details.open) {
      e.preventDefault();
      const to = (summary as HTMLElement).offsetHeight;
      animateHeight(details, from, to, () => { details.open = false; });
    } else {
      requestAnimationFrame(() => animateHeight(details, from, details.offsetHeight));
    }
  };
  root.addEventListener('click', onClick, true);
  return () => root.removeEventListener('click', onClick, true);
}
