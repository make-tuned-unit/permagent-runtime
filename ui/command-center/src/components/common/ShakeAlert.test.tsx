/**
 * @vitest-environment jsdom
 *
 * ShakeAlert - shakes when the failure appears or changes, never otherwise;
 * polite live region; dropped under Reduce Motion.
 */
import { afterEach, beforeEach, expect, it } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

import { ShakeAlert } from './ShakeAlert';
import { setReduceMotion } from '../../styles/tokens';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let container: HTMLDivElement;
let root: Root;
beforeEach(() => { setReduceMotion(false); container = document.createElement('div'); document.body.appendChild(container); root = createRoot(container); });
afterEach(() => { act(() => root.unmount()); container.remove(); setReduceMotion(false); });
const el = () => container.querySelector<HTMLElement>('[role="alert"]')!;

it('shakes once when the failure appears, announced politely, and not on re-render', () => {
  act(() => root.render(<ShakeAlert signal={null}>{null}</ShakeAlert>));
  expect(el().classList.contains('pa-shake')).toBe(false);
  act(() => root.render(<ShakeAlert signal="Nope">Nope</ShakeAlert>));
  expect(el().classList.contains('pa-shake')).toBe(true);
  expect(el().getAttribute('aria-live')).toBe('polite');   // the default
  act(() => { el().dispatchEvent(new Event('animationend')); });
  act(() => root.render(<ShakeAlert signal="Nope">Nope</ShakeAlert>));
  expect(el().classList.contains('pa-shake')).toBe(false);
  act(() => root.render(<ShakeAlert signal="Nope again">Nope again</ShakeAlert>));
  expect(el().classList.contains('pa-shake')).toBe(true);
});

it('a span shakes as inline-block; Reduce Motion drops the shake but keeps the text', () => {
  setReduceMotion(true);
  act(() => root.render(<ShakeAlert as="span" signal="x">x</ShakeAlert>));
  expect(el().style.display).toBe('inline-block');
  expect(el().classList.contains('pa-shake')).toBe(false);
  expect(el().textContent).toBe('x');
});

it('live="assertive" is announced assertively; shake={false} (a load failure) never shakes', () => {
  act(() => root.render(<ShakeAlert live="assertive" shake={false} signal="Could not load">Could not load</ShakeAlert>));
  expect(el().getAttribute('aria-live')).toBe('assertive');
  expect(el().getAttribute('role')).toBe('alert');
  expect(el().classList.contains('pa-shake')).toBe(false);
});
