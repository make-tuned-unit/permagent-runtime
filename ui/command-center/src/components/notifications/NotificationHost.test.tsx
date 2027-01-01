/**
 * @vitest-environment jsdom
 *
 * NotificationHost's list-management: how many toasts stack, the browser
 * overlay wiring, and the glass/radius tokens on the two floating surfaces
 * (the per-toast spring/timer/keyboard behaviour is `Toast.test.tsx`'s).
 *
 * The browser-overlay half is the fix for the gap `lib/notifications.ts`
 * flagged in place: the native browser webview composites above every DOM
 * layer regardless of z-index, so a toast or the tray landing while the
 * in-app browser is full-bleed would otherwise render invisibly underneath
 * it. `pushBrowserOverlay`/`popBrowserOverlay` is the app's one fix for that
 * (see `MeetingRecorder`, `ProjectChip`) — this proves NotificationHost now
 * uses it too.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

// The tray's Decision Inbox row reads the real queue; these tests are about
// the toast stack and the overlay, so it gets a still-loading one (no network).
vi.mock('../dashboard/decisions/useDecisions', () => ({
  useDecisions: () => ({ data: null, loading: true, error: false }),
}));

import { NotificationHost } from './NotificationHost';
import { setTrayOpen, toast, markAllRead, markRead, useNotifications } from '../../lib/notifications';
import { setReduceMotion, shape } from '../../styles/tokens';
import { useCommandCenter } from '../../lib/store';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.useFakeTimers();
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.useRealTimers();
  setTrayOpen(false);
  setReduceMotion(false);
  // The overlay counter is app-global Zustand state; a test that leaves it
  // non-zero would silently hide the browser for every test after it.
  useCommandCenter.setState({ overlayBlockingBrowser: 0 });
});

async function advance(ms: number) {
  await act(async () => {
    vi.advanceTimersByTime(ms);
    for (let i = 0; i < 4; i += 1) await Promise.resolve();
  });
}

function overlayCount(): number {
  return useCommandCenter.getState().overlayBlockingBrowser;
}

describe('NotificationHost — toast stack', () => {
  it('caps at 3 toasts, dropping nothing that is already on screen', async () => {
    await act(async () => {
      root.render(<NotificationHost />);
    });
    // Pushed one at a time, host already mounted — matches how it actually
    // arrives (a live daemon event), each one triggering the arrival effect
    // in turn rather than being backfilled from a single re-render.
    for (let i = 0; i < 5; i += 1) {
      await act(async () => { toast(`Toast ${i}`); });
    }
    expect(container.querySelectorAll('[role="status"]').length).toBe(3);
    // The three newest survive; the two oldest never got a card.
    expect(container.textContent).toContain('Toast 4');
    expect(container.textContent).toContain('Toast 3');
    expect(container.textContent).toContain('Toast 2');
    expect(container.textContent).not.toContain('Toast 0');
  });

  it('a toast never appears while the tray is open', async () => {
    setTrayOpen(true);
    toast('Should stay in the tray only');
    await act(async () => {
      root.render(<NotificationHost />);
    });
    expect(container.querySelectorAll('[role="status"]').length).toBe(0);
  });
});

describe('NotificationHost — browser overlay push', () => {
  it('pushes while a toast is up and pops once its exit spring finishes', async () => {
    toast('Deploy finished');
    await act(async () => {
      root.render(<NotificationHost />);
    });
    expect(overlayCount()).toBe(1);

    // The countdown, then the exit spring (well over both is safe here).
    await advance(10_000);
    expect(overlayCount()).toBe(0);
  });

  it('pushes independently for the tray, on top of any toast', async () => {
    await act(async () => {
      root.render(<NotificationHost />);
    });
    // A toast, mounted while the tray is closed, so it actually shows.
    await act(async () => { toast('One toast'); });
    expect(overlayCount()).toBe(1);

    // Opening the tray on top of it is a second, independent floating
    // surface — it does not replace the toast's push, it adds to it. (An
    // existing toast is unaffected by the tray opening; only a brand-new
    // arrival is suppressed while the tray is up.)
    await act(async () => { setTrayOpen(true); });
    expect(overlayCount()).toBe(2);

    await act(async () => {
      setTrayOpen(false);
    });
    expect(overlayCount()).toBe(1);
  });

  it('unmounting the host with a toast still up releases its push', async () => {
    toast('Still open when we tear down');
    await act(async () => {
      root.render(<NotificationHost />);
    });
    expect(overlayCount()).toBe(1);
    act(() => root.unmount());
    expect(overlayCount()).toBe(0);
  });
});

describe('NotificationHost — floating-glass radius (D4)', () => {
  it('the tray takes the toast\'s popover corner, with no border over the glass rim (X1)', async () => {
    setTrayOpen(true);
    await act(async () => {
      root.render(<NotificationHost />);
    });
    const tray = container.querySelector<HTMLElement>('[data-notifications-ui]')!;
    expect(tray.style.borderRadius).toBe(`${shape.popover}px`);
    // The tier's own rim is the edge: the 1px border stays (same box) but
    // draws nothing — never the cyan borderHi it used to wear.
    expect(tray.style.borderColor).toBe('transparent');
  });

  it('a toast\'s outer surface takes the popover corner (R1-D2)', async () => {
    toast('Same material family as the tray');
    await act(async () => {
      root.render(<NotificationHost />);
    });
    // R8: the glass surface (border/shadow/radius) moved from the inner
    // `<button>` to its wrapping `<div>` so an Undo action can render as a
    // sibling instead of a `<button>` nested inside a `<button>` (invalid
    // DOM). The card's outer radius is unchanged, just on a different node.
    const toastShell = container.querySelector<HTMLElement>('[role="status"] > div')!;
    expect(toastShell.style.borderRadius).toBe(`${shape.popover}px`);
  });
});


function UnreadProbe() {
  const { items, unread } = useNotifications();
  return <output data-testid="unread" data-count={unread}>{items.filter(i => !i.read).map(i => i.title).join('|')}</output>;
}

describe('notification acknowledgement is scoped to intent', () => {
  it('dismissal preserves unread events; selecting one keeps its sibling unread', async () => {
    markAllRead();
    const open = vi.fn();
    await act(async () => {
      toast('Unread sibling');
      toast('Selected event', '', open);
      setTrayOpen(true);
      root.render(<><NotificationHost /><UnreadProbe /></>);
    });
    // C6: click-away closes on the click, not the press.
    await act(async () => {
      document.body.dispatchEvent(new MouseEvent('mousedown', { bubbles: true }));
      document.body.dispatchEvent(new MouseEvent('mouseup', { bubbles: true }));
      document.body.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    });
    expect(container.querySelector('output')!.getAttribute('data-count')).toBe('2');
    await act(async () => setTrayOpen(true));
    // X1: tray rows are ListRows (role=button rows with their own body).
    const row = [...container.querySelectorAll('[data-notifications-ui] [role="button"]')].find(b => b.textContent?.includes('Selected event'))!;
    await act(async () => row.dispatchEvent(new MouseEvent('click', { bubbles: true })));
    expect(open).toHaveBeenCalledTimes(1);
    expect(container.querySelector('output')!.textContent).toBe('Unread sibling');
    await act(async () => setTrayOpen(true));
    const all = [...container.querySelectorAll('button')].find(b => b.textContent === 'Mark all read')!;
    await act(async () => all.dispatchEvent(new MouseEvent('click', { bubbles: true })));
    expect(container.querySelector('output')!.getAttribute('data-count')).toBe('0');
    expect(open).toHaveBeenCalledTimes(1);
  });

  it('read is idempotent and unread counts stay bounded by retained events', async () => {
    markAllRead();
    await act(async () => {
      root.render(<UnreadProbe />);
      for (let i = 0; i < 55; i++) toast(`Bounded ${i}`);
    });
    expect(container.querySelector('output')!.getAttribute('data-count')).toBe('50');
    await act(async () => { markRead('missing'); });
    expect(container.querySelector('output')!.getAttribute('data-count')).toBe('50');
  });

  it('anchors the tray dynamically to the live Bell button rect instead of a hardcoded bottom offset', async () => {
    const rail = document.createElement('div');
    rail.setAttribute('data-pa-rail', '');
    rail.getBoundingClientRect = () => ({ left: 0, right: 200, top: 0, bottom: 800, width: 200, height: 800, x: 0, y: 0, toJSON: () => ({}) });
    const bell = document.createElement('div');
    bell.setAttribute('data-pa-notification-bell', '');
    bell.getBoundingClientRect = () => ({ left: 8, right: 192, top: 610, bottom: 646, width: 184, height: 36, x: 8, y: 610, toJSON: () => ({}) });
    document.body.append(rail, bell);
    const prevHeight = window.innerHeight;
    Object.defineProperty(window, 'innerHeight', { configurable: true, value: 800 });
    try {
      setTrayOpen(true);
      await act(async () => { root.render(<NotificationHost />); });
      const tray = container.querySelector<HTMLElement>('[data-notifications-ui]')!;
      expect(tray.style.left).toBe('208px');
      expect(tray.style.bottom).toBe('154px');
    } finally {
      rail.remove();
      bell.remove();
      Object.defineProperty(window, 'innerHeight', { configurable: true, value: prevHeight });
    }
  });
});
