/** @vitest-environment jsdom */
import { describe, expect, it, vi } from 'vitest';
import { MotionCoordinator } from './motionCoordinator';

function make(over: ConstructorParameters<typeof MotionCoordinator>[0] = {}) {
  const clock = { t: 10_000 };
  const c = new MotionCoordinator({ now: () => clock.t, cooldownMs: 2000, maxSurfaces: 2, maxElements: 6, ...over });
  return { c, clock };
}
const ok = (r: ReturnType<MotionCoordinator['admit']>) => { if (!r.admitted) throw new Error(`refused: ${r.reason}`); return r; };

describe('admission', () => {
  it('admits a signal as full motion with optics on', () => {
    const { c } = make();
    const r = ok(c.admit({ surfaceId: 'a', kind: 'start', elements: 2 }));
    expect(r).toMatchObject({ mode: 'full', optical: true });
    expect(c.stats()).toMatchObject({ running: 1, runningElements: 2 });
  });
  it('done() frees the slot and is idempotent', () => {
    const { c } = make();
    const r = ok(c.admit({ surfaceId: 'a', kind: 'start' }));
    r.done(); r.done();
    expect(c.stats().running).toBe(0);
  });
});

describe('concurrency', () => {
  it('allows at most 2 containers in attention motion', () => {
    const { c } = make();
    ok(c.admit({ surfaceId: 'a', kind: 'k' }));
    ok(c.admit({ surfaceId: 'b', kind: 'k' }));
    const third = c.admit({ surfaceId: 'c', kind: 'k' });
    expect(third).toEqual({ admitted: false, reason: 'capacity' });
    expect(c.stats().runningSurfaces).toBe(2);
  });
  it('allows at most 6 moving elements', () => {
    const { c } = make({ maxSurfaces: 9 });
    ok(c.admit({ surfaceId: 'a', kind: 'k', elements: 3 }));
    ok(c.admit({ surfaceId: 'b', kind: 'k', elements: 3 }));
    expect(c.admit({ surfaceId: 'c', kind: 'k', elements: 1 })).toEqual({ admitted: false, reason: 'capacity' });
    expect(c.stats().runningElements).toBe(6);
  });
  it('refuses a signal that alone exceeds the element budget', () => {
    const { c } = make();
    expect(c.admit({ surfaceId: 'a', kind: 'k', elements: 7 })).toMatchObject({ admitted: false, reason: 'capacity' });
  });
  it('a higher priority preempts the lowest running one, which settles via cancel', () => {
    const { c } = make();
    const cancelA = vi.fn(); const cancelB = vi.fn();
    ok(c.admit({ surfaceId: 'a', kind: 'k', priority: 1, cancel: cancelA }));
    ok(c.admit({ surfaceId: 'b', kind: 'k', priority: 2, cancel: cancelB }));
    ok(c.admit({ surfaceId: 'c', kind: 'k', priority: 3 }));
    expect(cancelA).toHaveBeenCalledOnce();
    expect(cancelB).not.toHaveBeenCalled();
    expect(c.stats().runningSurfaces).toBe(2);
  });
  it('an equal priority never preempts', () => {
    const { c } = make();
    ok(c.admit({ surfaceId: 'a', kind: 'k', priority: 2 }));
    ok(c.admit({ surfaceId: 'b', kind: 'k', priority: 2 }));
    expect(c.admit({ surfaceId: 'c', kind: 'k', priority: 2 })).toMatchObject({ admitted: false, reason: 'capacity' });
  });
});

describe('cooldown', () => {
  it('one signal per surface per 2 seconds, then it plays again', () => {
    const { c, clock } = make();
    ok(c.admit({ surfaceId: 'a', kind: 'k' })).done();
    clock.t += 1999;
    expect(c.admit({ surfaceId: 'a', kind: 'k' })).toEqual({ admitted: false, reason: 'cooldown' });
    clock.t += 1;
    ok(c.admit({ surfaceId: 'a', kind: 'k' }));
  });
  it('other surfaces are not held by one surface\'s cooldown', () => {
    const { c } = make();
    ok(c.admit({ surfaceId: 'a', kind: 'k' })).done();
    ok(c.admit({ surfaceId: 'b', kind: 'k' }));
  });
});

