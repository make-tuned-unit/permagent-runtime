/**
 * The radius scale, and the gate that keeps it honest.
 *
 * The scale used to be 6/10/14/20 while the app's most-used corner — 8px, by a
 * wide margin — was not in it, so 263 radii were written by hand. That is not
 * developers ignoring a scale; it is a scale that did not have the step they
 * needed. It has been rebased to 4/6/8/12/16, which is what they reached for.
 *
 * The second test is the part that matters going forward: once a value IS in
 * the scale, writing it as a bare number again is how the sprawl regrows.
 */

import { describe, expect, it } from 'vitest';
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

import { radius, shape, concentric, WINDOW_RADIUS, GLASS_INSET } from './tokens';

const SRC = fileURLToPath(new URL('..', import.meta.url));

function sourceFiles(dir: string, out: string[] = []): string[] {
  for (const entry of readdirSync(dir)) {
    if (entry === 'node_modules') continue;
    const full = join(dir, entry);
    if (statSync(full).isDirectory()) { sourceFiles(full, out); continue; }
    if (!/\.tsx?$/.test(entry)) continue;
    if (/\.(test|spec)\.tsx?$/.test(entry)) continue;
    out.push(full);
  }
  return out;
}

describe('radius scale', () => {
  it('is the one the code converged on by hand', () => {
    // `glass` is the one step nobody converged on by hand, because nothing was
    // shaped like it yet: it is the outermost floating surface, derived from
    // the macOS window corner rather than chosen. Its derivation — and the
    // screencapture it was measured from — is in tokens.ts; the arithmetic is
    // re-checked in glassTokens.test.ts.
    //
    // Liquid Glass phase 2 (A4, spec §2.1/§2.3): `glass` 9 -> 8, from the
    // measured 16pt corner of our window type (concentric(16, 8) = 8); `xxl`
    // 24 is the sheet radius; `xxs` 2 is for glyph-scale marks only.
    expect(radius).toEqual({ xxs: 2, xs: 4, sm: 6, md: 8, lg: 12, xl: 16, xxl: 24, glass: 8, pill: 999 });
  });

  it('gives every role a value on the scale', () => {
    const scale = new Set<number>(Object.values(radius));
    for (const [role, px] of Object.entries(shape)) expect(scale.has(px), role).toBe(true);
    expect(shape.window).toBe(WINDOW_RADIUS);
    expect(shape.glass).toBe(concentric(WINDOW_RADIUS, GLASS_INSET));
    // Capsules are for large / xl controls only (spec §2.2, D5); the medium
    // control is a rounded rectangle, concentric inside a sheet's padding.
    expect(shape.control).toBe(concentric(shape.sheet, 16));
  });

  it('is not re-hardcoded anywhere the token already exists', () => {
    const inScale = new Set(Object.values(radius).map(String));
    const offenders = radiusLiterals().filter(h => inScale.has(h.value));
    expect(
      offenders.map(h => h.where),
      'use the radius token — the scale has this value',
    ).toEqual([]);
  });

  /**
   * The blind spot the audit found (§2.6 items 4–5): the gate above only ever
   * refused values that ARE on the scale, and only in the `borderRadius: N`
   * spelling, so `14`, `'10px'`, `'9px'`, `borderRadius:8` and every
   * `--pa-btn-radius: '3px'` string walked straight past it. A literal radius
   * is now refused in every spelling, on the scale or off it. What remains
   * legal: `0` (the square corner concentricity sometimes demands) and `50%`
   * (a circle is a shape, not a radius).
   */
  it('has no literal radius in any spelling, on the scale or off it', () => {
    const offenders = radiusLiterals().filter(h => !LEGAL.has(h.value));
    expect(
      offenders.map(h => h.where),
      'a literal radius bypasses the scale — use radius.* / shape.* or concentric()',
    ).toEqual([]);
  });
});

/** `0` and `50%` are shapes, not radii. */
const LEGAL = new Set(['0', '50%']);

/**
 * Every literal radius in production TS/TSX, in each spelling the old gate
 * missed: `borderRadius: 8`, `borderRadius:8`, `borderRadius: '8px'`, the
 * per-corner properties, and the `--pa-btn-radius` custom property string.
 */
function radiusLiterals(): { value: string; where: string }[] {
  const RE = [
    /\bborder(?:Top|Bottom)?(?:Left|Right)?Radius:\s*(?:'(\d+(?:\.\d+)?)(?:px)?'|"(\d+(?:\.\d+)?)(?:px)?"|(\d+(?:\.\d+)?)(?![\w.%]))/g,
    /'--pa-btn-radius':\s*'(\d+(?:\.\d+)?%?)(?:px)?'/g,
  ];
  const hits: { value: string; where: string }[] = [];
  for (const file of sourceFiles(SRC)) {
    const lines = readFileSync(file, 'utf8').split('\n');
    lines.forEach((line, i) => {
      for (const re of RE) {
        re.lastIndex = 0;
        let m: RegExpExecArray | null;
        while ((m = re.exec(line))) {
          const value = m[1] ?? m[2] ?? m[3];
          hits.push({ value, where: `${file.slice(SRC.length)}:${i + 1}  ${value}` });
        }
      }
    });
  }
  return hits;
}
