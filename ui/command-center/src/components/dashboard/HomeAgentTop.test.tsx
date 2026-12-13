/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { DashboardData } from './useDashboard';
import type { DashboardInsights } from './cards/useDashboardInsights';
import { HomeAgentTopView, resetHomeReveal } from './HomeAgentTop';
import { briefingCopy, greetingFor, todayLine, firstName, hasBriefing } from './homeBriefing';
import { surfaceMotion } from '../../styles/tokens';
import type { Decision } from './decisions/types';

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
    stalledPatterns: [], projectHealthGrid: [], watcherInsight: { isToday: false, latest: null },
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

const decision = (over: Partial<Decision> = {}): Decision => ({
  id: 'd1', kind: 'tool_approval', goal_id: null, project_id: null, tier: 2, headline: 'Allow Aria to run a shell command',
  detail: 'x', payload: { tool_name: 'developer__shell', input: { command: 'rm -rf build/cache && npm run build -- --production' } },
  rank: 1, status: 'open', answer: null, answer_note: null, answer_choice_id: null, answer_input: null, acted_by: null,
  created_at: ago(190), resolved_at: null,
  summary: 'Aria wants to clear the build cache and rebuild so the export can be verified against a clean build, which is the only way to be sure the fix holds on a fresh machine.',
  ...over,
});

