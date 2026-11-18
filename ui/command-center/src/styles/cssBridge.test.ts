// @vitest-environment jsdom
/**
 * The CSS-variable bridge (Liquid Glass phase 2, step A1).
 *
 * `cssScaleVars()` writes every non-colour scale onto <html> as `--pa-*`.
 * Three things have to stay true for that to mean anything:
 *
 *   1. The variables on <html> are the token values, exactly.
 *   2. Every literal FALLBACK written next to a `var(--pa-…)` — in
 *      tailwind.config.js and in every stylesheet — equals the token it
 *      stands in for. A fallback only paints before tokens.ts runs, which is
 *      exactly the frame nobody looks at, so a stale one would never be seen.
 *   3. No stylesheet reads a `--pa-*` scale variable the bridge does not
 *      write (a typo resolves to the fallback forever, silently).
 */

import { describe, expect, it } from 'vitest';
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join, resolve } from 'node:path';

import { cssScaleVars, radius, space, type, font, duration } from './tokens';

// `import.meta.url` is an http URL under jsdom (see ChatDock.resize.test.tsx);
// vitest runs from ui/command-center, so resolve from the working directory.
const SRC = resolve(process.cwd(), 'src') + '/';
const TAILWIND = resolve(process.cwd(), 'tailwind.config.js');

/** Scale prefixes the bridge owns. `--pa-ease-smooth/snappy/bouncy`, the
 *  per-instance `--pa-btn-*` and the theme colours are other mechanisms. */
const BRIDGED = /^--pa-(radius|shape|space|text|leading|weight|font|dur|z|control)-|^--pa-focus-(width|offset)$|^--pa-ease-(out|in-out|in|press)$|^--pa-(enter|exit|press)-scale$|^--pa-shake-(ms|px)$|^--pa-slide-distance$/;

function cssFiles(dir: string, out: string[] = []): string[] {
  for (const entry of readdirSync(dir)) {
    const full = join(dir, entry);
    if (statSync(full).isDirectory()) { cssFiles(full, out); continue; }
    if (entry.endsWith('.css')) out.push(full);
  }
  return out;
}

/** Every `var(--pa-name, fallback)` in a text, with balanced parentheses. */
function varReads(text: string): { name: string; fallback: string | null }[] {
  const out: { name: string; fallback: string | null }[] = [];
  const re = /var\((--pa-[a-z0-9-]+)\s*(,)?/g;
  let m: RegExpExecArray | null;
  while ((m = re.exec(text))) {
    if (!m[2]) { out.push({ name: m[1], fallback: null }); continue; }
    let depth = 1;
    let i = re.lastIndex;
    for (; i < text.length && depth > 0; i++) {
      if (text[i] === '(') depth++;
      else if (text[i] === ')') depth--;
    }
    out.push({ name: m[1], fallback: text.slice(re.lastIndex, i - 1).trim() });
  }
  return out;
}

const norm = (v: string) => v.replace(/\s+/g, ' ').replace(/\s*,\s*/g, ', ').trim();

describe('CSS-variable bridge', () => {
  const vars = cssScaleVars();

  it('writes every scale onto <html>, at the token value', () => {
    const root = document.documentElement.style;
    expect(Object.keys(vars).length).toBeGreaterThan(40);
    for (const [name, value] of Object.entries(vars)) {
      expect(root.getPropertyValue(name), name).toBe(value);
    }
  });

  it('covers every key of every bridged scale', () => {
    expect(vars['--pa-radius-md']).toBe(`${radius.md}px`);
    expect(vars['--pa-space-xl']).toBe(`${space.xl}px`);
    expect(vars['--pa-text-body']).toBe(`${type.body.fontSize}px`);
    expect(vars['--pa-leading-body']).toBe(type.body.lineHeight);
    expect(vars['--pa-font-mono']).toBe(font.mono);
    expect(vars['--pa-dur-fast']).toBe(`${duration.fast}ms`);
    const count = (prefix: string) => Object.keys(vars).filter(n => n.startsWith(prefix)).length;
    expect(count('--pa-radius-')).toBe(Object.keys(radius).length);
    expect(count('--pa-space-')).toBe(Object.keys(space).length);
    expect(count('--pa-text-')).toBe(Object.keys(type).length);
    expect(count('--pa-dur-')).toBe(Object.keys(duration).length);
  });

  it('keeps every Tailwind fallback equal to its token', () => {
    const reads = varReads(readFileSync(TAILWIND, 'utf8')).filter(r => BRIDGED.test(r.name));
    expect(reads.length).toBeGreaterThan(10);
    for (const { name, fallback } of reads) {
      expect(vars[name], `${name} is not written by cssScaleVars()`).toBeDefined();
      expect(fallback, `${name} needs a literal fallback`).not.toBeNull();
      expect(norm(fallback!), `tailwind.config.js fallback for ${name}`).toBe(norm(vars[name]));
    }
  });

  it('keeps every stylesheet fallback equal to its token, and reads no unbridged name', () => {
    for (const file of cssFiles(SRC)) {
      const text = readFileSync(file, 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
      for (const { name, fallback } of varReads(text)) {
        if (!BRIDGED.test(name)) continue;
        const where = `${file.slice(SRC.length)} ${name}`;
        expect(vars[name], `${where}: not written by cssScaleVars()`).toBeDefined();
        if (fallback !== null) expect(norm(fallback), where).toBe(norm(vars[name]));
      }
    }
  });
});
