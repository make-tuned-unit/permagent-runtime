/**
 * TEMPORARY comparison switch for the Liquid Glass facelift (phase 1).
 *
 * `data-glass-direction` on <html> is "faithful" (opaque content plane, solid
 * cards), "full" (ambient field behind Home and Settings, pseudo-glass card
 * and slab tiers) or "bold" (full, turned up: richer field with grain, more
 * translucent planes with liquid-glass edges, brighter muted ink on dark). The owner picks one from screenshots; the loser and this
 * file are then deleted. Settable by the harness through localStorage
 * (`permagent-glass-direction`) before load, or at runtime with
 * `window.__setGlassDirection('full')`. Default "faithful".
 */
export type GlassDirection = 'faithful' | 'full' | 'bold';
const KEY = 'permagent-glass-direction';

export function readGlassDirection(): GlassDirection {
  try {
    const v = localStorage.getItem(KEY);
    return v === 'full' || v === 'bold' ? v : 'faithful';
  } catch { return 'faithful'; }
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

// Applied at import (tokens.ts imports this first) so the attribute is on <html>
// before any module computes a colour.
initGlassDirection();
