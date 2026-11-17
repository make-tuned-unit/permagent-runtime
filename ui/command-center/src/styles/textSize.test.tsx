/**
 * @vitest-environment jsdom
 *
 * Text size up to 150% for now (C7, M2; validation report T5, HIG Accessibility "enlarge
 * text by at least 200 percent… through custom UI", WCAG 1.4.4).
 *
 * What jsdom CAN prove, and this does:
 *   - 100% is exactly the measured ramp and control scale (no drift);
 *   - the scale reaches every channel a size travels by — the JS tokens, the
 *     `--pa-*` CSS variables (Tailwind and the stylesheets read those), the
 *     control/field/row boxes that hold text — and is persisted;
 *   - a label grows WITH its box: at 200% a regular Button is 48px tall with
 *     a 26px label, so the box cannot clip the text it was sized for;
 *   - surfaces re-render when it changes, ⌘+/⌘−/⌘0 drive it, and the
 *     browser pane keeps those keys while it is on screen;
 *   - the main shell (chat, sidebar, the decision card) reads sizes at render
 *     — no module-scope copy of a size that would stay at 100%.
 *
 * What it CANNOT prove (jsdom has no layout): that nothing wraps badly,
 * overflows or overlaps at 200% in a 1280x800 window. That is a real-window
 * check, listed in the C7 commit and the report.
 */
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join, relative, sep } from 'node:path';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

import {
  clampTextScale, control, getTextScale, getThemedColors, metrics, setTextScale, stepTextScale,
  TEXT_SCALES, textBox, textSize, type,
} from './tokens';
import { hudCaption } from '../components/world/hudChrome';
import { useTheme } from './useTheme';
import { Button } from '../components/common/Button';
import { fieldVars } from '../components/common/Field';
import { IS_MAC, textSizeKey, useTextSizeShortcuts } from '../hooks/useTextSizeShortcuts';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
const rootVar = (name: string) => document.documentElement.style.getPropertyValue(name);

let container: HTMLDivElement;
let root: Root;
beforeEach(() => { setTextScale(1); container = document.createElement('div'); document.body.appendChild(container); root = createRoot(container); });
afterEach(() => { act(() => root.unmount()); container.remove(); setTextScale(1); localStorage.removeItem('permagent-text-scale'); });

describe('the text-size scale', () => {
  it('is exactly the measured sizes at 100%', () => {
    expect(getTextScale()).toBe(1);
    expect([textSize.body, textSize.micro, textSize.caption1]).toEqual([13, 11, 10]);
    expect(type.body.lineHeight).toBe('16px');
    expect([control.regular.height, control.regular.fontSize, control.small.height]).toEqual([24, 13, 20]);
    expect(rootVar('--pa-type-scale')).toBe('1');
    expect(rootVar('--pa-text-body')).toBe('13px');
  });

  it('reaches the tokens, the CSS variables and the boxes that hold text at 150%, and persists', () => {
    setTextScale(1.5);
    expect(getTextScale()).toBe(1.5);
    expect(localStorage.getItem('permagent-text-scale')).toBe('1.5');
    // JS tokens
    expect(textSize.body).toBe(19.5);
    expect(type.body).toMatchObject({ fontSize: 19.5, lineHeight: '24px' });
    expect({ ...type.micro }).toEqual({ fontSize: 16.5, lineHeight: '21px', fontWeight: 500 });
    // boxes grow with their text
    expect(control.regular.height).toBe(36);
    expect(control.regular.fontSize).toBe(19.5);
    expect(metrics.field.regular).toBe(36);
    expect(metrics.row.sidebar).toBe(48);
    expect(textBox(20)).toBe(30);
    // the CSS bridge (Tailwind's text-pa-*, the stylesheets, the .pa-btn default)
    expect(rootVar('--pa-type-scale')).toBe('1.5');
    expect(rootVar('--pa-text-body')).toBe('19.5px');
    expect(rootVar('--pa-leading-body')).toBe('24px');
    expect(rootVar('--pa-text-micro')).toBe('16.5px');
    expect(rootVar('--pa-control-regular-height')).toBe('36px');
    // and back
    setTextScale(1);
    expect(rootVar('--pa-text-body')).toBe('13px');
    expect(control.regular.height).toBe(24);
  });

  it('stays between 100% and 150% (M2: capped until verified in a window)', () => {
    expect(clampTextScale(3)).toBe(1.5);
    expect(clampTextScale(2)).toBe(1.5);
    expect(clampTextScale(0.5)).toBe(1);
    expect(clampTextScale(Number.NaN)).toBe(1);
    expect(TEXT_SCALES[0]).toBe(1);
    expect(TEXT_SCALES[TEXT_SCALES.length - 1]).toBe(1.5);
  });

  it('steps along the scale and stops at the ends', () => {
    const up = [1, 2, 3, 4].map(() => stepTextScale(1));
    expect(up).toEqual([1.1, 1.25, 1.5, 1.5]);
    expect(stepTextScale(-1)).toBe(1.25);
    setTextScale(1.2); // between steps: the next step either way
    expect(stepTextScale(-1)).toBe(1.1);
    setTextScale(1);
    expect(stepTextScale(-1)).toBe(1);
  });
});

