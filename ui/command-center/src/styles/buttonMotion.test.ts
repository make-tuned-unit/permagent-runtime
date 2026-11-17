// AF2a D9: `.pa-btn` (index.css, the Button primitive's shared rule set) used
// to transition on a hand-copied `cubic-bezier(0.22, 1, 0.36, 1)` literal —
// numerically identical to `--pa-ease-smooth`'s own bezier fallback, which is
// exactly the trap: hardcoding the fallback opted every button in the app out
// of the `@supports (transition-timing-function: linear(0, 1))` upgrade that
// swaps `--pa-ease-*` for the real sampled spring (SPRING_LINEAR in
// tokens.ts) on anything current. This pins the fix (reference the CSS
// custom property, not a literal) and keeps every `.pa-btn` transition under
// D9's 500ms ceiling.
import { describe, it, expect } from 'vitest';
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

import { duration } from './tokens';

const SRC_DIR = join(dirname(fileURLToPath(import.meta.url)), '..');
const CSS_PATH = join(SRC_DIR, 'index.css');

/**
 * A duration as written in the stylesheet, in ms: a literal `220ms`, or
 * `var(--pa-dur-snappy, 462ms)` resolved through the tokens (A6 moved the
 * stylesheet onto the duration variables, so it follows them).
 */
