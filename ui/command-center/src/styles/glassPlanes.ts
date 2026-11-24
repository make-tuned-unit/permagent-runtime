/**
 * The Liquid Glass facelift's content-layer tokens (phase 1, 2026-11-24).
 *
 * Pure data and string builders, no imports, so `tokens.ts` can emit them as
 * CSS variables without a cycle. Every value here is OPAQUE-by-default for a
 * browser: the stylesheet only reads them under `html.native-vibrancy`, the
 * class Tauri alone sets (lib/windowChrome.ts). A phone or remote browser
 * loading the same bundle at `/ui/` therefore keeps the opaque canvas.
 *
 * What lives here
 *   CANVAS      the opaque content plane (both directions)
 *   FIELD       the static ambient field behind Home and Settings (direction "full")
 *   PLANES      the pseudo-glass `card` and `slab` tiers (direction "full")
 *
 * The card and slab tiers have NO `backdrop-filter`, by construction and by
 * test (`glassPlanes.test.ts`): the field behind them is a smooth gradient,
 * so blurring it returns the field. The translucency shows the field through
 * the fill; rim light and shadow, not fill contrast, define the edge.
 * They are NEW tiers beside `GLASS_TIERS`; those and their tests are untouched.
 */

export type PlaneThemeId = 'dark' | 'aurora' | 'silver';
export type Rgb = readonly [number, number, number];
export type PlaneState = 'glass' | 'contrast' | 'opaque';

// Geometry (GLASS_INSET 8, WINDOW_RADIUS 16, canvas radius concentric(16, 8) = 8)
// is already in tokens.ts; the canvas reuses it.

const hexRgb = (hex: string): Rgb => {
  const s = hex.replace('#', '');
  return [parseInt(s.slice(0, 2), 16), parseInt(s.slice(2, 4), 16), parseInt(s.slice(4, 6), 16)];
};
const rgba = (c: Rgb, a: number) => `rgba(${c[0]},${c[1]},${c[2]},${a})`;

/** The opaque content plane: flat colour plus a faint vertical lift at the top. */
export interface CanvasSpec { base: string; top: string; fade: number; edge: string }
export const CANVAS: Record<PlaneThemeId, CanvasSpec> = {
  dark: { base: '#0B1220', top: '#101A2E', fade: 240,
    edge: '0 0 0 0.5px rgba(255,255,255,0.10), 0 4px 18px rgba(0,0,0,0.30)' },
  aurora: { base: '#0E0A1E', top: '#171036', fade: 240,
    edge: '0 0 0 0.5px rgba(255,255,255,0.10), 0 4px 18px rgba(0,0,0,0.32)' },
  silver: { base: '#F8FAFC', top: '#FFFFFF', fade: 240,
    edge: '0 0 0 0.5px rgba(30,37,48,0.12), 0 4px 18px rgba(30,37,48,0.12)' },
};
export function canvasCss(t: PlaneThemeId): string {
  const c = CANVAS[t];
  return `linear-gradient(180deg, ${c.top} 0, ${c.base} ${c.fade}px), ${c.base}`;
}

/** The ambient field: a base and soft static radial blobs. `alpha` is each blob's peak. */
export interface FieldSpec { base: string; blobs: readonly { rgb: Rgb; alpha: number; at: string; size: string }[] }
export const FIELD: Record<PlaneThemeId, FieldSpec> = {
  dark: { base: '#0B1220', blobs: [
    { rgb: [0, 213, 255], alpha: 0.16, at: '18% 12%', size: '60% 50%' },
    { rgb: [141, 68, 174], alpha: 0.12, at: '85% 80%', size: '50% 45%' },
  ] },
  // Aurora is the purple-led dark theme: the same two inks, swapped in weight.
  aurora: { base: '#0E0A1E', blobs: [
    { rgb: [141, 68, 174], alpha: 0.20, at: '18% 12%', size: '60% 50%' },
    { rgb: [0, 213, 255], alpha: 0.10, at: '85% 80%', size: '50% 45%' },
  ] },
  silver: { base: '#F8FAFC', blobs: [
    { rgb: [0, 191, 239], alpha: 0.22, at: '18% 12%', size: '60% 50%' },
    { rgb: [139, 92, 255], alpha: 0.16, at: '85% 80%', size: '50% 45%' },
  ] },
};
export function fieldCss(t: PlaneThemeId): string {
  const f = FIELD[t];
  return [...f.blobs.map(b => `radial-gradient(${b.size} at ${b.at}, ${rgba(b.rgb, b.alpha)}, transparent 70%)`), f.base].join(', ');
}

