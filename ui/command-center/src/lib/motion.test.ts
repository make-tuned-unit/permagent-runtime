// @vitest-environment jsdom
// Unit tests for lib/motion.ts: the utilities behind the ten motion rules.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createElement } from 'react';
import { createRoot } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

import {
  animateSpring, createTooltipGroup, directionBetween, NO_TRANSITIONS_CLASS, originFromTrigger,
  prefersReducedMotion, releaseVelocity, rubberBand, rubberBandClamp, shakeElement, slideClass, springStep, switchThemeInstantly,
  useDirection, useShake,
} from './motion';
import { releaseSpring, rubberBandC, tooltipDelay, tooltipSkip } from '../styles/tokens';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

/** Minimal renderHook (the repo has no testing-library): returns the latest value. */
function renderHook<P, R>(hook: (props: P) => R, { initialProps }: { initialProps: P } = { initialProps: undefined as unknown as P }) {
  const result = { current: undefined as unknown as R };
  const host = document.createElement('div');
  const root = createRoot(host);
  const Probe = ({ p }: { p: P }) => { result.current = hook(p); return null; };
  act(() => { root.render(createElement(Probe, { p: initialProps })); });
  return { result, rerender: (p: P) => act(() => { root.render(createElement(Probe, { p })); }) };
}

afterEach(() => { vi.useRealTimers(); vi.restoreAllMocks(); document.documentElement.removeAttribute('data-reduce-motion'); });

describe('rubberBand (rule 10)', () => {
  it('is zero at zero overshoot', () => { expect(rubberBand(0, 300)).toBe(0); });
  it('matches the formula (1 - 1 / (o * c / dim + 1)) * dim', () => {
    expect(rubberBand(100, 400)).toBeCloseTo((1 - 1 / ((100 * 0.55) / 400 + 1)) * 400, 10);
    expect(rubberBand(100, 400)).toBeCloseTo(48.4, 1);
    expect(rubberBand(50, 200, 1)).toBeCloseTo((1 - 1 / (50 / 200 + 1)) * 200, 10);
  });
  it('defaults c to the token (0.55)', () => {
    expect(rubberBandC).toBe(0.55);
    expect(rubberBand(80, 320)).toBe(rubberBand(80, 320, 0.55));
  });
  it('resists: always less than the overshoot, increasing, and bounded by dim', () => {
    let last = 0;
    for (const o of [1, 10, 50, 200, 1000, 1e5, 1e9]) {
      const v = rubberBand(o, 300);
      expect(v).toBeGreaterThan(last);
      expect(v).toBeLessThan(o);
      expect(v).toBeLessThan(300);
      last = v;
    }
    expect(rubberBand(1e9, 300)).toBeCloseTo(300, 3);
  });
  it('mirrors for negative overshoot and survives bad input', () => {
    expect(rubberBand(-100, 400)).toBe(-rubberBand(100, 400));
    expect(rubberBand(10, 0)).toBe(0);
    expect(rubberBand(NaN, 300)).toBe(0);
  });
  it('rubberBandClamp is identity inside the range and resists outside it', () => {
    expect(rubberBandClamp(350, 320, 700, 160)).toBe(350);
    expect(rubberBandClamp(720, 320, 700, 160)).toBeCloseTo(700 + rubberBand(20, 160), 10);
    expect(rubberBandClamp(300, 320, 700, 160)).toBeCloseTo(320 - rubberBand(20, 160), 10);
  });
});