describe('Home agent top: data present', () => {
  it('shows today’s grounded Watcher observation and its project', () => {
    const result = insights();
    result.watcherInsight = {
      isToday: true,
      latest: { text: 'The launch checklist has not changed since Tuesday.', projectId: 'p1', projectName: 'Launch', createdAt: '2026-11-24T08:00:00Z' },
    };
    render(dash(), result);
    expect(q('home-watcher-text')?.textContent).toBe('The launch checklist has not changed since Tuesday.');
    expect(q('home-watcher-insight')?.textContent).toContain('Launch');
  });

  it('states there is no new insight and dates the last one', () => {
    const result = insights();
    result.watcherInsight = {
      isToday: false,
      latest: { text: 'An older observation.', projectId: 'p1', projectName: 'Launch', createdAt: '2026-11-20T08:00:00Z' },
    };
    render(dash(), result);
    expect(q('home-watcher-quiet')?.textContent).toMatch(/No new insight today.*Nov 20, 2026/);
  });

  it('normalizes an offset timestamp to UTC before deciding it is today', () => {
    const result = insights();
    result.watcherInsight = { isToday: false, latest: {
      text: 'The site recorded a new human visit.', projectId: 'p1', projectName: 'Launch', createdAt: '2026-11-24T02:00:00+02:00',
    } };
    render(dash(), result);
    expect(q('home-watcher-text')?.textContent).toBe('The site recorded a new human visit.');
    expect(q('home-watcher-insight')?.textContent).toContain('Nov 24, 2026');
  });

  it('recomputes the day from a cached timestamp when Home crosses midnight', () => {
    const result = insights();
    result.watcherInsight = { isToday: true, latest: {
      text: 'Yesterday’s observation.', projectId: 'p1', projectName: 'Launch', createdAt: '2026-11-24T23:30:00Z',
    } };
    render(dash(), result, { now: Date.parse('2026-11-25T00:05:00Z') });
    expect(q('home-watcher-quiet')?.textContent).toMatch(/No new insight today.*Nov 24, 2026/);
  });

  it('keeps a refresh failure visible beside the last confirmed cached observation', () => {
    const result = insights();
    result.watcherInsight = { isToday: true, latest: {
      text: 'Last confirmed observation.', projectId: 'p1', projectName: 'Launch', createdAt: '2026-11-24T08:00:00Z',
    } };
    render(dash(), result, { watcherInsightFailed: true });
    expect(q('home-watcher-error')?.textContent).toContain('Couldn’t refresh');
    expect(q('home-watcher-error')?.textContent).toContain('Nov 24, 2026');
    expect(q('home-watcher-stale-text')?.textContent).toBe('Last confirmed observation.');
  });

  it.each(['not a timestamp', '2026-11-24T09:00:01Z'])(
    'does not display or date an invalid or future observation (%s)', createdAt => {
      const result = insights();
      result.watcherInsight = { isToday: true, latest: {
        text: 'Unverified text.', projectId: 'p1', projectName: 'Launch', createdAt,
      } };
      render(dash(), result);
      expect(q('home-watcher-error')?.textContent).toContain('Couldn’t verify');
      expect(q('home-watcher-insight')?.textContent).not.toContain('Unverified text.');
    },
  );

  it('distinguishes an unavailable insights response from a confirmed quiet day', () => {
    render(dash(), null, { watcherInsightFailed: true });
    expect(q('home-watcher-error')?.textContent).toBe('Couldn’t load today’s Watcher insight. No confirmed observation is available.');
    expect(q('home-watcher-quiet')).toBeNull();
  });

  it('greets, gives ONE compact count line, and leads with the running task', () => {
    render(
      dash({ agent: { name: 'Aria', state: 'thinking', active_count: 2, summary: '' },
        in_flight: [{ id: 's1', title: 'Research POS systems', started_at: ago(7), state: 'thinking', progress: 0.5 }] }),
      { ...insights({ finished: [{ id: 'f1', title: 'Weekly scan', projectId: null }], newMemories: 3, quiet: false }, 0) },
      { spend: { totalUsd: 1.42, sessions: 5 } },
    );
    expect(host.textContent).toContain('Good morning, Ines');
    expect(q('home-counts')!.textContent).toBe('2 running · 1 finished lately');
    expect(q('home-agents-running')).toBeNull();
    expect(q('home-briefing-stats')).toBeNull();
    expect(q('home-hero-headline')!.textContent).toBe('Research POS systems');
    expect(q('home-also')!.textContent).toContain('Weekly scan');
    expect(q('home-spend')!.textContent).toContain('$1.42 across 5 sessions');
  });

  it('a running task claims no progress: the dashboard "progress" is elapsed-time arithmetic, so none is shown', () => {
    render(dash({ agent: { name: 'Aria', state: 'thinking', active_count: 1, summary: '' },
      in_flight: [{ id: 's1', title: 'Research POS systems', started_at: ago(7), state: 'thinking', progress: 0.9 }] }), insights());
    expect(q('home-hero-progress')).toBeNull();
    expect(q('home-briefing')!.textContent).not.toMatch(/%|\b90\b|almost done/i);
    expect(q('home-hero-detail')!.textContent).toContain('Started 7m ago');
    expect(q('home-hero-detail')!.textContent).toContain('active within the last 2 minutes');
  });

  it('a decision leads with its reason, scope and consequences in full, never cut', () => {
    render(dash(), insights({}, 1), { decision: decision() });
    const cause = q('home-hero-cause')!.textContent!;
    expect(cause).toBe(decision().summary);
    expect(cause.endsWith('on a fresh machine.')).toBe(true);
    expect(q('home-hero-scope')!.textContent).toContain('Tool: shell');
    expect(q('home-hero-scope')!.textContent).toContain('command: rm -rf build/cache && npm run build -- --production');
    expect(q('home-hero-consequences')!.textContent!.length).toBeGreaterThan(20);
    // nothing in the hero is clamped
    expect(q('home-briefing')!.innerHTML).not.toMatch(/line-clamp|text-overflow/i);
  });

  it('says plainly when no check results are attached, and shows them when they are', () => {
    render(dash(), insights({}, 1), { decision: decision({ goal_id: 'g', project_id: 'p', kind: 'approve_review', summary: null, payload: {} }) });
    expect(q('home-hero-evidence-none')!.textContent).toBe('No check results are attached to this yet.');
    render(dash(), insights({}, 1), {
      decision: decision({ goal_id: 'g', project_id: 'p', kind: 'approve_review', summary: null, payload: {} }),
      evidence: { dispatch: null, digest: { checks_summary: { passed_count: 4, total_count: 4, one_line: 'All 4 automated checks passed (412 tests)' }, verifier_summary: 'The verifier found the change matches the goal.', diff: { files_changed: 3, insertions: 40, deletions: 8, per_file: [] } } as never },
    });
    expect(q('home-hero-evidence')!.textContent).toContain('All 4 automated checks passed (412 tests)');
    expect(q('home-hero-evidence')!.textContent).toContain('3 files changed (+40 / -8)');
    const onReview = vi.fn();
    render(dash(), insights({}, 1), { decision: decision(), onReviewDecision: onReview });
    act(() => host.querySelector<HTMLButtonElement>('[data-testid="home-briefing"] button')!.click());
    expect(onReview).toHaveBeenCalledWith('d1');
  });

  it('only names a recommendation when the data carries one', () => {
    render(dash(), insights({}, 1), { decision: decision() });
    expect(q('home-hero-recommended')).toBeNull();
    render(dash(), insights({}, 1), { decision: decision({ kind: 'choice', payload: { options: [{ id: 'a', label: 'Use Stripe' }, { id: 'b', label: 'Use Square' }], default: 'b' } }) });
    expect(q('home-hero-recommended')!.textContent).toBe('Recommended: Use Square');
  });

  it('when the hub stops answering the hero stops claiming: it says what it last confirmed', () => {
    render(dash({ agent: { name: 'Aria', state: 'thinking', active_count: 1, summary: '' },
      in_flight: [{ id: 's1', title: 'Research POS systems', started_at: ago(7), state: 'thinking', progress: 0.5 }] }), insights(),
    { stale: true, lastOkAt: NOW - 3 * 60_000 });
    expect(q('home-briefing')!.textContent).toContain("Can't confirm");
    expect(q('home-hero-detail')!.textContent).toContain('Last confirmed 3m ago');
    expect(q('home-hero-detail')!.textContent).toContain("can't say whether this is still running");
    render(dash({ in_flight: [{ id: 's1', title: 'T', started_at: ago(7), state: 'thinking', progress: 0.5 }] }), insights(), { stale: true, lastOkAt: NOW - 5_000 });
    expect(q('home-hero-detail')!.textContent).toContain('Last confirmed just now,');
    expect(q('home-hero-detail')!.textContent).not.toContain('just now ago');
    expect(q('home-hero-detail')!.textContent).not.toContain('active within');
  });

  it('a session that left the running list is "no longer active", never "done"', () => {
    render(dash(), insights(), { stopped: { id: 's1', title: 'Research POS systems' } });
    expect(q('home-briefing')!.textContent).toContain('No longer active');
    expect(q('home-hero-detail')!.textContent).toContain('does not say it finished');
    expect(q('home-briefing')!.textContent).not.toMatch(/\bdone\b|completed|success/i);
  });

  it('opens a running session and a finished one', () => {
    render(dash({ agent: { name: 'Aria', state: 'thinking', active_count: 1, summary: '' },
      in_flight: [{ id: 's1', title: 'Research POS systems', started_at: ago(7), state: 'thinking', progress: 0.5 }] }),
    insights({ finished: [{ id: 'f1', title: 'Weekly scan', projectId: null }], quiet: false }));
    act(() => [...host.querySelectorAll<HTMLButtonElement>('[data-testid="home-briefing"] button')].find(b => b.textContent === 'Open')!.click());
    expect(handlers.onOpenSession).toHaveBeenCalledWith('s1');
    const rows = [...host.querySelectorAll<HTMLElement>('[role="button"]')];
    act(() => rows.find(r => r.textContent!.includes('Weekly scan'))!.click());
    expect(handlers.onOpenSession).toHaveBeenCalledWith('f1');
  });

  it('plays the entrance stagger on the first reveal only', () => {
    const d = dash({ agent: { name: 'Aria', state: 'thinking', active_count: 1, summary: '' },
      in_flight: [{ id: 's1', title: 'Fix export', started_at: ago(7), state: 'thinking', progress: 0.5 }] });
    render(d, insights({}, 1));
    expect(q('home-greeting')!.classList.contains('pa-enter')).toBe(true);
    act(() => root.unmount()); root = createRoot(host);
    render(d, insights({}, 1));
    expect(q('home-greeting')!.classList.contains('pa-enter')).toBe(false);
    expect(q('home-briefing')!.closest('.pa-enter')).toBeNull();
  });

  it('the stagger comes from the motion token, not a literal', () => {
    render(dash({ in_flight: [{ id: 's1', title: 'Fix export', started_at: ago(7), state: 'thinking', progress: 0.5 }] }), insights({}, 0));
    const delays = [...host.querySelectorAll<HTMLElement>('.pa-enter')].map(e => e.style.getPropertyValue('--pa-enter-delay'));
    expect(delays.length).toBeGreaterThan(1);
    expect(delays).toContain(`${surfaceMotion.enterStagger}ms`);
  });
});

