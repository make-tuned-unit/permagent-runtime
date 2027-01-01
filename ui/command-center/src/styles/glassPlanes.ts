/**
 * The Liquid Glass look, in one file (facelift phase 1 + 2a, 2026-11-24).
 *
 * EVERY visual value of the glass look lives here and is emitted by
 * `tokens.ts` as a CSS variable: the field, the canvas, the card and slab
 * tiers, the control rim, the on-glass ink, the hover lift. Components and
 * `index.css` only read `var(--...)`; nothing about the look is hard-coded
 * anywhere else, so retuning the look is an edit to this file.
 *
 * Pure data and string builders with no imports, so `tokens.ts` can use them
 * without a cycle.
 *
 * GATING. The look applies only under `html.native-vibrancy`, the class Tauri
 * alone sets (lib/windowChrome.ts). A phone or a remote browser loading the
 * same bundle at `/ui/` keeps the opaque canvas and solid cards.
 *
 * NO `backdrop-filter` on the card and slab, by construction and by test
 * (`glassPlanes.test.ts`): they sit on a smooth static field, so a blur of it
 * returns the field. The translucency shows the field through the fill; rim
 * light and shadow, not fill contrast, define the edge. These are NEW tiers
 * beside `GLASS_TIERS` (menus, popovers, bars), which are untouched.
 *
 * What lives here
 *   CANVAS      the opaque content plane a browser sees, and the canvas edge
 *   FIELD       the ambient field, painted ONCE on the app canvas
 *   PLANES      the pseudo-glass `card` and `slab` tiers
 *   CONTROL_RIM the rim of a control-tier surface (the chat composer)
 *   GLASS_INK   secondary text colours for text printed on glass
 *   LIFT        the hover lift of an interactive card
 */

export type PlaneThemeId = 'graphite' | 'dark' | 'aurora' | 'silver';
export type Rgb = readonly [number, number, number];
/** `glass` normal; `contrast` Increase Contrast; `opaque` Reduce Transparency. */
export type PlaneState = 'glass' | 'contrast' | 'opaque';
export type PlaneTier = 'card' | 'slab';

// Geometry (GLASS_INSET 8, WINDOW_RADIUS 16, canvas radius concentric(16, 8) = 8)
// is in tokens.ts; the canvas reuses it.

const hexRgb = (hex: string): Rgb => {
  const s = hex.replace('#', '');
  return [parseInt(s.slice(0, 2), 16), parseInt(s.slice(2, 4), 16), parseInt(s.slice(4, 6), 16)];
};
const rgba = (c: Rgb, a: number) => `rgba(${c[0]},${c[1]},${c[2]},${a})`;

/** The opaque content plane (what a browser sees): flat colour plus a faint
 *  vertical lift at the top. `edge` is the shadow that frames the canvas over
 *  the native material. */
export interface CanvasSpec { base: string; top: string; fade: number; edge: string }
export const CANVAS: Record<PlaneThemeId, CanvasSpec> = {
  graphite: { base: '#16171A', top: '#1F2025', fade: 240,
    edge: '0 0 0 0.5px rgba(255,255,255,0.10), 0 4px 18px rgba(0,0,0,0.32)' },
  dark: { base: '#081221', top: '#0E2138', fade: 240,
    edge: '0 0 0 0.5px rgba(255,255,255,0.10), 0 4px 18px rgba(0,0,0,0.30)' },
  aurora: { base: '#110924', top: '#211145', fade: 240,
    edge: '0 0 0 0.5px rgba(255,255,255,0.12), 0 4px 18px rgba(0,0,0,0.34)' },
  silver: { base: '#F8FAFC', top: '#FFFFFF', fade: 240,
    edge: '0 0 0 0.5px rgba(30,37,48,0.12), 0 4px 18px rgba(30,37,48,0.12)' },
};
export function canvasCss(t: PlaneThemeId): string {
  const c = CANVAS[t];
  return `linear-gradient(180deg, ${c.top} 0, ${c.base} ${c.fade}px), ${c.base}`;
}

/* ---- The field --------------------------------------------------------- */

/** A soft radial blob in unit coordinates: centre (x, y), radii (rx, ry) as
 *  fractions of the field's width and height, so the geometry is aspect-free. */
export interface Blob { rgb: Rgb; alpha: number; x: number; y: number; rx: number; ry: number }
/** The blob fades linearly to transparent at this fraction of its radii. */
export const BLOB_END = 0.7;
export interface FieldSpec { base: string; blobs: readonly Blob[]; grain: { rgb: Rgb; alpha: number } }

