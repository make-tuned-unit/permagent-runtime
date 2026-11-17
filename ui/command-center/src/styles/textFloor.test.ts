/**
 * The text floor (C1, research T1/T2): nothing renders below 10px.
 *
 * 10pt is the macOS minimum (HIG Typography, "Ensuring legibility": macOS
 * default 13pt, minimum 10pt), and one CSS px is one AppKit point inside our
 * WKWebView at 100% zoom (measured, validation report T5). Even AppKit's own
 * mini controls use 9pt — the one place Apple goes under its own floor — and
 * this app does not use mini controls for text (C3).
 *
 * The gate reads every non-test `.ts`, `.tsx` and `.css` under `src/` and
 * fails on ANY font size below 10px, in every channel a size can arrive by:
 *
 *   - style objects        `fontSize: 9`, `fontSize: '9px'`, `fontSize: '0.5rem'`
 *   - a named constant     `fontSize: CHROME_CAPTION` with `const CHROME_CAPTION = 9`
 *   - JSX / SVG attributes `fontSize={9}`, `fontSize="9"`, `font-size="9"`
 *   - Tailwind             `text-[9px]`, `text-[0.5rem]`
 *   - CSS                  `font-size: 9px`, the `font:` shorthand, a `var()`
 *                          fallback (`var(--x, 9px)`)
 *   - canvas / shorthand   `'600 9px system-ui'` assigned to a `font`
 *   - relative sizes       an `em` or `%` font size under 1 (it shrinks below
 *                          a parent that may already sit on the floor)
 *   - the tokens           every ramp role and every control label size
 *
 * There is no budget and no allow-list. A genuinely non-text use (a glyph
 * drawn with a font, a 3D label sized in world units rather than px) would be
 * listed in `NOT_TEXT` below with its reason; today there are none.
 *
 * What a static scan cannot see — a size passed as a positional argument
 * (`chipVars(…, 10)`) or computed at run time (`Math.max(11, size * 0.36)`) —
 * is checked where it is written, not here.
 */

import { describe, expect, it } from 'vitest';
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join, relative, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

import { control, textSize, type } from './tokens';

const SRC = fileURLToPath(new URL('..', import.meta.url));
const FLOOR_PX = 10;
const REM_PX = 16;

/** `file:line` → why a sub-10 size there is not text. Empty, and meant to stay so. */
const NOT_TEXT: Record<string, string> = {};

function files(dir: string, out: string[] = []): string[] {
  for (const entry of readdirSync(dir)) {
    if (entry === 'node_modules' || entry === '__snapshots__') continue;
    const full = join(dir, entry);
    if (statSync(full).isDirectory()) { files(full, out); continue; }
    if (!/\.(tsx?|css)$/.test(entry)) continue;
    if (/\.(test|spec)\.tsx?$/.test(entry)) continue;
    out.push(full);
  }
  return out;
}

const rel = (f: string) => relative(SRC, f).split(sep).join('/');
const lineOf = (source: string, index: number) => source.slice(0, index).split('\n').length;

/** A size with its unit, in px; null when it cannot be known statically. */
function toPx(value: string, unit: string | undefined): number | null {
  const n = Number(value);
  if (!Number.isFinite(n)) return null;
  switch ((unit ?? 'px').toLowerCase()) {
    case 'px': return n;
    case 'rem': return n * REM_PX;
    case 'pt': return n * (4 / 3);
    // Relative to a parent we cannot see: anything under 1 shrinks it, and
    // the parent may already be on the floor. Reported as its fraction of 10.
    case 'em': return n < 1 ? n * FLOOR_PX : null;
    case '%': return n < 100 ? (n / 100) * FLOOR_PX : null;
    default: return null;
  }
}

interface Hit { site: string; px: number; text: string }

