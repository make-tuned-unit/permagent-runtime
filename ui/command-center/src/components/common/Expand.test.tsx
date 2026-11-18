/**
 * @vitest-environment jsdom
 *
 * Expand - the disclosure body (motion rule 5): mounted while open and for the
 * close, `inert` and hidden from assistive technology when not open, and
 * carrying no pixel height of its own.
 */
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

import { Expand } from './Expand';
import { duration, setReduceMotion } from '../../styles/tokens';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;
beforeEach(() => {
  vi.useFakeTimers();
  setReduceMotion(false);
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(() => { act(() => root.unmount()); container.remove(); vi.useRealTimers(); setReduceMotion(false); });

const body = () => container.querySelector<HTMLElement>('.pa-expand');
const flush = (ms = 40) => act(() => { vi.advanceTimersByTime(ms); });

it('renders nothing while closed, opens with data-open after a frame, and carries any copy', () => {
  act(() => root.render(<Expand open={false}><p>{'long copy '.repeat(200)}</p></Expand>));
  expect(body()).toBeNull();
  act(() => root.render(<Expand open><p>{'long copy '.repeat(200)}</p></Expand>));
  expect(body()).not.toBeNull();
  flush();
  expect(body()!.dataset.open).toBe('true');
  expect(body()!.hasAttribute('inert')).toBe(false);
  expect(body()!.style.height).toBe('');
  expect(body()!.querySelector('.pa-expand__inner')!.textContent).toContain('long copy');
});

it('stays mounted for the close, inert and aria-hidden, then unmounts', () => {
  act(() => root.render(<Expand open><p>x</p></Expand>));
  flush();
  act(() => root.render(<Expand open={false}><p>x</p></Expand>));
  expect(body()!.dataset.open).toBe('false');
  expect(body()!.getAttribute('aria-hidden')).toBe('true');
  expect(body()!.hasAttribute('inert')).toBe(true);
  flush(duration.snappy);
  expect(body()).toBeNull();
});

it('mounts and unmounts at once under Reduce Motion', () => {
  setReduceMotion(true);
  act(() => root.render(<Expand open><p>x</p></Expand>));
  expect(body()!.dataset.open).toBe('true');
  act(() => root.render(<Expand open={false}><p>x</p></Expand>));
  expect(body()).toBeNull();
});

it('stops clipping once open and settled (focus rings and dropdowns stay visible), and clips again while closing', () => {
  act(() => root.render(<Expand open={false}><p>x</p></Expand>));
  act(() => root.render(<Expand open><p>x</p></Expand>));
  expect(body()!.dataset.settled).toBeUndefined();
  flush(duration.snappy + 80);
  expect(body()!.dataset.settled).toBe('true');
  act(() => root.render(<Expand open={false}><p>x</p></Expand>));
  expect(body()!.dataset.settled).toBeUndefined();
});

it('keepMounted keeps the children (and their state) through a close, inert and hidden', () => {
  act(() => root.render(<Expand open keepMounted><input id="keep" defaultValue="draft" /></Expand>));
  flush();
  const input = container.querySelector<HTMLInputElement>('#keep')!;
  input.value = 'typed';
  act(() => root.render(<Expand open={false} keepMounted><input id="keep" defaultValue="draft" /></Expand>));
  flush(duration.snappy * 2);
  expect(container.querySelector('#keep')).toBe(input);
  expect(input.value).toBe('typed');
  expect(body()!.hasAttribute('inert')).toBe(true);
  expect(body()!.getAttribute('aria-hidden')).toBe('true');
});

it("keepMounted='lazy' mounts nothing until the first open, then keeps the children through closes", () => {
  act(() => root.render(<Expand open={false} keepMounted="lazy"><input id="lz" defaultValue="a" /></Expand>));
  expect(body()).toBeNull();
  expect(container.querySelector('#lz')).toBeNull();
  act(() => root.render(<Expand open keepMounted="lazy"><input id="lz" defaultValue="a" /></Expand>));
  flush();
  const input = container.querySelector<HTMLInputElement>('#lz')!;
  expect(input).not.toBeNull();
  input.value = 'kept';
  act(() => root.render(<Expand open={false} keepMounted="lazy"><input id="lz" defaultValue="a" /></Expand>));
  flush(duration.snappy * 2);
  expect(container.querySelector('#lz')).toBe(input);
  expect(input.value).toBe('kept');
  expect(body()!.hasAttribute('inert')).toBe(true);
});