/**
 * Distinct atmospheric fields per theme:
 * - `graphite` (System dark): neutral Apple charcoal/graphite with zero colour cast.
 * - `dark` (Permagent dark): deep midnight-ocean navy lit by electric cyan-teal.
 * - `aurora`: cosmic violet-indigo lit by northern-lights magenta/violet and aurora cyan.
 * - `silver`: cool daylight pearl tint.
 */
export const FIELD: Record<PlaneThemeId, FieldSpec> = {
  graphite: { base: '#16171A', grain: { rgb: [255, 255, 255], alpha: 0.03 }, blobs: [
    { rgb: [162, 166, 174], alpha: 0.10, x: 0.12, y: 0.04, rx: 0.62, ry: 0.55 },
    { rgb: [122, 126, 134], alpha: 0.08, x: 0.90, y: 0.40, rx: 0.50, ry: 0.48 },
    { rgb: [72, 75, 82], alpha: 0.14, x: 0.60, y: 1.0, rx: 0.65, ry: 0.55 },
  ] },
  dark: { base: '#081221', grain: { rgb: [255, 255, 255], alpha: 0.04 }, blobs: [
    { rgb: [0, 213, 255], alpha: 0.30, x: 0.12, y: 0.04, rx: 0.62, ry: 0.55 },
    { rgb: [0, 145, 195], alpha: 0.24, x: 0.90, y: 0.40, rx: 0.50, ry: 0.48 },
    { rgb: [12, 54, 132], alpha: 0.36, x: 0.60, y: 1.0, rx: 0.65, ry: 0.55 },
  ] },
  aurora: { base: '#110924', grain: { rgb: [255, 255, 255], alpha: 0.04 }, blobs: [
    { rgb: [176, 72, 230], alpha: 0.32, x: 0.14, y: 0.05, rx: 0.62, ry: 0.55 },
    { rgb: [0, 198, 225], alpha: 0.22, x: 0.88, y: 0.38, rx: 0.50, ry: 0.48 },
    { rgb: [108, 40, 185], alpha: 0.36, x: 0.58, y: 0.98, rx: 0.66, ry: 0.56 },
  ] },
  silver: { base: '#F3F6FA', grain: { rgb: [30, 37, 48], alpha: 0.04 }, blobs: [
    { rgb: [0, 170, 220], alpha: 0.30, x: 0.12, y: 0.04, rx: 0.62, ry: 0.55 },
    { rgb: [60, 130, 220], alpha: 0.22, x: 0.90, y: 0.48, rx: 0.52, ry: 0.50 },
  ] },
};

/**
 * Tint wash for the translucent canvas over native window vibrancy. Strong
 * enough (< 0.60) that each theme holds its unmistakable identity regardless of
 * the desktop wallpaper behind the window, while still letting native vibrancy
 * breathe through.
 */
export const CANVAS_TINT: Record<PlaneThemeId, { rgb: Rgb; alpha: number }> = {
  graphite: { rgb: [22, 23, 26], alpha: 0.56 },
  dark: { rgb: [4, 34, 62], alpha: 0.58 },
  aurora: { rgb: [32, 12, 62], alpha: 0.58 },
  silver: { rgb: [150, 200, 235], alpha: 0.30 },
};
/** The tint alone: what a translucent canvas wears over native glass. */
export function canvasTintCss(t: PlaneThemeId): string {
  const c = CANVAS_TINT[t];
  return rgba(c.rgb, c.alpha);
}
/** The blobs without the opaque base, over the tint wash, for the native-glass canvas. */
export function fieldOverNativeCss(t: PlaneThemeId): string {
  const f = FIELD[t];
  const blobs = f.blobs.map(b => `radial-gradient(${pct(b.rx)} ${pct(b.ry)} at ${pct(b.x)} ${pct(b.y)}, ${rgba(b.rgb, b.alpha)}, transparent ${BLOB_END * 100}%)`);
  return [...blobs, canvasTintCss(t)].join(', ');
}

/** A tiny tiling noise, baked into the image's own alpha (so no CSS filter and no
 *  opacity layer is involved): `feTurbulence` rendered once into a data URI. */
