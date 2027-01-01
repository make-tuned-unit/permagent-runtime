import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join, relative } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it } from 'vitest';

import { CAPTION_INKS, RAIL_FILL_OVER_VIBRANCY, type as typeRamp, getThemedColors, getThemePref, setNativeIncreaseContrast, setTheme, THEME_GLASS, THEME_GLASS_IC, type ThemeId } from './tokens';

const THEMES: ThemeId[] = ['graphite', 'dark', 'aurora', 'silver'];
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

/**
 * WCAG 1.4.3 "large text" (C5; validation report T7): at least 18pt, or 14pt
 * bold — and WCAG's own note: "1pt = 1.333px, therefore 14pt and 18pt are
 * equivalent to approximately 18.5px and 24px". Here 1 CSS px = 1 AppKit pt
 * (T5), so the thresholds are 24px regular and 18.5px bold (14pt is 18.67px;
 * no ramp size falls between the two readings). Only large text may use 3:1;
 * everything else needs 4.5:1. The older spec's 18 / 14 figures and its
 * "3:1 for secondary text on glass" were the pt numbers read as px, or a
 * large-text ratio applied to 11-13px text.
 */
export const LARGE_TEXT_PX = 24;
export const LARGE_BOLD_TEXT_PX = 18.5;
export function isLargeText(px: number, weight: number): boolean {
  return px >= LARGE_TEXT_PX || (weight >= 700 && px >= LARGE_BOLD_TEXT_PX);
}
/** The contrast a text of this size and weight needs (WCAG 1.4.3 AA). */
export function textContrastFloor(px: number, weight: number): number {
  return isLargeText(px, weight) ? 3 : 4.5;
}

afterEach(() => {
  // Keep the shared token module and localStorage state isolated for the rest
  // of the suite, including when a developer runs this alongside theme tests.
  setTheme(INITIAL_THEME_PREF);
});

