/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { DashboardData } from './useDashboard';
import type { DashboardInsights } from './cards/useDashboardInsights';
import { HomeAgentTopView, resetHomeReveal } from './HomeAgentTop';
import { briefingCopy, greetingFor, todayLine, firstName, hasBriefing } from './homeBriefing';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const NOW = Date.parse('2026-11-24T09:00:00Z');
const ago = (m: number) => new Date(NOW - m * 60_000).toISOString();

function dash(over: Partial<DashboardData> = {}): DashboardData {
  return {
    agent: { name: 'Aria', state: 'idle', active_count: 0, summary: '' },
    stats: { sessions_today: 2, sessions_total: 14, memory_count: 40, memory_delta_today: 1 },
    in_flight: [], recent: [], ...over,
  };
}
function insights(over: Partial<DashboardInsights['overnightDigest']> = {}, pending = 0): DashboardInsights {
  return {
    todayFocus: { top: null, runnersUp: [] },
    overnightDigest: { finished: [], stalledNew: [], newDecisions: [], newMemories: 0, quiet: true, ...over },
    fleetKpis: { projectCount: 3, activeGoalCount: 2, stalledGoalCount: 0, pendingDecisionCount: pending, sessionsToday: 2 },
    stalledPatterns: [], projectHealthGrid: [],
  };
}

let host: HTMLDivElement; let root: Root;
const handlers = { onOpenSession: vi.fn(), onOpenGoal: vi.fn(), onChat: vi.fn() };
beforeEach(() => {
  resetHomeReveal();
  Object.values(handlers).forEach(h => h.mockClear());
  host = document.createElement('div'); document.body.append(host); root = createRoot(host);
});
afterEach(() => { act(() => root.unmount()); host.remove(); });
const render = (data: DashboardData, ins: DashboardInsights | null, extra: Partial<Parameters<typeof HomeAgentTopView>[0]> = {}) =>
  act(() => root.render(
    <HomeAgentTopView data={data} insights={ins} ownerName="Ines Alvarez" agentName="Aria" spend={null}
      hour={8} now={NOW} {...handlers} {...extra} />,
  ));
const q = (id: string) => host.querySelector<HTMLElement>(`[data-testid="${id}"]`);

describe('Home agent top: data present', () => {
  it('greets, says one true line, and briefs from real counts', () => {
    render(
      dash({ agent: { name: 'Aria', state: 'thinking', active_count: 2, summary: '' },
        in_flight: [{ id: 's1', title: 'Research POS systems', started_at: ago(7), state: 'thinking', progress: 0.5 }] }),
      { ...insights({ finished: [{ id: 'f1', title: 'Weekly scan', projectId: null }], newMemories: 3, quiet: false }, 3),
        todayFocus: { top: { kind: 'decision', refId: 'd1', projectId: null, title: 'Launch plan', reason: 'the oldest of 3 decisions waiting, from 2d ago' }, runnersUp: [] } },
      { spend: { totalUsd: 1.42, sessions: 5 } },
    );
    expect(host.textContent).toContain('Good morning, Ines');
    expect(q('home-today-line')!.textContent).toBe('3 decisions are waiting for you. Aria is working on 2 things.');
    expect(q('home-agents-running')!.textContent).toBe('2 agents running');
    expect(q('home-briefing-headline')!.textContent).toBe('Start with “Launch plan”');
    expect(q('home-briefing-detail')!.textContent).toBe('The oldest of 3 decisions waiting, from 2d ago.');
    expect(q('home-running-now')!.textContent).toContain('Research POS systems');
    expect(q('home-while-away')!.textContent).toContain('Weekly scan');
    expect(q('home-while-away')!.textContent).toContain('3 new memories saved');
    expect(q('home-spend')!.textContent).toContain('$1.42 across 5 sessions');
  });

  it('opens a running session and a finished one', () => {
    render(dash({ agent: { name: 'Aria', state: 'thinking', active_count: 1, summary: '' },
      in_flight: [{ id: 's1', title: 'Research POS systems', started_at: ago(7), state: 'thinking', progress: 0.5 }] }),
    insights({ finished: [{ id: 'f1', title: 'Weekly scan', projectId: null }], quiet: false }));
    const rows = [...host.querySelectorAll<HTMLElement>('[role="button"]')];
    act(() => rows.find(r => r.textContent!.includes('Research POS'))!.click());
    expect(handlers.onOpenSession).toHaveBeenCalledWith('s1');
    act(() => rows.find(r => r.textContent!.includes('Weekly scan'))!.click());
    expect(handlers.onOpenSession).toHaveBeenCalledWith('f1');
  });

  it('plays the entrance stagger on the first reveal only', () => {
    const d = dash({ agent: { name: 'Aria', state: 'thinking', active_count: 1, summary: '' } });
    render(d, insights({}, 1));
    expect(q('home-greeting')!.classList.contains('pa-enter')).toBe(true);
    act(() => root.unmount()); root = createRoot(host);
    render(d, insights({}, 1));
    expect(q('home-greeting')!.classList.contains('pa-enter')).toBe(false);
    expect(q('home-briefing')!.querySelector('.pa-enter')).toBeNull();
  });
});

