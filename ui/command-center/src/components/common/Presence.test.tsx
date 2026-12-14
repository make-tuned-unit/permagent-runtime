/**
 * @vitest-environment jsdom
 *
 * Presence - enter class on arrival, exit class for duration.exit, then gone;
 * origin from the trigger; immediate under Reduce Motion.
 */
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';
import { createRef } from 'react';

import { Presence } from './Presence';
import { duration, setReduceMotion } from '../../styles/tokens';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let container: HTMLDivElement;
let root: Root;
beforeEach(() => { vi.useFakeTimers(); setReduceMotion(false); container = document.createElement('div'); document.body.appendChild(container); root = createRoot(container); });
afterEach(() => { act(() => root.unmount()); container.remove(); vi.useRealTimers(); setReduceMotion(false); });
const panel = () => container.querySelector<HTMLElement>('#p');

it('enters with pa-enter, leaves with pa-exit for the exit duration, then unmounts', () => {
  act(() => root.render(<Presence show={false}><div id="p" className="x" /></Presence>));
  expect(panel()).toBeNull();
  act(() => root.render(<Presence show><div id="p" className="x" /></Presence>));
  expect(panel()!.className).toBe('x pa-enter');
  act(() => root.render(<Presence show={false}><div id="p" className="x" /></Presence>));
  expect(panel()!.className).toBe('x pa-exit');
  expect(panel()!.getAttribute('aria-hidden')).toBe('true');
  act(() => { vi.advanceTimersByTime(duration.exit); });
  expect(panel()).toBeNull();
});

it('re-showing during the exit cancels it', () => {
  act(() => root.render(<Presence show><div id="p" /></Presence>));
  act(() => root.render(<Presence show={false}><div id="p" /></Presence>));
  act(() => root.render(<Presence show><div id="p" /></Presence>));
  act(() => { vi.advanceTimersByTime(duration.exit * 2); });
  expect(panel()!.className).toBe('pa-enter');
});

it('unmounts at once under Reduce Motion', () => {
  setReduceMotion(true);
  act(() => root.render(<Presence show><div id="p" /></Presence>));
  act(() => root.render(<Presence show={false}><div id="p" /></Presence>));
  expect(panel()).toBeNull();
});

it('sets --pa-origin from the anchor', () => {
  const anchor = document.createElement('button');
  anchor.getBoundingClientRect = () => ({ left: 10, top: 10, width: 20, height: 20, right: 30, bottom: 30, x: 10, y: 10, toJSON() {} } as DOMRect);
  const ref = createRef<HTMLElement>(); (ref as { current: HTMLElement | null }).current = anchor;
  const proto = HTMLElement.prototype.getBoundingClientRect;
  HTMLElement.prototype.getBoundingClientRect = () => ({ left: 0, top: 30, width: 200, height: 100, right: 200, bottom: 130, x: 0, y: 30, toJSON() {} } as DOMRect);
  try {
    act(() => root.render(<Presence show anchorRef={ref}><div id="p" /></Presence>));
    expect(panel()!.style.getPropertyValue('--pa-origin')).toBe('20px 0px');
  } finally { HTMLElement.prototype.getBoundingClientRect = proto; }
});
