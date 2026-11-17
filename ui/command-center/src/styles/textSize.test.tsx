/**
 * @vitest-environment jsdom
 *
 * Text size up to 200% (C7; validation report T5, HIG Accessibility "enlarge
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
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

import {
  clampTextScale, control, getTextScale, getThemedColors, metrics, setTextScale, stepTextScale,
  TEXT_SCALES, textSize, type,
} from './tokens';
import { useTheme } from './useTheme';
import { Button } from '../components/common/Button';
import { fieldVars } from '../components/common/Field';
import { textSizeKey, useTextSizeShortcuts } from '../hooks/useTextSizeShortcuts';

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

  it('reaches the tokens, the CSS variables and the boxes that hold text at 200%, and persists', () => {
    setTextScale(2);
    expect(getTextScale()).toBe(2);
    expect(localStorage.getItem('permagent-text-scale')).toBe('2');
    // JS tokens
    expect(textSize.body).toBe(26);
    expect(type.body).toMatchObject({ fontSize: 26, lineHeight: '32px' });
    expect({ ...type.micro }).toEqual({ fontSize: 22, lineHeight: '28px', fontWeight: 500 });
    // boxes grow with their text
    expect(control.regular.height).toBe(48);
    expect(control.regular.fontSize).toBe(26);
    expect(metrics.field.regular).toBe(48);
    expect(metrics.row.sidebar).toBe(64);
    // the CSS bridge (Tailwind's text-pa-*, the stylesheets, the .pa-btn default)
    expect(rootVar('--pa-type-scale')).toBe('2');
    expect(rootVar('--pa-text-body')).toBe('26px');
    expect(rootVar('--pa-leading-body')).toBe('32px');
    expect(rootVar('--pa-text-micro')).toBe('22px');
    expect(rootVar('--pa-control-regular-height')).toBe('48px');
    // and back
    setTextScale(1);
    expect(rootVar('--pa-text-body')).toBe('13px');
    expect(control.regular.height).toBe(24);
  });

  it('stays between 100% and 200%', () => {
    expect(clampTextScale(3)).toBe(2);
    expect(clampTextScale(0.5)).toBe(1);
    expect(clampTextScale(Number.NaN)).toBe(1);
    expect(TEXT_SCALES[0]).toBe(1);
    expect(TEXT_SCALES[TEXT_SCALES.length - 1]).toBe(2);
  });

  it('steps along the scale and stops at the ends', () => {
    const up = [1, 2, 3, 4, 5, 6].map(() => stepTextScale(1));
    expect(up).toEqual([1.1, 1.25, 1.5, 1.75, 2, 2]);
    expect(stepTextScale(-1)).toBe(1.75);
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

  it('re-renders and grows a regular Button with its label: 24/13 -> 48/26', () => {
    act(() => { root.render(<Probe />); });
    const b = () => container.querySelector('button')!;
    expect([b().style.height, b().style.fontSize]).toEqual(['24px', '13px']);
    act(() => { setTextScale(2); });
    expect([b().style.height, b().style.fontSize]).toEqual(['48px', '26px']);
  });

  it('grows a field with its text', () => {
    setTextScale(2);
    const v = fieldVars(getThemedColors()) as Record<string, string>;
    expect([v['--pa-field-h'], v['--pa-field-font']]).toEqual(['48px', '26px']);
  });
});

describe('⌘+ / ⌘− / ⌘0', () => {
  const press = (key: string, init: KeyboardEventInit = { metaKey: true }) => act(() => {
    window.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...init }));
  });

  it('reads the keys, with Ctrl standing in for ⌘', () => {
    expect(textSizeKey({ key: '=', metaKey: true, ctrlKey: false, altKey: false })).toBe(1);
    expect(textSizeKey({ key: '+', metaKey: true, ctrlKey: false, altKey: false })).toBe(1);
    expect(textSizeKey({ key: '-', metaKey: false, ctrlKey: true, altKey: false })).toBe(-1);
    expect(textSizeKey({ key: '0', metaKey: true, ctrlKey: false, altKey: false })).toBe(0);
    expect(textSizeKey({ key: '=', metaKey: false, ctrlKey: false, altKey: false })).toBeNull();
    expect(textSizeKey({ key: '=', metaKey: true, ctrlKey: false, altKey: true })).toBeNull();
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

  it('leaves the keys to a surface that owns them (the browser pane zooms its page)', () => {
    let browserVisible = true;
    function Keys() { useTextSizeShortcuts(() => browserVisible); return null; }
    act(() => { root.render(<Keys />); });
    press('=');
    expect(getTextScale()).toBe(1);
    browserVisible = false;
    press('=');
    expect(getTextScale()).toBe(1.1);
  });
});

describe('a browser left mounted in a hidden workspace does not take the keys', () => {
  it("guards Browser's page-zoom keys on the pane being on screen", () => {
    const src = readFileSync(join(process.cwd(), 'src/components/browser/Browser.tsx'), 'utf8');
    for (const key of ["case '+':", "case '-':", "case '0':"]) {
      const at = src.indexOf(key);
      expect(at, key).toBeGreaterThan(-1);
      expect(src.slice(at, at + 200), key).toMatch(/browserPaneRect === null\) break;/);
    }
  });
});

describe('the main shell reads sizes at render (no copy frozen at 100%)', () => {
  const SRC = join(process.cwd(), 'src');
  // chat, sidebar and the inbox / decision card, plus the primitives they use
  const SHELL = [
    'components/sidebar/Sidebar.tsx', 'components/chat/ChatInput.tsx', 'components/chat/ChatDock.tsx',
    'components/chat/MessageBubble.tsx', 'components/chat/MessageList.tsx', 'components/chat/Lightbox.tsx',
    'components/dashboard/decisions/DecisionInbox.tsx', 'components/dashboard/decisions/DecisionReview.tsx',
    'components/dashboard/decisions/DecisionItem.tsx', 'components/dashboard/decisions/DiscussionPane.tsx',
    'components/inbox/InboxPanel.tsx', 'components/common/Button.tsx', 'components/common/IconButton.tsx',
    'components/common/Field.tsx', 'components/common/SegmentedControl.tsx', 'components/common/ListRow.tsx',
  ];
  /** A top-level `const` whose initializer reads a size token directly (not
   *  inside a function body). */
  function frozenAtLoad(source: string): string[] {
    const out: string[] = [];
    const code = source.replace(/\/\*[\s\S]*?\*\//g, '').replace(/(^|[^:])\/\/[^\n]*/g, '$1');
    let depth = 0;
    for (const line of code.split('\n')) {
      if (depth === 0) {
        const m = /^(?:export\s+)?const\s+(\w+)[^=]*=\s*(.*)$/.exec(line);
        if (m && !/^\(|^function|^async|^\w+\s*=>|^\([^)]*\)\s*(?::[^=]+)?=>|^forwardRef|^memo|^React\./.test(m[2].trim())
          && /\b(?:textSize|type|control|metrics)\.\w+/.test(m[2])) out.push(m[1]);
      }
      for (const ch of line) { if (ch === '{' || ch === '(' || ch === '[') depth++; else if (ch === '}' || ch === ')' || ch === ']') depth--; }
    }
    return out;
  }

  it.each(SHELL)('%s', file => {
    expect(frozenAtLoad(readFileSync(join(SRC, file), 'utf8'))).toEqual([]);
  });

  it('the detector sees a frozen copy', () => {
    expect(frozenAtLoad('const H = control.regular.height;\nconst f = () => control.regular.height;')).toEqual(['H']);
  });
});
