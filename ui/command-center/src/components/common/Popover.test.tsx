/**
 * @vitest-environment jsdom
 *
 * Popover and Menu (step B7).
 */
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { useRef, useState } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

import { Menu, MenuItem, MenuSeparator, Popover } from './Popover';
import { duration, setNativeReduceTransparency, shape, z } from '../../styles/tokens';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let container: HTMLDivElement;
let root: Root;
beforeEach(() => {
  container = document.createElement('div'); document.body.appendChild(container); root = createRoot(container);
  localStorage.setItem('permagent-reduce-motion', 'false');
});
afterEach(() => {
  act(() => root.unmount()); container.remove(); vi.useRealTimers();
  setNativeReduceTransparency(false);
  localStorage.removeItem('permagent-reduce-motion');
});
const panel = () => document.querySelector<HTMLElement>('[data-popover]');

function MenuHarness({ onPick }: { onPick: (k: string) => void }) {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLButtonElement>(null);
  return (
    <>
      <button ref={ref} id="trigger" onClick={() => setOpen(o => !o)}>More</button>
      <Menu open={open} onClose={() => setOpen(false)} anchorRef={ref} label="More">
        <MenuItem onSelect={() => onPick('copy')} shortcut="⌘C">Copy</MenuItem>
        <MenuItem onSelect={() => onPick('nope')} disabled>Disabled</MenuItem>
        <MenuSeparator />
        <MenuItem onSelect={() => onPick('delete')} destructive>Delete</MenuItem>
      </Menu>
    </>
  );
}
const items = () => [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')];
const key = (k: string) => act(() => {
  document.activeElement!.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true }));
});

it('portals a panel-glass menu above modals, focusing the first item', () => {
  act(() => { root.render(<MenuHarness onPick={() => {}} />); });
  expect(panel()).toBeNull();
  act(() => { document.getElementById('trigger')!.click(); });
  const p = panel()!;
  expect(p.getAttribute('role')).toBe('menu');
  expect(container.contains(p)).toBe(false);
  expect(p.style.zIndex).toBe(String(z.popover));
  expect(p.style.borderRadius).toBe(`${shape.menu}px`);
  expect(p.style.backdropFilter).toMatch(/^blur\(/);
  expect(p.className).toBe('pa-popover-in');
  expect(document.activeElement).toBe(items()[0]);
});

it('navigates enabled items with the arrow keys and selects with Enter, closing', () => {
  const onPick = vi.fn();
  act(() => { root.render(<MenuHarness onPick={onPick} />); });
  act(() => { document.getElementById('trigger')!.click(); });
  key('ArrowDown');
  expect(document.activeElement).toBe(items()[2]); // skips the disabled item
  key('ArrowDown');
  expect(document.activeElement).toBe(items()[0]); // wraps
  key('End');
  key('Enter');
  expect(onPick).toHaveBeenCalledWith('delete');
});

it('animates OUT before it unmounts, then is gone', () => {
  vi.useFakeTimers();
  act(() => { root.render(<MenuHarness onPick={() => {}} />); });
  act(() => { document.getElementById('trigger')!.click(); });
  act(() => { document.getElementById('trigger')!.click(); });
  expect(panel()!.className).toBe('pa-popover-out');
  expect(panel()!.dataset.leaving).toBe('true');
  act(() => { vi.advanceTimersByTime(duration.exit); });
  expect(panel()).toBeNull();
});

it('closes on Escape and returns focus to the anchor', () => {
  act(() => { root.render(<MenuHarness onPick={() => {}} />); });
  act(() => { document.getElementById('trigger')!.click(); });
  act(() => { document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
  expect(document.activeElement).toBe(document.getElementById('trigger'));
});

it('closes on an outside press but not on a press inside', () => {
  const onClose = vi.fn();
  function P() {
    const ref = useRef<HTMLButtonElement>(null);
    return <><button ref={ref}>a</button><Popover open onClose={onClose} anchorRef={ref}><span id="in">x</span></Popover></>;
  }
  act(() => { root.render(<P />); });
  act(() => { document.getElementById('in')!.dispatchEvent(new Event('pointerdown', { bubbles: true })); });
  expect(onClose).not.toHaveBeenCalled();
  act(() => { document.body.dispatchEvent(new Event('pointerdown', { bubbles: true })); });
  expect(onClose).toHaveBeenCalled();
});

it('goes opaque under Reduce Transparency, and skips the motion under Reduce Motion', () => {
  setNativeReduceTransparency(true);
  localStorage.setItem('permagent-reduce-motion', 'true');
  function P() {
    const ref = useRef<HTMLButtonElement>(null);
    return <><button ref={ref}>a</button><Popover open onClose={() => {}} anchorRef={ref}>x</Popover></>;
  }
  act(() => { root.render(<P />); });
  expect(panel()!.style.backdropFilter).toBeFalsy();
  expect(panel()!.className).toBe('');
  expect(panel()!.style.borderRadius).toBe(`${shape.popover}px`);
});

it('takes Escape before an enclosing modal does: one key closes only the menu', async () => {
  const { DetailModal } = await import('./DetailModal');
  const modalClose = vi.fn();
  function InModal() {
    const [open, setOpen] = useState(true);
    const ref = useRef<HTMLButtonElement>(null);
    return (
      <DetailModal title="Dialog" onClose={modalClose}>
        <button ref={ref}>anchor</button>
        <Menu open={open} onClose={() => setOpen(false)} anchorRef={ref}>
          <MenuItem onSelect={() => {}}>Item</MenuItem>
        </Menu>
      </DetailModal>
    );
  }
  act(() => { root.render(<InModal />); });
  act(() => { document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
  expect(modalClose).not.toHaveBeenCalled();
  act(() => { document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
  expect(modalClose).toHaveBeenCalledTimes(1);
});


it('returns focus to the trigger when an item is chosen, and runs it once (R1-H1)', () => {
  const onPick = vi.fn();
  act(() => { root.render(<MenuHarness onPick={onPick} />); });
  act(() => { document.getElementById('trigger')!.click(); });
  key('Enter');
  expect(onPick).toHaveBeenCalledTimes(1);
  expect(document.activeElement).toBe(document.getElementById('trigger'));
  // A second activation during the exit is ignored.
  act(() => { items()[0]?.click(); });
  expect(onPick).toHaveBeenCalledTimes(1);
});

it('lets a dialog popover opened inside a modal keep focus past its first control (R1-H1)', async () => {
  const { DetailModal } = await import('./DetailModal');
  function InModal() {
    const ref = useRef<HTMLButtonElement>(null);
    return (
      <DetailModal title="Dialog" onClose={() => {}}>
        <button ref={ref}>anchor</button>
        <Popover open onClose={() => {}} anchorRef={ref}>
          <button id="p1">one</button><button id="p2">two</button>
        </Popover>
      </DetailModal>
    );
  }
  act(() => { root.render(<InModal />); });
  // M4: focus lands on the first control, not the bare panel.
  expect(document.activeElement?.id).toBe('p1');
  act(() => { document.getElementById('p2')!.focus(); });
  act(() => { document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', bubbles: true })); });
  expect(document.activeElement?.id).toBe('p2');
});
