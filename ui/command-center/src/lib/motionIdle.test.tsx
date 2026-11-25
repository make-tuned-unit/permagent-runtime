/** @vitest-environment jsdom */
// The idle proof, as far as jsdom can show it: after a signal has played and
// settled, the motion layer holds no timer, no frame, no running slot and no
// listener that fires on its own. The real-browser half (document.getAnimations(),
// rAF and timers over a measured window, ASSERTED: it fails the run) is idle() in
// scripts/glass-shots/live.mjs, run with `--only idle` (Home) and `--only idleviews`
// (chat and Meetings).
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { feedActivity, motionCoordinator, resetSurfaceActivity, useSurfaceMotion } from '../components/common/useSurfaceMotion';
import { installCursorLight } from '../components/common/cursorLight';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
function S() { const r = useSurfaceMotion('s', () => true); return <div ref={r as (e: HTMLDivElement | null) => void} data-pa-light>x</div>; }

let dispose: () => void;
beforeEach(() => { vi.useFakeTimers(); localStorage.clear(); resetSurfaceActivity(); motionCoordinator.reset(); dispose = installCursorLight(); });
afterEach(() => { dispose(); vi.useRealTimers(); vi.restoreAllMocks(); });

describe('idle', () => {
  it('after settling there are 0 timers, 0 pending frames, 0 running slots, and a minute passes with nothing scheduled', async () => {
    const raf = vi.spyOn(globalThis, 'requestAnimationFrame');
    const host = document.createElement('div'); document.body.append(host);
    const root = createRoot(host);
    act(() => root.render(<S />));
    act(() => { feedActivity({ source: 'sessions', ok: true, entities: [] }); });
    act(() => { feedActivity({ source: 'sessions', ok: true, entities: [{ id: 'a', revision: 'r' }] }); }); // plays (and releases: nothing animating in jsdom)
    act(() => { feedActivity({ source: 'sessions', ok: false, entities: [{ id: 'a', revision: 'r' }] }); });
    await act(async () => { await Promise.resolve(); });
    const timersBefore = vi.getTimerCount();
    const framesBefore = motionCoordinator.stats().framesScheduled;
    await act(async () => { vi.advanceTimersByTime(60_000); });
    expect(vi.getTimerCount()).toBe(timersBefore);
    expect(timersBefore).toBe(0);
    expect(raf).not.toHaveBeenCalled();
    expect(motionCoordinator.stats()).toMatchObject({ running: 0, runningElements: 0, framesPending: 0, framesScheduled: framesBefore });
    act(() => root.unmount()); host.remove();
  });

  it('identical polls over a minute of fake time do not reach the motion layer at all', async () => {
    feedActivity({ source: 'sessions', ok: true, entities: [{ id: 'a', revision: 'r' }] });
    const before = motionCoordinator.stats().admitted;
    for (let i = 0; i < 4; i++) { feedActivity({ source: 'sessions', ok: true, entities: [{ id: 'a', revision: 'r' }] }); await vi.advanceTimersByTimeAsync(15_000); }
    expect(motionCoordinator.stats().admitted).toBe(before);
  });
});