function grainUri(rgb: Rgb, alpha: number): string {
  const [r, g, b] = rgb.map(v => (v / 255).toFixed(3));
  // Written already percent-encoded (no literal angle brackets), as a data URI.
  const q = (v: string) => v.replace(/ /g, '%20');
  const svg = [
    `%3Csvg xmlns='http://www.w3.org/2000/svg' width='160' height='160'%3E`,
    `%3Cfilter id='n' x='0' y='0' width='100%25' height='100%25'%3E`,
    `%3CfeTurbulence type='fractalNoise' baseFrequency='0.9' numOctaves='2' stitchTiles='stitch'/%3E`,
    `%3CfeColorMatrix values='0 0 0 0 ${r} 0 0 0 0 ${g} 0 0 0 0 ${b} 0 0 0 ${alpha} 0'/%3E`,
    `%3C/filter%3E%3Crect width='160' height='160' filter='url(%23n)'/%3E%3C/svg%3E`,
  ].join('');
  return `url("data:image/svg+xml,${q(svg)}")`;
}
const pct = (v: number) => `${+(v * 100).toFixed(1)}%`;
export function fieldCss(t: PlaneThemeId): string {
  const f = FIELD[t];
  const blobs = f.blobs.map(b => `radial-gradient(${pct(b.rx)} ${pct(b.ry)} at ${pct(b.x)} ${pct(b.y)}, ${rgba(b.rgb, b.alpha)}, transparent ${BLOB_END * 100}%)`);
  return [`${grainUri(f.grain.rgb, f.grain.alpha)} 0 0 / 160px 160px repeat`, ...blobs, f.base].join(', ');
}
/** Reduce Transparency and Increase Contrast turn the field off: the flat base. */
export function fieldFor(t: PlaneThemeId, state: PlaneState): string {
  return state === 'glass' ? fieldCss(t) : FIELD[t].base;
}
/** The field's colour at a unit-square point (grain excluded; the test adds its bound). */
export function fieldAt(t: PlaneThemeId, nx: number, ny: number): Rgb {
  const f = FIELD[t];
  let c = hexRgb(f.base);
  // CSS paints the first listed layer on top, so composite from the last blob up.
  for (const b of [...f.blobs].reverse()) {
    const d = Math.hypot((nx - b.x) / b.rx, (ny - b.y) / b.ry);
    const a = d >= BLOB_END ? 0 : b.alpha * (1 - d / BLOB_END);
    c = [0, 1, 2].map(i => b.rgb[i] * a + c[i] * (1 - a)) as unknown as Rgb;
  }
  return c;
}

/* ---- Card and slab ----------------------------------------------------- */

/** A plane: translucent base under a stack of sheens, each fading to
 *  transparent at `stop`. `angle` 180 = from the top, 135 = from the top-left. */
