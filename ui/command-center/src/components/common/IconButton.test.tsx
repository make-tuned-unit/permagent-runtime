/**
 * @vitest-environment jsdom
 *
 * Button sizes and IconButton (Liquid Glass phase 2, step B1).
 */
import { afterEach, beforeEach, expect, it } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';
import { FiX } from 'react-icons/fi';

import { Button } from './Button';
import { IconButton, ICON_BUTTON } from './IconButton';
import { control, getThemedColors, shape } from '../../styles/tokens';

const colors = getThemedColors();
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;
beforeEach(() => {
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(() => { act(() => root.unmount()); container.remove(); });
const btn = () => container.querySelector('button') as HTMLButtonElement;

// C3: regular (24px, 13px label) is the default; the pre-C3 unsized box is
// only reachable as the explicit size="legacy" migration marker.
it('is regular when no size is given', () => {
  act(() => { root.render(<Button colors={colors}>Go</Button>); });
  expect(btn().style.height).toBe(`${control.regular.height}px`);
  expect(btn().style.fontSize).toBe('13px');
  expect(btn().dataset.size).toBe('regular');
});

it('keeps the legacy box for size="legacy"', () => {
  act(() => { root.render(<Button colors={colors} size="legacy">Go</Button>); });
  expect(btn().style.height).toBe('');
  expect(btn().style.fontSize).toBe('');
  expect(btn().style.getPropertyValue('--pa-btn-pad')).toBe('6px 10px');
  expect(btn().dataset.size).toBe('legacy');
});

it('has no label size for mini (glyph-only)', () => {
  act(() => { root.render(<Button colors={colors} size="mini" aria-label="x" />); });
  expect(btn().style.height).toBe('16px');
  expect(btn().style.fontSize).toBe('');
  expect(control.mini.fontSize).toBeNull();
});

it.each(['small', 'regular', 'large', 'extraLarge'] as const)('takes its %s geometry from the control tokens', size => {
  act(() => { root.render(<Button colors={colors} size={size}>Go</Button>); });
  const c = control[size];
  expect(btn().style.height).toBe(`${c.height}px`);
  expect(btn().style.fontSize).toBe(`${c.fontSize}px`);
  expect(btn().style.getPropertyValue('--pa-btn-pad')).toBe(`0 ${c.padX}px`);
  expect(btn().style.getPropertyValue('--pa-btn-radius')).toBe(`${c.radius}px`);
  expect(btn().dataset.size).toBe(size);
});

it('makes large and extraLarge capsules and keeps mini/small/regular rounded rectangles (spec §2.3)', () => {
  expect(control.mini.radius).toBe(shape.controlSmall);
  expect(control.small.radius).toBe(shape.controlSmall);
  expect(control.regular.radius).toBe(shape.control);
  expect(control.large.radius).toBe(shape.capsule);
  expect(control.extraLarge.radius).toBe(shape.capsule);
});

it('lets a caller style still win over the size', () => {
  act(() => { root.render(<Button colors={colors} size="regular" style={{ height: 30 }}>Go</Button>); });
  expect(btn().style.height).toBe('30px');
});

it('gives the selected-filter (ghostOn) label the accent TEXT colour', () => {
  act(() => { root.render(<Button colors={colors} variant="ghostOn">On</Button>); });
  expect(btn().style.getPropertyValue('--pa-btn-fg')).toBe(colors.accentText);
  expect(btn().style.getPropertyValue('--pa-btn-border')).toBe(colors.cyan);
});

it('requires a label and puts it on the button as its accessible name', () => {
  act(() => { root.render(<IconButton colors={colors} label="Close"><FiX /></IconButton>); });
  expect(btn().getAttribute('aria-label')).toBe('Close');
  expect(btn().className).toContain('pa-btn');
  expect(btn().getAttribute('aria-pressed')).toBeNull();
});

it.each(['mini', 'small', 'regular', 'large', 'toolbar'] as const)('draws a %s box from the tokens', size => {
  act(() => { root.render(<IconButton colors={colors} label="x" size={size}><FiX /></IconButton>); });
  const box = ICON_BUTTON[size];
  // It IS that control size, so the <24px hit-area rule (data-size) applies.
  expect(btn().dataset.size).toBe(box.control);
  expect(btn().style.width).toBe(`${box.width}px`);
  expect(btn().style.height).toBe(`${box.height}px`);
  expect(btn().style.getPropertyValue('--pa-btn-radius')).toBe(`${box.radius}px`);
  expect(btn().style.getPropertyValue('--pa-btn-pad')).toBe('0');
});

it('defaults to the 28px hit target and a 32x28 toolbar button', () => {
  expect(ICON_BUTTON.large).toMatchObject({ width: 28, height: 28 });
  expect(ICON_BUTTON.toolbar).toMatchObject({ width: 32, height: 28 });
});

it('reports and draws the selected state', () => {
  act(() => { root.render(<IconButton colors={colors} label="Pin" selected><FiX /></IconButton>); });
  expect(btn().getAttribute('aria-pressed')).toBe('true');
  expect(btn().style.getPropertyValue('--pa-btn-fg')).toBe(colors.accentText);
  expect(btn().style.getPropertyValue('--pa-btn-bg')).toBe(colors.cyanSoft);
});

it('rests muted and comes up to full ink on hover, over the fill ladder', () => {
  act(() => { root.render(<IconButton colors={colors} label="x"><FiX /></IconButton>); });
  expect(btn().style.getPropertyValue('--pa-btn-fg')).toBe(colors.textMuted);
  expect(btn().style.getPropertyValue('--pa-btn-fg-hover')).toBe(colors.text);
  expect(btn().style.getPropertyValue('--pa-btn-bg-hover')).toBe(colors.fillHover);
  expect(btn().style.outline).toBe('');
});

it('is disabled like any button', () => {
  act(() => { root.render(<IconButton colors={colors} label="x" disabled><FiX /></IconButton>); });
  expect(btn().disabled).toBe(true);
});
