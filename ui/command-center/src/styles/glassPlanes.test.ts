// @vitest-environment jsdom
/**
 * Gates for the Liquid Glass facelift's NEW tiers (phase 1): the pseudo-glass
 * `card` and `slab`, the ambient field, and the inset canvas. They sit BESIDE
 * the frozen `glassTokens.test.ts` / `semanticContrast.test.ts` (which keep
 * guarding `GLASS_TIERS`) and loosen nothing there.
 *
 * Three promises:
 *   1. TEXT FLOOR. The field's brightest point is a design constant, so the
 *      worst case under a card or slab is computable: composite every tier over
 *      the field at its worst and require `textMuted` 4.5:1 and primary text 7:1.
 *   2. NO FILTER. The card and slab tiers carry no `backdrop-filter`; the
 *      field is a smooth gradient, so a blur of it is the field (spec F.2).
 *   3. NATIVE ONLY. Without `html.native-vibrancy` (a phone or a remote
 *      browser loading the same bundle) the content canvas is opaque and no
 *      new rule applies.
 */
import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';

import {
  BOLD_TEXT_MUTED, CANVAS, FIELD, FIELD_BOLD, PLANES, PLANES_BOLD, canvasCss, fieldBoldAt, fieldBoldCss, fieldBoldFor,
  fieldCss, fieldFor, planeBoldFill, planeBoldShadow, planeFill, planeShadow,
  type PlaneState, type PlaneThemeId, type PlaneTier, type Rgb,
} from './glassPlanes';
import {
  GLASS_INSET, WINDOW_RADIUS, concentric, getThemedColors, getThemePref, setNativeIncreaseContrast,
  setNativeReduceTransparency, setTheme, type ThemeId,
} from './tokens';