export interface PlaneSpec {
  base: string; alpha: number;
  sheens: readonly { angle: number; rgb: Rgb; alpha: number; stop: number }[];
  /** The Reduce Transparency fill (the theme's flat surface). */
  opaque: string; hairline: string;
  /** Rim light, outer shadow, contact shadow. */
  rim: readonly string[]; rimContrast: readonly string[];
}
// Lighter panes of each theme's own tint: neutral charcoal for System dark,
// deep ocean-teal for Permagent dark, plum-violet for Aurora, white for Silver.
const graphitePlane = (alpha: number, outer: readonly string[]): PlaneSpec => ({
  base: '#2D2F36', alpha,
  sheens: [
    { angle: 180, rgb: [255, 255, 255], alpha: 0.10, stop: 36 },
    { angle: 135, rgb: [255, 255, 255], alpha: 0.03, stop: 55 },
  ],
  opaque: '#222327', hairline: 'inset 0 0 0 1px rgba(255,255,255,0.08)',
  rim: ['inset 0 0 0 0.5px rgba(255,255,255,0.24)', 'inset 0 1px 0 rgba(255,255,255,0.30)', ...outer],
  rimContrast: ['inset 0 0 0 1px rgba(255,255,255,0.50)', '0 1px 2px rgba(0,0,0,0.30)'],
});
const darkPlane = (alpha: number, outer: readonly string[]): PlaneSpec => ({
  base: '#163147', alpha,
  sheens: [
    { angle: 180, rgb: [255, 255, 255], alpha: 0.12, stop: 36 },
    { angle: 135, rgb: [255, 255, 255], alpha: 0.04, stop: 55 },
  ],
  opaque: '#1E2433', hairline: 'inset 0 0 0 1px rgba(255,255,255,0.07)',
  rim: ['inset 0 0 0 0.5px rgba(255,255,255,0.24)', 'inset 0 1px 0 rgba(255,255,255,0.30)', ...outer],
  rimContrast: ['inset 0 0 0 1px rgba(255,255,255,0.50)', '0 1px 2px rgba(0,0,0,0.30)'],
});
const auroraPlane = (alpha: number, outer: readonly string[]): PlaneSpec => ({
  base: '#2F1D4D', alpha,
  sheens: [
    { angle: 180, rgb: [232, 205, 255], alpha: 0.13, stop: 36 },
    { angle: 135, rgb: [192, 132, 252], alpha: 0.05, stop: 55 },
  ],
  opaque: '#24183B', hairline: 'inset 0 0 0 1px rgba(216,180,254,0.10)',
  rim: ['inset 0 0 0 0.5px rgba(255,255,255,0.24)', 'inset 0 1px 0 rgba(255,255,255,0.30)', ...outer],
  rimContrast: ['inset 0 0 0 1px rgba(255,255,255,0.50)', '0 1px 2px rgba(0,0,0,0.30)'],
});
const silverPlane = (alpha: number, outer: readonly string[]): PlaneSpec => ({
  base: '#FFFFFF', alpha,
  sheens: [
    { angle: 180, rgb: [255, 255, 255], alpha: 0.50, stop: 36 },
    { angle: 135, rgb: [255, 255, 255], alpha: 0.20, stop: 55 },
  ],
  opaque: '#FFFFFF', hairline: 'inset 0 0 0 1px rgba(167,176,190,0.35)',
  rim: ['inset 0 0 0 0.5px rgba(255,255,255,0.95)', 'inset 0 1px 0 rgba(255,255,255,1)', ...outer],
  rimContrast: ['inset 0 0 0 1px rgba(30,37,48,0.50)', '0 1px 2px rgba(30,37,48,0.12)'],
});
export const PLANES: Record<PlaneTier, Record<PlaneThemeId, PlaneSpec>> = {
  // Outer shadow then the contact shadow (the opaque state keeps the contact shadow only).
  card: {
    graphite: graphitePlane(0.42, ['0 10px 30px rgba(0,0,0,0.30)', '0 1px 2px rgba(0,0,0,0.30)']),
    dark: darkPlane(0.42, ['0 10px 30px rgba(0,0,0,0.28)', '0 1px 2px rgba(0,0,0,0.30)']),
    aurora: auroraPlane(0.42, ['0 10px 30px rgba(0,0,0,0.32)', '0 1px 2px rgba(0,0,0,0.32)']),
    silver: silverPlane(0.46, ['0 10px 30px rgba(30,37,48,0.12)', '0 1px 2px rgba(30,37,48,0.10)']),
  },
  slab: {
    graphite: graphitePlane(0.45, ['0 10px 30px rgba(0,0,0,0.28)', '0 1px 2px rgba(0,0,0,0.28)']),
    dark: darkPlane(0.45, ['0 10px 30px rgba(0,0,0,0.26)', '0 1px 2px rgba(0,0,0,0.28)']),
    aurora: auroraPlane(0.45, ['0 10px 30px rgba(0,0,0,0.30)', '0 1px 2px rgba(0,0,0,0.30)']),
    silver: silverPlane(0.50, ['0 10px 30px rgba(30,37,48,0.10)', '0 1px 2px rgba(30,37,48,0.08)']),
  },
};
/** The veil under a modal's text bands (header, body, footer). A modal sits on
 *  the panel glass over the page, and page text read through that glass behind
 *  the title and the buttons. The veil is the theme's own flat surface at 0.90,
 *  so the glass still shows at the rim and the page cannot show through the
 *  text; Increase Contrast takes it to 0.97 and Reduce Transparency to the solid
 *  surface itself. */
export const MODAL_VEIL = { glass: 0.90, contrast: 0.97 } as const;
export function modalVeil(t: PlaneThemeId, state: PlaneState): string {
  const p = PLANES.slab[t];
  if (state === 'opaque') return p.opaque;
  return rgba(hexRgb(p.opaque), state === 'contrast' ? MODAL_VEIL.contrast : MODAL_VEIL.glass);
}
/** Corner radius of the glass planes, px (applied by index.css; the Card/Slab
 *  inline radius is the opaque fallback a browser keeps). Kept strictly below
 *  WINDOW_RADIUS (16) so slabs and cards harmonize concentrically inside the
 *  inset canvas rather than bulging past the outer window corner. */