describe('the scale in rendered UI', () => {
  function Probe() {
    const { colors } = useTheme();
    return <Button colors={colors}>Approve</Button>;
  }

  it('re-renders and grows a regular Button with its label: 24/13 -> 36/19.5', () => {
    act(() => { root.render(<Probe />); });
    const b = () => container.querySelector('button')!;
    expect([b().style.height, b().style.fontSize]).toEqual(['24px', '13px']);
    act(() => { setTextScale(1.5); });
    expect([b().style.height, b().style.fontSize]).toEqual(['36px', '19.5px']);
  });

  it('grows a field with its text', () => {
    setTextScale(1.5);
    const v = fieldVars(getThemedColors()) as Record<string, string>;
    expect([v['--pa-field-h'], v['--pa-field-font']]).toEqual(['36px', '19.5px']);
  });

  it('follows the setting in module-level style objects read at render (Chip, HUD captions)', () => {
    setTextScale(1.5);
    expect({ ...hudCaption }.fontSize).toBe(16.5);
  });
});

describe('⌘+ / ⌘− / ⌘0', () => {
  const press = (key: string, init: KeyboardEventInit = IS_MAC ? { metaKey: true } : { ctrlKey: true }) => act(() => {
    window.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...init }));
  });

  it('reads the keys: ⌘ only on macOS, Ctrl elsewhere', () => {
    const k = (key: string, metaKey: boolean, ctrlKey: boolean, mac: boolean, altKey = false) => textSizeKey({ key, metaKey, ctrlKey, altKey }, mac);
    expect(k('=', true, false, true)).toBe(1);
    expect(k('+', true, false, true)).toBe(1);
    expect(k('-', true, false, true)).toBe(-1);
    expect(k('0', true, false, true)).toBe(0);
    expect(k('=', false, true, true)).toBeNull(); // Ctrl is not the Mac modifier
    expect(k('-', false, true, false)).toBe(-1);  // ... but is elsewhere
    expect(k('=', true, false, false)).toBeNull();
    expect(k('=', false, false, true)).toBeNull();
    expect(k('=', true, false, true, true)).toBeNull();
  });

  it('steps the text size, and ⌘0 puts it back', () => {
    function Keys() { useTextSizeShortcuts(); return null; }
    act(() => { root.render(<Keys />); });
    press('=');
    press('=');
    expect(getTextScale()).toBe(1.25);
    press('-');
    expect(getTextScale()).toBe(1.1);
    press('0');
    expect(getTextScale()).toBe(1);
    press('=', { metaKey: false }); // a plain '=' is typing
    expect(getTextScale()).toBe(1);
  });

  it('leaves the keys to a surface that owns them (the browser pane, while it has focus)', () => {
    let browserFocused = true;
    function Keys() { useTextSizeShortcuts(() => browserFocused); return null; }
    act(() => { root.render(<Keys />); });
    press('=');
    expect(getTextScale()).toBe(1);
    browserFocused = false;
    press('=');
    expect(getTextScale()).toBe(1.1);
  });
});

describe('the browser pane takes ⌘± only while focus is in it (M2)', () => {
  it("guards Browser's page-zoom keys on focus inside its pane, and App yields on the same marker", () => {
    const src = readFileSync(join(process.cwd(), 'src/components/browser/Browser.tsx'), 'utf8');
    for (const key of ["case '+':", "case '-':", "case '0':"]) {
      const at = src.indexOf(key);
      expect(at, key).toBeGreaterThan(-1);
      expect(src.slice(at, at + 200), key).toMatch(/if \(!rootRef\.current\?\.contains\(document\.activeElement\)\) break;/);
    }
    expect(src).toMatch(/ref=\{rootRef\} data-browser-pane/);
    const app = readFileSync(join(process.cwd(), 'src/App.tsx'), 'utf8');
    expect(app).toMatch(/useTextSizeShortcuts\(\(\) => Boolean\(\(document\.activeElement[^)]*\)\?\.closest\?\.\('\[data-browser-pane\]'\)\)\)/);
  });
});

