/**
 * @vitest-environment jsdom
 *
 * Control labels follow control size (C3; validation report T3/T8).
 *
 * AppKit, measured on 26.2: mini 16px / 9pt label, small 20 / 11, regular 24
 * / 13, large 28 / 13, extraLarge 36 / 13. So:
 *
 *   - every primitive's DEFAULT size is regular, and its label is 13px;
 *   - small labels are 11px; no labelled control anywhere is under 11px;
 *   - mini carries no label at all (its 9pt is under the 10px floor);
 *   - a control whose box is under 24px has a hit area that reaches 24
 *     (WCAG 2.5.8), drawn by index.css without changing the box.
 *
 * The source half scans every non-test .tsx for a Button / button / summary /
 * Chip whose own style sets a label size under 11px (a number, or a 10pt
 * token), and for a size="mini" Button with text in it.
 */
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join, relative, sep } from 'node:path';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

import { control, DEFAULT_CONTROL_SIZE, getThemedColors, MIN_TARGET, textSize, type ControlSize } from './tokens';
import { Button, needsHitArea } from '../components/common/Button';
import { Segmented, SEGMENT_INSET } from '../components/common/SegmentedControl';
import { fieldVars } from '../components/common/Field';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
// jsdom's import.meta.url is not a file: URL; vitest runs from the package root.
const SRC = join(process.cwd(), 'src');
const LABEL_FLOOR = 11;
const DEFAULT_LABEL = 13;

let container: HTMLDivElement;
let root: Root;
beforeEach(() => { container = document.createElement('div'); document.body.appendChild(container); root = createRoot(container); });
afterEach(() => { act(() => root.unmount()); container.remove(); });

describe('the control scale (T8)', () => {
  it('is AppKit\'s: heights 16/20/24/28/36, labels none/11/13/13/13', () => {
    const scale = Object.fromEntries(Object.entries(control).map(([k, c]) => [k, [c.height, c.fontSize]]));
    expect(scale).toEqual({ mini: [16, null], small: [20, 11], regular: [24, 13], large: [28, 13], extraLarge: [36, 13] });
  });

  it('defaults to regular, whose label is 13px', () => {
    expect(DEFAULT_CONTROL_SIZE).toBe('regular');
    expect(control[DEFAULT_CONTROL_SIZE].fontSize).toBe(DEFAULT_LABEL);
  });

  it('labels no size under 11px', () => {
    for (const [size, c] of Object.entries(control)) {
      if (c.fontSize !== null) expect(c.fontSize, size).toBeGreaterThanOrEqual(LABEL_FLOOR);
    }
  });
});

describe('the primitives\' default size has a 13px label', () => {
  const colors = getThemedColors();

  it('Button', () => {
    act(() => { root.render(<Button colors={colors}>Go</Button>); });
    const b = container.querySelector('button')!;
    expect(b.dataset.size).toBe('regular');
    expect(b.style.fontSize).toBe(`${DEFAULT_LABEL}px`);
  });

  it('Segmented', () => {
    act(() => { root.render(<Segmented label="View" value="a" onChange={() => {}} items={[{ key: 'a', label: 'A' }, { key: 'b', label: 'B' }]} />); });
    for (const b of Array.from(container.querySelectorAll('button'))) expect(b.style.fontSize).toBe(`${DEFAULT_LABEL}px`);
  });

  it('Field', () => {
    expect((fieldVars(colors) as Record<string, string>)['--pa-field-font']).toBe(`${DEFAULT_LABEL}px`);
    expect((fieldVars(colors, 'small') as Record<string, string>)['--pa-field-font']).toBe(`${textSize.micro}px`);
  });
});