const DUR = String.raw`(?:\d+ms|var\(--pa-dur-[\w-]+(?:,\s*\d+ms)?\))`;
function ms(written: string): number {
  const lit = /^(\d+)ms$/.exec(written.trim());
  if (lit) return Number(lit[1]);
  const v = /^var\(--pa-dur-([\w-]+)/.exec(written.trim());
  expect(v, `not a duration: ${written}`).not.toBeNull();
  const key = v![1] as keyof typeof duration;
  expect(duration[key], `--pa-dur-${key} is not a duration token`).toBeDefined();
  return duration[key];
}

function pabtnTransitionBlock(css: string): string {
  const start = css.indexOf('.pa-btn {');
  expect(start).toBeGreaterThan(-1);
  const end = css.indexOf('}', start);
  return css.slice(start, end);
}

describe('.pa-btn motion (D9)', () => {
  const css = readFileSync(CSS_PATH, 'utf8');
  const block = pabtnTransitionBlock(css);

  it('uses the --pa-ease-* spring tokens, not a hardcoded cubic-bezier literal', () => {
    expect(block).toMatch(/transition:/);
    // A bezier may appear only as a var() FALLBACK (the frame before tokens.ts
    // writes the variable), never as the timing function itself.
    const withoutVars = block.replace(/var\([^()]*(?:\([^()]*\)[^()]*)*\)/g, 'VAR');
    expect(withoutVars).not.toMatch(/cubic-bezier/);
    // Every transitioned property names a --pa-ease-* var as its timing function.
    const props = ['background-color', 'border-color', 'color', 'box-shadow', 'opacity', 'transform'];
    for (const prop of props) {
      const re = new RegExp(`${prop}\\s+${DUR}\\s+var\\(--pa-ease-[\\w-]+`);
      expect(block).toMatch(re);
    }
    // A6: hover is 120ms ease-out (spec §4.2), and `filter` is applied,
    // never animated (spec §4.3).
    expect(block).toMatch(/background-color\s+var\(--pa-dur-fast[^)]*\)\s+var\(--pa-ease-out/);
    expect(block).not.toMatch(/\bfilter\s+(?:\d+ms|var\(--pa-dur)/);
  });

  it('every transitioned property stays under D9\'s 500ms ceiling', () => {
    const durations = [...block.matchAll(new RegExp(`(${DUR})\\s+var\\(--pa-ease-`, 'g'))].map(m => ms(m[1]));
    expect(durations.length).toBeGreaterThan(0);
    for (const d of durations) expect(d).toBeLessThan(500);
  });

  it('Reduce Motion still collapses it: the app-wide guard uses !important on transition-duration', () => {
    const guardStart = css.indexOf('@media (prefers-reduced-motion: reduce)');
    expect(guardStart).toBeGreaterThan(-1);
    const guardBlock = css.slice(guardStart, guardStart + 400);
    expect(guardBlock).toMatch(/transition-duration:\s*0\.001ms\s*!important/);
    // Applies universally, so it reaches `.pa-btn` buttons with no per-class opt-out needed.
    expect(guardBlock).toMatch(/\*\s*,/);
  });

  it('the press-in overrides transition-duration so the dip reads as near-instant', () => {
    const activeStart = css.indexOf('.pa-btn:active:not(:disabled) {');
    expect(activeStart).toBeGreaterThan(-1);
    const activeBlock = css.slice(activeStart, css.indexOf('}', activeStart));
    expect(activeBlock).toMatch(/transform:\s*scale\(0\.96\)/);
    // A6: the press-in is `--pa-dur-press` (60ms, spec §4.2) on the press curve.
    expect(activeBlock).toMatch(/transition-duration:\s*var\(--pa-dur-press/);
    expect(duration.press).toBe(60);
    expect(activeBlock).toMatch(/transition-timing-function:\s*var\(--pa-ease-press/);
  });
});

describe('failure state (R8): shake + danger tint on a rejected promise', () => {
  const css = readFileSync(CSS_PATH, 'utf8');

  it('animates a bounded, single-pass shake', () => {
    expect(css).toMatch(new RegExp(`\\.pa-btn\\[data-state='failure'\\]\\s*{[^}]*animation:\\s*pa-btn-shake\\s+${DUR}`));
    const kfStart = css.indexOf('@keyframes pa-btn-shake');
    expect(kfStart).toBeGreaterThan(-1);
  });

  it('stays under D9\'s 500ms ceiling', () => {
    const match = css.match(new RegExp(`\\.pa-btn\\[data-state='failure'\\][^}]*animation:\\s*pa-btn-shake\\s+(${DUR})`));
    expect(match).toBeTruthy();
    expect(ms(match![1])).toBeLessThan(500);
  });
});

describe('global pressable feedback (R8): native roles + .pa-pressable', () => {
  const css = readFileSync(CSS_PATH, 'utf8');

  it('covers every role the brief names, plus the escape-hatch class', () => {
    const selectorsBlockStart = css.indexOf("button,\n[role='button']");
    expect(selectorsBlockStart).toBeGreaterThan(-1);
    const block = css.slice(selectorsBlockStart, css.indexOf('{', selectorsBlockStart));
    for (const sel of ["[role='button']", "[role='tab']", "[role='menuitem']", "[role='option']", 'summary', "a[href]", '.pa-pressable']) {
      expect(block).toContain(sel);
    }
  });

  it('.pa-pressable presses with transform/filter only (compositor-friendly, no shadow/glow)', () => {
    // The standalone `.pa-pressable { cursor: pointer; }` rule (as opposed to
    // its appearance inside the shared multi-selector list above it).
    const start = css.indexOf('.pa-pressable {\n  cursor: pointer;');
    expect(start).toBeGreaterThan(-1);
    const block = css.slice(start, start + 400);
    expect(block).not.toMatch(/box-shadow/);
    expect(block).toMatch(/filter:\s*brightness/);
  });
});

describe('.pa-enter (R8): fade + rise, staggerable, capped duration', () => {
  const css = readFileSync(CSS_PATH, 'utf8');

  it('animates opacity and a small translateY only', () => {
    const kf = css.slice(css.indexOf('@keyframes pa-enter'), css.indexOf('@keyframes pa-enter') + 200);
    expect(kf).toMatch(/opacity:\s*0/);
    expect(kf).toMatch(/translateY\(7px\)/);
  });

  it('exposes a per-item delay custom property for staggering', () => {
    const start = css.indexOf('.pa-enter {');
    const block = css.slice(start, css.indexOf('}', start));
    expect(block).toMatch(/animation-delay:\s*var\(--pa-enter-delay/);
  });

  it('stays under the 500ms ceiling', () => {
    const start = css.indexOf('.pa-enter {');
    const block = css.slice(start, css.indexOf('}', start));
    const match = block.match(new RegExp(`animation:\\s*pa-enter\\s+(${DUR})`));
    expect(match).toBeTruthy();
    expect(ms(match![1])).toBeLessThan(500);
  });
});

describe('skeleton shimmer, modal/popover entrance, agent pulse, toast springs', () => {
  const css = readFileSync(CSS_PATH, 'utf8');

  it('.pa-skeleton sweeps a background-position, not layout-affecting properties', () => {
    expect(css).toContain('@keyframes pa-skeleton-sweep');
    expect(css).toMatch(/\.pa-skeleton\s*{[^}]*animation:\s*pa-skeleton-sweep/);
  });

  it('.pa-modal-in and .pa-popover-in scale from a fraction toward 1 (scale-from-origin)', () => {
    expect(css).toMatch(/@keyframes pa-modal-in\s*{\s*from\s*{\s*opacity:\s*0;\s*transform:\s*scale\(0\.96\)/);
    expect(css).toMatch(/@keyframes pa-popover-in\s*{\s*from\s*{\s*opacity:\s*0;\s*transform:\s*scale\(0\.94\)/);
  });

  it('.pa-agent-pulse animates opacity only (never a data value)', () => {
    const kf = css.slice(css.indexOf('@keyframes pa-agent-pulse'), css.indexOf('@keyframes pa-agent-pulse') + 150);
    expect(kf).toMatch(/opacity:\s*1/);
    expect(kf).not.toMatch(/transform/);
  });

  it('toast enter is a spring, exit is quicker than enter', () => {
    const inMatch = css.match(new RegExp(`\\.pa-toast-in\\s*{\\s*animation:\\s*pa-toast-in\\s+(${DUR})`));
    const outMatch = css.match(new RegExp(`\\.pa-toast-out\\s*{\\s*animation:\\s*pa-toast-out\\s+(${DUR})`));
    expect(inMatch).toBeTruthy();
    expect(outMatch).toBeTruthy();
    expect(ms(outMatch![1])).toBeLessThan(ms(inMatch![1]));
  });
});

describe('the app\'s own Reduce Motion setting collapses motion too, not only the OS one (R8)', () => {
  const css = readFileSync(CSS_PATH, 'utf8');

  it('mirrors the same !important collapse under [data-reduce-motion="true"]', () => {
    const start = css.indexOf(":root[data-reduce-motion='true']");
    expect(start).toBeGreaterThan(-1);
    const block = css.slice(start, start + 400);
    expect(block).toMatch(/animation-duration:\s*0\.001ms\s*!important/);
    expect(block).toMatch(/transition-duration:\s*0\.001ms\s*!important/);
  });
});

/**
 * The pairing rule (A6, Liquid Glass spec §4.2): a sampled spring is only the
 * spring at its own settle time. The audit found `--pa-ease-snappy` run at
 * 220, 180, 140 and 320ms in index.css and `--pa-ease-smooth` at 280/240ms in
 * homeFocus.css — each a different, clipped curve. Every stylesheet that uses
 * a spring easing must now pair it with that spring's own duration variable.
 */
describe('springs are paired with their own settle time, in every stylesheet', () => {
  function cssFiles(dir: string, out: string[] = []): string[] {
    for (const entry of readdirSync(dir)) {
      const full = join(dir, entry);
      if (statSync(full).isDirectory()) { cssFiles(full, out); continue; }
      if (entry.endsWith('.css')) out.push(full);
    }
    return out;
  }

  it('never runs --pa-ease-smooth/-snappy/-bouncy at another duration', () => {
    const offenders: string[] = [];
    for (const file of cssFiles(SRC_DIR)) {
      const text = readFileSync(file, 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
      // Declarations only (the @supports block DEFINES the variables).
      for (const decl of text.split(/[;{}]/)) {
        const spring = /var\(--pa-ease-(smooth|snappy|bouncy)\b/.exec(decl);
        if (!spring || /--pa-ease-\w+\s*:/.test(decl)) continue;
        const name = spring[1];
        const durations = decl.match(new RegExp(DUR, 'g')) ?? [];
        // A timing-function-only declaration inherits its duration from a
        // sibling `animation-duration`, checked in the same block below.
        if (/timing-function/.test(decl)) continue;
        const paired = durations.some(d => d.startsWith(`var(--pa-dur-${name}`));
        if (!paired) offenders.push(`${file.slice(SRC_DIR.length)}: ${decl.trim().slice(0, 90)}`);
      }
      for (const block of text.match(/{[^{}]*}/g) ?? []) {
        const tf = /animation-timing-function:\s*var\(--pa-ease-(smooth|snappy|bouncy)/.exec(block);
        if (!tf) continue;
        if (!new RegExp(`animation-duration:\\s*var\\(--pa-dur-${tf[1]}`).test(block)) {
          offenders.push(`${file.slice(SRC_DIR.length)}: ${block.replace(/\s+/g, ' ').slice(0, 90)}`);
        }
      }
    }
    expect(offenders, 'pair a spring with its own --pa-dur-<spring>').toEqual([]);
  });
});

/**
 * R1-L7: the same rule for inline JS — a template string that pairs
 * `${duration.X}ms` with `${ease.<spring>}` must use that spring's own
 * duration (ChatDock and growChrome ran ease.smooth at 120ms).
 */
describe('springs are paired with their own settle time, in TS/TSX too', () => {
  function tsFiles(dir: string, out: string[] = []): string[] {
    for (const entry of readdirSync(dir)) {
      if (entry === 'node_modules') continue;
      const full = join(dir, entry);
      if (statSync(full).isDirectory()) { tsFiles(full, out); continue; }
      if (/\.tsx?$/.test(entry) && !/\.(test|spec)\./.test(entry)) out.push(full);
    }
    return out;
  }
  it('never writes ${duration.X}ms ${ease.<spring>} with X other than that spring', () => {
    const offenders: string[] = [];
    for (const file of tsFiles(SRC_DIR)) {
      const text = readFileSync(file, 'utf8');
      for (const m of text.matchAll(/\$\{duration\.(\w+)\}ms \$\{ease\.(smooth|snappy|bouncy)\}/g)) {
        if (m[1] !== m[2]) offenders.push(`${file.slice(SRC_DIR.length)}: duration.${m[1]} with ease.${m[2]}`);
      }
    }
    expect(offenders).toEqual([]);
  });
});