describe('spring (rule 9)', () => {
  it('uses the token spring: stiffness 400, damping 35', () => {
    expect(releaseSpring).toEqual({ stiffness: 400, damping: 35 });
  });
  it('settles exactly at the target and stays', () => {
    let s = { x: 0, v: 0 };
    for (let i = 0; i < 400; i++) s = springStep(s, 100, 1 / 60);
    expect(s).toEqual({ x: 100, v: 0 });
    expect(springStep(s, 100, 1 / 60)).toEqual({ x: 100, v: 0 });
  });
  it('is deterministic, and mid-flight states agree across frame rates (the internal step is fixed)', () => {
    // 0.1 s into the motion, nowhere near settled: 6 x 1/60 against 12 x 1/120.
    const at = (dt: number, n: number) => { let s = { x: 0, v: 300 }; for (let i = 0; i < n; i++) s = springStep(s, 50, dt); return s; };
    const a = at(1 / 60, 6); const b = at(1 / 120, 12);
    expect(Math.abs(a.x - 50)).toBeGreaterThan(1);
    expect(a.x).toBeCloseTo(b.x, 1);
    expect(at(1 / 60, 6)).toEqual(a);
  });
  it('rests at a visible threshold (0.5 px, 5 px/s) instead of creeping for another quarter second', () => {
    expect(springStep({ x: 99.7, v: 2 }, 100, 1 / 240)).toEqual({ x: 100, v: 0 });
    expect(springStep({ x: 98, v: 2 }, 100, 1 / 240).x).not.toBe(100);
  });
  it('releaseVelocity: zero when the pointer was held still before release, clamped to 4000 px/s', () => {
    expect(releaseVelocity({ pos: 0, t: 0 }, { pos: 10, t: 10 }, 200)).toBe(0);
    expect(releaseVelocity({ pos: 0, t: 0 }, { pos: 10, t: 10 }, 20)).toBe(1000);
    expect(releaseVelocity({ pos: 0, t: 0 }, { pos: 500, t: 1 }, 2)).toBe(4000);
    expect(releaseVelocity({ pos: 500, t: 0 }, { pos: 0, t: 1 }, 2)).toBe(-4000);
  });
  it('one reduced-motion truth: an explicit in-app "off" beats the OS', () => {
    localStorage.setItem('permagent-reduce-motion', 'false');
    vi.stubGlobal('matchMedia', () => ({ matches: true, addEventListener() {}, removeEventListener() {} }));
    try { expect(prefersReducedMotion()).toBe(false); } finally { vi.unstubAllGlobals(); localStorage.removeItem('permagent-reduce-motion'); }
  });
  it('useDirection keeps the direction in state: a re-render for another reason does not flip it', () => {
    const { result, rerender } = renderHook(({ i, n }) => { void n; return useDirection(i); }, { initialProps: { i: 3, n: 0 } });
    rerender({ i: 1, n: 0 }); expect(result.current).toBe('back');
    rerender({ i: 1, n: 1 }); expect(result.current).toBe('back');
  });
  it('carries initial velocity: a push away goes further out than a standing start', () => {
    const peak = (v: number) => { let s = { x: 0, v }; let max = 0; for (let i = 0; i < 120; i++) { s = springStep(s, 0, 1 / 60); max = Math.max(max, s.x); } return max; };
    expect(peak(0)).toBe(0);
    expect(peak(800)).toBeGreaterThan(5);
    expect(peak(1600)).toBeGreaterThan(peak(800));
  });
  it('first step with velocity moves in the velocity direction', () => {
    expect(springStep({ x: 0, v: 500 }, 0, 1 / 60).x).toBeGreaterThan(0);
    expect(springStep({ x: 0, v: -500 }, 0, 1 / 60).x).toBeLessThan(0);
  });
  it('releaseVelocity is px/s from two samples, 0 without a pair', () => {
    expect(releaseVelocity(null, { pos: 10, t: 100 })).toBe(0);
    expect(releaseVelocity({ pos: 0, t: 0 }, { pos: 10, t: 20 })).toBe(500);
    expect(releaseVelocity({ pos: 5, t: 10 }, { pos: 5, t: 10 })).toBe(0);
  });

  describe('animateSpring', () => {
    let now = 0;
    let queue: Array<(t: number) => void> = [];
    beforeEach(() => {
      now = 0; queue = [];
      vi.stubGlobal('requestAnimationFrame', (cb: (t: number) => void) => { queue.push(cb); return queue.length; });
      vi.stubGlobal('cancelAnimationFrame', () => { queue = []; });
    });
    afterEach(() => { vi.unstubAllGlobals(); });
    const frame = () => { const cbs = queue; queue = []; now += 16; cbs.forEach(cb => cb(now)); };

    it('ends with onFrame(to, true) and stops scheduling', () => {
      const xs: number[] = []; let done = false;
      animateSpring(0, 10, 0, (x, d) => { xs.push(x); done = d; });
      for (let i = 0; i < 400 && queue.length; i++) frame();
      expect(done).toBe(true);
      expect(xs[xs.length - 1]).toBe(10);
      expect(queue.length).toBe(0);
    });
    it('carries the initial velocity into the first frames', () => {
      const xs: number[] = [];
      animateSpring(0, 0, 900, x => xs.push(x));
      frame(); frame(); frame();
      expect(Math.max(...xs)).toBeGreaterThan(1);
    });
    it('lands on the target at once under reduced motion', () => {
      document.documentElement.setAttribute('data-reduce-motion', 'true');
      const calls: Array<[number, boolean]> = [];
      animateSpring(0, 50, 900, (x, d) => calls.push([x, d]));
      expect(calls).toEqual([[50, true]]);
      expect(queue.length).toBe(0);
    });
    it('cancel stops further frames', () => {
      const xs: number[] = [];
      const h = animateSpring(0, 100, 0, x => xs.push(x));
      frame(); frame();
      const n = xs.length;
      h.cancel();
      frame(); frame();
      expect(xs.length).toBe(n);
    });
  });
});

