/**
 * @vitest-environment jsdom
 *
 * ToastCard — the per-toast spring, dismiss timer, hover-pause and keyboard
 * dismissal. Split out of NotificationHost precisely so this behaviour could
 * be pinned in isolation, against fake timers, without three siblings and a
 * daemon event stream in the way.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

import { ToastCard } from './Toast';
import type { AppNotification } from '../../lib/notifications';
import { duration, setReduceMotion } from '../../styles/tokens';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;

function makeNotification(over: Partial<AppNotification> = {}): AppNotification {
  return {
    id: 'n1', kind: 'system', title: 'Build finished', body: 'v1.31.0',
    ts: Date.now(), read: false,
    ...over,
  };
}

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
  setReduceMotion(false);
});

async function advance(ms: number) {
  await act(async () => {
    vi.advanceTimersByTime(ms);
    // Let any microtask chains queued by the timer settle too.
    for (let i = 0; i < 4; i += 1) await Promise.resolve();
  });
}

function card() {
  return container.querySelector<HTMLDivElement>('[role="status"]')!;
}

describe('ToastCard', () => {
  it('does not extend an undo deadline on hover or accept Undo while leaving', async () => {
    const undo = vi.fn(); const commit = vi.fn(); const dismiss = vi.fn();
    await act(async () => root.render(<ToastCard notification={makeNotification({
      expiresAt: Date.now() + 8000, action: { label: 'Undo', onAction: undo }, onDismiss: commit,
    })} ttlMs={6000} onDismiss={dismiss} onActivate={vi.fn()} />));
    await advance(4000);
    act(() => card().dispatchEvent(new MouseEvent('mouseover', { bubbles: true, relatedTarget: document.body })));
    await advance(4000);
    expect(commit).toHaveBeenCalledTimes(1);
    const button = Array.from(container.querySelectorAll('button')).find(b => b.textContent === 'Undo')!;
    act(() => button.click());
    expect(undo).not.toHaveBeenCalled();
    await advance(duration.snappy); expect(dismiss).toHaveBeenCalledTimes(1);
  });

  it('auto-dismisses ttlMs after mount, once the exit spring finishes', async () => {
    const onDismiss = vi.fn();
    await act(async () => {
      root.render(
        <ToastCard notification={makeNotification()} ttlMs={1000} onDismiss={onDismiss} onActivate={vi.fn()} />,
      );
    });

    await advance(999);
    expect(onDismiss).not.toHaveBeenCalled();

    // The countdown elapses — the card starts leaving, but the exit spring
    // (`duration.snappy`, <500ms) still has to play before it's actually gone.
    await advance(1);
    expect(onDismiss).not.toHaveBeenCalled();

    await advance(duration.snappy);
    expect(onDismiss).toHaveBeenCalledWith('n1');
  });

  it('hovering pauses the countdown, and it resumes from where it left off', async () => {
    const onDismiss = vi.fn();
    await act(async () => {
      root.render(
        <ToastCard notification={makeNotification()} ttlMs={1000} onDismiss={onDismiss} onActivate={vi.fn()} />,
      );
    });

    // Half the countdown elapses, then the pointer lands on the toast.
    // React's onMouseEnter/onMouseLeave are synthesised from the BUBBLING
    // native `mouseover`/`mouseout` (its EnterLeaveEventPlugin), not from the
    // native non-bubbling `mouseenter`/`mouseleave` — so those are what a
    // jsdom dispatch has to send.
    await advance(500);
    await act(async () => {
      card().dispatchEvent(new MouseEvent('mouseover', { bubbles: true, relatedTarget: document.body }));
    });

    // Whatever would have been the rest of the 1000ms window passes while
    // hovered — nothing fires, because the timer is paused, not merely slow.
    await advance(600);
    expect(onDismiss).not.toHaveBeenCalled();

    // Pointer leaves: the remaining ~500ms resumes from where it was paused,
    // not from a fresh 1000ms.
    await act(async () => {
      card().dispatchEvent(new MouseEvent('mouseout', { bubbles: true, relatedTarget: document.body }));
    });
    await advance(499);
    expect(onDismiss).not.toHaveBeenCalled();
    await advance(1 + duration.snappy);
    expect(onDismiss).toHaveBeenCalledWith('n1');
  });

  it('Escape dismisses immediately, without waiting for the countdown', async () => {
    const onDismiss = vi.fn();
    await act(async () => {
      root.render(
        <ToastCard notification={makeNotification()} ttlMs={60_000} onDismiss={onDismiss} onActivate={vi.fn()} />,
      );
    });

    await act(async () => {
      card().dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    });
    await advance(duration.snappy);
    expect(onDismiss).toHaveBeenCalledWith('n1');
  });

  it('activating the toast body fires onActivate and starts the exit', async () => {
    const onDismiss = vi.fn();
    const onActivate = vi.fn();
    await act(async () => {
      root.render(
        <ToastCard notification={makeNotification()} ttlMs={60_000} onDismiss={onDismiss} onActivate={onActivate} />,
      );
    });

    const button = card().querySelector('button')!;
    await act(async () => {
      button.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    });
    expect(onActivate).toHaveBeenCalledTimes(1);

    await advance(duration.snappy);
    expect(onDismiss).toHaveBeenCalledWith('n1');
  });

  it('under Reduce Motion, only opacity transitions — no transform, and the exit is the fast fade', async () => {
    setReduceMotion(true);
    const onDismiss = vi.fn();
    await act(async () => {
      root.render(
        <ToastCard notification={makeNotification()} ttlMs={1000} onDismiss={onDismiss} onActivate={vi.fn()} />,
      );
    });

    // No rAF flip needed — Reduce Motion opens straight into the settled
    // state, and never sets a transform at all.
    expect(card().style.transform).toBeFalsy();
    expect(card().style.transition).not.toMatch(/transform/);
    expect(card().style.transition).toMatch(/opacity/);
    expect(card().style.opacity).toBe('1');

    await advance(1000);
    expect(onDismiss).not.toHaveBeenCalled();
    // The fast, fade-only exit — not the full snappy spring.
    await advance(duration.fast);
    expect(onDismiss).toHaveBeenCalledWith('n1');
  });

  it('without Reduce Motion, mounts unentered and springs in on the next frame', async () => {
    await act(async () => {
      root.render(
        <ToastCard notification={makeNotification()} ttlMs={60_000} onDismiss={vi.fn()} onActivate={vi.fn()} />,
      );
    });
    // requestAnimationFrame is faked alongside the timers; nothing has fired
    // the frame yet, so the card is still in its pre-entry pose.
    expect(card().style.opacity).toBe('0');

    await advance(32); // one faked animation frame's worth
    expect(card().style.opacity).toBe('1');
  });

  // R8 item 3: tone, an inline action ("Undo"), and swipe-to-dismiss.
  describe('R8 additions', () => {
    it('tints the title by tone (danger for a failed action)', async () => {
      await act(async () => {
        root.render(
          <ToastCard
            notification={makeNotification({ title: 'Action failed', tone: 'danger' })}
            ttlMs={60_000}
            onDismiss={vi.fn()}
            onActivate={vi.fn()}
          />,
        );
      });
      const title = card().querySelector('button > div')! as HTMLElement;
      expect(title.textContent).toBe('Action failed');
      expect(title.style.color).not.toBe('');
    });

    it('renders an inline action and firing it calls onAction and dismisses', async () => {
      const onAction = vi.fn();
      const onDismiss = vi.fn();
      await act(async () => {
        root.render(
          <ToastCard
            notification={makeNotification({ action: { label: 'Undo', onAction } })}
            ttlMs={60_000}
            onDismiss={onDismiss}
            onActivate={vi.fn()}
          />,
        );
      });
      const undoBtn = Array.from(card().querySelectorAll('button')).find(b => b.textContent === 'Undo')!;
      await act(async () => {
        undoBtn.dispatchEvent(new MouseEvent('click', { bubbles: true }));
      });
      expect(onAction).toHaveBeenCalledTimes(1);
      await advance(duration.snappy);
      expect(onDismiss).toHaveBeenCalledWith('n1');
    });

    it('a small drag springs back rather than dismissing', async () => {
      const onDismiss = vi.fn();
      await act(async () => {
        root.render(
          <ToastCard notification={makeNotification()} ttlMs={60_000} onDismiss={onDismiss} onActivate={vi.fn()} />,
        );
      });
      const el = card();
      await act(async () => {
        el.dispatchEvent(new MouseEvent('pointerdown', { clientX: 0, bubbles: true }));
        el.dispatchEvent(new MouseEvent('pointermove', { clientX: 30, bubbles: true }));
        el.dispatchEvent(new MouseEvent('pointerup', { clientX: 30, bubbles: true }));
      });
      expect(onDismiss).not.toHaveBeenCalled();
    });

    it('dragging past the swipe threshold dismisses', async () => {
      const onDismiss = vi.fn();
      await act(async () => {
        root.render(
          <ToastCard notification={makeNotification()} ttlMs={60_000} onDismiss={onDismiss} onActivate={vi.fn()} />,
        );
      });
      const el = card();
      // Each dispatch gets its own `act()` — React 18's automatic batching
      // otherwise leaves `pointerup`'s handler closing over the PRE-move
      // `dragX` when all three fire inside one synchronous block, which a
      // real browser's discrete native events would not do.
      await act(async () => { el.dispatchEvent(new MouseEvent('pointerdown', { clientX: 0, bubbles: true })); });
      await act(async () => { el.dispatchEvent(new MouseEvent('pointermove', { clientX: 120, bubbles: true })); });
      await act(async () => { el.dispatchEvent(new MouseEvent('pointerup', { clientX: 120, bubbles: true })); });
      await advance(duration.snappy);
      expect(onDismiss).toHaveBeenCalledWith('n1');
    });

    it('resists a pull the wrong way (rubber band, motion rule 10) instead of hard-stopping at 0', async () => {
      await act(async () => {
        root.render(
          <ToastCard notification={makeNotification()} ttlMs={60_000} onDismiss={vi.fn()} onActivate={vi.fn()} />,
        );
      });
      const el = card();
      await act(async () => { el.dispatchEvent(new MouseEvent('pointerdown', { clientX: 200, bubbles: true })); });
      await act(async () => { el.dispatchEvent(new MouseEvent('pointermove', { clientX: 100, bubbles: true })); });
      const shown = Number(/translateX\((-?[\d.]+)px\)/.exec(el.style.transform)?.[1]);
      expect(shown).toBeLessThan(0);          // it moves ...
      expect(shown).toBeGreaterThan(-100);    // ... but less than the pointer did
    });

    // Click vs drag is decided from the gesture (largest travel), not from dragX.
    function ptr(type: string, clientX: number, t: number): Event {
      const ev = new MouseEvent(type, { clientX, bubbles: true });
      Object.defineProperty(ev, 'timeStamp', { value: t });
      return ev;
    }
    async function gesture(el: HTMLElement, steps: Array<[string, number, number]>, click = true) {
      for (const [type, x, t] of steps) await act(async () => { el.dispatchEvent(ptr(type, x, t)); });
      if (click) await act(async () => { (el.querySelector('button') as HTMLElement).dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1 })); });
    }
    async function mount(onDismiss = vi.fn(), onActivate = vi.fn()) {
      await act(async () => { root.render(<ToastCard notification={makeNotification()} ttlMs={60_000} onDismiss={onDismiss} onActivate={onActivate} />); });
      return { el: card(), onDismiss, onActivate };
    }

    it('a click with a 1 px slip still activates', async () => {
      const { el, onActivate } = await mount();
      await gesture(el, [['pointerdown', 100, 0], ['pointermove', 101, 30], ['pointerup', 101, 40]]);
      expect(onActivate).toHaveBeenCalledTimes(1);
      expect(el.style.transform).not.toMatch(/translateX/);
    });

    it('a click that slips left by 2 px activates too', async () => {
      const { el, onActivate } = await mount();
      await gesture(el, [['pointerdown', 100, 0], ['pointermove', 98, 30], ['pointerup', 98, 40]]);
      expect(onActivate).toHaveBeenCalledTimes(1);
    });

    it('a 6 px drift in 8 ms is not a flick: it springs back, does not dismiss, and the click is swallowed', async () => {
      const { el, onDismiss, onActivate } = await mount();
      await gesture(el, [['pointerdown', 100, 0], ['pointermove', 106, 8], ['pointerup', 106, 9]]);
      await advance(duration.snappy * 3);
      expect(onDismiss).not.toHaveBeenCalled();
      expect(onActivate).not.toHaveBeenCalled();
    });

    it('a real flick (fast, 30 px) dismisses', async () => {
      const { el, onDismiss } = await mount();
      await gesture(el, [['pointerdown', 100, 0], ['pointermove', 110, 10], ['pointermove', 130, 20], ['pointerup', 130, 25]], false);
      await advance(duration.snappy);
      expect(onDismiss).toHaveBeenCalledWith('n1');
    });

    it('after a drag has sprung back, a keyboard activation (Enter on the button) activates', async () => {
      const { el, onActivate } = await mount();
      await gesture(el, [['pointerdown', 100, 0], ['pointermove', 130, 10], ['pointerup', 130, 400]], false);
      await advance(duration.snappy * 3);
      const btn = el.querySelector('button') as HTMLElement;
      await act(async () => { btn.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 0 })); });
      expect(onActivate).toHaveBeenCalledTimes(1);
    });

    it('the click right after a real drag is swallowed once, then clicks work again', async () => {
      const { el, onActivate } = await mount();
      await gesture(el, [['pointerdown', 100, 0], ['pointermove', 130, 10], ['pointerup', 130, 400]], false);
      const btn = el.querySelector('button') as HTMLElement;
      await act(async () => { btn.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1 })); });
      expect(onActivate).not.toHaveBeenCalled();
      await advance(duration.snappy * 3);
      await act(async () => { btn.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1 })); });
      expect(onActivate).toHaveBeenCalledTimes(1);
    });

    it('a slow 30 px drag then a pause does not flick (stale velocity), it springs back', async () => {
      const { el, onDismiss } = await mount();
      await gesture(el, [['pointerdown', 100, 0], ['pointermove', 130, 10], ['pointerup', 130, 400]], false);
      await advance(duration.snappy * 3);
      expect(onDismiss).not.toHaveBeenCalled();
    });
  });
});
