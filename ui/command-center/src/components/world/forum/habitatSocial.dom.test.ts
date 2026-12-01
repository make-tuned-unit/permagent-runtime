// @vitest-environment jsdom
/**
 * The ambient scheduler's window and document hooks: input listeners (capture + passive, removed on reset, never
 * leaked) and the page-visibility pause. These need a real DOM; the scheduler itself is pinned in habitatSocial.test.ts.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  advanceHabitatSocial,
  getHabitatSocialLastInputAt,
  isHabitatSocialPlanning,
  prepareHabitatSocial,
  resetHabitatSocial,
  scheduleHabitatSocialPreparation,
  setHabitatSocialActive,
} from './habitatSocial';

const frame = { dt: 0.05, active: true, reducedMotion: false, conversation: false, liveWorking: [] as string[], following: null, directing: null };
const EVENTS = ['pointerdown', 'pointermove', 'keydown', 'wheel', 'touchstart'];
const setHidden = (hidden: boolean) => {
  Object.defineProperty(document, 'hidden', { configurable: true, get: () => hidden });
  document.dispatchEvent(new Event('visibilitychange'));
};

describe('habitat social DOM hooks', () => {
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    resetHabitatSocial();
  });
  afterEach(() => {
    resetHabitatSocial();
    setHidden(false);
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it('registers capture + passive input listeners once, and removes the same ones on reset', () => {
    const add = vi.spyOn(window, 'addEventListener'), remove = vi.spyOn(window, 'removeEventListener');
    scheduleHabitatSocialPreparation();
    scheduleHabitatSocialPreparation();
    const added = add.mock.calls.filter(c => EVENTS.includes(c[0] as string));
    expect(added.map(c => c[0]).sort()).toEqual([...EVENTS].sort());
    for (const call of added) expect(call[2]).toEqual({ capture: true, passive: true });
    resetHabitatSocial();
    const removed = remove.mock.calls.filter(c => EVENTS.includes(c[0] as string));
    expect(removed.map(c => c[0]).sort()).toEqual([...EVENTS].sort());
    for (const call of removed) {
      expect(call[2]).toEqual({ capture: true });
      expect(added.some(a => a[0] === call[0] && a[1] === call[1])).toBe(true);
    }
  });

  it('sees input that an ancestor stops on capture, and stops listening after reset', () => {
    const host = document.createElement('div');
    document.body.appendChild(host);
    // ForumView / HudShell swallow keys on capture; a bubble listener would never hear them.
    const stopper = (e: Event) => e.stopPropagation();
    document.addEventListener('keydown', stopper, { capture: true });
    scheduleHabitatSocialPreparation();
    while (isHabitatSocialPlanning()) vi.advanceTimersToNextTimer();
    advanceHabitatSocial(frame);
    expect(getHabitatSocialLastInputAt()).toBe(0);
    host.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    advanceHabitatSocial(frame);
    expect(getHabitatSocialLastInputAt()).toBeGreaterThan(0);
    document.removeEventListener('keydown', stopper, { capture: true });
    // After reset nothing is listening: a new input is not dated.
    resetHabitatSocial();
    host.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    prepareHabitatSocial();
    advanceHabitatSocial(frame);
    expect(getHabitatSocialLastInputAt()).toBe(0);
    host.remove();
  });

  it('a hidden page pauses planning, and returning while still off-panel does not resume it', () => {
    scheduleHabitatSocialPreparation();
    vi.advanceTimersToNextTimer();
    expect(vi.getTimerCount()).toBe(1);
    setHidden(true);
    expect(vi.getTimerCount()).toBe(0);
    setHidden(false);
    expect(vi.getTimerCount()).toBe(1);
    // Off-panel (frameloop never) and then the page toggles visibility: still paused.
    setHabitatSocialActive(false);
    expect(vi.getTimerCount()).toBe(0);
    setHidden(true);
    setHidden(false);
    expect(vi.getTimerCount()).toBe(0);
    setHabitatSocialActive(true);
    expect(vi.getTimerCount()).toBe(1);
    while (isHabitatSocialPlanning()) vi.advanceTimersToNextTimer();
  });
});
