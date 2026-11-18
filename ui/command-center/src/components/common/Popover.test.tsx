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

it('closes on an outside click but not on a press inside', () => {
  const onClose = vi.fn();
  function P() {
    const ref = useRef<HTMLButtonElement>(null);
    return <><button ref={ref}>a</button><Popover open onClose={onClose} anchorRef={ref}><span id="in">x</span></Popover></>;
  }
  act(() => { root.render(<P />); });
  const press = (el: Element) => act(() => {
    el.dispatchEvent(new Event('pointerdown', { bubbles: true }));
    el.dispatchEvent(new Event('pointerup', { bubbles: true }));
    el.dispatchEvent(new MouseEvent('click', { bubbles: true }));
  });
  press(document.getElementById('in')!);
  expect(onClose).not.toHaveBeenCalled();
  // C6 (WCAG 2.5.2): the outside PRESS alone does nothing — it closes on the click.
  act(() => { document.body.dispatchEvent(new Event('pointerdown', { bubbles: true })); });
  expect(onClose).not.toHaveBeenCalled();
  act(() => {
    document.body.dispatchEvent(new Event('pointerup', { bubbles: true }));
    document.body.dispatchEvent(new MouseEvent('click', { bubbles: true }));
  });
  expect(onClose).toHaveBeenCalled();
});