describe('useDirection (rule 4)', () => {
  it('forward when the index rises, back when it falls, held when unchanged', () => {
    const { result, rerender } = renderHook(({ i }) => useDirection(i), { initialProps: { i: 2 } });
    expect(result.current).toBe('forward');
    rerender({ i: 3 }); expect(result.current).toBe('forward');
    rerender({ i: 1 }); expect(result.current).toBe('back');
    rerender({ i: 1 }); expect(result.current).toBe('back');
    rerender({ i: 4 }); expect(result.current).toBe('forward');
  });
  it('directionBetween and slideClass are mirrors', () => {
    expect(directionBetween(1, 2)).toBe('forward');
    expect(directionBetween(2, 1)).toBe('back');
    expect(directionBetween(2, 2, 'back')).toBe('back');
    expect(slideClass('forward')).toBe('pa-slide-fwd');
    expect(slideClass('back')).toBe('pa-slide-back');
  });
});

describe('shake (rule 3)', () => {
  it('toggles the class once and removes it when the animation ends', () => {
    const el = document.createElement('div');
    document.body.appendChild(el);
    shakeElement(el);
    expect(el.classList.contains('pa-shake')).toBe(true);
    el.dispatchEvent(new Event('animationend'));
    expect(el.classList.contains('pa-shake')).toBe(false);
    el.remove();
  });
  it('a descendant\'s animationend does not cut the shake short', () => {
    const el = document.createElement('div');
    const child = document.createElement('span');
    el.appendChild(child);
    shakeElement(el);
    child.dispatchEvent(new Event('animationend', { bubbles: true }));
    expect(el.classList.contains('pa-shake')).toBe(true);
    el.dispatchEvent(new Event('animationend'));
    expect(el.classList.contains('pa-shake')).toBe(false);
  });
  it('restarts rather than stacking when called twice', () => {
    const el = document.createElement('div');
    shakeElement(el); shakeElement(el);
    el.dispatchEvent(new Event('animationend'));
    expect(el.classList.contains('pa-shake')).toBe(false);
  });
  it('is dropped under the in-app reduce-motion attribute', () => {
    document.documentElement.setAttribute('data-reduce-motion', 'true');
    const el = document.createElement('div');
    shakeElement(el);
    expect(el.classList.contains('pa-shake')).toBe(false);
  });
  it('useShake returns a ref and a shake() that acts on it', () => {
    const { result } = renderHook(() => useShake<HTMLDivElement>());
    const el = document.createElement('div');
    (result.current.ref as { current: HTMLDivElement | null }).current = el;
    act(() => result.current.shake());
    expect(el.classList.contains('pa-shake')).toBe(true);
  });
  it('shakeElement(null) is a no-op', () => { expect(() => shakeElement(null)).not.toThrow(); });
});