export const PLANE_RADIUS: Record<PlaneTier, number> = { card: 12, slab: 14 };
export function planeFill(tier: PlaneTier, t: PlaneThemeId, state: PlaneState): string {
  const p = PLANES[tier][t];
  if (state === 'opaque') return p.opaque;
  if (state === 'contrast') return rgba(hexRgb(p.base), 0.94);
  const sheens = p.sheens.map(s => `linear-gradient(${s.angle}deg, ${rgba(s.rgb, s.alpha)}, transparent ${s.stop}%)`);
  return [...sheens, rgba(hexRgb(p.base), p.alpha)].join(', ');
}
export function planeShadow(tier: PlaneTier, t: PlaneThemeId, state: PlaneState): string {
  const p = PLANES[tier][t];
  if (state === 'opaque') return [p.hairline, p.rim[p.rim.length - 1]].join(', ');
  if (state === 'contrast') return p.rimContrast.join(', ');
  return p.rim.join(', ');
}

/* ---- The control tier's rim ---------------------------------------------- */

/** The rim of a control-tier surface (the chat composer): the same specular
 *  edge as the planes, with the control's shorter shadow. The fill is the
 *  existing `control` glass tier (`THEME_GLASS`), untouched. */
export const CONTROL_RIM: Record<PlaneThemeId, { rim: readonly string[]; rimContrast: readonly string[]; hairline: string }> = {
  graphite: { rim: ['inset 0 0 0 0.5px rgba(255,255,255,0.16)', 'inset 0 1px 0 rgba(255,255,255,0.20)', '0 6px 18px rgba(0,0,0,0.28)', '0 1px 2px rgba(0,0,0,0.30)'],
    rimContrast: ['inset 0 0 0 1px rgba(255,255,255,0.60)'], hairline: 'inset 0 0 0 1px rgba(255,255,255,0.08)' },
  dark: { rim: ['inset 0 0 0 0.5px rgba(255,255,255,0.16)', 'inset 0 1px 0 rgba(255,255,255,0.20)', '0 6px 18px rgba(0,0,0,0.26)', '0 1px 2px rgba(0,0,0,0.30)'],
    rimContrast: ['inset 0 0 0 1px rgba(255,255,255,0.60)'], hairline: 'inset 0 0 0 1px rgba(255,255,255,0.07)' },
  aurora: { rim: ['inset 0 0 0 0.5px rgba(233,213,255,0.20)', 'inset 0 1px 0 rgba(255,255,255,0.22)', '0 6px 18px rgba(0,0,0,0.30)', '0 1px 2px rgba(0,0,0,0.32)'],
    rimContrast: ['inset 0 0 0 1px rgba(255,255,255,0.60)'], hairline: 'inset 0 0 0 1px rgba(216,180,254,0.10)' },
  silver: { rim: ['inset 0 0 0 0.5px rgba(30,37,48,0.10)', 'inset 0 1px 0 rgba(255,255,255,0.95)', '0 6px 18px rgba(30,37,48,0.10)', '0 1px 2px rgba(30,37,48,0.10)'],
    rimContrast: ['inset 0 0 0 1px rgba(30,37,48,0.55)'], hairline: 'inset 0 0 0 1px rgba(167,176,190,0.35)' },
};
export function controlRim(t: PlaneThemeId, state: PlaneState): string {
  const c = CONTROL_RIM[t];
  return (state === 'opaque' ? [c.hairline] : state === 'contrast' ? c.rimContrast : c.rim).join(', ');
}

/* ---- Ink on glass ------------------------------------------------------- */

/**
 * Secondary text colours for text PRINTED ON GLASS (and on the field itself).
 * The app's `textMuted`/`textDim` are tuned for solid planes; on a plane at
 * 0.42-0.45 over this field they fall to about 3.6:1 and 2.2:1 at worst, so
 * text on glass wears these instead; `accent` is the link/label colour on glass,
 * a neutral (accent discipline: cyan is for the ONE primary action, the active
 * nav item and live dots only). Applied through `OnGlassContext`
 * (`<GlassView>` and `<Card>` provide it; `<SolidPlane>` takes it off), never
 * as a global swap, so reading planes keep their tuned colours.
 */
