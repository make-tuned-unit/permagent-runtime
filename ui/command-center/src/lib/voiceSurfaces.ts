// Which surfaces currently show a voice control (mic or orb). The in-app
// presence orb appears only when voice is live and nothing else does, so a
// live microphone always has exactly one visible way to end it. Each surface
// registers a token while it is on screen, like `setWorldPanelOpen`.
import { useEffect, useState, useSyncExternalStore, type RefObject } from 'react';

const surfaces = new Set<symbol>();
const subs = new Set<() => void>();

export function setVoiceSurface(token: symbol, on: boolean): void {
  const changed = on ? !surfaces.has(token) : surfaces.has(token);
  if (!changed) return;
  if (on) surfaces.add(token); else surfaces.delete(token);
  subs.forEach(s => s());
}
export function hasVoiceSurface(): boolean { return surfaces.size > 0; }
export function useHasVoiceSurface(): boolean {
  return useSyncExternalStore(cb => { subs.add(cb); return () => { subs.delete(cb); }; }, hasVoiceSurface);
}

/**
 * Register this component as a voice surface while mounted and, when a ref is
 * given, while that element has a real layout box (a hidden workspace tab does
 * not count). Without ResizeObserver (jsdom) it is assumed on screen.
 */
export function useVoiceSurface(ref?: RefObject<HTMLElement | null>): void {
  const [token] = useState(() => Symbol('voice-surface'));
  const [onScreen, setOnScreen] = useState(!ref || typeof ResizeObserver === 'undefined');
  useEffect(() => {
    if (!ref || typeof ResizeObserver === 'undefined') return;
    const el = ref.current;
    if (!el) return;
    const observer = new ResizeObserver(entries => {
      const rect = entries[entries.length - 1].contentRect;
      setOnScreen(rect.width > 1 && rect.height > 1);
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, [ref]);
  useEffect(() => {
    setVoiceSurface(token, onScreen);
    return () => setVoiceSurface(token, false);
  }, [token, onScreen]);
}
