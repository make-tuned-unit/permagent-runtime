// @vitest-environment jsdom
/**
 * Gates for the Liquid Glass look (styles/glassPlanes.ts): the field, the card
 * and slab tiers, the on-glass ink and the inset canvas. They sit BESIDE the
 * frozen `glassTokens.test.ts` / `semanticContrast.test.ts` (which keep
 * guarding `GLASS_TIERS`) and loosen nothing there.
 *
 * Four promises:
 *   1. TEXT FLOOR. The field's worst case is SAMPLED from the real gradient
 *      geometry (grain at its maximum alpha), and every card and slab tier
 *      composited over it holds the on-glass secondary inks at 4.5:1 and
 *      primary text at 7:1, in every theme.
 *   2. NO FILTER. The card and slab tiers (and every rule that paints them or
 *      the field) carry no `backdrop-filter`, `will-change` or animation.
 *   3. NATIVE ONLY. Without `html.native-vibrancy` (a phone or a remote
 *      browser loading the same bundle) the content canvas is opaque and no
 *      glass rule applies.
 *   4. ONE PLACE. The look's values live in glassPlanes.ts: the glass section of
 *      index.css and the glass primitives hold no colour, shadow or radius literal.
 */
import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';

import {
  CANVAS, CANVAS_TINT, CONTROL_RIM, FIELD, GLASS_INK, LIFT, PLANES, TEXT_SAFE, canvasCss, controlRim, fieldAt, fieldCss, fieldFor,
  PLANE_RADIUS, MODAL_VEIL, modalVeil, canvasTintCss, fieldOverNativeCss, planeFill, planeShadow,
  type PlaneState, type PlaneThemeId, type PlaneTier, type Rgb,
} from './glassPlanes';
import {
  GLASS_INSET, WINDOW_RADIUS, concentric, getIncreaseContrast, getOnGlassColors, getThemedColors, getThemePref,
  setNativeIncreaseContrast, setNativeReduceTransparency, setTheme, type ThemeId,
} from './tokens';

