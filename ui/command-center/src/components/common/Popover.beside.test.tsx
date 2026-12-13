/**
 * @vitest-environment jsdom
 *
 * Beside-the-anchor placement (right-end / right-start): the first placement
 * aligns to the anchor; every later one keeps the top and moves up only by the
 * overflow, never above 16px from the top. jsdom has no layout, so sizes are
 * supplied through offsetHeight / getBoundingClientRect.
 */
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { act, createRef } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { Popover, keepTop } from './Popover';
import { space } from '../../styles/tokens';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let root: Root; let host: HTMLDivElement; let anchor: HTMLDivElement;
let panelHeight = 300;
const roCallbacks: Array<() => void> = [];

beforeEach(() => {
  panelHeight = 300;
  roCallbacks.length = 0;
  (globalThis as Record<string, unknown>).ResizeObserver = class { constructor(cb: () => void) { roCallbacks.push(cb); } observe() {} disconnect() {} };
  // A box taller than its max-height is clipped to it (border-box), like a real layout:
  // offsetHeight follows maxHeight while scrollHeight keeps the content's height.
  Object.defineProperty(HTMLElement.prototype, 'offsetHeight', { configurable: true, get() {
    const el = this as HTMLElement;
    if (!el.getAttribute('data-popover')) return 0;
    const max = parseFloat(el.style.maxHeight);
    return Number.isFinite(max) ? Math.min(panelHeight, max) : panelHeight;
  } });
  Object.defineProperty(HTMLElement.prototype, 'scrollHeight', { configurable: true, get() { return (this as HTMLElement).getAttribute('data-popover') ? panelHeight : 0; } });
  Object.defineProperty(HTMLElement.prototype, 'offsetWidth', { configurable: true, get() { return (this as HTMLElement).getAttribute('data-popover') ? 320 : 0; } });
  Object.defineProperty(window, 'innerWidth', { configurable: true, value: 1280 });
  Object.defineProperty(window, 'innerHeight', { configurable: true, value: 800 });
  host = document.createElement('div'); document.body.append(host); root = createRoot(host);
  anchor = document.createElement('div'); document.body.append(anchor);
  anchor.getBoundingClientRect = () => ({ top: 570, bottom: 610, left: 12, right: 200, width: 188, height: 40, x: 12, y: 570, toJSON() {} }) as DOMRect;
});
afterEach(() => { act(() => root.unmount()); host.remove(); anchor.remove(); });

const panel = () => document.querySelector<HTMLElement>('[data-popover]')!;
const top = () => parseFloat(panel().style.top);
const left = () => parseFloat(panel().style.left);
async function open() {
  const ref = createRef<HTMLElement>();
  (ref as { current: HTMLElement | null }).current = anchor;
  await act(async () => root.render(<Popover open onClose={() => {}} anchorRef={ref} placement="right-end"><div>content</div></Popover>));
}
const resize = () => act(() => { for (const cb of roCallbacks) cb(); });

describe('keepTop', () => {
  it('keeps the top while the panel fits, moves up by the overflow only, never above 16px', () => {
    expect(keepTop(311, 400, 800)).toBe(311);
    expect(keepTop(311, 497, 800)).toBe(311 - (311 + 497 - 784));
    expect(keepTop(311, 2000, 800)).toBe(16);
  });
});

describe('right-end', () => {
  it('first placement: bottom aligned to the anchor, 16px clear of it', async () => {
    await open();
    expect(top()).toBe(610 - 300);
    expect(left()).toBe(200 + 16);
  });

  it('opening Options after placement: the top does not move while the panel still fits', async () => {
    await open();
    const first = top();
    panelHeight = 420; // 310 + 420 = 730 <= 784
    resize();
    expect(top()).toBe(first);
  });

  it('overflowing the window moves it up by the overflow only', async () => {
    await open();
    const first = top();
    panelHeight = 497; // 310 + 497 = 807 > 784 by 23
    resize();
    expect(top()).toBe(first - 23);
  });

  it('a scroll (as inside the results list) does not move it', async () => {
    await open();
    panelHeight = 497; resize();
    const settled = top();
    act(() => { window.dispatchEvent(new Event('scroll')); window.dispatchEvent(new Event('resize')); });
    expect(top()).toBe(settled);
  });

  it('a panel taller than the window less its margins scrolls inside instead of leaving it', async () => {
    await open();
    panelHeight = 900;
    resize();
    expect(top()).toBe(16);
    expect(panel().style.maxHeight).toBe('768px');
    expect(panel().style.overflowY).toBe('auto');
  });

  it('stays at its maximum height across repeated observer callbacks (it does not flip between two heights)', async () => {
    await open();
    panelHeight = 900;
    for (let i = 0; i < 4; i++) {
      resize();
      expect(panel().style.maxHeight).toBe('768px');
      expect(top()).toBe(16);
    }
    // Content shrinks to fit: only then does the cap go.
    panelHeight = 400;
    resize();
    expect(panel().style.maxHeight).toBe('');
  });
});