/** Every statically known font size in one file. */
export function fontSizesIn(source: string, isCss: boolean): { line: number; px: number; text: string }[] {
  const out: { line: number; px: number; text: string }[] = [];
  const push = (index: number, px: number | null, text: string) => {
    if (px !== null) out.push({ line: lineOf(source, index), px, text: text.trim() });
  };
  const NUM = String.raw`(\d+(?:\.\d+)?|\.\d+)`;
  const UNIT = String.raw`(px|rem|em|pt|%)?`;

  if (isCss) {
    const css = source.replace(/\/\*[\s\S]*?\*\//g, m => m.replace(/[^\n]/g, ' '));
    // `font-size: 9px`, and any px inside a font-size value (var fallbacks, calc).
    for (const m of css.matchAll(/font-size\s*:\s*([^;}]+)/g)) {
      for (const v of m[1].matchAll(new RegExp(`(?<![\\w.-])${NUM}${UNIT}(?![\\w-])`, 'g'))) {
        if (!v[2]) continue; // a unitless number in a font-size is a calc factor, not a size
        push(m.index!, toPx(v[1], v[2]), m[0]);
      }
    }
    // The `font:` shorthand: the size is the length right before the family
    // (optionally `/line-height`).
    for (const m of css.matchAll(/(?<![\w-])font\s*:\s*([^;}]+)/g)) {
      for (const v of m[1].matchAll(new RegExp(`(?<![\\w.-])${NUM}(px|rem|em|pt|%)(?=\\s*(?:/|\\s|\\)|,))`, 'g'))) {
        push(m.index!, toPx(v[1], v[2]), m[0]);
      }
    }
    return out;
  }

  const code = source;
  // Named numeric constants in this file: `const CHROME_CAPTION = 10;`
  const constants = new Map<string, number>();
  for (const m of code.matchAll(/\bconst\s+([A-Z][A-Z0-9_]*)\s*(?::\s*number\s*)?=\s*(\d+(?:\.\d+)?)\s*;/g)) {
    constants.set(m[1], Number(m[2]));
  }
  // Style objects: `fontSize: 9`, `fontSize: '9px'`, `fontSize: "0.5rem"`.
  for (const m of code.matchAll(new RegExp(String.raw`\bfontSize\s*:\s*(['"\x60]?)${NUM}${UNIT}\1(?![\w.])`, 'g'))) {
    push(m.index!, toPx(m[2], m[3]), m[0]);
  }
  // A named constant: `fontSize: CHROME_CAPTION`.
  for (const m of code.matchAll(/\bfontSize\s*:\s*([A-Z][A-Z0-9_]*)\b/g)) {
    const n = constants.get(m[1]);
    if (n !== undefined) push(m.index!, n, `${m[0]} (= ${n})`);
  }
  // JSX / SVG attributes.
  for (const m of code.matchAll(new RegExp(String.raw`\b(?:fontSize|font-size)\s*=\s*(?:\{\s*)?(['"]?)${NUM}${UNIT}\1`, 'g'))) {
    push(m.index!, toPx(m[2], m[3]), m[0]);
  }
  // Tailwind arbitrary sizes.
  for (const m of code.matchAll(new RegExp(String.raw`\btext-\[${NUM}(px|rem|em|pt)\]`, 'g'))) {
    push(m.index!, toPx(m[1], m[2]), m[0]);
  }
  // A font shorthand in a string: canvas `ctx.font = '600 9px …'`, an inline
  // `font: '9px …'`, or a `*_FONT` constant.
  for (const m of code.matchAll(/(?:\bfont\s*[:=]|\b[A-Z_]*FONT\s*=)\s*(['"`])([^'"`\n]*)\1/g)) {
    for (const v of m[2].matchAll(new RegExp(`(?<![\\w.$-])${NUM}(px|rem|pt)(?![\\w-])`, 'g'))) {
      push(m.index!, toPx(v[1], v[2]), m[0]);
    }
  }
  return out;
}

function belowFloor(): Hit[] {
  const hits: Hit[] = [];
  for (const file of files(SRC)) {
    const r = rel(file);
    for (const { line, px, text } of fontSizesIn(readFileSync(file, 'utf8'), file.endsWith('.css'))) {
      const site = `${r}:${line}`;
      if (px < FLOOR_PX && !(site in NOT_TEXT)) hits.push({ site, px, text });
    }
  }
  return hits;
}

describe('the 10px text floor (C1)', () => {
  it('finds no font size below 10px anywhere in the renderer', () => {
    const hits = belowFloor().map(h => `${h.site}  ${Math.round(h.px * 100) / 100}px  ${h.text}`);
    expect(hits, 'nothing renders below 10px (HIG: macOS minimum 10pt). Use a textSize role.').toEqual([]);
  });

  it('keeps every ramp role and every control label at or above the floor', () => {
    for (const [role, px] of Object.entries(textSize)) expect(px, `textSize.${role}`).toBeGreaterThanOrEqual(FLOOR_PX);
    for (const [role, t] of Object.entries(type)) expect(t.fontSize, `type.${role}`).toBeGreaterThanOrEqual(FLOOR_PX);
    for (const [size, c] of Object.entries(control)) {
      if (typeof c.fontSize === 'number') expect(c.fontSize, `control.${size}`).toBeGreaterThanOrEqual(FLOOR_PX);
    }
  });

  it('lists no not-text exception that no longer exists', () => {
    for (const site of Object.keys(NOT_TEXT)) {
      const [file, line] = site.split(':');
      const source = readFileSync(join(SRC, file), 'utf8');
      const sizes = fontSizesIn(source, file.endsWith('.css')).filter(s => s.line === Number(line) && s.px < FLOOR_PX);
      expect(sizes.length, `${site} is listed as not-text but has no sub-10 size`).toBeGreaterThan(0);
    }
  });

  // The scanner itself, so a regex that silently matches nothing cannot pass.
  it('sees every channel a size can arrive by', () => {
    const tsx = [
      `const A = { fontSize: 9 };`,
      `const B = { fontSize: '8px' };`,
      `const C = { fontSize: "0.5rem" };`,
      `const CHROME_CAPTION = 9;`,
      `const D = { fontSize: CHROME_CAPTION };`,
      `<text fontSize={8}>x</text>`,
      `<text font-size="7">x</text>`,
      `<span className="text-[9px] uppercase" />`,
      `ctx.font = '600 9px system-ui';`,
      `const LABEL_FONT = '500 8px -apple-system';`,
      `const E = { fontSize: '0.8em' };`,
      `const OK = { fontSize: 10, other: textSize.micro };`,
    ].join('\n');
    const px = fontSizesIn(tsx, false).map(s => s.px).filter(p => p < FLOOR_PX).sort((a, b) => a - b);
    expect(px).toEqual([7, 8, 8, 8, 8, 8, 9, 9, 9, 9]);
    const css = [
      `.a { font-size: 9px; }`,
      `.b { font: 600 8px/1.2 var(--forum-mono); }`,
      `.c { font-size: var(--pa-text-micro, 9px); }`,
      `.d { font: var(--pa-text-micro, 11px) var(--forum-mono); }`,
      `/* .e { font-size: 6px } is a comment */`,
      `.f { font-size: 10px; }`,
    ].join('\n');
    expect(fontSizesIn(css, true).filter(s => s.px < FLOOR_PX).map(s => s.px).sort()).toEqual([8, 9, 9]);
  });
});