it('stays open when a press that began inside is released outside (a drag out of it)', () => {
  const onClose = vi.fn();
  function P() {
    const ref = useRef<HTMLButtonElement>(null);
    return <><button ref={ref}>a</button><Popover open onClose={onClose} anchorRef={ref}><span id="in">x</span></Popover></>;
  }
  act(() => { root.render(<P />); });
  act(() => {
    document.getElementById('in')!.dispatchEvent(new Event('pointerdown', { bubbles: true }));
    document.body.dispatchEvent(new Event('pointerup', { bubbles: true }));
    document.body.dispatchEvent(new MouseEvent('click', { bubbles: true }));
  });
  expect(onClose).not.toHaveBeenCalled();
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

// R2-M2: Tab / Shift+Tab that would leave the panel closes it and returns
// focus to the anchor; Tab between a dialog popover's own controls does not.
function tab(shift = false) {
  const e = new KeyboardEvent('keydown', { key: 'Tab', shiftKey: shift, bubbles: true, cancelable: true });
  act(() => { document.activeElement!.dispatchEvent(e); });
  return e;
}

it('closes a menu on Tab and returns focus to the trigger (R2-M2)', () => {
  act(() => { root.render(<MenuHarness onPick={() => {}} />); });
  act(() => { document.getElementById('trigger')!.click(); });
  expect(document.activeElement?.getAttribute('role')).toBe('menuitem');
  const e = tab();
  expect(e.defaultPrevented).toBe(true);
  expect(document.activeElement).toBe(document.getElementById('trigger'));
  expect(panel()?.dataset.leaving === 'true' || panel() === null).toBe(true);
});

it('lets Tab move between a dialog popover’s controls, closing only when it would leave (R2-M2)', () => {
  const onClose = vi.fn();
  function P() {
    const ref = useRef<HTMLButtonElement>(null);
    return (
      <>
        <button ref={ref} id="anchor">a</button>
        <Popover open onClose={onClose} anchorRef={ref}>
          <button id="p1">one</button><button id="p2">two</button>
        </Popover>
      </>
    );
  }
  act(() => { root.render(<P />); });
  expect(document.activeElement?.id).toBe('p1');
  expect(tab().defaultPrevented).toBe(false); // p1 -> p2 is the browser's to do
  expect(onClose).not.toHaveBeenCalled();
  act(() => { document.getElementById('p2')!.focus(); });
  expect(tab().defaultPrevented).toBe(true); // past the last control
  expect(onClose).toHaveBeenCalledTimes(1);
  expect(document.activeElement?.id).toBe('anchor');
  act(() => { document.getElementById('p1')!.focus(); });
  expect(tab(true).defaultPrevented).toBe(true); // before the first
  expect(onClose).toHaveBeenCalledTimes(2);
});

// R2-M3: the first focus is never a destructive or mutating control.
it('opens on [data-autofocus] when a caller marks one', () => {
  function P() {
    const ref = useRef<HTMLButtonElement>(null);
    return (
      <>
        <button ref={ref}>a</button>
        <Popover open onClose={() => {}} anchorRef={ref}>
          <button id="p1">one</button><button id="p2" data-autofocus>two</button>
        </Popover>
      </>
    );
  }
  act(() => { root.render(<P />); });
  expect(document.activeElement?.id).toBe('p2');
});

it('skips destructive menu items and data-no-autofocus controls for the first focus', () => {
  function P({ onlyDestructive }: { onlyDestructive?: boolean }) {
    const ref = useRef<HTMLButtonElement>(null);
    return (
      <>
        <button ref={ref}>a</button>
        <Menu open onClose={() => {}} anchorRef={ref} label="m">
          <MenuItem destructive onSelect={() => {}}>Delete</MenuItem>
          {!onlyDestructive && <MenuItem onSelect={() => {}}>Rename</MenuItem>}
        </Menu>
      </>
    );
  }
  act(() => { root.render(<P />); });
  expect(document.activeElement?.textContent).toBe('Rename');
  act(() => { root.render(<></>); });
  act(() => { root.render(<P onlyDestructive />); });
  // Nothing safe to land on: the panel itself (↓ then reaches the item).
  expect(document.activeElement).toBe(panel());
  key('ArrowDown');
  expect(document.activeElement?.textContent).toBe('Delete');

  function D() {
    const ref = useRef<HTMLButtonElement>(null);
    return (
      <>
        <button ref={ref}>a</button>
        <Popover open onClose={() => {}} anchorRef={ref}>
          <button id="new" data-no-autofocus>+ New</button><button id="row">row</button>
        </Popover>
      </>
    );
  }
  act(() => { root.render(<></>); });
  act(() => { root.render(<D />); });
  expect(document.activeElement?.id).toBe('row');
});

it('never opens a menu on a mutating item marked noAutofocus (R2-M3)', () => {
  function P() {
    const ref = useRef<HTMLButtonElement>(null);
    return (
      <>
        <button ref={ref}>a</button>
        <Menu open onClose={() => {}} anchorRef={ref} label="m">
          <MenuItem noAutofocus onSelect={() => {}}>Revert</MenuItem>
          <MenuItem onSelect={() => {}}>Rename</MenuItem>
        </Menu>
      </>
    );
  }
  act(() => { root.render(<P />); });
  expect(document.activeElement?.textContent).toBe('Rename');
  expect(items()[0].getAttribute('data-no-autofocus')).toBe('true');
});

it('grows from the trigger: --pa-origin is a point on the panel edge facing the anchor (motion rule 1)', () => {
  act(() => { root.render(<MenuHarness onPick={() => {}} />); });
  act(() => { document.getElementById('trigger')!.click(); });
  expect(panel()!.style.getPropertyValue('--pa-origin')).toMatch(/^\d+px \d+px$/);
  // The corner keywords stay as the fallback for older callers.
  expect(panel()!.style.getPropertyValue('--pa-pop-origin')).toMatch(/^(top|bottom) (left|right)$/);
});

it('--pa-origin sits under the anchor centre, on the edge facing it (real boxes)', () => {
  const proto = HTMLElement.prototype;
  const rect = Object.getOwnPropertyDescriptor(Element.prototype, 'getBoundingClientRect')!;
  const ow = Object.getOwnPropertyDescriptor(proto, 'offsetWidth');
  const oh = Object.getOwnPropertyDescriptor(proto, 'offsetHeight');
  Object.defineProperty(proto, 'offsetWidth', { configurable: true, get() { return 200; } });
  Object.defineProperty(proto, 'offsetHeight', { configurable: true, get() { return 100; } });
  Element.prototype.getBoundingClientRect = function (this: Element) {
    return this.id === 'trigger'
      ? ({ left: 100, top: 40, width: 40, height: 20, right: 140, bottom: 60, x: 100, y: 40, toJSON() {} } as DOMRect)
      : ({ left: 0, top: 0, width: 0, height: 0, right: 0, bottom: 0, x: 0, y: 0, toJSON() {} } as DOMRect);
  };
  try {
    act(() => { root.render(<MenuHarness onPick={() => {}} />); });
    act(() => { document.getElementById('trigger')!.click(); });
    // bottom-start: panel left = anchor.left (100); the anchor centre is 120, i.e. 20px into the panel; top edge.
    expect(panel()!.style.getPropertyValue('--pa-origin')).toBe('20px 0px');
  } finally {
    Element.prototype.getBoundingClientRect = rect.value as () => DOMRect;
    if (ow) Object.defineProperty(proto, 'offsetWidth', ow); else delete (proto as unknown as Record<string, unknown>).offsetWidth;
    if (oh) Object.defineProperty(proto, 'offsetHeight', oh); else delete (proto as unknown as Record<string, unknown>).offsetHeight;
  }
});
