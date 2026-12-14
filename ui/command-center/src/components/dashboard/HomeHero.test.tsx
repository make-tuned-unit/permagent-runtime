/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { HomeHeroView } from './HomeHero';
import { feedActivity, motionCoordinator, resetSurfaceActivity } from '../common/useSurfaceMotion';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let host: HTMLDivElement; let root: Root;
const NOW = Date.parse('2026-11-24T09:00:00Z');
const session = { id: 's1', title: 'Research POS systems', started_at: new Date(NOW - 7 * 60_000).toISOString(), state: 'thinking', progress: 0.9 };
const props = { agentName: 'Aria', evidence: null, stale: false, lastOkAt: NOW, now: NOW, onReview: vi.fn(), onOpenSession: vi.fn(), onOpenGoal: vi.fn() };
beforeEach(() => {
  localStorage.clear(); resetSurfaceActivity(); motionCoordinator.reset();
  host = document.createElement('div'); document.body.append(host); root = createRoot(host);
});
afterEach(() => { act(() => root.unmount()); host.remove(); });
const q = (id: string) => host.querySelector<HTMLElement>(`[data-testid="${id}"]`);
const feed = (ids: string[], ok = true) => act(() => { feedActivity({ source: 'sessions', ok, entities: ids.map(id => ({ id, revision: 'thinking' })) }); });

describe('HomeHeroView', () => {
  it('shows a progress fill only when handed a REAL value, scaled by transform', () => {
    act(() => root.render(<HomeHeroView {...props} lead={{ kind: 'working', sessions: [session] }} />));
    expect(q('home-hero-progress')).toBeNull();
    act(() => root.render(<HomeHeroView {...props} progress={0.4} lead={{ kind: 'working', sessions: [session] }} />));
    expect(q('home-hero-progress')!.getAttribute('aria-valuenow')).toBe('40');
    expect(host.querySelector<HTMLElement>('[data-live-progress]')!.style.transform).toBe('scaleX(0.4)');
    act(() => root.render(<HomeHeroView {...props} stale progress={0.4} lead={{ kind: 'working', sessions: [session] }} />));
    expect(q('home-hero-progress')).toBeNull(); // a stale hub claims no progress either
  });

  it('plays work-start on the hero, not on first sight or an identical poll', () => {
    act(() => root.render(<HomeHeroView {...props} lead={{ kind: 'working', sessions: [session] }} />));
    const surface = q('home-hero-surface')!;
    feed([]);
    expect(surface.dataset.signalLast).toBeUndefined();
    feed(['s1']);
    expect(surface.dataset.signalLast).toBe('start');
    feed(['s1']);
    expect(motionCoordinator.stats().admitted).toBe(1);
  });

  it('a hidden window plays nothing, but the hero still says the truth', () => {
    act(() => root.render(<HomeHeroView {...props} lead={{ kind: 'working', sessions: [session] }} />));
    feed([]);
    motionCoordinator.setPaused(true);
    feed(['s1']);
    expect(q('home-hero-surface')!.dataset.signalLast).toBeUndefined();
    expect(q('home-hero-headline')!.textContent).toBe('Research POS systems');
  });

  it('has a decorative layer that is aria-hidden and carries no words', () => {
    act(() => root.render(<HomeHeroView {...props} lead={{ kind: 'working', sessions: [session] }} />));
    const layer = host.querySelector('.pa-signal')!;
    expect(layer.getAttribute('aria-hidden')).toBe('true');
    expect(layer.textContent).toBe('');
  });
});
