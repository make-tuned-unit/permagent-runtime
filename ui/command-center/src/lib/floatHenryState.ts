// Whether the floating Henry window is currently on screen. The in-app orb
// hides while it is. Tiny external store so VoicePresence can subscribe.
import { useSyncExternalStore } from 'react';

let active = false;
const visibleWorlds = new Set<symbol>();
const subs = new Set<() => void>();
const worldSubs = new Set<() => void>();
export function setFloatActive(on: boolean): void {
  if (active === on) return;
  active = on;
  subs.forEach(s => s());
}
export function isFloatActive(): boolean { return active; }
export function useFloatActive(): boolean {
  return useSyncExternalStore(cb => { subs.add(cb); return () => { subs.delete(cb); }; }, () => active);
}

/** Actual visibility reported by ForumView after both host and layout checks. */
export function setWorldInstanceVisible(token: symbol, on: boolean): void {
  const changed = on ? !visibleWorlds.has(token) : visibleWorlds.has(token);
  if (!changed) return;
  if (on) visibleWorlds.add(token); else visibleWorlds.delete(token);
  worldSubs.forEach(s => s());
}
export function isWorldSurfaceVisible(): boolean { return visibleWorlds.size > 0; }
export function useWorldSurfaceVisible(): boolean {
  return useSyncExternalStore(cb => { worldSubs.add(cb); return () => { worldSubs.delete(cb); }; }, isWorldSurfaceVisible);
}