describe('Home agent top: empty', () => {
  it('collapses the hero and says so plainly when nothing needs you', () => {
    render(dash(), insights(), { attentionGoals: 0 });
    expect(q('home-briefing')).toBeNull();
    expect(q('home-agents-running')).toBeNull();
    expect(q('home-counts')!.textContent).toBe('Nothing needs you right now');
  });

  it('counts parked goals as needing attention instead of claiming all clear', () => {
    render(dash(), insights(), { attentionGoals: 6 });
    expect(q('home-counts')!.textContent).toBe('6 goals need attention');
    expect(q('home-counts')!.textContent).not.toContain('Nothing needs you');
  });

  it('uses the decisions read when it disagrees with stale insights', () => {
    render(dash(), insights({}, 0), { attentionGoals: 0, pendingDecisions: 1 });
    expect(q('home-counts')!.textContent).toBe('1 needs you');
    expect(q('home-counts')!.textContent).not.toContain('Nothing needs you');
  });

  it('uses an open decision row as positive evidence even when its reported count is zero', () => {
    render(dash(), insights({}, 0), { attentionGoals: 0, pendingDecisions: 0, decision: decision() });
    expect(q('home-counts')!.textContent).toBe('1 needs you');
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
    expect(q('home-counts')!.textContent).toBe('1 running');
    expect(q('home-hero-headline')!.textContent).toBe('Fix export');
  });

  it('with nothing known it says nothing and invents no empty state', () => {
    render(dash(), null);
    expect(q('home-counts')).toBeNull();
    expect(q('home-briefing')).toBeNull();
    expect(q('home-empty')).toBeNull();
    expect(q('home-spend')).toBeNull();
  });

  it('does not turn an unavailable attention count into zero', () => {
    render(dash(), insights(), { attentionGoals: null });
    expect(q('home-counts')).toBeNull();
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