describe('duplicates', () => {
  it('a key plays once', () => {
    const { c, clock } = make();
    ok(c.admit({ surfaceId: 'a', kind: 'k', key: 'x@1' })).done();
    clock.t += 5000;
    expect(c.admit({ surfaceId: 'a', kind: 'k', key: 'x@1' })).toEqual({ admitted: false, reason: 'duplicate' });
    ok(c.admit({ surfaceId: 'a', kind: 'k', key: 'x@2' }));
  });
  it('the key store is bounded', () => {
    const { c, clock } = make({ keyLimit: 3 });
    for (let i = 0; i < 5; i++) { ok(c.admit({ surfaceId: `s${i}`, kind: 'k', key: `k${i}` })).done(); clock.t += 3000; }
    // k0 fell out of the 3-key store, so it may play again
    ok(c.admit({ surfaceId: 'z', kind: 'k', key: 'k0' }));
  });
});

describe('pause and preemption', () => {
  it('pausing cancels what plays and admits nothing while hidden', () => {
    const { c } = make();
    const cancel = vi.fn();
    ok(c.admit({ surfaceId: 'a', kind: 'k', cancel }));
    c.setPaused(true);
    expect(cancel).toHaveBeenCalledOnce();
    expect(c.stats().running).toBe(0);
    expect(c.admit({ surfaceId: 'b', kind: 'k' })).toEqual({ admitted: false, reason: 'paused' });
    c.setPaused(false);
    ok(c.admit({ surfaceId: 'b', kind: 'k' }));
  });
  it('user input preempts everything that is playing', () => {
    const { c } = make();
    const a = vi.fn(); const b = vi.fn();
    ok(c.admit({ surfaceId: 'a', kind: 'k', cancel: a }));
    ok(c.admit({ surfaceId: 'b', kind: 'k', cancel: b }));
    c.preempt();
    expect(a).toHaveBeenCalled(); expect(b).toHaveBeenCalled();
    expect(c.stats().running).toBe(0);
  });
});

describe('accessibility branches', () => {
  it('Reduce Motion admits the reduced form with one element', () => {
    const { c } = make({ reduceMotion: () => true });
    const r = ok(c.admit({ surfaceId: 'a', kind: 'start', elements: 2 }));
    expect(r.mode).toBe('reduced');
    expect(c.stats().runningElements).toBe(1);
  });
  it('Reduce Transparency admits with optics off, motion intact', () => {
    const { c } = make({ reduceTransparency: () => true });
    expect(ok(c.admit({ surfaceId: 'a', kind: 'start' }))).toMatchObject({ mode: 'full', optical: false });
  });
  it('both together', () => {
    const { c } = make({ reduceTransparency: () => true, reduceMotion: () => true });
    expect(ok(c.admit({ surfaceId: 'a', kind: 'k' }))).toMatchObject({ mode: 'reduced', optical: false });
  });
});

describe('idle', () => {
  it('an idle coordinator schedules no frame and no timer', () => {
    vi.useFakeTimers();
    const raf = vi.spyOn(globalThis, 'requestAnimationFrame').mockImplementation(() => 1);
    const { c } = make();
    ok(c.admit({ surfaceId: 'a', kind: 'k' })).done();
    vi.advanceTimersByTime(60_000);
    expect(raf).not.toHaveBeenCalled();
    expect(vi.getTimerCount()).toBe(0);
    expect(c.stats()).toMatchObject({ running: 0, framesPending: 0, framesScheduled: 0 });
    raf.mockRestore(); vi.useRealTimers();
  });
  it('scheduleFrame counts and cancelFrame clears', () => {
    const { c } = make();
    const raf = vi.spyOn(globalThis, 'requestAnimationFrame').mockImplementation(() => 7);
    const h = c.scheduleFrame(() => {});
    expect(c.stats()).toMatchObject({ framesScheduled: 1, framesPending: 1 });
    c.cancelFrame(h);
    expect(c.stats().framesPending).toBe(0);
    raf.mockRestore();
  });
});
