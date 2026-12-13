/**
 * LOCAL MOTION BLOCK for the meeting surfaces (docs/design/MOTION_RULES_2026-11-18.md).
 *
 * The shared utilities (`.pa-enter`, `.pa-shake`, `.pa-expand`, `src/lib/motion.ts`)
 * are being added on another branch. Until they merge, the meeting surfaces carry
 * their own copies, built only from existing motion tokens, all under the
 * `pa-mtg-` prefix so a merge can swap them for the shared ones by search.
 *
 *   .pa-mtg-in     enter from scale 0.97 + opacity, origin = `--pa-mtg-origin`
 *   .pa-mtg-out    leave to scale 0.98 + opacity
 *   .pa-mtg-shake  one horizontal shake: 350ms, 6px, 4 cycles (transform only)
 *   <Expand>       height by grid-template-rows 0fr -> 1fr (the rules' fallback), snappy
 *
 * Reduced motion (media query and the app's own data attribute): a 150ms fade,
 * no shake, no height travel.
 */
import { cloneElement, useEffect, useInsertionEffect, useRef, useState, type ReactElement, type ReactNode } from 'react';
import { duration, ease } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';

/** Shake length (ms) and distance (px) from the rules; no token exists yet. */
const SHAKE_MS = 350;
const SHAKE_PX = 6;

/** Eight swings (four cycles) that settle at rest. */
const swing = (n: number) => Array.from({ length: 7 }, (_, i) => `${(i + 1) * 12.5}% { transform: translateX(${(i % 2 === 0 ? -1 : 1) * n}px); }`).join(' ');

const CSS = `
@keyframes pa-mtg-in { from { opacity: 0; transform: scale(0.97); } to { opacity: 1; transform: scale(1); } }
@keyframes pa-mtg-out { from { opacity: 1; transform: scale(1); } to { opacity: 0; transform: scale(0.98); } }
@keyframes pa-mtg-fade { from { opacity: 0; } to { opacity: 1; } }
@keyframes pa-mtg-shake { 0% { transform: translateX(0); } ${swing(SHAKE_PX)} 100% { transform: translateX(0); } }
.pa-mtg-in { transform-origin: var(--pa-mtg-origin, bottom left); animation: pa-mtg-in ${duration.enter}ms ${ease.out} both; animation-delay: var(--pa-mtg-delay, 0ms); }
.pa-mtg-out { transform-origin: var(--pa-mtg-origin, bottom left); animation: pa-mtg-out ${duration.exit}ms ${ease.in} both; }
.pa-mtg-shake { animation: pa-mtg-shake ${SHAKE_MS}ms ${ease.out} 1; }
.pa-mtg-fade { animation: pa-mtg-fade ${duration.base}ms ${ease.out} both; }
.pa-mtg-fadeout { animation: pa-mtg-fade ${duration.exit}ms ${ease.in} reverse both; }
.pa-mtg-expand { display: grid; grid-template-rows: 0fr; transition: grid-template-rows ${duration.snappy}ms ${ease.snappy}, opacity ${duration.base}ms ${ease.out}; }
.pa-mtg-expand[data-open='true'] { grid-template-rows: 1fr; }
.pa-mtg-expand > div { min-height: 0; overflow: hidden; padding: 3px; margin: -3px; }
@media (prefers-reduced-motion: reduce) {
  .pa-mtg-in, .pa-mtg-out { animation-name: pa-mtg-fade; animation-duration: ${duration.fade}ms; }
  .pa-mtg-out { animation-direction: reverse; }
  .pa-mtg-shake { animation: none; }
  .pa-mtg-fade, .pa-mtg-fadeout { animation-duration: ${duration.fade}ms; }
  .pa-mtg-expand { transition: opacity ${duration.fade}ms linear; }
}
:root[data-reduce-motion='true'] .pa-mtg-in, :root[data-reduce-motion='true'] .pa-mtg-out { animation-name: pa-mtg-fade; animation-duration: ${duration.fade}ms; }
:root[data-reduce-motion='true'] .pa-mtg-out { animation-direction: reverse; }
:root[data-reduce-motion='true'] .pa-mtg-shake { animation: none; }
:root[data-reduce-motion='true'] .pa-mtg-fade, :root[data-reduce-motion='true'] .pa-mtg-fadeout { animation-duration: ${duration.fade}ms; }
:root[data-reduce-motion='true'] .pa-mtg-expand { transition: opacity ${duration.fade}ms linear; }
`;

/** Puts the block in <head> once (not in the surface, so it is never read as text). */
export function MeetingMotionStyles() {
  // Before the first paint, so a card that is the first surface of a session
  // never shows one frame at full opacity before its entrance starts.
  useInsertionEffect(() => {
    if (document.head.querySelector('style[data-meeting-motion]')) return;
    const el = document.createElement('style');
    el.setAttribute('data-meeting-motion', '');
    el.textContent = CSS;
    document.head.appendChild(el);
  }, []);
  return null;
}

/** Content that grows to its natural height and back; nothing is sized in px. */
export function Expand({ open, children }: { open: boolean; children: ReactNode }) {
  const { reduceMotion } = useTheme();
  const [present, setPresent] = useState(open);
  const [shown, setShown] = useState(open);
  // Clipped while it travels, visible once settled (a dropdown inside must not be cut off).
  const [settled, setSettled] = useState(open);
  useEffect(() => {
    if (open) {
      setPresent(true);
      const r = requestAnimationFrame(() => requestAnimationFrame(() => setShown(true)));
      const t = setTimeout(() => setSettled(true), reduceMotion ? 0 : duration.snappy + 50);
      return () => { cancelAnimationFrame(r); clearTimeout(t); };
    }
    setShown(false);
    setSettled(false);
    if (reduceMotion) { setPresent(false); return; }
    const t = setTimeout(() => setPresent(false), duration.snappy);
    return () => clearTimeout(t);
  }, [open, reduceMotion]);
  if (!present) return null;
  const inert = open ? {} : { inert: '' } as Record<string, string>;
  return (
    <div className="pa-mtg-expand" data-open={shown} aria-hidden={open ? undefined : true} style={{ opacity: shown ? 1 : 0 }} {...inert}>
      <div style={settled ? { overflow: 'visible' } : undefined}>{children}</div>
    </div>
  );
}

/**
 * Keeps the last surface on screen while it leaves (fade + scale to 0.98), then
 * drops it. `surface` is a PanelFrame element (or null); while leaving the
 * clone gets `leaving`. Reduced motion (the app setting) drops it at once.
 */
export function useExitFrame(surface: ReactElement | null): ReactElement | null {
  const { reduceMotion } = useTheme();
  const last = useRef<ReactElement | null>(null);
  const [, bump] = useState(0);
  if (surface) last.current = surface;
  const leaving = surface === null && last.current !== null;
  useEffect(() => {
    if (!leaving) return;
    if (reduceMotion) { last.current = null; bump(n => n + 1); return; }
    const t = setTimeout(() => { last.current = null; bump(n => n + 1); }, duration.exit);
    return () => clearTimeout(t);
  }, [leaving, reduceMotion]);
  if (surface) return surface;
  return last.current && !reduceMotion ? cloneElement(last.current, { leaving: true }) : null;
}
