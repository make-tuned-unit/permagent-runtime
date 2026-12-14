/**
 * @vitest-environment jsdom
 *
 * Card — the one content-card shell (step B3).
 */
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

import { Card, StatRow, cardSurface } from './Card';
import { getThemedColors, shape, space } from '../../styles/tokens';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let container: HTMLDivElement;
let root: Root;
beforeEach(() => { container = document.createElement('div'); document.body.appendChild(container); root = createRoot(container); });
afterEach(() => { act(() => root.unmount()); container.remove(); });
const q = (sel: string) => container.querySelector<HTMLElement>(sel)!;
const colors = getThemedColors();

it('is an opaque, flat content surface from the tokens', () => {
  const s = cardSurface(colors);
  expect(s.borderRadius).toBe(shape.card);
  expect(s.background).toBe(colors.surface);
  // Content is flat (D13): the contact shadow, never a floating elevation.
  expect(String(s.boxShadow)).toContain(colors.cardShadow);
  expect(String(s.boxShadow)).not.toContain(colors.elevationRaised);
});

it('renders a static card with no control semantics', () => {
  act(() => { root.render(<Card data-testid="c">x</Card>); });
  const c = q('[data-testid="c"]');
  expect(c.getAttribute('role')).toBeNull();
  expect(c.getAttribute('tabindex')).toBeNull();
  expect(c.style.padding).toBe(`${space.xxl}px`);
  expect(c.style.backdropFilter).toBeFalsy();
});

it('becomes a keyboard control with hover/press/focus when it has an action', () => {
  const onClick = vi.fn();
  act(() => { root.render(<Card data-testid="c" onClick={onClick} selected={false}>Open</Card>); });
  const c = q('[data-testid="c"]');
  expect(c.getAttribute('role')).toBe('button');
  expect(c.tabIndex).toBe(0);
  expect(c.className).toContain('pa-pressable');
  expect(c.getAttribute('aria-pressed')).toBe('false');
  act(() => { c.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })); });
  expect(onClick).toHaveBeenCalledTimes(1);
});

it('draws selected and disabled', () => {
  act(() => { root.render(<Card data-testid="c" onClick={() => {}} selected>Pick</Card>); });
  expect(q('[data-testid="c"]').getAttribute('aria-pressed')).toBe('true');
  expect(q('[data-testid="c"]').style.borderColor).not.toBe('');
  const onClick = vi.fn();
  act(() => { root.render(<Card data-testid="d" onClick={onClick} disabled>Nope</Card>); });
  const d = q('[data-testid="d"]');
  expect(d.getAttribute('aria-disabled')).toBe('true');
  expect(d.tabIndex).toBe(-1);
  act(() => { d.click(); });
  expect(onClick).not.toHaveBeenCalled();
});

it('keeps StatRow concentric with its card, floored at 4 (spec §2.3)', () => {
  act(() => { root.render(<Card><StatRow left="a" right="b" /></Card>); });
  const row = container.querySelector<HTMLElement>('[style*="border-radius"] [style*="border-radius"]')!;
  // 12 − 16 would square it; the spec floors nested corners at 4.
  expect(row.style.borderRadius).toBe('4px');
});
