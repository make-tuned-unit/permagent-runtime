import { afterEach, describe, expect, it } from 'vitest';

import { getThemedColors, getThemePref, setNativeIncreaseContrast, setTheme, THEME_GLASS, THEME_GLASS_IC, type ThemeId } from './tokens';

const THEMES: ThemeId[] = ['dark', 'aurora', 'silver'];
const READABLE_SURFACES = ['bg', 'surface'] as const;
const SOLID_SURFACES = ['bg', 'surface', 'surfaceHi'] as const;
const INITIAL_THEME_PREF = getThemePref();

function rgb(hex: string): [number, number, number] {
  expect(hex).toMatch(/^#[0-9a-f]{6}$/i);
  return [
    Number.parseInt(hex.slice(1, 3), 16),
    Number.parseInt(hex.slice(3, 5), 16),
    Number.parseInt(hex.slice(5, 7), 16),
  ];
}

function relativeLuminance(hex: string): number {
  return rgb(hex)
    .map(channel => channel / 255)
    .map(channel => channel <= 0.04045
      ? channel / 12.92
      : ((channel + 0.055) / 1.055) ** 2.4)
    .reduce((sum, channel, index) => sum + channel * [0.2126, 0.7152, 0.0722][index], 0);
}

function contrastRatio(foreground: string, background: string): number {
  const foregroundLuminance = relativeLuminance(foreground);
  const backgroundLuminance = relativeLuminance(background);
  const lighter = Math.max(foregroundLuminance, backgroundLuminance);
  const darker = Math.min(foregroundLuminance, backgroundLuminance);
  return (lighter + 0.05) / (darker + 0.05);
}

afterEach(() => {
  // Keep the shared token module and localStorage state isolated for the rest
  // of the suite, including when a developer runs this alongside theme tests.
  setTheme(INITIAL_THEME_PREF);
});

describe('semantic text contrast', () => {
  it.each(THEMES)('keeps explanatory textMuted copy readable on body/card surfaces in %s', theme => {
    setTheme(theme);
    const colors = getThemedColors();

    for (const surface of READABLE_SURFACES) {
      expect(
        contrastRatio(colors.textMuted, colors[surface]),
        `${theme}: textMuted on ${surface}`,
      ).toBeGreaterThanOrEqual(4.5);
    }
  });

  it.each(THEMES)('keeps primary text readable on every solid surface in %s', theme => {
    setTheme(theme);
    const colors = getThemedColors();

    for (const surface of SOLID_SURFACES) {
      expect(
        contrastRatio(colors.text, colors[surface]),
        `${theme}: text on ${surface}`,
      ).toBeGreaterThanOrEqual(4.5);
    }
  });

  it.each(THEMES)('keeps textMuted stronger than the dim metadata semantic in %s', theme => {
    setTheme(theme);
    const colors = getThemedColors();

    for (const surface of READABLE_SURFACES) {
      expect(
        contrastRatio(colors.textMuted, colors[surface]),
        `${theme}: textMuted must outrank textDim on ${surface}`,
      ).toBeGreaterThan(contrastRatio(colors.textDim, colors[surface]));
    }
  });
});

/** `rgba(r,g,b,a)` composited over a solid `#RRGGBB` backdrop -> `#RRGGBB`. */
function over(rgba: string, backdrop: string): string {
  const m = /^rgba\((\d+),(\d+),(\d+),([\d.]+)\)$/.exec(rgba);
  expect(m, rgba).not.toBeNull();
  const [r, g, b, a] = m!.slice(1).map(Number);
  const [br, bg, bb] = rgb(backdrop);
  const mix = (f: number, k: number) => Math.round(f * a + k * (1 - a));
  return '#' + [mix(r, br), mix(g, bg), mix(b, bb)].map(v => v.toString(16).padStart(2, '0')).join('');
}

/**
 * Text on glass (Liquid Glass spec §2.5, §7 "Contrast"; step A5).
 *
 * Translucency means the backdrop is part of the colour, so each tier is
 * composited over the worst cases — pure black and pure white content
 * scrolled underneath — and over the theme's own content surfaces. The
 * spec's floors were computed for Apple's label colours; these are this
 * app's, so the check is re-run here rather than trusted.
 *
 *   - `text` must reach 4.5:1 on EVERY tier, over black and over white.
 *   - `textMuted` on the text-bearing tiers (bar, panel = glass, glassHi):
 *     3:1 worst case — the spec's own floor for secondary text on glass —
 *     and 4.5:1 over the theme's own bg/surface, where it actually sits.
 *   - The control tier carries no secondary text by rule (spec §2.5).
 */
describe('text on glass', () => {
  const TEXT_TIERS = ['bar', 'panel', 'glass', 'glassHi'] as const;
  const ALL_TIERS = ['control', ...TEXT_TIERS] as const;

  it.each(THEMES)('keeps primary text at 4.5:1 on every tier over black and white in %s', theme => {
    setTheme(theme);
    const colors = getThemedColors();
    for (const tier of ALL_TIERS) {
      for (const backdrop of ['#000000', '#FFFFFF']) {
        const fill = over(THEME_GLASS[theme][tier].background, backdrop);
        expect(contrastRatio(colors.text, fill), `${theme} text on ${tier} over ${backdrop}`)
          .toBeGreaterThanOrEqual(4.5);
      }
    }
  });

  it.each(THEMES)('keeps textMutedOnGlass at AA on the text tiers over black and white in %s', theme => {
    setTheme(theme);
    const colors = getThemedColors();
    for (const tier of TEXT_TIERS) {
      for (const backdrop of ['#000000', '#FFFFFF']) {
        const fill = over(THEME_GLASS[theme][tier].background, backdrop);
        expect(contrastRatio(colors.textMutedOnGlass, fill), `${theme} textMutedOnGlass on ${tier} over ${backdrop}`)
          .toBeGreaterThanOrEqual(4.5);
      }
    }
  });

  it.each(THEMES)('keeps secondary text legible on the text-bearing tiers in %s', theme => {
    setTheme(theme);
    const colors = getThemedColors();
    for (const tier of TEXT_TIERS) {
      const fill = THEME_GLASS[theme][tier].background;
      for (const backdrop of ['#000000', '#FFFFFF']) {
        expect(contrastRatio(colors.textMuted, over(fill, backdrop)), `${theme} textMuted on ${tier} over ${backdrop}`)
          .toBeGreaterThanOrEqual(3);
      }
      for (const surface of READABLE_SURFACES) {
        expect(contrastRatio(colors.textMuted, over(fill, colors[surface])), `${theme} textMuted on ${tier} over ${surface}`)
          .toBeGreaterThanOrEqual(4.5);
      }
    }
  });
});

/**
 * A8: the two text colours the audit measured failing AA (§2.3) — `textDim`
 * at 2.60:1 on dark `surface`, cyan-as-text at 2.17:1 on silver — and the
 * focus ring, which is non-text and needs 3:1 against what it sits on.
 */
describe('dim text, accent text and the focus ring', () => {
  it.each(THEMES)('keeps textDim at AA on body/card surfaces in %s', theme => {
    setTheme(theme);
    const colors = getThemedColors();
    for (const surface of READABLE_SURFACES) {
      expect(contrastRatio(colors.textDim, colors[surface]), `${theme}: textDim on ${surface}`)
        .toBeGreaterThanOrEqual(4.5);
    }
  });

  it.each(THEMES)('keeps accentText at AA on every solid surface in %s', theme => {
    setTheme(theme);
    const colors = getThemedColors();
    for (const surface of SOLID_SURFACES) {
      expect(contrastRatio(colors.accentText, colors[surface]), `${theme}: accentText on ${surface}`)
        .toBeGreaterThanOrEqual(4.5);
    }
    // ... including on the selected-tab wash it sits on in segmented controls.
    expect(contrastRatio(colors.accentText, over(colors.cyanSoft.replace(/\s/g, ''), colors.surface)))
      .toBeGreaterThanOrEqual(4.5);
  });

  it.each(THEMES)('draws the focus ring at 3:1 against the page in %s', theme => {
    setTheme(theme);
    const colors = getThemedColors();
    for (const surface of READABLE_SURFACES) {
      expect(contrastRatio(over(colors.focusRing, colors[surface]), colors[surface]), `${theme}: ring on ${surface}`)
        .toBeGreaterThanOrEqual(3);
    }
  });
});


/**
 * R1-H2 / M7: composite against the backdrops these colours actually sit on —
 * bgDeeper (segment strips, wells), surfaceHi (modals, popovers), the
 * selection fills, and each glass tier over worst-case light and dark content.
 */
describe('selection, status text and secondary text where they really sit', () => {
  const ALL_SOLID = ['bg', 'surface', 'surfaceHi', 'bgDeeper'] as const;

  it.each(THEMES)('puts white text on the accent and danger fills at AA in %s', theme => {
    setTheme(theme);
    const c = getThemedColors();
    expect(contrastRatio(c.onAccentFill, c.accentFill)).toBeGreaterThanOrEqual(4.5);
    expect(contrastRatio(c.onAccentFill, c.dangerFill)).toBeGreaterThanOrEqual(4.5);
  });

  it.each(THEMES)('keeps the selected segment label at AA on its thumb in %s', theme => {
    setTheme(theme);
    const c = getThemedColors();
    expect(contrastRatio(c.text, c.selectionThumb)).toBeGreaterThanOrEqual(4.5);
  });

  it.each(THEMES)('keeps status text and dim text at AA on every solid backdrop in %s', theme => {
    setTheme(theme);
    const c = getThemedColors();
    for (const s of ALL_SOLID) {
      expect(contrastRatio(c.successText, c[s]), `${theme} successText on ${s}`).toBeGreaterThanOrEqual(4.5);
      expect(contrastRatio(c.warningText, c[s]), `${theme} warningText on ${s}`).toBeGreaterThanOrEqual(4.5);
    }
    for (const s of ['bg', 'surface', 'surfaceHi'] as const) {
      expect(contrastRatio(c.textMuted, c[s]), `${theme} textMuted on ${s}`).toBeGreaterThanOrEqual(4.5);
      expect(contrastRatio(c.textDim, c[s]), `${theme} textDim on ${s}`).toBeGreaterThanOrEqual(4.5);
    }
  });

  it.each(THEMES)('keeps danger text on glass at AA over black and white in %s', theme => {
    setTheme(theme);
    const c = getThemedColors();
    for (const tier of ['bar', 'panel', 'glass', 'glassHi'] as const) {
      for (const backdrop of ['#000000', '#FFFFFF']) {
        expect(contrastRatio(c.dangerOnGlass, over(THEME_GLASS[theme][tier].background, backdrop)), `${theme} ${tier} ${backdrop}`)
          .toBeGreaterThanOrEqual(4.5);
      }
    }
  });
});

/**
 * L8 (review R1): where the ring alone can vanish — drawn on the accent fill
 * (a selected row's inset ring), beside the raised segment thumb, or over a
 * popover's glass — the ring has a second tone, `focusHalo`, in the 1px gap.
 * On every such backdrop at least one of the two tones clears 3:1 (WCAG
 * 1.4.11 / 2.4.13), in every theme and under Increase Contrast.
 */
describe('the two-tone focus ring (L8)', () => {
  function worstBackdrops(theme: ThemeId, c: ReturnType<typeof getThemedColors>, ic: boolean) {
    const glass = ic ? THEME_GLASS_IC[theme] : THEME_GLASS[theme];
    const out: [string, string][] = [['accentFill', c.accentFill], ['selectionThumb', c.selectionThumb]];
    for (const tier of ['control', 'bar', 'panel', 'glass', 'glassHi'] as const) {
      for (const backdrop of ['#000000', '#FFFFFF']) out.push([`${tier} over ${backdrop}`, over(glass[tier].background, backdrop)]);
    }
    return out;
  }
  for (const ic of [false, true]) {
    it.each(THEMES)(`keeps one tone at 3:1 on every worst-case backdrop in %s${ic ? ' (Increase Contrast)' : ''}`, theme => {
      setNativeIncreaseContrast(ic);
      setTheme(theme);
      const c = getThemedColors();
      expect(c.focusHalo).toMatch(/^#[0-9A-F]{6}$/i);
      for (const [name, b] of worstBackdrops(theme, c, ic)) {
        // Under Increase Contrast the ring is solid.
        const ring = contrastRatio(c.focusRing.startsWith('#') ? c.focusRing : over(c.focusRing, b), b);
        const halo = contrastRatio(c.focusHalo, b);
        expect(Math.max(ring, halo), `${theme}${ic ? ' IC' : ''}: ring ${ring.toFixed(2)} / halo ${halo.toFixed(2)} on ${name}`)
          .toBeGreaterThanOrEqual(3);
      }
      setNativeIncreaseContrast(false);
    });
  }
});

/** X3: the inactive-window selection — `text` on `selectionInactive` at AA,
 *  in every theme and under Increase Contrast (the fill a selected row and a
 *  prominent button take while the window is not key). */
describe('the inactive-window selection (X3)', () => {
  for (const ic of [false, true]) {
    it.each(THEMES)(`keeps text at AA on selectionInactive in %s${ic ? ' (Increase Contrast)' : ''}`, theme => {
      setNativeIncreaseContrast(ic);
      setTheme(theme);
      const c = getThemedColors();
      expect(c.selectionInactive).toMatch(/^#[0-9A-F]{6}$/i);
      expect(contrastRatio(c.text, c.selectionInactive), `${theme}${ic ? ' IC' : ''}`).toBeGreaterThanOrEqual(4.5);
      setNativeIncreaseContrast(false);
    });
    // R2-M1: the secondary ink a selected row's body takes on that grey
    // (--pa-selection-inactive-muted = textMutedOnGlass; Brain's rows).
    it.each(THEMES)(`keeps secondary text at AA on selectionInactive in %s${ic ? ' (Increase Contrast)' : ''}`, theme => {
      setNativeIncreaseContrast(ic);
      setTheme(theme);
      const c = getThemedColors();
      expect(contrastRatio(c.textMutedOnGlass, c.selectionInactive), `${theme}${ic ? ' IC' : ''}`).toBeGreaterThanOrEqual(4.5);
      setNativeIncreaseContrast(false);
    });
  }
});