const THEMES: PlaneThemeId[] = ['graphite', 'dark', 'aurora', 'silver'];
const TIERS: PlaneTier[] = ['card', 'slab'];
// jsdom's import.meta.url is not a file URL; vitest runs with the repo's src/ as cwd or one level up.
const SRC = [join(process.cwd(), 'src'), process.cwd()].find(d => existsSync(join(d, 'index.css')))!;
const INITIAL = getThemePref();
const stripComments = (css: string) => css.replace(/\/\*[\s\S]*?\*\//g, '');
const readCss = () => readFileSync(join(SRC, 'index.css'), 'utf8');
/** The glass section of index.css, comments stripped. */
function glassCss(): string {
  const raw = readCss();
  return stripComments(raw.slice(raw.lastIndexOf('/*', raw.indexOf('Liquid Glass facelift')), raw.indexOf('/* Scrollbar styling')));
}

const hex = (h: string): Rgb => [parseInt(h.slice(1, 3), 16), parseInt(h.slice(3, 5), 16), parseInt(h.slice(5, 7), 16)];
const over = (top: Rgb, a: number, under: Rgb): Rgb => [0, 1, 2].map(i => top[i] * a + under[i] * (1 - a)) as unknown as Rgb;
const lum = (c: Rgb) => c.map(v => v / 255).map(v => (v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4))
  .reduce((s, v, i) => s + v * [0.2126, 0.7152, 0.0722][i], 0);
const ratio = (a: Rgb, b: Rgb) => { const [x, y] = [lum(a), lum(b)]; return (Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05); };

afterEach(() => {
  setNativeReduceTransparency(false);
  setNativeIncreaseContrast(false);
  setTheme(INITIAL);
});

/**
 * The sheens are evaluated at the corner of the text-safe zone (TEXT_SAFE):
 * the 180deg specular band (stop 38%) and the 135deg diagonal (stop 60%,
 * t = (x + y) / (w + h)) have already faded there. On light themes the sheens
 * only brighten, so the worst case there is no sheen at all.
 */
describe('text floor over the sampled field worst case', () => {
  const sheenAlpha = (s: { angle: number; alpha: number; stop: number }) => {
    const t = s.angle === 180 ? TEXT_SAFE.y / TEXT_SAFE.h : (TEXT_SAFE.x + TEXT_SAFE.y) / (TEXT_SAFE.w + TEXT_SAFE.h);
    return s.alpha * Math.max(0, 1 - t / (s.stop / 100));
  };
  function worst(tier: PlaneTier, t: PlaneThemeId, ink: { text: string; muted: string; dim: string }) {
    const p = PLANES[tier][t]; const g = FIELD[t].grain;
    const w = { muted: Infinity, dim: Infinity, primary: Infinity };
    for (let i = 0; i <= 40; i++) for (let j = 0; j <= 40; j++) {
      const f = over(g.rgb, g.alpha, fieldAt(t, i / 40, j / 40));
      let c = over(hex(p.base), p.alpha, f);
      if (t !== 'silver') for (const sh of p.sheens) c = over(sh.rgb, sheenAlpha(sh), c);
      w.muted = Math.min(w.muted, ratio(hex(ink.muted), c));
      w.dim = Math.min(w.dim, ratio(hex(ink.dim), c));
      w.primary = Math.min(w.primary, ratio(hex(ink.text), c));
    }
    return w;
  }
  for (const tier of TIERS) for (const t of THEMES) {
    it(`${tier} in ${t}: on-glass muted and dim >= 4.5:1, text >= 7:1`, () => {
      setTheme(t as ThemeId);
      const c = getOnGlassColors();
      const w = worst(tier, t, { text: c.text, muted: c.textMuted, dim: c.textDim });
      expect(w.muted, `${tier}/${t} muted ${c.textMuted}`).toBeGreaterThanOrEqual(4.5);
      expect(w.dim, `${tier}/${t} dim ${c.textDim}`).toBeGreaterThanOrEqual(4.5);
      expect(w.primary, `${tier}/${t} text`).toBeGreaterThanOrEqual(7);
    });
  }
  it('the on-glass ink is only the secondary inks and the accent text; every other colour is shared, and solid planes keep their own', () => {
    for (const t of THEMES) {
      setTheme(t as ThemeId);
      const solid = getThemedColors(); const glass = getOnGlassColors();
      expect(glass.textMuted).toBe(GLASS_INK[t].muted);
      expect(glass.textDim).toBe(GLASS_INK[t].dim);
      expect({ ...glass, textMuted: solid.textMuted, textDim: solid.textDim, accentText: solid.accentText }).toEqual(solid);
          }
  });
  it('Increase Contrast keeps its own tuned inks (its planes are 0.94 opaque)', () => {
    setTheme('dark');
    setNativeIncreaseContrast(true);
    expect(getIncreaseContrast()).toBe(true);
    expect(getOnGlassColors()).toBe(getThemedColors());
  });
  it('the fill alpha stays translucent enough to show the field (dark palettes <= .45, silver <= .50)', () => {
    for (const tier of TIERS) {
      for (const t of ['graphite', 'dark', 'aurora'] as const) { expect(PLANES[tier][t].alpha).toBeGreaterThanOrEqual(0.4); expect(PLANES[tier][t].alpha).toBeLessThanOrEqual(0.45); }
      expect(PLANES[tier].silver.alpha).toBeGreaterThanOrEqual(0.45);
      expect(PLANES[tier].silver.alpha).toBeLessThanOrEqual(0.5);
    }
  });
  it('graphite, dark and aurora planes and fields are visually distinct palettes, never duplicates', () => {
    const hue = ([r, g, b]: Rgb) => { const mx = Math.max(r, g, b), mn = Math.min(r, g, b); if (mx === mn) return -1; const d = mx - mn;
      const h = mx === r ? ((g - b) / d) % 6 : mx === g ? (b - r) / d + 2 : (r - g) / d + 4; return ((h * 60) + 360) % 360; };
    const chroma = ([r, g, b]: Rgb) => Math.max(r, g, b) - Math.min(r, g, b);
    for (const tier of TIERS) {
      const gBase = hex(PLANES[tier].graphite.base);
      const dBase = hex(PLANES[tier].dark.base);
      const aBase = hex(PLANES[tier].aurora.base);
      // Graphite (System dark) is neutral low-chroma charcoal.
      expect(chroma(gBase)).toBeLessThanOrEqual(14);
      // Permagent dark is deep ocean cyan-navy (185..220 deg).
      expect(hue(dBase)).toBeGreaterThan(185);
      expect(hue(dBase)).toBeLessThan(215);
      // Aurora is cosmic plum-violet (255..305 deg).
      expect(hue(aBase)).toBeGreaterThan(255);
      expect(hue(aBase)).toBeLessThan(305);
      for (const t of ['graphite', 'dark', 'aurora'] as const) {
        expect(lum(hex(PLANES[tier][t].base))).toBeGreaterThan(lum(hex(FIELD[t].base)));
      }
    }
    // Canvas tints over native vibrancy are distinct too.
    expect(CANVAS_TINT.graphite.rgb).not.toEqual(CANVAS_TINT.dark.rgb);
    expect(CANVAS_TINT.aurora.rgb).not.toEqual(CANVAS_TINT.dark.rgb);
    expect(CANVAS_TINT.aurora.rgb).not.toEqual(CANVAS_TINT.graphite.rgb);
    // Aurora's primary blob carries real violet-magenta, while Permagent dark stays cyan-navy.
    expect(hue(FIELD.aurora.blobs[0].rgb)).toBeGreaterThan(265);
    expect(hue(FIELD.aurora.blobs[0].rgb)).toBeLessThan(315);
  });
  it('each theme\'s field blobs stay inside that theme\'s hue bands (dark/silver one cyan-navy band; aurora two: violet plus one cyan counter-glow)', () => {
    const hue = ([r, g, b]: Rgb) => { const mx = Math.max(r, g, b), mn = Math.min(r, g, b); const d = mx - mn;
      const h = mx === r ? ((g - b) / d) % 6 : mx === g ? (b - r) / d + 2 : (r - g) / d + 4; return ((h * 60) + 360) % 360; };
    const chroma = ([r, g, b]: Rgb) => Math.max(r, g, b) - Math.min(r, g, b);
    // Cyan-to-navy: the original one-family band, kept for dark and silver.
    const cyanNavy: Array<[number, number]> = [[180, 235]];
    // Aurora really spans two families: violet-plum washes plus one cyan
    // counter-glow (its 0,198,225 blob, ~187 deg) — both are encoded.
    const bands: Partial<Record<PlaneThemeId, Array<[number, number]>>> = {
      dark: cyanNavy,
      silver: cyanNavy,
      aurora: [[255, 305], [180, 235]],
    };
    for (const t of THEMES) for (const b of FIELD[t].blobs) {
      if (t === 'graphite') { expect(chroma(b.rgb), `graphite blob ${b.rgb} is neutral`).toBeLessThanOrEqual(14); continue; }
      const h = hue(b.rgb);
      expect(bands[t]!.some(([lo, hi]) => h >= lo && h <= hi), `${t} blob ${b.rgb} hue ${Math.round(h)}`).toBe(true);
    }
  });
  it('opaque fills are each theme\'s own flat surface', () => {
    for (const t of THEMES) { setTheme(t as ThemeId); for (const tier of TIERS) expect(PLANES[tier][t].opaque.toLowerCase()).toBe(getThemedColors().surface.toLowerCase()); }
  });
});

describe('the look\'s numbers', () => {
  it('every plane has the specular band and the diagonal sheen', () => {
    for (const tier of TIERS) for (const t of THEMES) {
      expect(PLANES[tier][t].sheens.map(s => s.angle)).toEqual([180, 135]);
      expect(planeFill(tier, t, 'glass')).toMatch(/linear-gradient\(180deg.*?transparent \d+%\), linear-gradient\(135deg/);
    }
  });
  it('the dark field has three blobs lit from the top-left, the brightest first', () => {
    expect(FIELD.dark.blobs).toHaveLength(3);
    expect(FIELD.dark.blobs[0].x).toBeLessThan(0.3);
    expect(FIELD.dark.blobs[0].y).toBeLessThan(0.2);
    expect(lum(FIELD.dark.blobs[0].rgb)).toBeGreaterThan(lum(FIELD.dark.blobs[2].rgb));
    expect(FIELD.silver.base).toBe('#F3F6FA');
  });
  it('card and slab corners are 12 and 14 (within WINDOW_RADIUS), applied by the stylesheet from a variable', () => {
    expect(PLANE_RADIUS).toEqual({ card: 12, slab: 14 });
    expect(PLANE_RADIUS.slab).toBeLessThanOrEqual(WINDOW_RADIUS);
    expect(PLANE_RADIUS.card).toBeLessThanOrEqual(PLANE_RADIUS.slab);
    setTheme('dark');
    expect(document.documentElement.style.getPropertyValue('--pa-glass-card-radius')).toBe('12px');
    expect(document.documentElement.style.getPropertyValue('--pa-glass-slab-radius')).toBe('14px');
  });
  it('the canvas tint is ready for native glass as colour + alpha, and the field stays the fallback', () => {
    setTheme('dark');
    const root = document.documentElement.style;
    for (const t of THEMES) {
      expect(CANVAS_TINT[t].alpha).toBeGreaterThan(0);
      expect(CANVAS_TINT[t].alpha).toBeLessThan(0.6); // a wash, not a paint: the wallpaper must show
      expect(canvasTintCss(t)).toMatch(/^rgba\(\d+,\d+,\d+,[\d.]+\)$/);
      expect(fieldOverNativeCss(t)).not.toContain(FIELD[t].base); // no opaque base over native glass
      expect(fieldCss(t)).toContain(FIELD[t].base); // the fallback keeps it
    }
    expect(root.getPropertyValue('--pa-canvas-tint')).toBe(canvasTintCss('dark'));
    expect(root.getPropertyValue('--field-over-native')).toContain('radial-gradient');
    // The window is transparent, so the translucent canvas is switched on in the normal state.
    expect(document.documentElement.dataset.nativeGlass).toBe('true');
  });
  it('Increase Contrast falls back to the opaque field (no native glass)', () => {
    setNativeIncreaseContrast(true);
    setTheme('dark');
    expect(document.documentElement.dataset.nativeGlass).toBe('false');
    expect(document.documentElement.style.getPropertyValue('--field')).toBe(fieldFor('dark', 'contrast'));
    expect(fieldFor('dark', 'contrast')).toContain('#');
    setNativeIncreaseContrast(false);
  });
  it('Reduce Transparency keeps the opaque canvas (no native glass)', () => {
    setNativeReduceTransparency(true);
    setTheme('dark');
    expect(document.documentElement.dataset.nativeGlass).toBe('false');
    setNativeReduceTransparency(false);
  });
  it('accent discipline: on glass, links and labels are neutral (cyan is for the one action, the active nav item, live dots)', () => {
    for (const t of THEMES) {
      setTheme(t as ThemeId);
      const g = getOnGlassColors(); const solid = getThemedColors();
      expect(g.accentText).toBe(GLASS_INK[t].accent);
      expect(g.cyan).toBe(solid.cyan); // fills of the one primary action keep the accent
    }
    expect(readCss()).not.toMatch(/pa-hero/);
  });
  it('the grain is at most 0.04 alpha, baked into an image, with no CSS filter or opacity', () => {
    for (const t of THEMES) {
      expect(FIELD[t].grain.alpha).toBeLessThanOrEqual(0.04);
      const css = fieldCss(t);
      expect(css).toContain('feTurbulence');
      expect(css).toMatch(/^url\("data:image\/svg\+xml,/);
      expect(css).not.toMatch(/backdrop|filter:|opacity:|will-change/);
    }
  });
  it('the rim, outer shadow and contact shadow are all present', () => {
    for (const tier of TIERS) for (const t of ['graphite', 'dark', 'aurora'] as const) {
      const sh = planeShadow(tier, t, 'glass');
      expect(sh).toContain('inset 0 0 0 0.5px rgba(255,255,255,0.24)');
      expect(sh).toMatch(/0 10px 30px rgba\(0,0,0,/);
      expect(sh).toMatch(/0 1px 2px rgba\(0,0,0,/);
    }
  });
  it('the canvas radius is concentric with the window about the inset; the lift is a small rise', () => {
    setTheme('dark');
    const root = document.documentElement.style;
    expect(root.getPropertyValue('--pa-canvas-radius')).toBe(`${concentric(WINDOW_RADIUS, GLASS_INSET)}px`);
    expect(root.getPropertyValue('--pa-canvas-inset')).toBe(`${GLASS_INSET}px`);
    expect(root.getPropertyValue('--pa-lift')).toBe(`-${LIFT.rise}px`);
    expect(LIFT.rise).toBeLessThanOrEqual(4);
  });
});

describe('no backdrop-filter on the card, slab or field', () => {
  it('no tier, state or theme emits one', () => {
    const states: PlaneState[] = ['glass', 'contrast', 'opaque'];
    for (const tier of TIERS) for (const t of THEMES) for (const s of states) {
      expect(planeFill(tier, t, s)).not.toMatch(/blur|backdrop|saturate/i);
      expect(planeShadow(tier, t, s)).not.toMatch(/blur\(|backdrop/i);
    }
    for (const t of THEMES) for (const s of states) expect(controlRim(t, s)).not.toMatch(/blur\(|backdrop/i);
    expect(Object.keys(PLANES.card.dark)).not.toContain('backdropFilter');
  });
  it('no stylesheet rule in the glass section sets a filter, will-change or animation', () => {
    const css = glassCss();
    expect(css).not.toMatch(/backdrop-filter|filter:|will-change|animation/);
    expect(css.split('}').filter(r => /var\(--(glass-|field)/.test(r)).length).toBeGreaterThan(3);
  });
});

describe('without native-vibrancy the content canvas is opaque', () => {
  const css = stripComments(readCss());
  const block = (sel: string) => css.split('}').map(r => r.split('{')).find(([s]) => s.trim() === sel)?.[1] ?? '';

  it('the canvas column paints the opaque canvas colour with no selector prefix', () => {
    expect(block('.pa-canvas-col')).toMatch(/background:\s*var\(--pa-canvas-bg\)/);
    expect(block('.pa-canvas-col')).not.toMatch(/padding|transparent/);
    expect(block('.pa-canvas')).toBe(''); // no un-gated canvas rule: no inset, no radius, no field
  });
  it('every canvas colour is a solid colour, and the field is not the canvas a browser paints', () => {
    for (const t of THEMES) {
      const c = CANVAS[t];
      expect(c.base).toMatch(/^#[0-9a-f]{6}$/i); expect(c.top).toMatch(/^#[0-9a-f]{6}$/i);
      expect(canvasCss(t)).not.toMatch(/rgba|transparent/);
      expect(fieldFor(t, 'glass')).toContain(FIELD[t].base);
    }
    expect(css).not.toMatch(/\.pa-canvas-col[^{]*\{[^}]*var\(--field\)/);
  });
  it('the inset, the transparent column, the field and every glass rule apply only under html.native-vibrancy', () => {
    const UNGATED_OK = new Set(['.pa-canvas-col', '.pa-titlebar-spacer', '.pa-rail-pill']); // opaque / var-driven defaults
    const rules = glassCss().split('}').map(r => r.split('{')).filter(([, body]) => body !== undefined);
    expect(rules.length).toBeGreaterThan(10);
    for (const [sel] of rules) for (const one of sel.split(',').map(x => x.trim()).filter(Boolean)) {
      if (UNGATED_OK.has(one)) continue;
      expect(one, one).toMatch(/^html\.native-vibrancy/);
    }
  });
  it('the comparison switch is gone: no data-glass-direction anywhere in the stylesheet', () => {
    expect(readCss()).not.toMatch(/glass-direction/);
  });
});

describe('the states of the look', () => {
  it('Reduce Transparency: opaque surface plus hairline, flat field, no canvas shadow', () => {
    for (const t of THEMES) for (const tier of TIERS) {
      expect(planeFill(tier, t, 'opaque')).toBe(PLANES[tier][t].opaque);
      expect(planeShadow(tier, t, 'opaque')).toContain('inset 0 0 0 1px');
      expect(fieldFor(t, 'opaque')).toBe(FIELD[t].base);
      expect(controlRim(t, 'opaque')).toBe(CONTROL_RIM[t].hairline);
    }
  });
  it('Increase Contrast: fills at 0.94 or more, a 1px rim, field off', () => {
    for (const t of THEMES) for (const tier of TIERS) {
      const a = Number(/,([\d.]+)\)$/.exec(planeFill(tier, t, 'contrast'))![1]);
      expect(a).toBeGreaterThanOrEqual(0.94);
      expect(planeShadow(tier, t, 'contrast')).toMatch(/inset 0 0 0 1px/);
      expect(fieldFor(t, 'contrast')).toBe(FIELD[t].base);
      expect(controlRim(t, 'contrast')).toMatch(/inset 0 0 0 1px/);
    }
  });
  it('the CSS variables follow the accessibility attributes', () => {
    setTheme('dark');
    const root = document.documentElement;
    expect(root.style.getPropertyValue('--glass-card')).toContain('rgba(22,49,71,0.42)');
    expect(root.style.getPropertyValue('--field')).toContain('feTurbulence');
    expect(root.style.getPropertyValue('--glass-control-rim')).toContain('0 6px 18px');
    setNativeReduceTransparency(true);
    expect(root.dataset.reduceTransparency).toBe('true');
    expect(root.style.getPropertyValue('--glass-card')).toBe('#1E2433');
    expect(root.style.getPropertyValue('--field')).toBe(FIELD.dark.base);
    setNativeReduceTransparency(false);
    setNativeIncreaseContrast(true);
    expect(root.dataset.increaseContrast).toBe('true');
    expect(root.style.getPropertyValue('--glass-card')).toContain('0.94');
    expect(root.style.getPropertyValue('--field')).toBe(FIELD.dark.base);
    expect(root.style.getPropertyValue('--pa-canvas-shadow')).toBe('none');
  });
});

describe('the look lives in glassPlanes.ts and nowhere else', () => {
  const LITERAL = /#[0-9a-fA-F]{3,8}\b|rgba?\(|hsla?\(|\b\d+px\s+\d+px\s+\d+px|box-shadow:\s*[^v;]*\d+px/;
  it('the glass section of index.css holds no colour, shadow or radius literal', () => {
    const css = glassCss();
    // `color-mix(in srgb, var(--pa-accent-text) 65%, transparent)` is a mix of a variable, not a literal colour.
    expect(css.replace(/color-mix\([^)]*\)/g, '')).not.toMatch(LITERAL);
    expect(css).not.toMatch(/border-radius:\s*\d/);
  });
  it('the glass primitives hold no colour literal', () => {
    for (const f of ['components/common/GlassView.tsx', 'components/common/SolidPlane.tsx', 'components/common/Slab.tsx']) {
      expect(stripComments(readFileSync(join(SRC, f), 'utf8')), f).not.toMatch(/#[0-9a-fA-F]{3,8}\b|rgba?\(/);
    }
  });
});

describe('the modal veil (text bands of a DetailModal)', () => {
  const alphaOf = (c: string) => Number(/rgba\([^)]*,\s*([\d.]+)\)$/.exec(c)![1]);
  it('hides the page behind the header: at least 0.90 in the glass state, firmer under Increase Contrast', () => {
    for (const t of THEMES) {
      expect(alphaOf(modalVeil(t, 'glass')), t).toBeGreaterThanOrEqual(0.9);
      expect(alphaOf(modalVeil(t, 'contrast')), t).toBeGreaterThan(alphaOf(modalVeil(t, 'glass')));
    }
    expect(MODAL_VEIL.glass).toBeGreaterThanOrEqual(0.9);
  });
  it('is the solid surface under Reduce Transparency', () => {
    for (const t of THEMES) expect(modalVeil(t, 'opaque'), t).toBe(PLANES.slab[t].opaque);
  });
});
