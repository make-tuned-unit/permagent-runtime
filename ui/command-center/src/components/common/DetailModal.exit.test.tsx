/**
 * @vitest-environment jsdom
 *
 * DetailModal as a sheet (step B8): the sheet corner and elevation, and the
 * exit animation played on a snapshot after the owner unmounts it.
 */
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

import { DetailModal } from './DetailModal';
import { duration, getThemedColors, shape, z } from '../../styles/tokens';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let container: HTMLDivElement;
let root: Root;
const proto = HTMLElement.prototype as unknown as { animate?: unknown };
const realAnimate = proto.animate;
beforeEach(() => {
  container = document.createElement('div'); document.body.appendChild(container); root = createRoot(container);
  localStorage.setItem('permagent-reduce-motion', 'false');
});
afterEach(async () => {
  // Unmount, then let the exit snapshot (queued in a microtask) land, so a
  // ghost from one test is removed here rather than leaking into the next.
  await act(async () => { root.unmount(); await Promise.resolve(); });
  container.remove(); vi.useRealTimers();
  proto.animate = realAnimate;
  localStorage.removeItem('permagent-reduce-motion');
  document.querySelectorAll('[inert]').forEach(n => n.remove());
});

it('is a sheet: the sheet corner and the floating elevation', () => {
  act(() => { root.render(<DetailModal title="T" onClose={() => {}}>body</DetailModal>); });
  const dialog = document.querySelector<HTMLElement>('[role="dialog"]')!;
  expect(dialog.style.borderRadius).toBe(`${shape.sheet}px`);
  expect(dialog.style.boxShadow).toContain(getThemedColors().elevationFloating.split(', ')[0]);
  // The close control is the shared IconButton: named, 28px.
  const close = dialog.querySelector<HTMLButtonElement>('[aria-label="Close"]')!;
  // M5: regular (24px, radius 8) — concentric in the sheet corner at 16px.
  expect(close.dataset.iconSize).toBe('regular');
});

it('plays its exit on an inert snapshot after the owner removes it, then cleans up', async () => {
  vi.useFakeTimers();
  const runs: { keyframes: unknown }[] = [];
  proto.animate = function animate(keyframes: unknown) {
    runs.push({ keyframes });
    return { finished: new Promise(() => {}) };
  };
  const onClose = vi.fn();
  act(() => { root.render(<DetailModal title="Ghost test" onClose={onClose}><input id="field" /></DetailModal>); });
  await act(async () => { root.render(<></>); await Promise.resolve(); });
  // The real dialog is gone at once — nothing a test or a screen reader can find.
  expect(document.querySelector('[role="dialog"]')).toBeNull();
  const ghost = document.querySelector<HTMLElement>('[inert]')!;
  expect(ghost).not.toBeNull();
  expect(ghost.getAttribute('aria-hidden')).toBe('true');
  // R1-H3: no replayed entrance animations, and below the modal layer.
  expect(ghost.hasAttribute('data-pa-ghost')).toBe(true);
  expect(ghost.style.zIndex).toBe(String(z.modal - 1));
  expect(ghost.querySelector('[id], [role], [data-testid]')).toBeNull();
  expect(runs.length).toBe(2); // scrim opacity + panel scale
  act(() => { vi.advanceTimersByTime(duration.base + 100); });
  expect(document.querySelector('[inert]')).toBeNull();
});

it('copies no field value into the ghost — an API key must not ride the fade (R2-L)', async () => {
  vi.useFakeTimers();
  proto.animate = () => ({ finished: new Promise(() => {}) });
  act(() => {
    root.render(
      <DetailModal title="Key" onClose={() => {}}>
        <input id="key" defaultValue="sk-attr" />
        <textarea id="note" defaultValue="secret note" />
      </DetailModal>,
    );
  });
  act(() => {
    (document.getElementById('key') as HTMLInputElement).value = 'sk-live-typed';
    (document.getElementById('note') as HTMLTextAreaElement).value = 'typed note';
  });
  await act(async () => { root.render(<></>); await Promise.resolve(); });
  const ghost = document.querySelector<HTMLElement>('[inert]')!;
  const input = ghost.querySelector('input')!;
  const area = ghost.querySelector('textarea')!;
  expect(input.value).toBe('');
  expect(input.hasAttribute('value')).toBe(false);
  expect(area.value).toBe('');
  expect(ghost.outerHTML).not.toMatch(/sk-|secret|typed/);
  act(() => { vi.advanceTimersByTime(duration.base + 100); });
});

it('does not ghost a modal StrictMode merely re-mounts', async () => {
  proto.animate = () => ({ finished: Promise.resolve() });
  const { StrictMode } = await import('react');
  await act(async () => {
    root.render(<StrictMode><DetailModal title="Strict" onClose={() => {}}>b</DetailModal></StrictMode>);
    await Promise.resolve();
  });
  expect(document.querySelector('[role="dialog"]')).not.toBeNull();
  expect(document.querySelector('[inert]')).toBeNull();
});

it('skips the snapshot under Reduce Motion', async () => {
  localStorage.setItem('permagent-reduce-motion', 'true');
  proto.animate = () => ({ finished: Promise.resolve() });
  act(() => { root.render(<DetailModal title="T" onClose={() => {}}>b</DetailModal>); });
  await act(async () => { root.render(<></>); await Promise.resolve(); });
  expect(document.querySelector('[inert]')).toBeNull();
});