export const GLASS_INK: Record<PlaneThemeId, { muted: string; dim: string; accent: string }> = {
  graphite: { muted: '#D5D7DC', dim: '#CACDD4', accent: '#EAECEF' },
  dark: { muted: '#D6DCE4', dim: '#CCD4DE', accent: '#E8EEF5' },
  aurora: { muted: '#DDD5EC', dim: '#D1C7E4', accent: '#EFEAF8' },
  silver: { muted: '#4B5563', dim: '#566172', accent: '#1E2530' },
};

/* ---- Interaction -------------------------------------------------------- */

/** How far an interactive card rises on hover, in px (transform only, on the snappy spring). */
export const LIFT = { rise: 2 } as const;

/** Where the text sits on a card, for the worst-case contrast test: at least
 *  this far inside a card at least this big, where the sheens have already faded. */
export const TEXT_SAFE = { x: 16, y: 16, w: 240, h: 120 } as const;

/**
 * LIVE CONTAINERS (2026-11-24): the optical values of the motion layer.
 *
 * Material stays static: these are the PRE-PAINTED pieces the motion layer
 * moves (transform) or fades (opacity), never gradients that animate. The
 * stylesheet is `styles/surfaceMotion.css`; the material rules above carry no
 * animation (`glassPlanes.test.ts`).
 *
 *   SIGNAL      the work-start strip (a short neutral band that travels once
 *               along a container's top edge) and the edge emphasis a newly
 *               arrived decision wears for a moment
 *   CURSOR_LIGHT the highlight under the pointer on interactive glass
 *
 * Under Reduce Transparency every optical value is `none` (everything sits on
 * opaque planes); under Increase Contrast the strip gets stronger and the
 * cursor light is off.
 */
export const SIGNAL = {
  /** Strip height, px. */
  stripHeight: 2,
  /** The bright band's share of the strip's width (the rest is transparent). */
  stripBand: 0.3,
  /** The cursor light's diameter, px. */
  lightSize: 280,
} as const;
export const SIGNAL_OPTICS: Record<PlaneThemeId, {
  strip: Rgb; stripAlpha: number; stripAlphaContrast: number; edge: Rgb; edgeAlpha: number; light: Rgb; lightAlpha: number;
}> = {
  graphite: { strip: [255, 255, 255], stripAlpha: 0.58, stripAlphaContrast: 0.95, edge: [255, 255, 255], edgeAlpha: 0.28, light: [255, 255, 255], lightAlpha: 0.07 },
  dark: { strip: [255, 255, 255], stripAlpha: 0.62, stripAlphaContrast: 0.95, edge: [255, 255, 255], edgeAlpha: 0.30, light: [255, 255, 255], lightAlpha: 0.075 },
  aurora: { strip: [240, 225, 255], stripAlpha: 0.65, stripAlphaContrast: 0.95, edge: [233, 213, 255], edgeAlpha: 0.32, light: [233, 213, 255], lightAlpha: 0.085 },
  silver: { strip: [255, 255, 255], stripAlpha: 0.95, stripAlphaContrast: 1, edge: [30, 37, 48], edgeAlpha: 0.20, light: [255, 255, 255], lightAlpha: 0.7 },
};
/** A band, centred, over a transparent strip: one static gradient that is moved, never re-painted. */
export function signalStripCss(t: PlaneThemeId, state: PlaneState): string {
  if (state === 'opaque') return 'none';
  const o = SIGNAL_OPTICS[t];
  const a = state === 'contrast' ? o.stripAlphaContrast : o.stripAlpha;
  const half = (SIGNAL.stripBand * 100) / 2;
  return `linear-gradient(90deg, transparent ${50 - half * 2}%, ${rgba(o.strip, a)} ${50}%, transparent ${50 + half * 2}%)`;
}
/** The arrival's edge emphasis: an inset hairline, faded once. */
export function signalEdgeCss(t: PlaneThemeId, state: PlaneState): string {
  if (state === 'opaque') return 'none';
  const o = SIGNAL_OPTICS[t];
  return `inset 0 0 0 1px ${rgba(o.edge, state === 'contrast' ? 0.7 : o.edgeAlpha)}`;
}
/** The pre-painted spot the pointer moves. None when opaque or high-contrast. */
export function cursorLightCss(t: PlaneThemeId, state: PlaneState): string {
  if (state !== 'glass') return 'none';
  const o = SIGNAL_OPTICS[t];
  return `radial-gradient(circle closest-side, ${rgba(o.light, o.lightAlpha)}, ${rgba(o.light, 0)})`;
}
