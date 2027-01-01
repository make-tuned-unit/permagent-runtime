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
import './meetingMotion.css';
import { cloneElement, useEffect, useRef, useState, type ReactElement, type ReactNode } from 'react';
import { duration } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';

/** Static CSS (`meetingMotion.css`) owns the rules so Tauri's CSP never blocks
 *  them; keep the component export so existing callers stay unchanged. */
export function MeetingMotionStyles() {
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
    <div className="pa-expand" data-open={shown ? 'true' : 'false'} data-settled={settled ? 'true' : undefined} aria-hidden={open ? undefined : true} style={{ opacity: shown ? 1 : 0 }} {...inert}>
      <div className="pa-expand__inner" style={settled ? { overflow: 'visible' } : undefined}>{children}</div>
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