describe('switchThemeInstantly (rule 7)', () => {
  it('adds the class around apply, and removes it on the next frame', () => {
    let frameCb: (() => void) | null = null;
    vi.stubGlobal('requestAnimationFrame', (cb: () => void) => { frameCb = cb; return 1; });
    const seen: boolean[] = [];
    switchThemeInstantly(() => { seen.push(document.documentElement.classList.contains(NO_TRANSITIONS_CLASS)); });
    expect(seen).toEqual([true]);
    expect(document.documentElement.classList.contains(NO_TRANSITIONS_CLASS)).toBe(true);
    frameCb!();
    expect(document.documentElement.classList.contains(NO_TRANSITIONS_CLASS)).toBe(false);
    vi.unstubAllGlobals();
  });
  it('removes the class even when apply throws', () => {
    let frameCb: (() => void) | null = null;
    vi.stubGlobal('requestAnimationFrame', (cb: () => void) => { frameCb = cb; return 1; });
    expect(() => switchThemeInstantly(() => { throw new Error('boom'); })).toThrow('boom');
    frameCb!();
    expect(document.documentElement.classList.contains(NO_TRANSITIONS_CLASS)).toBe(false);
    vi.unstubAllGlobals();
  });
});

describe('createTooltipGroup (rule 8)', () => {
  it('uses the tokens: 400 ms first delay, 300 ms skip', () => {
    expect(tooltipDelay).toBe(400);
    expect(tooltipSkip).toBe(300);
  });
  it('the first tooltip waits the full delay and animates', () => {
    vi.useFakeTimers();
    const g = createTooltipGroup();
    const show = vi.fn();
    g.schedule(show);
    vi.advanceTimersByTime(399);
    expect(show).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);
    expect(show).toHaveBeenCalledWith(false);
  });
  it('a neighbour within 300 ms of the hide shows at once, with no animation', () => {
    vi.useFakeTimers();
    const g = createTooltipGroup();
    g.notifyHidden();
    vi.advanceTimersByTime(299);
    const show = vi.fn();
    g.schedule(show);
    expect(show).toHaveBeenCalledTimes(1);
    expect(show).toHaveBeenCalledWith(true);
  });
  it('after the skip window it waits again', () => {
    vi.useFakeTimers();
    const g = createTooltipGroup();
    g.notifyHidden();
    vi.advanceTimersByTime(300);
    const show = vi.fn();
    g.schedule(show);
    expect(show).not.toHaveBeenCalled();
    vi.advanceTimersByTime(400);
    expect(show).toHaveBeenCalledWith(false);
  });
  it('cancel prevents a pending show; keyboard focus shows at once but animates', () => {
    vi.useFakeTimers();
    const g = createTooltipGroup();
    const a = vi.fn();
    g.schedule(a)();
    vi.advanceTimersByTime(1000);
    expect(a).not.toHaveBeenCalled();
    const b = vi.fn();
    g.schedule(b, { immediate: true });
    expect(b).toHaveBeenCalledWith(false);
  });
  it('reset forgets the last hide', () => {
    vi.useFakeTimers();
    const g = createTooltipGroup();
    g.notifyHidden(); g.reset();
    expect(g.isWarm()).toBe(false);
  });
});

describe('originFromTrigger (rule 1)', () => {
  it('is the trigger centre in the panel\'s coordinates, clamped', () => {
    expect(originFromTrigger({ left: 100, top: 20, width: 40, height: 20 }, { left: 80, top: 50, width: 300, height: 200 })).toBe('40px 0px');
    expect(originFromTrigger({ left: 900, top: 900, width: 10, height: 10 }, { left: 0, top: 0, width: 300, height: 200 })).toBe('300px 200px');
  });
  it('is null for an empty box', () => {
    expect(originFromTrigger({ left: 0, top: 0, width: 0, height: 0 }, { left: 0, top: 0, width: 300, height: 200 })).toBeNull();
  });
});