/**
 * One pseudo-glass tier: a translucent base (`base` at `alpha`) under a sheen
 * that runs `sheenTop` to `sheenBottom` alpha down the plane. Fills are
 * surface-tinted, never white veils, on dark (a white veil drops textMuted to
 * 4.17:1, spec F.2).
 */
export interface PlaneSpec {
  base: string; alpha: number;
  sheen: Rgb; sheenTop: number; sheenBottom: number; sheenStop: string;
  /** The Reduce Transparency fill (the theme's flat surface). */
  opaque: string;
  /** Hairline under Reduce Transparency. */
  hairline: string;
  /** Rim light and shadow, outermost last. */
  rim: readonly string[];
  /** Increase Contrast: opaque-ish fill, 1px rim at 0.5. */
  rimContrast: readonly string[];
}
export type PlaneTier = 'card' | 'slab';

const DARK_RIM = ['inset 0 0 0 0.5px rgba(255,255,255,0.10)', 'inset 0 1px 0 rgba(255,255,255,0.14)'];
const SILVER_RIM = ['inset 0 0 0 0.5px rgba(167,176,190,0.45)', 'inset 0 1px 0 rgba(255,255,255,0.90)'];

const darkPlane = (alpha: number, outer: readonly string[]): PlaneSpec => ({
  base: '#1E2433', alpha, sheen: [255, 255, 255], sheenTop: 0.07, sheenBottom: 0, sheenStop: '42%',
  opaque: '#1E2433', hairline: 'inset 0 0 0 1px rgba(255,255,255,0.07)',
  rim: [...DARK_RIM, ...outer],
  rimContrast: ['inset 0 0 0 1px rgba(255,255,255,0.50)', '0 1px 2px rgba(0,0,0,0.24)'],
});
const silverPlane = (alpha: number, outer: readonly string[]): PlaneSpec => ({
  base: '#FFFFFF', alpha, sheen: [255, 255, 255], sheenTop: 0.55, sheenBottom: 0.2, sheenStop: '100%',
  opaque: '#FFFFFF', hairline: 'inset 0 0 0 1px rgba(167,176,190,0.35)',
  rim: [...SILVER_RIM, ...outer],
  rimContrast: ['inset 0 0 0 1px rgba(30,37,48,0.50)', '0 1px 2px rgba(30,37,48,0.08)'],
});

export const PLANES: Record<PlaneTier, Record<PlaneThemeId, PlaneSpec>> = {
  card: {
    dark: darkPlane(0.55, ['0 1px 2px rgba(0,0,0,0.24)', '0 8px 24px rgba(0,0,0,0.18)']),
    aurora: darkPlane(0.55, ['0 1px 2px rgba(0,0,0,0.26)', '0 8px 24px rgba(0,0,0,0.22)']),
    silver: silverPlane(0.60, ['0 1px 2px rgba(30,37,48,0.08)', '0 6px 20px rgba(30,37,48,0.06)']),
  },
  // The slab is text-dense (a settings group), so it is a touch more opaque and
  // casts the quieter shadow; the corner is the larger `radius.xl`.
  slab: {
    dark: darkPlane(0.62, ['0 1px 2px rgba(0,0,0,0.22)', '0 6px 20px rgba(0,0,0,0.14)']),
    aurora: darkPlane(0.62, ['0 1px 2px rgba(0,0,0,0.24)', '0 6px 20px rgba(0,0,0,0.18)']),
    silver: silverPlane(0.66, ['0 1px 2px rgba(30,37,48,0.07)', '0 4px 16px rgba(30,37,48,0.05)']),
  },
};

/** The plane's `background` for a state. No `backdrop-filter` anywhere (tested). */
export function planeFill(tier: PlaneTier, t: PlaneThemeId, state: PlaneState): string {
  const p = PLANES[tier][t];
  if (state === 'opaque') return p.opaque;
  if (state === 'contrast') return rgba(hexRgb(p.base), 0.94);
  const sheen = `linear-gradient(180deg, ${rgba(p.sheen, p.sheenTop)}, ${rgba(p.sheen, p.sheenBottom)} ${p.sheenStop})`;
  return `${sheen}, ${rgba(hexRgb(p.base), p.alpha)}`;
}
export function planeShadow(tier: PlaneTier, t: PlaneThemeId, state: PlaneState): string {
  const p = PLANES[tier][t];
  if (state === 'opaque') return [p.hairline, p.rim[p.rim.length - 2]].join(', ');
  if (state === 'contrast') return p.rimContrast.join(', ');
  return p.rim.join(', ');
}
/** Reduce Transparency and Increase Contrast turn the field off: flat canvas colour. */
export function fieldFor(t: PlaneThemeId, state: PlaneState): string {
  return state === 'glass' ? fieldCss(t) : FIELD[t].base;
}