const THEMES: PlaneThemeId[] = ['dark', 'aurora', 'silver'];
const TIERS: PlaneTier[] = ['card', 'slab'];
// jsdom's import.meta.url is not a file URL; vitest runs with the repo's src/ as cwd or one level up.
const SRC = [join(process.cwd(), 'src'), process.cwd()].find(d => existsSync(join(d, 'index.css')))!;
const INITIAL = getThemePref();
const stripComments = (css: string) => css.replace(/\/\*[\s\S]*?\*\//g, '');
const readCss = () => readFileSync(join(SRC, 'index.css'), 'utf8');

const hex = (h: string): Rgb => [parseInt(h.slice(1, 3), 16), parseInt(h.slice(3, 5), 16), parseInt(h.slice(5, 7), 16)];
const over = (top: Rgb, a: number, under: Rgb): Rgb => [0, 1, 2].map(i => top[i] * a + under[i] * (1 - a)) as unknown as Rgb;
const lum = (c: Rgb) => c.map(v => v / 255).map(v => (v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4))
  .reduce((s, v, i) => s + v * [0.2126, 0.7152, 0.0722][i], 0);
const ratio = (a: Rgb, b: Rgb) => { const [x, y] = [lum(a), lum(b)]; return (Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05); };

/** Every background the plane can sit on: the bare field and the field at its
 *  worst (all blobs overlapping at peak, in either order of compositing). */
function fieldPoints(t: PlaneThemeId): Rgb[] {
  const f = FIELD[t];
  const peak = f.blobs.reduce<Rgb>((acc, b) => over(b.rgb, b.alpha, acc), hex(f.base));
  const peakReversed = [...f.blobs].reverse().reduce<Rgb>((acc, b) => over(b.rgb, b.alpha, acc), hex(f.base));
  return [hex(f.base), peak, peakReversed];
}
/** The plane's colour on a point, at the sheen's extremes (top and bottom alpha). */
function planeColours(tier: PlaneTier, t: PlaneThemeId, under: Rgb): Rgb[] {
  const p = PLANES[tier][t];
  const base = over(hex(p.base), p.alpha, under);
  return [p.sheenTop, p.sheenBottom].map(a => over(p.sheen, a, base));
}

afterEach(() => {
  setNativeReduceTransparency(false);
  setNativeIncreaseContrast(false);
  setTheme(INITIAL);
});

describe('card and slab text floor over the field worst case', () => {
  for (const tier of TIERS) for (const t of THEMES) {
    it(`${tier} in ${t}: textMuted >= 4.5:1, text >= 7:1`, () => {
      setTheme(t as ThemeId);
      const c = getThemedColors();
      let muted = Infinity; let primary = Infinity;
      for (const under of fieldPoints(t)) for (const bg of planeColours(tier, t, under)) {
        muted = Math.min(muted, ratio(hex(c.textMuted), bg));
        primary = Math.min(primary, ratio(hex(c.text), bg));
      }
      expect(muted, `${tier}/${t} textMuted`).toBeGreaterThanOrEqual(4.5);
      expect(primary, `${tier}/${t} text`).toBeGreaterThanOrEqual(7);
    });
  }
  it('the fill alpha floor of spec F.2 holds (0.55 dark, 0.60 silver)', () => {
    for (const tier of TIERS) for (const t of THEMES) {
      expect(PLANES[tier][t].alpha).toBeGreaterThanOrEqual(t === 'silver' ? 0.6 : 0.55);
    }
  });
  it('dark fills are surface-tinted, never white veils (a veil sinks textMuted to 4.17:1)', () => {
    for (const tier of TIERS) for (const t of ['dark', 'aurora'] as const) {
      setTheme(t);
      expect(PLANES[tier][t].base.toLowerCase()).toBe(getThemedColors().surface.toLowerCase());
    }
  });
  it('opaque fills are each theme\'s own flat surface', () => {
    for (const t of THEMES) { setTheme(t as ThemeId); for (const tier of TIERS) expect(PLANES[tier][t].opaque.toLowerCase()).toBe(getThemedColors().surface.toLowerCase()); }
  });
});

describe('card and slab carry no backdrop-filter', () => {
  it('no tier, state or theme emits one', () => {
    const states: PlaneState[] = ['glass', 'contrast', 'opaque'];
    for (const tier of TIERS) for (const t of THEMES) for (const s of states) {
      expect(planeFill(tier, t, s)).not.toMatch(/blur|backdrop|saturate/i);
      expect(planeShadow(tier, t, s)).not.toMatch(/blur\(|backdrop/i);
    }
    expect(fieldCss('dark')).not.toMatch(/blur\(|backdrop/i);
    expect(Object.keys(PLANES.card.dark)).not.toContain('backdropFilter');
  });
  it('no stylesheet rule that paints the card, slab or field sets a filter or will-change', () => {
    const css = stripComments(readCss());
    const rules = css.split('}').filter(r => /var\(--(glass-card|glass-slab|field)/.test(r));
    expect(rules.length).toBeGreaterThan(0);
    for (const r of rules) expect(r).not.toMatch(/backdrop-filter|filter:|will-change|animation/);
  });
});

describe('without native-vibrancy the content canvas is opaque', () => {
  const css = stripComments(readCss());
  const block = (sel: string) => css.split('}').map(r => r.split('{')).find(([s]) => s.trim() === sel)?.[1] ?? '';

  it('the canvas column paints the opaque canvas colour with no selector prefix', () => {
    expect(block('.pa-canvas-col')).toMatch(/background:\s*var\(--pa-canvas-bg\)/);
    expect(block('.pa-canvas-col')).not.toMatch(/padding|transparent/);
    expect(block('.pa-canvas')).toBe(''); // no un-gated canvas rule: no inset, no radius
  });
  it('every canvas colour is a solid (opaque) colour', () => {
    for (const t of THEMES) {
      const c = CANVAS[t];
      expect(c.base).toMatch(/^#[0-9a-f]{6}$/i); expect(c.top).toMatch(/^#[0-9a-f]{6}$/i);
      expect(canvasCss(t)).not.toMatch(/rgba|transparent/);
      expect(fieldFor(t, 'glass')).toContain(FIELD[t].base);
    }
  });
  it('the inset, the transparent column, the field and the glass tiers apply only under html.native-vibrancy', () => {
    const raw = readCss();
    const facelift = stripComments(raw.slice(raw.lastIndexOf('/*', raw.indexOf('Liquid Glass facelift, phase 1')), raw.indexOf('/* Scrollbar styling')));
    const UNGATED_OK = new Set(['.pa-canvas-col', '.pa-titlebar-spacer']); // opaque / var-driven defaults
    const rules = facelift.split('}').map(r => r.split('{')).filter(([, body]) => body !== undefined);
    expect(rules.length).toBeGreaterThan(5);
    for (const [sel] of rules) for (const one of sel.split(',').map(x => x.trim()).filter(Boolean)) {
      if (UNGATED_OK.has(one)) continue;
      expect(one, one).toMatch(/^html\.native-vibrancy/);
    }
  });
  it('the direction switch defaults to faithful', async () => {
    localStorage.removeItem('permagent-glass-direction');
    const { readGlassDirection } = await import('./glassDirection');
    expect(readGlassDirection()).toBe('faithful');
  });
});

describe('the states of the facelift tokens', () => {
  it('Reduce Transparency: opaque surface plus hairline, flat field, no canvas shadow', () => {
    for (const t of THEMES) for (const tier of TIERS) {
      expect(planeFill(tier, t, 'opaque')).toBe(PLANES[tier][t].opaque);
      expect(planeShadow(tier, t, 'opaque')).toContain('inset 0 0 0 1px');
      expect(fieldFor(t, 'opaque')).toBe(FIELD[t].base);
    }
  });
  it('Increase Contrast: fills at 0.94 or more, a 1px rim, field off', () => {
    for (const t of THEMES) for (const tier of TIERS) {
      const a = Number(/,([\d.]+)\)$/.exec(planeFill(tier, t, 'contrast'))![1]);
      expect(a).toBeGreaterThanOrEqual(0.94);
      expect(planeShadow(tier, t, 'contrast')).toMatch(/inset 0 0 0 1px/);
      expect(fieldFor(t, 'contrast')).toBe(FIELD[t].base);
    }
  });
  it('the CSS variables follow the accessibility attributes', () => {
    setTheme('dark');
    const root = document.documentElement;
    expect(root.style.getPropertyValue('--glass-card')).toContain('rgba(30,36,51,0.55)');
    setNativeReduceTransparency(true);
    expect(root.dataset.reduceTransparency).toBe('true');
    expect(root.style.getPropertyValue('--glass-card')).toBe('#1E2433');
    expect(root.style.getPropertyValue('--field')).toBe(FIELD.dark.base);
    setNativeReduceTransparency(false);
    setNativeIncreaseContrast(true);
    expect(root.dataset.increaseContrast).toBe('true');
    expect(root.style.getPropertyValue('--glass-card')).toContain('0.94');
    expect(root.style.getPropertyValue('--pa-canvas-shadow')).toBe('none');
  });
  it('the canvas radius is concentric with the window about the inset', () => {
    setTheme('dark');
    expect(document.documentElement.style.getPropertyValue('--pa-canvas-radius')).toBe(`${concentric(WINDOW_RADIUS, GLASS_INSET)}px`);
    expect(document.documentElement.style.getPropertyValue('--pa-canvas-inset')).toBe(`${GLASS_INSET}px`);
  });
});

/**
 * Direction "bold". The field's worst case is SAMPLED from the real gradient
 * geometry (not "every blob at peak"), with the grain at its maximum alpha.
 * The sheens are evaluated at the corner of the text-safe zone: text sits at
 * least 16px inside a card at least 240x120 px, where the 180deg specular
 * band (stop 38%) and the 135deg diagonal (stop 60%, t = (x + y) / (w + h))
 * have already faded. On light themes the sheens only brighten, so the worst
 * case there is no sheen at all.
 */
describe('bold: text floor over the sampled field worst case', () => {
  const SAFE = { x: 16, y: 16, w: 240, h: 120 };
  const sheenAlpha = (s: { angle: number; alpha: number; stop: number }) => {
    const t = s.angle === 180 ? SAFE.y / SAFE.h : (SAFE.x + SAFE.y) / (SAFE.w + SAFE.h);
    return s.alpha * Math.max(0, 1 - t / (s.stop / 100));
  };
  function worst(tier: PlaneTier, t: PlaneThemeId, ink: { text: string; muted: string }) {
    const p = PLANES_BOLD[tier][t]; const g = FIELD_BOLD[t].grain;
    let muted = Infinity; let primary = Infinity;
    for (let i = 0; i <= 40; i++) for (let j = 0; j <= 40; j++) {
      const f = over(g.rgb, g.alpha, fieldBoldAt(t, i / 40, j / 40));
      let c = over(hex(p.base), p.alpha, f);
      if (t !== 'silver') for (const sh of p.sheens) c = over(sh.rgb, sheenAlpha(sh), c);
      muted = Math.min(muted, ratio(hex(ink.muted), c));
      primary = Math.min(primary, ratio(hex(ink.text), c));
    }
    return { muted, primary };
  }
  for (const tier of TIERS) for (const t of THEMES) {
    it(`${tier} in ${t}: muted ink >= 4.5:1, text >= 7:1`, () => {
      setTheme(t as ThemeId);
      document.documentElement.dataset.glassDirection = 'bold';
      const c = getThemedColors();
      document.documentElement.dataset.glassDirection = 'faithful';
      const { muted, primary } = worst(tier, t, { text: c.text, muted: c.textMuted });
      expect(muted, `${tier}/${t} muted ink ${c.textMuted}`).toBeGreaterThanOrEqual(4.5);
      expect(primary, `${tier}/${t} text`).toBeGreaterThanOrEqual(7);
    });
  }
  it('the brighter muted ink is only worn under bold, and is brighter than textMuted', () => {
    setTheme('dark');
    document.documentElement.dataset.glassDirection = 'faithful';
    const base = getThemedColors().textMuted;
    document.documentElement.dataset.glassDirection = 'bold';
    const bold = getThemedColors().textMuted;
    document.documentElement.dataset.glassDirection = 'faithful';
    expect(bold).toBe(BOLD_TEXT_MUTED.dark);
    expect(bold).not.toBe(base);
    expect(ratio(hex(bold), hex('#0B1220'))).toBeGreaterThan(ratio(hex(base), hex('#0B1220')));
    setTheme('silver');
    document.documentElement.dataset.glassDirection = 'bold';
    expect(getThemedColors().textMuted).toBe('#4B5563'); // silver keeps its own
    document.documentElement.dataset.glassDirection = 'faithful';
  });
});

describe('bold: the brief\'s numbers', () => {
  it('fills are translucent enough to show the field (dark <= .45, silver <= .50)', () => {
    for (const tier of TIERS) {
      for (const t of ['dark', 'aurora'] as const) { expect(PLANES_BOLD[tier][t].alpha).toBeGreaterThanOrEqual(0.4); expect(PLANES_BOLD[tier][t].alpha).toBeLessThanOrEqual(0.45); }
      expect(PLANES_BOLD[tier].silver.alpha).toBeGreaterThanOrEqual(0.45);
      expect(PLANES_BOLD[tier].silver.alpha).toBeLessThanOrEqual(0.5);
    }
  });
  it('every plane has the specular band and the diagonal sheen', () => {
    for (const tier of TIERS) for (const t of THEMES) {
      const angles = PLANES_BOLD[tier][t].sheens.map(s => s.angle);
      expect(angles).toEqual([180, 135]);
      expect(planeBoldFill(tier, t, 'glass')).toMatch(/linear-gradient\(180deg.*?transparent \d+%\), linear-gradient\(135deg/);
    }
  });
  it('the dark field has three blobs with the brief\'s weights; silver is stronger than full', () => {
    expect(FIELD_BOLD.dark.blobs.map(b => b.alpha)).toEqual([0.28, 0.26, 0.22]);
    expect(FIELD_BOLD.dark.blobs[0].x).toBeLessThan(0.3); // the light source is top-left
    expect(FIELD_BOLD.dark.blobs[0].y).toBeLessThan(0.2);
    expect(FIELD_BOLD.silver.base).toBe('#F3F6FA');
    expect(FIELD_BOLD.silver.blobs[0].alpha).toBeGreaterThan(FIELD.silver.blobs[0].alpha);
    expect(FIELD_BOLD.silver.blobs[1].alpha).toBeGreaterThan(FIELD.silver.blobs[1].alpha);
  });
  it('the grain is at most 0.04 alpha, baked into an image, with no CSS filter or opacity', () => {
    for (const t of THEMES) {
      expect(FIELD_BOLD[t].grain.alpha).toBeLessThanOrEqual(0.04);
      const css = fieldBoldCss(t);
      expect(css).toContain('feTurbulence');
      expect(css).toMatch(/^url\("data:image\/svg\+xml,/);
      expect(css).not.toMatch(/backdrop|filter:|opacity:|will-change/);
    }
  });
  it('no bold tier emits a backdrop-filter, in any state', () => {
    const states: PlaneState[] = ['glass', 'contrast', 'opaque'];
    for (const tier of TIERS) for (const t of THEMES) for (const s of states) {
      expect(planeBoldFill(tier, t, s)).not.toMatch(/blur|backdrop|saturate/i);
      expect(planeBoldShadow(tier, t, s)).not.toMatch(/blur\(|backdrop/i);
    }
  });
  it('the rim, outer shadow and contact shadow are all present', () => {
    for (const tier of TIERS) for (const t of ['dark', 'aurora'] as const) {
      const sh = planeBoldShadow(tier, t, 'glass');
      expect(sh).toContain('inset 0 0 0 0.5px rgba(255,255,255,0.16)');
      expect(sh).toMatch(/0 10px 30px rgba\(0,0,0,/);
      expect(sh).toMatch(/0 1px 2px rgba\(0,0,0,/);
    }
  });
  it('Reduce Transparency and Increase Contrast collapse bold exactly as they do full', () => {
    for (const t of THEMES) for (const tier of TIERS) {
      expect(planeBoldFill(tier, t, 'opaque')).toBe(planeFill(tier, t, 'opaque'));
      expect(fieldBoldFor(t, 'opaque')).toBe(fieldFor(t, 'opaque') === FIELD[t].base ? FIELD_BOLD[t].base : '');
      expect(fieldBoldFor(t, 'contrast')).toBe(FIELD_BOLD[t].base);
      const a = Number(/,([\d.]+)\)$/.exec(planeBoldFill(tier, t, 'contrast'))![1]);
      expect(a).toBeGreaterThanOrEqual(0.94);
      expect(planeBoldShadow(tier, t, 'contrast')).toMatch(/inset 0 0 0 1px/);
    }
  });
  it('the bold CSS variables follow the accessibility attributes', () => {
    setTheme('dark');
    const root = document.documentElement;
    expect(root.style.getPropertyValue('--glass-card-bold')).toContain('rgba(30,36,51,0.42)');
    expect(root.style.getPropertyValue('--field-bold')).toContain('feTurbulence');
    setNativeReduceTransparency(true);
    expect(root.style.getPropertyValue('--glass-card-bold')).toBe('#1E2433');
    expect(root.style.getPropertyValue('--field-bold')).toBe(FIELD_BOLD.dark.base);
    setNativeReduceTransparency(false);
    setNativeIncreaseContrast(true);
    expect(root.style.getPropertyValue('--glass-card-bold')).toContain('0.94');
    expect(root.style.getPropertyValue('--field-bold')).toBe(FIELD_BOLD.dark.base);
  });
});
