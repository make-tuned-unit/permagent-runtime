/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from 'vitest';
import { getTheme, getThemedColors, normalizeThemePref, setTheme, type ThemePref, type UserThemePref } from './tokens';

describe('theme preferences', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    setTheme('dark');
  });

  it.each<UserThemePref>(['dark', 'aurora', 'silver', 'system'])(
    'accepts the supported %s preference',
    preference => expect(normalizeThemePref(preference)).toBe(preference),
  );

  it('migrates the former slate preference to silver', () => {
    expect(normalizeThemePref('slate')).toBe('silver');
  });

  it('falls back safely for missing or invalid stored preferences', () => {
    expect(normalizeThemePref(null)).toBe('dark');
    expect(normalizeThemePref('unknown')).toBe('dark');
  });

  it('resolves system in dark mode to neutral graphite, distinct from Permagent dark and Aurora', () => {
    vi.stubGlobal('matchMedia', (query: string) => ({
      matches: query === '(prefers-color-scheme: dark)',
      addEventListener: () => {},
      removeEventListener: () => {},
    }));
    setTheme('system' as ThemePref);
    expect(getTheme()).toBe('graphite');
    const sysColors = getThemedColors();

    setTheme('dark');
    const darkColors = getThemedColors();
    setTheme('aurora');
    const auroraColors = getThemedColors();

    expect(sysColors.surface).not.toBe(darkColors.surface);
    expect(auroraColors.surface).not.toBe(darkColors.surface);
    expect(auroraColors.surface).not.toBe(sysColors.surface);
  });
});
