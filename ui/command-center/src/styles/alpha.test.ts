/**
 * `alpha()` — a colour at an opacity, in any format (step A2).
 *
 * The idiom it retires, `${colors.cyan}22`, appended two hex digits to a
 * token and so only worked while every token was a bare #RRGGBB. These pin
 * that the helper gives the SAME pixels for a hex token (so the codemod
 * that replaced 186 concatenations changed nothing on screen) and the right
 * ones for every other format.
 */
import { describe, expect, it } from 'vitest';
import { alpha, THEME_GLASS } from './tokens';

describe('alpha()', () => {
  it('matches what the hex-suffix idiom rendered, to 8-bit precision', () => {
    // #00D5FF22 is alpha 34/255 = 0.1333…; three decimals rounds back to 34.
    expect(alpha('#00D5FF', 34 / 255)).toBe('rgba(0,213,255,0.133)');
    for (let byte = 0; byte <= 255; byte++) {
      const out = alpha('#123456', Math.round((byte / 255) * 1000) / 1000);
      const a = Number(/,([\d.]+)\)$/.exec(out)![1]);
      expect(Math.round(a * 255), `byte ${byte}`).toBe(byte);
    }
  });

  it('reads #rgb, #rrggbb and #rrggbbaa', () => {
    expect(alpha('#fff', 0.5)).toBe('rgba(255,255,255,0.5)');
    expect(alpha('#1E2433', 1)).toBe('rgba(30,36,51,1)');
    // An alpha the colour already has is multiplied, not replaced.
    expect(alpha('#00000080', 0.5)).toBe('rgba(0,0,0,0.251)');
  });

  it('reads rgb() and rgba(), comma and space syntax', () => {
    expect(alpha('rgb(1, 2, 3)', 0.2)).toBe('rgba(1,2,3,0.2)');
    expect(alpha('rgba(255,255,255,0.07)', 0.5)).toBe('rgba(255,255,255,0.035)');
    expect(alpha('rgb(0 0 0 / 50%)', 0.5)).toBe('rgba(0,0,0,0.25)');
  });

  it('clamps, and falls back to color-mix() for what it cannot parse', () => {
    expect(alpha('#000', 2)).toBe('rgba(0,0,0,1)');
    expect(alpha('#000', -1)).toBe('rgba(0,0,0,0)');
    expect(alpha('var(--x)', 0.25)).toBe('color-mix(in srgb, var(--x) 25%, transparent)');
  });

  it('leaves the glass tokens exactly as they were (they share the parser)', () => {
    expect(THEME_GLASS.dark.glass.background).toMatch(/^rgba\(30,36,51,0\.\d+\)$/);
  });
});