describe('what counts as large text (C5, WCAG 1.4.3)', () => {
  it('uses the px thresholds: 24px regular, 18.5px bold', () => {
    expect(isLargeText(23.9, 400)).toBe(false);
    expect(isLargeText(24, 400)).toBe(true);
    expect(isLargeText(18, 700)).toBe(false);
    expect(isLargeText(18.5, 700)).toBe(true);
    expect(isLargeText(18.5, 600)).toBe(false);
    // the old reading (14px bold / 18px regular) is NOT large
    expect(isLargeText(14, 700)).toBe(false);
    expect(isLargeText(18, 400)).toBe(false);
  });

  it('makes only the two largest ramp roles large; every other role needs 4.5:1', () => {
    const large = Object.entries(typeRamp).filter(([, t]) => isLargeText(t.fontSize, t.fontWeight)).map(([k]) => k).sort();
    expect(large).toEqual(['display', 'title']);
  });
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
 *     the floor for the size it is worn at (caption, 12px: 4.5:1) worst
 *     case, and over the theme's own bg/surface. C5: this was 3:1, "the
 *     spec's own floor for secondary text on glass" — WCAG's LARGE-text
 *     ratio applied to small text. Raising it failed dark's textMuted
 *     (3.52:1 on the bar over white), and the colour moved, not the floor.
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

  it.each(THEMES)('keeps secondary text at AA on the text-bearing tiers in %s', theme => {
    setTheme(theme);
    const colors = getThemedColors();
    for (const tier of TEXT_TIERS) {
      const fill = THEME_GLASS[theme][tier].background;
      // Secondary text is worn at caption size and below: never large.
      const floor = textContrastFloor(typeRamp.caption.fontSize, typeRamp.caption.fontWeight);
      for (const backdrop of ['#000000', '#FFFFFF']) {
        expect(contrastRatio(colors.textMuted, over(fill, backdrop)), `${theme} textMuted on ${tier} over ${backdrop}`)
          .toBeGreaterThanOrEqual(floor);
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

  // The Agents list's health line sits on a glass ROW (`fillSubtle` over the
  // slab tier). Healthy / off / no-result use the neutral on-glass ink and a
  // problem uses the danger ink; both must be AA at the 11px micro size on every
  // glass tier, over black and white, in every theme.
  it.each(THEMES)('keeps the agent health line inks at AA on a glass row in %s', theme => {
    setTheme(theme);
    const c = getThemedColors();
    // Settings slabs are panel / glass / glassHi; `bar` is the toolbar and
    // sidebar tier, which holds no list rows.
    // Backdrops: pure black (the worst case for light themes) and the theme's
    // own content surfaces. Pure WHITE under a dark theme is not a state the
    // app can be in (the global text-tier tests above still cover it for the
    // slab alone, without the row's extra tint).
    for (const tier of ['panel', 'glass', 'glassHi'] as const) {
      for (const backdrop of ['#000000', c.bg, c.surface, ...(theme === 'silver' ? ['#FFFFFF'] : [])]) {
        const slab = over(THEME_GLASS[theme][tier].background, backdrop);
        const row = over(c.fillSubtle, slab);
        for (const ink of ['textMutedOnGlass', 'dangerOnGlass'] as const) {
          expect(contrastRatio(c[ink], row), `${theme} ${ink} on a row over ${tier}/${backdrop}`)
            .toBeGreaterThanOrEqual(4.5);
        }
      }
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

/**
 * R3-N2: a selection thumb on a strip of its own colour is invisible.
 * Automate's "When should it run?" strip sat on `surface`, which in silver
 * IS the thumb (#FFFFFF) — the chosen schedule kind did not show at all.
 * The token checks above could not see it: it is a pairing made at the call
 * site. So the strip's own background token is read from source — for every
 * code line that paints the thumb (`segmentedTab(colors, …)` or
 * `colors.selectionThumb`), the nearest `background: colors.<token>` above it
 * (the tab's own fill is a --pa-btn-* custom property, never `background:`)
 * — and the thumb must stand apart from that token in every theme, under
 * Increase Contrast too. The floor is "visibly a different surface", not a
 * text or 3:1 floor: macOS draws its thumb only slightly lighter than the
 * track (silver's #FFFFFF on bgDeeper #EEF2F7 is ~1.1:1, by design), and the
 * contact shadow carries the rest; equal colours are 1.00. Today: 1.54 on
 * the dark themes, 1.12 on silver.
 */
describe('the selection thumb against its own strip (R3-N2)', () => {
  const SRC = fileURLToPath(new URL('..', import.meta.url));
  const THUMB_FLOOR = 1.1;
  const LOOKBACK = 40;
  const THUMB = /segmentedTab\(colors\b|colors\.selectionThumb\b/;
  const STRIP_BG = /\bbackground:\s*colors\.(\w+)/;
  // The thumb's own definitions, not call sites.
  const SKIP = new Set(['components/common/segmented.ts', 'styles/tokens.ts']);

  function sources(dir: string, out: string[] = []): string[] {
    for (const entry of readdirSync(dir)) {
      const p = join(dir, entry);
      if (statSync(p).isDirectory()) sources(p, out);
      else if (/\.tsx?$/.test(entry) && !/\.(test|spec)\.tsx?$/.test(entry)) out.push(p);
    }
    return out;
  }

  /** Every strip that holds a thumb: `file:line` of its background, and its token. */
  function strips(): Map<string, string> {
    const found = new Map<string, string>();
    for (const file of sources(SRC)) {
      const rel = relative(SRC, file).split('\\').join('/');
      if (SKIP.has(rel)) continue;
      const lines = readFileSync(file, 'utf8').split('\n');
      lines.forEach((line, i) => {
        const code = line.trim();
        if (!THUMB.test(code) || /^(\/\/|\*|\/\*|\{\/\*)/.test(code)) return;
        // Handed to a stylesheet as a variable (ForumView's --forum-thumb):
        // the strip is in the CSS, checked below.
        if (/'--[\w-]+':\s*colors\.selectionThumb/.test(code)) return;
        for (let j = i - 1; j >= Math.max(0, i - LOOKBACK); j--) {
          const m = STRIP_BG.exec(lines[j]);
          if (m) { found.set(`${rel}:${j + 1}`, m[1]); return; }
        }
        found.set(`${rel}:${i + 1}`, '(no strip background within ' + LOOKBACK + ' lines above)');
      });
    }
    return found;
  }

  it('finds the hand-built strips (the scan is not silently empty)', () => {
    // SegmentedControl, Automate, Grow x2, Calendar card x2 (People, History & Grow's main tabs moved onto Segmented).
    expect(strips().size).toBeGreaterThanOrEqual(6);
  });

  /** Pressed-tab rules with NO strip behind them, each with why that is not
   *  a segmented control. C9: any other unpaired rule FAILS — it used to be
   *  skipped silently, so a new segmented strip the pairing could not read
   *  was simply never checked. */
  const FORUM_UNSTRIPPED: Record<string, string> = {
    '.forum-shell .lesson-steps .pa-btn[aria-pressed=true]':
      'the lesson steps are separate circles on the panel, not tabs in a filled strip',
  };

  /** The World forum's strips live in forum.css on --forum-* variables, which
   *  ForumView maps from theme tokens: every `… .pa-btn[aria-pressed=true]`
   *  rule with a background, paired with the rule for its strip (the same
   *  selector without the tab) and its background, both as token names.
   *  `unpaired` collects every such rule the pairing could not find a strip
   *  for. */
  function forumStrips(unpaired: string[] = []): [site: string, thumb: string, strip: string][] {
    const css = readFileSync(join(SRC, 'components/world/forum/forum.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
    const view = readFileSync(join(SRC, 'components/world/forum/ForumView.tsx'), 'utf8');
    const token = new Map(Array.from(view.matchAll(/'(--forum-[\w-]+)':\s*colors\.(\w+)/g), m => [m[1], m[2]] as const));
    const rules = Array.from(css.matchAll(/([^{}]+)\{([^}]*)\}/g), m => [m[1].trim(), m[2]] as const);
    const bg = (body: string) => /(?:^|[;\s])background:\s*var\((--forum-[\w-]+)\)/.exec(body)?.[1];
    const out: [string, string, string][] = [];
    for (const [selector, body] of rules) {
      const tab = ' .pa-btn[aria-pressed=true]';
      if (!selector.endsWith(tab) || !bg(body)) continue;
      const stripSel = selector.slice(0, -tab.length);
      // A pressed button with no filled strip behind it is not a segmented
      // control — but only the ones FORUM_UNSTRIPPED names, with a reason.
      const stripBody = rules.find(([s, b]) => s === stripSel && bg(b))?.[1];
      if (!stripBody) { unpaired.push(selector); continue; }
      out.push([selector, token.get(bg(body)!) ?? bg(body)!, token.get(bg(stripBody)!) ?? bg(stripBody)!]);
    }
    return out;
  }

  it('finds the forum\'s segmented strip', () => {
    expect(forumStrips().length).toBeGreaterThanOrEqual(1);
  });

  it('cannot pair no pressed-tab rule except the named, non-segmented ones (C9)', () => {
    const unpaired: string[] = [];
    forumStrips(unpaired);
    expect(unpaired.sort(), 'a pressed-tab rule with no strip the check can read: give its strip a token background, or name it in FORUM_UNSTRIPPED with why it is not a segmented control').toEqual(Object.keys(FORUM_UNSTRIPPED).sort());
  });

  for (const ic of [false, true]) {
    it.each(THEMES)(`keeps the forum's chosen tab distinct from its strip in %s${ic ? ' (Increase Contrast)' : ''}`, theme => {
      setNativeIncreaseContrast(ic);
      setTheme(theme);
      const c = getThemedColors() as unknown as Record<string, string>;
      for (const [site, thumb, strip] of forumStrips()) {
        expect(c[thumb], `${site}: tab token ${thumb}`).toMatch(/^#[0-9a-f]{6}$/i);
        expect(c[strip], `${site}: strip token ${strip}`).toMatch(/^#[0-9a-f]{6}$/i);
        expect(contrastRatio(c[thumb], c[strip]), `${theme}${ic ? ' IC' : ''}: ${thumb} on ${strip} (${site})`)
          .toBeGreaterThanOrEqual(THUMB_FLOOR);
      }
      setNativeIncreaseContrast(false);
    });
  }

  for (const ic of [false, true]) {
    it.each(THEMES)(`keeps the thumb distinct from every strip it sits on in %s${ic ? ' (Increase Contrast)' : ''}`, theme => {
      setNativeIncreaseContrast(ic);
      setTheme(theme);
      const c = getThemedColors() as unknown as Record<string, string>;
      for (const [site, token] of strips()) {
        const strip = c[token];
        expect(strip, `${site}: strip token ${token}`).toMatch(/^#[0-9a-f]{6}$/i);
        expect(contrastRatio(c.selectionThumb, strip), `${theme}${ic ? ' IC' : ''}: selectionThumb on ${token} (${site})`)
          .toBeGreaterThanOrEqual(THUMB_FLOOR);
      }
      setNativeIncreaseContrast(false);
    });
  }
});

/**
 * R3: the forum's rail handle sits flush on the window's left edge, so its
 * ring was clipped on that side; it — and World's "Return to the rotunda",
 * whose pill's overflow clipped the whole ring — now draw the two-tone ring
 * INSIDE (`.pa-ring-inset`, index.css). Inside, the ring lands on the
 * control's own glass: the forum's material is glassHi, the return pill's
 * is glass. Over worst-case content the ring alone is 2.95:1 on the dark
 * forum glass over white — under 3:1 — so the halo hairline is what carries
 * it; at least one tone must clear 3:1 everywhere (WCAG 1.4.11).
 */
describe('the inset two-tone ring on World glass (R3)', () => {
  for (const ic of [false, true]) {
    it.each(THEMES)(`keeps one tone at 3:1 on the rail handle and the return pill in %s${ic ? ' (Increase Contrast)' : ''}`, theme => {
      setNativeIncreaseContrast(ic);
      setTheme(theme);
      const c = getThemedColors();
      const glass = ic ? THEME_GLASS_IC[theme] : THEME_GLASS[theme];
      for (const [site, tier] of [['rail handle', 'glassHi'], ['return pill', 'glass']] as const) {
        for (const backdrop of ['#000000', '#FFFFFF']) {
          const b = over(glass[tier].background, backdrop);
          const ring = contrastRatio(c.focusRing.startsWith('#') ? c.focusRing : over(c.focusRing, b), b);
          const halo = contrastRatio(c.focusHalo, b);
          expect(Math.max(ring, halo), `${theme}${ic ? ' IC' : ''} ${site} over ${backdrop}: ring ${ring.toFixed(2)} / halo ${halo.toFixed(2)}`)
            .toBeGreaterThanOrEqual(3);
        }
      }
      setNativeIncreaseContrast(false);
    });
  }

  it('draws both of them with the inset ring', () => {
    const read = (p: string) => readFileSync(join(fileURLToPath(new URL('..', import.meta.url)), p), 'utf8');
    expect(read('index.css')).toMatch(/\.pa-ring-inset:focus-visible\s*\{[^}]*outline-offset:\s*calc\(-1 \* var\(--pa-focus-width[^}]*box-shadow:\s*inset[^}]*--pa-focus-halo/);
    expect(read('components/world/forum/ForumPlaceRail.tsx')).toMatch(/className="pa-btn pa-ring-inset forum-rail-handle"/);
    expect(read('components/world/WorldView.tsx')).toMatch(/className="pa-ring-inset"/);
  });
});

/**
 * C2.2 (validation report T4): 10px text.
 *
 * Apple defines three 10pt styles (Footnote, Caption 1, Caption 2), and the
 * ramp now has them — for glanceable METADATA only. The blocker the report
 * names is colour, not size: macOS's own `secondaryLabelColor` composites to
 * 3.95:1 on white, under WCAG 1.4.3's 4.5:1. So 10px text may wear only a
 * `CAPTION_INKS` colour, and each of those must clear 4.5:1 on every opaque
 * surface it can sit on, in every theme and under Increase Contrast.
 *
 * The source half: every style that sets a 10pt role (`textSize.footnote /
 * caption1 / caption2`, a `...type.*` spread of one, or the Tailwind
 * `text-pa-*` class) must name its colour from that list in the SAME style
 * (an inherited colour cannot be checked), must not dim it with `opacity`,
 * and must not be a control's label: not on, or inside, a button, field,
 * summary, chip, label or kbd. Stylesheets cannot use the 10pt variables at
 * all — a CSS rule has no ink this gate can see.
 */
describe('10px metadata text (C2.2)', () => {
  const SURFACES = ['bg', 'bgDeeper', 'surface', 'surfaceHi', 'inputBg'] as const;

  for (const ic of [false, true]) {
    it.each(THEMES)(`keeps every caption ink at 4.5:1 on every opaque surface in %s${ic ? ' (Increase Contrast)' : ''}`, theme => {
      setNativeIncreaseContrast(ic);
      setTheme(theme);
      const c = getThemedColors() as unknown as Record<string, string>;
      for (const ink of CAPTION_INKS) {
        for (const surface of SURFACES) {
          expect(contrastRatio(c[ink], c[surface]), `${theme}${ic ? ' IC' : ''}: ${ink} on ${surface}`).toBeGreaterThanOrEqual(4.5);
        }
      }
      setNativeIncreaseContrast(false);
    });
    // M4 (review): and on every text-bearing glass tier over pure black and
    // pure white content — a 10px caption can sit on a popover or a HUD.
    it.each(THEMES)(`keeps every caption ink at 4.5:1 on every text glass tier over black and white in %s${ic ? ' (Increase Contrast)' : ''}`, theme => {
      setNativeIncreaseContrast(ic);
      setTheme(theme);
      const c = getThemedColors() as unknown as Record<string, string>;
      const glass = ic ? THEME_GLASS_IC[theme] : THEME_GLASS[theme];
      for (const ink of CAPTION_INKS) {
        for (const tier of ['bar', 'panel', 'glass', 'glassHi'] as const) {
          for (const backdrop of ['#000000', '#FFFFFF']) {
            expect(contrastRatio(c[ink], over(glass[tier].background, backdrop)), `${theme}${ic ? ' IC' : ''}: ${ink} on ${tier} over ${backdrop}`).toBeGreaterThanOrEqual(4.5);
          }
        }
      }
      setNativeIncreaseContrast(false);
    });
  }

  const SRC = fileURLToPath(new URL('..', import.meta.url));
  const CONTROL_TAGS = ['Button', 'button', 'input', 'select', 'textarea', 'summary', 'Chip', 'label', 'kbd', 'a'];
  const TEN_TS = /\btextSize\.(?:footnote|caption1|caption2)\b|\.\.\.type\.(?:footnote|caption1|caption2)\b/g;
  const TEN_TW = /\btext-pa-(?:footnote|caption1|caption2)\b/g;
  const INK = new Set<string>(CAPTION_INKS);

  function walk(dir: string, ext: RegExp, out: string[] = []): string[] {
    for (const entry of readdirSync(dir)) {
      if (entry === 'node_modules' || entry === '__snapshots__') continue;
      const p = join(dir, entry);
      if (statSync(p).isDirectory()) walk(p, ext, out);
      else if (ext.test(entry) && !/\.(test|spec)\.tsx?$/.test(entry)) out.push(p);
    }
    return out;
  }
  /** End of a JSX opening tag that starts at `i` (`<Tag …>`), braces respected. */
  function tagEnd(s: string, i: number): number {
    let depth = 0;
    for (let j = i + 1; j < s.length; j++) {
      const ch = s[j];
      if (ch === '{') depth++;
      else if (ch === '}') depth--;
      else if (ch === '>' && depth === 0 && s[j - 1] !== '=') return j;
    }
    return s.length;
  }
  /** The `{ … }` object literal around index `i`. */
  function objectAround(s: string, i: number): [number, number] {
    let depth = 0, a = i, b = i;
    for (; a >= 0; a--) { if (s[a] === '}') depth++; else if (s[a] === '{') { if (depth === 0) break; depth--; } }
    depth = 0;
    for (; b < s.length; b++) { if (s[b] === '{') depth++; else if (s[b] === '}') { if (depth === 0) break; depth--; } }
    return [a, b];
  }
  /** The JSX tag whose opening tag contains index `i`, if any. */
  function ownerTag(s: string, i: number): string | null {
    const before = s.slice(0, i);
    for (const m of Array.from(before.matchAll(/<([A-Za-z][\w.]*)\b/g)).reverse().slice(0, 12)) {
      if (tagEnd(s, m.index!) > i) return m[1];
    }
    return null;
  }
  /** Is index `i` inside an open control element (`<button …> … here … </button>`)? */
  function insideControl(s: string, i: number): string | null {
    const before = s.slice(0, i);
    for (const tag of CONTROL_TAGS) {
      let open = 0;
      for (const m of before.matchAll(new RegExp(`<${tag}\\b`, 'g'))) {
        const end = tagEnd(s, m.index!);
        if (end < i && s[end - 1] !== '/') open++;
      }
      open -= (before.match(new RegExp(`</${tag}>`, 'g')) ?? []).length;
      if (open > 0) return tag;
    }
    return null;
  }
  function problems(style: string, owner: string | null, around: string | null): string[] {
    const out: string[] = [];
    const ink = /\bcolor:\s*(?:colors|c)\.(\w+)\b(?!\s*[?(.])/.exec(style)?.[1];
    if (!ink) out.push('no colour of its own (an inherited colour cannot be checked)');
    else if (!INK.has(ink)) out.push(`ink ${ink} is not a CAPTION_INKS colour`);
    if (/\bcolor:\s*[^,}\n]*\?/.test(style)) out.push('a conditional colour');
    if (/\bopacity:\s*0?\.\d/.test(style)) out.push('dimmed with opacity');
    if (/--pa-btn-|cursor:\s*'pointer'/.test(style)) out.push('a control (button vars / pointer cursor)');
    if (owner && CONTROL_TAGS.includes(owner)) out.push(`on a <${owner}>`);
    if (around) out.push(`inside a <${around}>`);
    return out;
  }

  function scan(): { sites: number; bad: string[] } {
    let sites = 0;
    const bad: string[] = [];
    for (const file of walk(SRC, /\.tsx?$/)) {
      const rel = relative(SRC, file).split('\\').join('/');
      if (rel === 'styles/tokens.ts') continue;
      // Comments blanked in place (positions kept): a `<select>` in prose is
      // not an open element.
      const s = readFileSync(file, 'utf8')
        .replace(/\/\*[\s\S]*?\*\//g, m => m.replace(/[^\n]/g, ' '))
        .replace(/(^|[\s;{}(,])\/\/[^\n]*/g, (m, lead: string) => lead + ' '.repeat(m.length - lead.length));
      const line = (i: number) => s.slice(0, i).split('\n').length;
      for (const m of s.matchAll(TEN_TS)) {
        sites++;
        const [a, b] = objectAround(s, m.index!);
        const why = problems(s.slice(a, b + 1), ownerTag(s, a), insideControl(s, a));
        if (why.length) bad.push(`${rel}:${line(m.index!)}  ${why.join('; ')}`);
      }
      for (const m of s.matchAll(TEN_TW)) {
        sites++;
        const start = s.lastIndexOf('<', m.index!);
        const tag = /^<([A-Za-z][\w.]*)/.exec(s.slice(start))?.[1] ?? null;
        const end = tagEnd(s, start);
        const styleAt = s.slice(start, end).indexOf('style={{');
        const style = styleAt < 0 ? '' : s.slice(start + styleAt, end);
        const why = problems(style, tag, insideControl(s, start));
        if (why.length) bad.push(`${rel}:${line(m.index!)}  ${why.join('; ')}`);
      }
    }
    for (const file of walk(SRC, /\.css$/)) {
      const rel = relative(SRC, file).split('\\').join('/');
      const s = readFileSync(file, 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
      for (const m of s.matchAll(/var\(--pa-(?:text|leading)-(?:footnote|caption1|caption2)\b/g)) {
        bad.push(`${rel}:${s.slice(0, m.index!).split('\n').length}  a stylesheet cannot prove its ink — 10pt roles are inline-only`);
      }
    }
    return { sites, bad };
  }

  it('wears a caption ink, at full opacity, on no control — at every 10px site in the source', () => {
    const { bad } = scan();
    expect(bad, '10px is metadata only, in a CAPTION_INKS colour (tokens.ts). A label, body text or any other ink takes textSize.micro (11px).').toEqual([]);
  });

  it('finds the 10px sites (the scan is not silently empty)', () => {
    // Exact on purpose (it was a floor of 60, then 50, 51 -> 50 after ProjectWorkspace moved its slug to ViewHeader subtitle).
    expect(scan().sites).toBe(50);
  });

  it('rejects what it should', () => {
    expect(problems('{ fontSize: textSize.caption1, color: colors.textMuted }', 'span', null)).toEqual([]);
    expect(problems('{ fontSize: textSize.caption1, color: colors.textDim }', 'span', null)).toEqual(['ink textDim is not a CAPTION_INKS colour']);
    expect(problems('{ fontSize: textSize.caption1 }', 'span', null)).toEqual(['no colour of its own (an inherited colour cannot be checked)']);
    expect(problems('{ fontSize: textSize.caption1, color: colors.danger }', 'span', null)).toEqual(['ink danger is not a CAPTION_INKS colour']);
    expect(problems('{ fontSize: textSize.caption1, color: colors.textMuted, opacity: 0.7 }', 'span', null)).toEqual(['dimmed with opacity']);
    expect(problems('{ fontSize: textSize.caption1, color: colors.text }', 'Button', null)).toEqual(['on a <Button>']);
    expect(problems('{ fontSize: textSize.caption1, color: colors.text }', 'span', 'button')).toEqual(['inside a <button>']);
    expect(problems('{ fontSize: textSize.caption1, color: ok ? colors.text : colors.danger }', 'span', null)).toContain('a conditional colour');
  });
});

/**
 * M4 (review): the sidebar rail's own labels (Collapse / Expand) sit on the
 * rail's translucent tint over macOS's `sidebar` material, which itself lets
 * the wallpaper through dimmed. The material's colour cannot be read from
 * the web view, so the check composites the rail fill over a deliberately
 * unfavourable material (D): a light-ish #3C3C3C under the dark themes, a
 * darkish #CFCFCF under silver. The rail's secondary ink must hold 4.5:1 on
 * both (it is textMuted; textDim did not have the margin).
 */
describe('the sidebar rail labels on their real surface (M4)', () => {
  const MATERIAL: Record<ThemeId, string> = { graphite: '#3C3C3C', dark: '#3C3C3C', aurora: '#3C3C3C', silver: '#CFCFCF' };
  it.each(THEMES)('keeps textMuted at AA on the rail fill over the sidebar material in %s', theme => {
    setTheme(theme);
    const c = getThemedColors();
    const surface = over(RAIL_FILL_OVER_VIBRANCY[theme], MATERIAL[theme]);
    expect(contrastRatio(c.textMuted, surface), `${theme}: textMuted on the rail`).toBeGreaterThanOrEqual(4.5);
  });
  it('labels the rail controls in textMuted, not textDim', () => {
    const src = readFileSync(join(fileURLToPath(new URL('..', import.meta.url)), 'components/sidebar/Sidebar.tsx'), 'utf8');
    expect(src).not.toMatch(/'--pa-btn-fg': colors\.textDim/);
  });
});