describe('Home agent top: empty', () => {
  it('collapses the hero and says so plainly when nothing needs you', () => {
    render(dash(), insights());
    expect(q('home-briefing')).toBeNull();
    expect(q('home-agents-running')).toBeNull();
    expect(q('home-today-line')!.textContent).toBe('Nothing needs you right now.');
  });

  it('a new install gets one honest empty state with one action', () => {
    render(dash({ stats: { sessions_today: 0, sessions_total: 0, memory_count: 0, memory_delta_today: 0 } }),
      { ...insights(), fleetKpis: { projectCount: 0, activeGoalCount: 0, stalledGoalCount: 0, pendingDecisionCount: 0, sessionsToday: 0 } });
    expect(q('home-briefing')).toBeNull();
    expect(q('home-empty')!.textContent).toContain('Aria will report here');
    act(() => q('home-empty')!.querySelector<HTMLButtonElement>('button')!.click());
    expect(handlers.onChat).toHaveBeenCalledOnce();
  });
});

describe('Home agent top: partly loaded', () => {
  it('with no insights it states only what /api/dashboard knows', () => {
    render(dash({ agent: { name: 'Aria', state: 'thinking', active_count: 1, summary: '' },
      in_flight: [{ id: 's1', title: 'Fix export', started_at: ago(3), state: 'thinking', progress: 0.2 }] }), null);
    expect(q('home-today-line')!.textContent).toBe('Aria is working on 1 thing.');
    expect(q('home-briefing-headline')!.textContent).toBe('Aria is working on 1 thing');
    const stats = q('home-briefing-stats')!.textContent!;
    expect(stats).toContain('Running now');
    expect(stats).not.toContain('Need you');
    expect(stats).not.toContain('Finished');
  });

  it('with nothing known it says nothing and invents no empty state', () => {
    render(dash(), null);
    expect(q('home-today-line')).toBeNull();
    expect(q('home-briefing')).toBeNull();
    expect(q('home-empty')).toBeNull();
    expect(q('home-spend')).toBeNull();
  });

  it('shows no spend line at zero', () => {
    render(dash({ agent: { name: 'Aria', state: 'thinking', active_count: 1, summary: '' } }), insights(), { spend: { totalUsd: 0, sessions: 0 } });
    expect(q('home-spend')).toBeNull();
  });
});

describe('homeBriefing words', () => {
  it('greets by the hour and takes a first name', () => {
    expect([2, 8, 14, 20].map(greetingFor)).toEqual(['Good evening', 'Good morning', 'Good afternoon', 'Good evening']);
    expect(firstName('  Ines Alvarez ')).toBe('Ines');
    expect(firstName(null)).toBeNull();
  });
  it('stalled goals brief on their own', () => {
    const input = { data: dash(), insights: insights({ stalledNew: [{ id: 'g', title: 'G', projectId: 'p' }], quiet: false }), agentName: 'Aria' };
    expect(briefingCopy(input)!.headline).toBe('1 goal has stalled');
    expect(hasBriefing(input)).toBe(true);
    expect(todayLine(input)).toBe('Nothing needs you right now.');
  });
});
