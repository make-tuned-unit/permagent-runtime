/**
 * TEMPORARY comparison switch for the Liquid Glass facelift (phase 1).
 *
 * `data-glass-direction` on <html> is "faithful" (opaque content plane, solid
 * cards) or "full" (ambient field behind Home and Settings, pseudo-glass card
 * and slab tiers). The owner picks one from screenshots; the loser and this
 * file are then deleted. Settable by the harness through localStorage
 * (`permagent-glass-direction`) before load, or at runtime with
 * `window.__setGlassDirection('full')`. Default "faithful".
 */
export type GlassDirection = 'faithful' | 'full';
const KEY = 'permagent-glass-direction';

export function readGlassDirection(): GlassDirection {
  try { return localStorage.getItem(KEY) === 'full' ? 'full' : 'faithful'; } catch { return 'faithful'; }
}

export function setGlassDirection(d: GlassDirection): void {
  try { localStorage.setItem(KEY, d); } catch { /* private window */ }
  document.documentElement.dataset.glassDirection = d;
}

export function initGlassDirection(): void {
  if (typeof document === 'undefined') return;
  document.documentElement.dataset.glassDirection = readGlassDirection();
  (window as unknown as { __setGlassDirection?: (d: GlassDirection) => void }).__setGlassDirection = setGlassDirection;
}
