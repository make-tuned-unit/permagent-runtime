// @vitest-environment jsdom
/**
 * Increase Contrast and the accessibility attributes on <html> (step A9).
 *
 * WebKit has no `prefers-reduced-transparency`, and Increase Contrast may
 * arrive natively, so tokens.ts mirrors both onto <html> as
 * `data-reduce-transparency` / `data-increase-contrast` ('true'|'false',
 * the same convention as useTheme's `data-reduce-motion`) for stylesheets,
 * and swaps colours and glass to their high-contrast forms for inline styles.
 */
import { afterEach, describe, expect, it } from 'vitest';
import {
  THEME_GLASS, getIncreaseContrast, getThemedColors, getThemedGlass, getThemePref,
  setNativeIncreaseContrast, setNativeReduceTransparency, setTheme, contrastRatio,
  type ThemeId,
} from './tokens';

const INITIAL = getThemePref();
afterEach(() => {
  setNativeIncreaseContrast(false);
  setNativeReduceTransparency(false);
  setTheme(INITIAL);
});

const alpha = (bg: string) => Number(/,\s*([\d.]+)\)$/.exec(bg)?.[1]);

describe('Increase Contrast', () => {
  it('is off by default and follows the native bridge', () => {
    expect(getIncreaseContrast()).toBe(false);
    setNativeIncreaseContrast(true);
    expect(getIncreaseContrast()).toBe(true);
  });

  it.each(['graphite', 'dark', 'aurora', 'silver'] as ThemeId[])('raises secondary text, hairlines and the ring in %s', theme => {
    setTheme(theme);
    const base = getThemedColors();
    setNativeIncreaseContrast(true);
    const ic = getThemedColors();
    for (const surface of ['bg', 'surface'] as const) {
      expect(contrastRatio(ic.textMuted, ic[surface])).toBeGreaterThan(contrastRatio(base.textMuted, base[surface]));
      expect(contrastRatio(ic.textMuted, ic[surface])).toBeGreaterThanOrEqual(7);
      expect(contrastRatio(ic.textDim, ic[surface])).toBeGreaterThanOrEqual(4.5);
    }
    expect(alpha(ic.border)).toBeGreaterThan(alpha(base.border));
    // The ring goes solid: no alpha channel at all.
    expect(ic.focusRing).toMatch(/^#[0-9A-F]{6}$/i);
  });

  it('turns glass near-opaque with a solid contrasting border (spec §6.1)', () => {
    setTheme('dark');
    setNativeIncreaseContrast(true);
    const g = getThemedGlass();
    expect(alpha(g.control.background)).toBeGreaterThanOrEqual(0.92);
    expect(alpha(g.panel.background)).toBeGreaterThanOrEqual(0.96);
    expect(g.panel.boxShadow).toContain('inset 0 0 0 1px rgba(255,255,255,0.60)');
    expect(g.panel.boxShadow).not.toContain('0.5px 0 rgba(255,255,255');
    // The base set is untouched — only the getter switches.
    expect(THEME_GLASS.dark.panel.background).toBe('rgba(30,36,51,0.86)');
  });
});

describe('accessibility attributes on <html>', () => {
  it('mirrors Reduce Transparency and Increase Contrast as true/false', () => {
    const ds = document.documentElement.dataset;
    expect(ds.reduceTransparency).toBe('false');
    expect(ds.increaseContrast).toBe('false');
    setNativeReduceTransparency(true);
    setNativeIncreaseContrast(true);
    expect(ds.reduceTransparency).toBe('true');
    expect(ds.increaseContrast).toBe('true');
  });

  it('collapses the stylesheet glass variables under Reduce Transparency', () => {
    const root = document.documentElement.style;
    expect(root.getPropertyValue('--pa-glass-panel-filter')).toMatch(/^blur\(/);
    setNativeReduceTransparency(true);
    expect(root.getPropertyValue('--pa-glass-panel-filter')).toBe('none');
    expect(root.getPropertyValue('--pa-glass-panel-bg')).toMatch(/^#/);
  });

  it('swaps the stylesheet focus ring to the solid high-contrast colour', () => {
    setTheme('silver');
    const root = document.documentElement.style;
    const before = root.getPropertyValue('--pa-focus-ring');
    setNativeIncreaseContrast(true);
    expect(root.getPropertyValue('--pa-focus-ring')).not.toBe(before);
    expect(root.getPropertyValue('--pa-focus-ring')).toMatch(/^#/);
  });
});