describe('nothing in src keeps a size frozen at 100% (M2)', () => {
  const SRC = join(process.cwd(), 'src');
  function files(dir: string, out: string[] = []): string[] {
    for (const entry of readdirSync(dir)) {
      if (entry === 'node_modules' || entry === '__snapshots__') continue;
      const p = join(dir, entry);
      if (statSync(p).isDirectory()) files(p, out);
      else if (/\.tsx?$/.test(entry) && !/\.(test|spec)\.tsx?$/.test(entry)) out.push(p);
    }
    return out;
  }
  /** Top-level consts whose initializer reads a size token OUTSIDE any
   *  function body, arrow body or getter — i.e. once, at module load. */
  function frozenAtLoad(source: string): string[] {
    const code = source
      .replace(/\/\*[\s\S]*?\*\//g, m => m.replace(/[^\n]/g, ' '))
      .replace(/(^|[^:])\/\/[^\n]*/g, (m, lead: string) => lead + ' '.repeat(m.length - lead.length))
      .replace(/(['"`])(?:\\.|(?!\1)[^\\\n])*\1/g, m => m[0] + ' '.repeat(m.length - 2) + m[0]);
    const out: string[] = [];
    for (const m of code.matchAll(/^(?:export\s+)?const\s+(\w+)[^=\n]*=/gm)) {
      // Walk the initializer with a scope stack; a bracket opened as a
      // function/arrow/getter body (or inside one) is deferred.
      const stack: boolean[] = [false];
      let arrowExpr = false; // an arrow with an expression body at this level
      let frozen = false;
      let i = m.index! + m[0].length;
      for (; i < code.length; i++) {
        const ch = code[i];
        const before = code.slice(Math.max(0, i - 80), i).replace(/\s+$/, '');
        if (ch === '{' || ch === '(' || ch === '[') {
          const fnBody = /=>$/.test(before) || (ch === '{' && /\)(?:\s*:\s*[\w<>[\]|., ]+)?$/.test(before)) || (ch === '{' && /\bget\s+\w+\s*\(\s*\)$/.test(before));
          stack.push(stack[stack.length - 1] || fnBody || arrowExpr);
          continue;
        }
        if (ch === '}' || ch === ')' || ch === ']') {
          stack.pop();
          if (stack.length === 0) break;
          continue;
        }
        if (ch === '=' && code[i + 1] === '>') { arrowExpr = true; i++; continue; }
        if ((ch === ',' || ch === ';') && stack.length === 1) arrowExpr = false;
        if (ch === ';' && stack.length === 1) break;
        if (ch === '\n' && stack.length === 1 && !/^\s*[.?:+\-*/|&]/.test(code.slice(i + 1))) break;
        // A scaled size token starting HERE (metrics.hit / toolbarButton do
        // not scale, so reading them once is fine).
        if (!stack[stack.length - 1] && !arrowExpr && /^(?:textSize|type|control|metrics)\.(?!hit\b|toolbarButton\b)\w/.test(code.slice(i, i + 24))
          && !/[\w.$]$/.test(code.slice(0, i))) frozen = true;
      }
      if (frozen) out.push(m[1]);
    }
    return out;
  }

  it('finds none', () => {
    const bad: string[] = [];
    for (const f of files(SRC)) {
      const r = relative(SRC, f).split(sep).join('/');
      if (r === 'styles/tokens.ts') continue;
      for (const name of frozenAtLoad(readFileSync(f, 'utf8'))) bad.push(`${r}: ${name}`);
    }
    expect(bad, 'read the size at render (a function, a getter) so it follows the text-size setting').toEqual([]);
  });

  it('the detector sees a frozen copy, and not a getter or a function', () => {
    expect(frozenAtLoad([
      'const H = control.regular.height;',
      'const f = () => control.regular.height;',
      'const g = { get h() { return control.small.height; } };',
      'const S = {\n  a: 1,\n  fontSize: textSize.micro,\n};',
      'export const B = forwardRef<HTMLDivElement, P>(function B(p, ref) { return <div style={{ fontSize: textSize.micro }} />; });',
      'const tab = (colors: C, on: boolean): CSSProperties => ({ fontSize: textSize.caption });',
      "const store = create((set) => ({ size: () => control.small.height }));",
      'const W = Math.max(10, control.small.height);',
    ].join('\n'))).toEqual(['H', 'S', 'W']);
  });
});
