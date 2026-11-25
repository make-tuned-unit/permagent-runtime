/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { setReduceMotion, setReduceTransparency } from '../../styles/tokens';
import {
  feedActivity, motionCoordinator, resetSurfaceActivity, SIGNAL_FALLBACK_MS, signalFor, useSurfaceMotion,
} from './useSurfaceMotion';
import { SurfaceSignal } from './SurfaceSignal';
import type { ActivityTransition } from '../../lib/surfaceActivity';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let host: HTMLDivElement; let root: Root;
const quiet = vi.fn();
function Surface({ id = 'hero', accepts = (_t: ActivityTransition) => true }: { id?: string; accepts?: (t: ActivityTransition) => boolean }) {
  const ref = useSurfaceMotion(id, accepts, { onQuiet: quiet });
  return <div ref={ref as (e: HTMLDivElement | null) => void} data-testid={id}><SurfaceSignal /></div>;
}
const el = (id = 'hero') => host.querySelector<HTMLElement>(`[data-testid="${id}"]`)!;
const feed = (ids: string[], ok = true) =>
  act(() => { feedActivity({ source: 'sessions', ok, entities: ids.map(id => ({ id, revision: 'thinking' })) }); });

/** A running CSS animation stub the test finishes by hand. */
function holdAnimations(target: HTMLElement) {
  let resolve!: () => void;
  const finished = new Promise<void>(r => { resolve = r; });
  (target as unknown as { getAnimations: () => unknown[] }).getAnimations = () => [{ finished, animationName: 'pa-sig-start' }];
  return resolve;
}

beforeEach(() => {
  localStorage.clear();
  resetSurfaceActivity();
  motionCoordinator.reset();
  quiet.mockClear();
  host = document.createElement('div'); document.body.append(host); root = createRoot(host);
});
afterEach(() => { act(() => root.unmount()); host.remove(); });

describe('a foreign infinite animation never leaks the slot (S10)', () => {
  it('waits only on its own pa-sig-* animations, so an infinite spinner inside the surface does not hold the slot', async () => {
    act(() => root.render(<Surface />));
    feed([]);
    const never = new Promise<void>(() => {});
    let resolveOwn!: () => void;
    const own = new Promise<void>(r => { resolveOwn = r; });
    (el() as unknown as { getAnimations: () => unknown[] }).getAnimations = () => [
      { finished: never, animationName: 'pa-spin' },
      { finished: own, animationName: 'pa-sig-start' },
    ];
    feed(['s1']);
    expect(el().dataset.signal).toBe('start');
    await act(async () => { resolveOwn(); await Promise.resolve(); await Promise.resolve(); });
    expect(el().dataset.signal).toBeUndefined();
    expect(motionCoordinator.stats().running).toBe(0);
  });
  it('a recipe that never finishes is freed by the fallback timer, and no timer is left once it ends normally', async () => {
    vi.useFakeTimers();
    try {
      act(() => root.render(<Surface />));
      feed([]);
      (el() as unknown as { getAnimations: () => unknown[] }).getAnimations = () => [{ finished: new Promise<void>(() => {}), animationName: 'pa-sig-start' }];
      feed(['s1']);
      expect(el().dataset.signal).toBe('start');
      await act(async () => { vi.advanceTimersByTime(SIGNAL_FALLBACK_MS + 10); await Promise.resolve(); });
      expect(el().dataset.signal).toBeUndefined();
      expect(motionCoordinator.stats().running).toBe(0);
    } finally { vi.useRealTimers(); }
  });
});

describe('signalFor', () => {
  it('weights decisions above sessions and maps change to no animation', () => {
    expect(signalFor({ type: 'start', source: 'decisions', id: 'd', revision: 'r' })).toMatchObject({ kind: 'arrive', priority: 3 });
    expect(signalFor({ type: 'start', source: 'sessions', id: 's', revision: 'r' })).toMatchObject({ kind: 'start', priority: 1 });
    expect(signalFor({ type: 'change', source: 'sessions', id: 's', revision: 'r' })).toBeNull();
  });
});

describe('surface signals', () => {
  it('the baseline and identical polls are silent; a new session starts once', () => {
    act(() => root.render(<Surface />));
    feed([]);                       // baseline
    expect(el().dataset.signalLast).toBeUndefined();
    feed(['s1']);
    expect(el().dataset.signalLast).toBe('start');
    expect(motionCoordinator.stats().admitted).toBe(1);
    feed(['s1']); feed(['s1']);
    expect(motionCoordinator.stats().admitted).toBe(1);
  });

  it('puts the recipe, its mode and its optics on the element while it plays, then clears them', async () => {
    act(() => root.render(<Surface />));
    feed([]);
    const finish = holdAnimations(el());
    feed(['s1']);
    expect(el().dataset.signal).toBe('start');
    expect(el().dataset.signalMode).toBe('full');
    expect(el().dataset.signalOptical).toBe('true');
    expect(motionCoordinator.stats().running).toBe(1);
    await act(async () => { finish(); await Promise.resolve(); await Promise.resolve(); });
    expect(el().dataset.signal).toBeUndefined();
    expect(motionCoordinator.stats().running).toBe(0);
  });

  it('Reduce Motion plays the reduced recipe; Reduce Transparency turns the optics off', () => {
    setReduceMotion(true); setReduceTransparency(true);
    act(() => root.render(<Surface />));
    feed([]);
    holdAnimations(el());
    feed(['s1']);
    expect(el().dataset.signalMode).toBe('reduced');
    expect(el().dataset.signalOptical).toBe('false');
  });

  it('a hidden window plays nothing and the surface is told to update quietly', () => {
    act(() => root.render(<Surface />));
    feed([]);
    motionCoordinator.setPaused(true);
    feed(['s1']);
    expect(el().dataset.signalLast).toBeUndefined();
    expect(quiet).toHaveBeenCalledWith(expect.objectContaining({ type: 'start' }), 'paused');
  });

  it('stale, then recovered, each signal once (cooldown aside)', () => {
    act(() => root.render(<Surface />));
    feed(['s1']);
    feed(['s1'], false);
    expect(el().dataset.signalLast).toBe('stale');
    feed(['s1'], false);
    expect(motionCoordinator.stats().admitted).toBe(1);
  });

  it('only the surfaces that accept a transition receive it', () => {
    act(() => root.render(<><Surface id="a" accepts={t => t.id === 'x'} /><Surface id="b" accepts={t => t.id === 'y'} /></>));
    feed([]);
    feed(['x']);
    expect(el('a').dataset.signalLast).toBe('start');
    expect(el('b').dataset.signalLast).toBeUndefined();
  });

  it('a remounted surface does not replay what the module already saw', () => {
    act(() => root.render(<Surface />));
    feed([]); feed(['s1']);
    act(() => root.unmount());
    root = createRoot(host);
    act(() => root.render(<Surface />));
    feed(['s1']);
    expect(el().dataset.signalLast).toBeUndefined();
  });

  it('a signal with nothing animating releases its slot at once (no leak)', () => {
    act(() => root.render(<Surface />));
    feed([]); feed(['s1']);
    expect(motionCoordinator.stats().running).toBe(0);
  });

  it('is decoration only: aria-hidden, no text', () => {
    act(() => root.render(<Surface />));
    const layer = host.querySelector('.pa-signal')!;
    expect(layer.getAttribute('aria-hidden')).toBe('true');
    expect(layer.textContent).toBe('');
  });
});