describe('a menu held below its heading', () => {
  async function openMenu(height: number) {
    panelHeight = height;
    const heading = document.createElement('div');
    heading.getBoundingClientRect = () => ({ top: 500, bottom: 530, left: 0, right: 10, width: 10, height: 30, x: 0, y: 500, toJSON() {} }) as DOMRect;
    document.body.append(heading);
    const ref = createRef<HTMLElement>(); (ref as { current: HTMLElement | null }).current = anchor;
    const stop = createRef<HTMLElement>(); (stop as { current: HTMLElement | null }).current = heading;
    anchor.getBoundingClientRect = () => ({ top: 600, bottom: 640, left: 12, right: 200, width: 188, height: 40, x: 12, y: 600, toJSON() {} }) as DOMRect;
    await act(async () => root.render(<Popover open onClose={() => {}} anchorRef={ref} stopBelowRef={stop} placement="top-end"><div>m</div></Popover>));
    return heading;
  }
  const bottomLimit = () => 800 - space.md;

  it('may cover its own button: stopping below the heading is not a reason to cut it short', async () => {
    const heading = await openMenu(165); // 534 + 165 = 699, inside the window
    expect(top()).toBe(534);
    expect(panel().style.maxHeight).toBe('');
    heading.remove();
  });

  it('is capped only at the window\'s bottom margin, and the cap holds on a second reposition (a scroll inside it)', async () => {
    const heading = await openMenu(300); // 534 + 300 crosses the bottom margin
    const cap = `${bottomLimit() - 534}px`;
    expect(top()).toBe(534);
    expect(panel().style.maxHeight).toBe(cap);
    // The next pass measures the uncapped content, not the clipped box: the cap does not come and go.
    for (let i = 0; i < 3; i++) {
      act(() => { window.dispatchEvent(new Event('scroll')); });
      expect(panel().style.maxHeight).toBe(cap);
      expect(top()).toBe(534);
    }
    heading.remove();
  });
});

describe('a popover that opens downward (bottom-end, under the library\'s New meeting button)', () => {
  async function openBelow() {
    Object.defineProperty(window, 'innerHeight', { configurable: true, value: 640 });
    anchor.getBoundingClientRect = () => ({ top: 20, bottom: 52, left: 900, right: 1000, width: 100, height: 32, x: 900, y: 20, toJSON() {} }) as DOMRect;
    const ref = createRef<HTMLElement>(); (ref as { current: HTMLElement | null }).current = anchor;
    await act(async () => root.render(<Popover open onClose={() => {}} anchorRef={ref} placement="bottom-end"><div>content</div></Popover>));
  }

  it('grows downward past the window (Options opening): the body scrolls inside, and the cap holds across observer passes', async () => {
    await openBelow();
    expect(panel().style.maxHeight).toBe(''); // 300px fits
    panelHeight = 700; // Options open
    const cap = `${640 - space.md - (52 + space.sm)}px`;
    for (let i = 0; i < 3; i++) {
      resize();
      expect(panel().style.maxHeight).toBe(cap);
      expect(panel().style.overflowY).toBe('auto');
      expect(top()).toBe(52 + space.sm);
    }
    panelHeight = 300; // closes again: the cap goes
    resize();
    expect(panel().style.maxHeight).toBe('');
  });

  it('stays below its anchor when content grows past the space below, even where above would fit, and scrolls', async () => {
    Object.defineProperty(window, 'innerHeight', { configurable: true, value: 800 });
    anchor.getBoundingClientRect = () => ({ top: 500, bottom: 532, left: 900, right: 1000, width: 100, height: 32, x: 900, y: 500, toJSON() {} }) as DOMRect;
    const ref = createRef<HTMLElement>(); (ref as { current: HTMLElement | null }).current = anchor;
    panelHeight = 100;
    await act(async () => root.render(<Popover open onClose={() => {}} anchorRef={ref} placement="bottom-end"><div>content</div></Popover>));
    expect(top()).toBe(532 + space.sm); // fits below
    panelHeight = 280; // below now overflows; above (500 - gap - 280) would fit, and a flip is what used to happen
    resize();
    expect(top()).toBe(532 + space.sm); // did not jump over the anchor
    expect(panel().style.maxHeight).toBe(`${800 - space.md - (532 + space.sm)}px`);
    expect(panel().style.overflowY).toBe('auto');
    panelHeight = 100;
    resize();
    expect(top()).toBe(532 + space.sm);
    expect(panel().style.maxHeight).toBe('');
  });
});
