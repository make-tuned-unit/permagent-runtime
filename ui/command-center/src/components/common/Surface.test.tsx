/**
 * @vitest-environment jsdom
 *
 * Surface — the opaque content-layer box (step B2).
 */
import { afterEach, beforeEach, expect, it } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

import { Surface } from './Surface';
import { useConcentricRadius } from './Glass';
import { getThemedColors, shape, space } from '../../styles/tokens';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let container: HTMLDivElement;
let root: Root;
beforeEach(() => { container = document.createElement('div'); document.body.appendChild(container); root = createRoot(container); });
afterEach(() => { act(() => root.unmount()); container.remove(); });
const q = (sel: string) => container.querySelector<HTMLElement>(sel)!;

it('draws a card from the tokens, opaque and flat', () => {
  act(() => { root.render(<Surface data-testid="c">x</Surface>); });
  const c = q('[data-testid="c"]');
  const colors = getThemedColors();
  expect(c.style.borderRadius).toBe(`${shape.card}px`);
  expect(c.style.padding).toBe(`${space.xl}px`);
  expect(c.style.backdropFilter).toBeFalsy();
  expect(c.style.boxShadow).toBe(colors.cardShadow);
  expect(c.dataset.surface).toBe('card');
});

it('makes an inset concentric with its card, floored at 4 (spec §2.3)', () => {
  act(() => {
    root.render(
      <Surface padding={8}><Surface level="inset" data-testid="i">x</Surface></Surface>,
    );
  });
  expect(q('[data-testid="i"]').style.borderRadius).toBe(`${shape.card - 8}px`);
  act(() => {
    root.render(
      <Surface padding={16}><Surface level="well" data-testid="w">x</Surface></Surface>,
    );
  });
  expect(q('[data-testid="w"]').style.borderRadius).toBe('4px');
});

it('tells its own children their corner', () => {
  function Child() { return <span id="k" data-r={useConcentricRadius()} />; }
  act(() => { root.render(<Surface radius={16} padding={4}><Child /></Surface>); });
  expect(q('#k').dataset.r).toBe('12');
});