describe('pointer targets under 24px (WCAG 2.5.8)', () => {
  const css = readFileSync(join(SRC, 'index.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
  /** The hit-area extension a selector gets, in px (the var's fallback, or its override). */
  function extend(selector: string): number {
    const rule = new RegExp(`${selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}\\s*\\{[^}]*--pa-hit-extend:\\s*(\\d+)px`).exec(css);
    if (rule) return Number(rule[1]);
    const fallback = /inset:\s*calc\(-1 \* var\(--pa-hit-extend,\s*(\d+)px\)\)/.exec(css);
    return fallback ? Number(fallback[1]) : 0;
  }
  const UNDER: [selector: string, box: number][] = [
    ["\\.pa-btn\\[data-size='mini'\\]", control.mini.height],
    ["\\.pa-btn\\[data-size='small'\\]", control.small.height],
    // a legacy text-link button (Button marks it data-hit=extend): at most a
    // 14px line + 2 x 3px pad + 1px border top and bottom
    ["\\.pa-btn\\[data-hit='extend'\\]", 22],
  ];

  it.each(UNDER)('%s reaches 24px', (selector, box) => {
    expect(css).toMatch(new RegExp(`${selector}::after`));
    // position: relative inside :where() — specificity 0, so a class or an
    // inline position still wins.
    expect(css).toMatch(new RegExp(`:where\\([^)]*${selector}[^)]*\\)\\s*\\{\\s*position:\\s*relative`));
    const unescaped = selector.replace(/\\/g, '');
    expect(box + 2 * extend(unescaped), unescaped).toBeGreaterThanOrEqual(MIN_TARGET);
  });

  it('covers every size under 24px', () => {
    const under = (Object.keys(control) as ControlSize[]).filter(s => control[s].height < MIN_TARGET).sort();
    expect(under).toEqual(['mini', 'small']);
  });
});

describe('which legacy buttons get the extended hit area', () => {
  it('only a legacy box with (almost) no vertical padding and no 24px height', () => {
    expect(needsHitArea('legacy', { '--pa-btn-pad': '0' })).toBe(true);
    expect(needsHitArea('legacy', { '--pa-btn-pad': '2px 5px' })).toBe(true);
    expect(needsHitArea('legacy', { '--pa-btn-pad': '6px 10px' })).toBe(false);
    expect(needsHitArea('legacy', {})).toBe(false); // the .pa-btn default, 6px 10px
    expect(needsHitArea('legacy', { '--pa-btn-pad': '0', height: 32 })).toBe(false);
    expect(needsHitArea('regular', { '--pa-btn-pad': '0' })).toBe(false); // sized: data-size rules
  });

  it('marks a rendered inline text link, and not a full-size legacy button', () => {
    const colors = getThemedColors();
    act(() => { root.render(<><Button colors={colors} size="legacy" variant="bare" style={{ '--pa-btn-pad': '0' } as React.CSSProperties}>Retry</Button><Button colors={colors} size="legacy">Go</Button></>); });
    const [link, full] = Array.from(container.querySelectorAll('button'));
    expect(link.dataset.hit).toBe('extend');
    expect(full.dataset.hit).toBeUndefined();
  });
});

describe('hit areas that must not overlap or overflow (M6)', () => {
  const css = readFileSync(join(SRC, 'index.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
  const colors = getThemedColors();

  it('lets a control opt out of the extension (hitArea="none")', () => {
    act(() => { root.render(<Button colors={colors} size="small" hitArea="none" aria-label="Remove">×</Button>); });
    expect(container.querySelector('button')!.dataset.hit).toBe('none');
    expect(css).toMatch(/\.pa-btn\[data-hit='none'\]::after\s*\{\s*content:\s*none/);
  });

  it('never extends the bookmark Remove control (a click in the gap must not remove) or anything in the chip scroller', () => {
    const bar = readFileSync(join(SRC, 'components/browser/BookmarksBar.tsx'), 'utf8');
    const remove = bar.slice(bar.lastIndexOf('<Button', bar.indexOf('aria-label={`Remove bookmark')), bar.indexOf('aria-label={`Remove bookmark'));
    expect(remove).toMatch(/hitArea="none"/);
    const open = bar.slice(bar.lastIndexOf('<Button', bar.indexOf('aria-label={`Open bookmark')), bar.indexOf('aria-label={`Open bookmark'));
    expect(open).toMatch(/hitArea="none"/);
  });

  it('extends each segment to the strip edges (vertical only), so segments are 24px+ targets, small included', () => {
    expect(css).toMatch(/\.pa-seg::after\s*\{[^}]*left:\s*0;\s*right:\s*0;\s*top:\s*calc\(-1 \* var\(--pa-seg-reach, 3px\)\);\s*bottom:\s*calc\(-1 \* var\(--pa-seg-reach, 3px\)\)/);
    for (const size of ['regular', 'small'] as const) {
      act(() => { root.render(<Segmented size={size} label="View" value="a" onChange={() => {}} items={[{ key: 'a', label: 'A' }, { key: 'b', label: 'B' }]} />); });
      const seg = container.querySelector('button.pa-seg') as HTMLButtonElement;
      const h = parseFloat(seg.style.height);
      expect(h, size).toBeGreaterThanOrEqual(20);
      expect(h + 6, size).toBeGreaterThanOrEqual(MIN_TARGET);
      // A5: the reach is set from the strip's inset and ends inside the strip:
      // from the segment's padding edge, the strip's outer edge is inset + 2 borders away.
      const strip = container.querySelector('[data-segmented]') as HTMLElement;
      const reach = parseFloat(strip.style.getPropertyValue('--pa-seg-reach'));
      expect(reach, size).toBe(SEGMENT_INSET + 1);
      expect(reach, size).toBeLessThan(SEGMENT_INSET + 2);
    }
  });
});

describe('no labelled control under 11px, and no labelled mini (source)', () => {
  function files(dir: string, out: string[] = []): string[] {
    for (const entry of readdirSync(dir)) {
      if (entry === 'node_modules' || entry === '__snapshots__') continue;
      const p = join(dir, entry);
      if (statSync(p).isDirectory()) files(p, out);
      else if (/\.tsx$/.test(entry) && !/\.(test|spec)\.tsx$/.test(entry)) out.push(p);
    }
    return out;
  }
  const blank = (s: string) => s
    .replace(/\/\*[\s\S]*?\*\//g, m => m.replace(/[^\n]/g, ' '))
    .replace(/(^|[\s;{}(,])\/\/[^\n]*/g, (m, lead: string) => lead + ' '.repeat(m.length - lead.length));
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
  /** Problems with one control's opening tag (and, for mini, its children). */
  function labelProblems(tag: string, children: string): string[] {
    const out: string[] = [];
    const literal = /\bfontSize:\s*'?(\d+(?:\.\d+)?)(?:px)?'?/.exec(tag);
    if (literal && Number(literal[1]) < LABEL_FLOOR) out.push(`label ${literal[1]}px`);
    if (/\bfontSize:\s*textSize\.(?:footnote|caption1|caption2)\b/.test(tag)) out.push('label on a 10pt metadata role');
    if (/\bsize="mini"/.test(tag) && children.replace(/<[^>]*\/?>|\{[^}]*\}/g, '').trim()) out.push('text in a mini control');
    return out;
  }

  it('finds none', () => {
    const bad: string[] = [];
    let controls = 0;
    for (const file of files(SRC)) {
      const rel = relative(SRC, file).split(sep).join('/');
      const s = blank(readFileSync(file, 'utf8'));
      for (const m of s.matchAll(/<(Button|button|summary|Chip)\b/g)) {
        controls++;
        const end = tagEnd(s, m.index!);
        const tag = s.slice(m.index!, end + 1);
        const close = s.indexOf(`</${m[1]}>`, end);
        const children = tag.endsWith('/>') || close < 0 ? '' : s.slice(end + 1, close);
        for (const why of labelProblems(tag, children)) bad.push(`${rel}:${s.slice(0, m.index!).split('\n').length}  ${why}`);
      }
    }
    expect(controls, 'the scan saw the app\'s controls').toBeGreaterThan(500);
    expect(bad, 'a control label is 11px at the smallest (small), 13px by default; mini has no label').toEqual([]);
  });

  it('rejects what it should', () => {
    expect(labelProblems('<Button style={{ fontSize: 10.5 }}>', 'Due')).toEqual(['label 10.5px']);
    expect(labelProblems('<button style={{ fontSize: textSize.caption1, color: c }}>', 'x')).toEqual(['label on a 10pt metadata role']);
    expect(labelProblems('<Button size="mini" aria-label="x">', 'Go')).toEqual(['text in a mini control']);
    expect(labelProblems('<Button size="mini" aria-label="Close">', '<FiX size={12} />')).toEqual([]);
    expect(labelProblems('<Button size="small" style={{ fontSize: textSize.micro }}>', 'Go')).toEqual([]);
  });
});
