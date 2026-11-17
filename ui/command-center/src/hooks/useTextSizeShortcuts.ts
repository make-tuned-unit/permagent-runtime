/**
 * ⌘+ / ⌘− / ⌘0 change the app's text size inside the web view (C7). Tauri's
 * own zoom hotkeys are off by default (`zoomHotkeysEnabled`, validation
 * report T5), and turning them on would be a page zoom — the wrong tool, see
 * `TEXT_SCALES` in styles/tokens.ts — so the renderer handles the keys itself.
 *
 *   ⌘= or ⌘+   one step larger  (100 → 110 → 125 → 150 → 175 → 200%)
 *   ⌘−         one step smaller
 *   ⌘0         back to 100%
 *
 * Ctrl stands in for ⌘ off macOS. `yieldTo` lets a surface that owns the
 * same keys keep them: the in-app browser zooms its PAGE with them while it
 * is on screen. A key another handler already took (`defaultPrevented`) is
 * left alone too.
 */
import { useEffect, useRef } from 'react';
import { setTextScale, stepTextScale } from '../styles/tokens';

/** +1 larger, −1 smaller, 0 reset, null for any other key. */
export function textSizeKey(e: Pick<KeyboardEvent, 'key' | 'metaKey' | 'ctrlKey' | 'altKey'>): 1 | -1 | 0 | null {
  if (!(e.metaKey || e.ctrlKey) || e.altKey) return null;
  if (e.key === '=' || e.key === '+') return 1;
  if (e.key === '-' || e.key === '−' || e.key === '_') return -1;
  if (e.key === '0') return 0;
  return null;
}

export function useTextSizeShortcuts(yieldTo?: () => boolean): void {
  const yieldRef = useRef(yieldTo);
  yieldRef.current = yieldTo;
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const step = textSizeKey(e);
      if (step === null || e.defaultPrevented || yieldRef.current?.()) return;
      e.preventDefault();
      if (step === 0) setTextScale(1);
      else stepTextScale(step);
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);
}
