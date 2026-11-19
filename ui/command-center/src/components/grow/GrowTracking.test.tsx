/**
 * @vitest-environment jsdom
 *
 * Phase 4: every Grow action is self-measuring. Once the owner sends or
 * starts it, the card shows what is tracked — the baseline frozen at Start,
 * when it shipped, whether the events it reads are arriving — and once judged,
 * whether it helped or hindered, with the change ± its band and any guardrail
 * that breached. Results answers "did Grow's advice work?" at a glance.
 *
 * Rendered directly (TrackingRail, ActionVerify, ActionCard, GrowResults), so
 * the assertions are about what reaches the screen.
 */

import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

const { apiFetch } = vi.hoisted(() => ({ apiFetch: vi.fn() }));

vi.mock('../../lib/api', () => ({
  apiFetch,
  getApiBaseUrl: vi.fn(() => 'http://localhost:1234'),
}));

import { TrackingRail } from './TrackingRail';
import { ActionVerify } from './ActionVerify';
import { ActionCard } from './ActionCard';
import { GrowResults } from './GrowResults';
import {
  formatChange,
  isRateMetric,
  metricLabel,
  metricValue,
  settledVerdict,
  windowProgress,
} from './growthWindows';
import { groupByVerdict, type GrowthResultRow } from './growthResults';
import { getThemedColors } from '../../styles/tokens';
import type { ActionIdentity, GrowthAction, TrackingView } from './growTypes';
import type { Project } from '../projects/types';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const colors = getThemedColors();

const project: Project = {
  id: 'p1', slug: 'p1', name: 'Evntally', description: '', status: 'active',
  rootPath: null, siteUrl: null, repoUrl: null, tags: [], metadataJson: {},
  createdAt: '2026-08-01T00:00:00Z', updatedAt: '2026-08-01T00:00:00Z',
  lastOpenedAt: '2026-08-01T00:00:00Z',
};

function tracking(overrides: Partial<TrackingView> = {}): TrackingView {
  return {
    metric: 'conversion_rate:signup_complete',
    metricLabel: 'conversion to signup_complete',
    dir: 'up',
    scope: 'sessions viewing /signup',
    startedAt: '2026-11-09T10:00:00Z',
    baselineFrozenAt: '2026-11-09T10:00:00Z',
    frozenAtStart: true,
    baseline: {
      windowDays: 28, start: '2026-10-12', end: '2026-11-09', value: 0.1, denominator: 560,
    },
    guardrails: [{ metric: 'bounce_rate', label: 'bounce_rate', mustNot: 'rise', defaulted: true }],
    events: [{ event: 'signup_complete', newWithChange: false, count: 0 }],
    ...overrides,
  };
}

function identity(overrides: Partial<ActionIdentity> = {}): ActionIdentity {
  return {
    id: 'act-1',
    status: 'in_progress',
    targetMetric: 'conversion_rate:signup_complete',
    targetDir: 'up',
    verifiedBy: null,
    verifiedAt: null,
    outcomes: [],
    startedAt: '2026-11-09T10:00:00Z',
    tracking: tracking(),
    ...overrides,
  };
}

function action(id: ActionIdentity | null, overrides: Partial<GrowthAction> = {}): GrowthAction {
  return {
    evidenceStatus: 'verified',
    actionMode: 'implementation',
    title: 'Shorten the signup form',
    evidence: '560 sessions reach /signup; 10% finish',
    recommendation: 'Cut the form to email and password',
    steps: [],
    artifactKind: 'none',
    artifact: null,
    category: 'conversion',
    impact: 'high',
    confidence: 'medium',
    identity: id,
    ...overrides,
  };
}

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  apiFetch.mockReset();
  apiFetch.mockResolvedValue({});
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

function text(testId: string): string {
  return container.querySelector(`[data-testid="${testId}"]`)?.textContent ?? '';
}

describe('the vocabulary', () => {
  it('names every metric string the backend pre-registers', () => {
    expect(metricLabel('conversion_rate:signup_complete')).toBe('conversion to signup_complete');
    expect(metricLabel('funnel_step_rate:checkout_started>order_completed'))
      .toBe('checkout_started → order_completed step rate');
    expect(metricLabel('retention_d7')).toBe('day-7 retention');
    expect(metricLabel('event_count:cta_clicked')).toBe('cta_clicked events');
    expect(metricLabel('conversion_rate:js_error')).toBe('sessions with a script error');
    expect(metricLabel('bounce_rate')).toBe('bounce rate');
    expect(metricLabel('something_new')).toBe('something_new');
    expect(isRateMetric('conversion_rate:x')).toBe(true);
    expect(isRateMetric('event_count:x')).toBe(false);
    expect(metricValue('conversion_rate:x', 0.024)).toBe('2.4%');
    expect(metricValue('bounce_rate', 0.62)).toBe('62%');
    expect(formatChange(0.25, [0.1, 0.4])).toBe('+25% (+10% to +40%)');
    expect(formatChange(null)).toBeNull();
  });

  it('reads windows from the server pivot, and retention from 14 days', () => {
    const shipped = identity({
      verifiedBy: 'git', verifiedAt: '2026-11-09T12:00:00Z',
      tracking: tracking({ measuringFrom: '2026-11-10' }),
    });
    const progress = windowProgress(shipped, new Date('2026-11-18T00:00:00Z'));
    expect(progress.map((w) => w.days)).toEqual([7, 14, 28]);
    expect(progress[0].dueAt?.toISOString()).toBe('2026-11-17T00:00:00.000Z');
    expect(progress[0].state).toBe('due');
    const retention = windowProgress(identity({
      targetMetric: 'retention_d7', tracking: tracking({ metric: 'retention_d7' }),
    }));
    expect(retention.map((w) => w.days)).toEqual([14, 28]);
    expect(settledVerdict(identity())).toBeNull();
  });
});

describe('the tracking rail', () => {
  it('shows a started action as tracked from Start, before it ships', async () => {
    await act(async () => { root.render(<TrackingRail identity={identity()} colors={colors} />); });
    expect(text('tracking-started')).toContain('baseline frozen at Start');
    expect(text('tracking-baseline')).toContain('before: 10% of 560 sessions over 28 days');
    expect(text('tracking-shipped')).toContain('Not shipped yet');
    expect(text('tracking-guardrails')).toContain('bounce rate (must not rise)');
    expect(container.textContent).toContain('sessions viewing /signup');
  });

  it('says it is waiting for an event, and when it shipped relative to Start', async () => {
    const shipped = identity({
      status: 'verified', verifiedBy: 'git', verifiedAt: '2026-11-14T12:00:00Z',
      tracking: tracking({
        shippedAt: '2026-11-14T12:00:00Z',
        measuringFrom: '2026-11-15',
        startGapDays: 5,
        finalWindowCloses: '2026-12-13',
        waitingFor: ['signup_complete'],
        events: [{ event: 'signup_complete', newWithChange: true, arriving: false, count: 0 }],
      }),
    });
    await act(async () => { root.render(<TrackingRail identity={shipped} colors={colors} />); });
    expect(text('tracking-shipped')).toContain('5 days after Start');
    expect(text('tracking-shipped')).toContain('Final reading due');
    expect(text('tracking-waiting')).toContain('Waiting for “signup_complete” to arrive');
    expect(text('tracking-waiting')).toContain('not measurable');
    // The windows still render once it has shipped.
    expect(container.textContent).toContain('7-day');
  });

  it('says plainly when an action cannot be measured automatically', async () => {
    const qual = identity({
      targetMetric: null, targetDir: null,
      tracking: { metric: '', metricLabel: '', dir: '', frozenAtStart: false,
        startedAt: '2026-11-09T10:00:00Z',
        notMeasurable: 'Not measured automatically: its plan is a qualitative check.' },
    });
    await act(async () => { root.render(<TrackingRail identity={qual} colors={colors} />); });
    expect(text('tracking-not-measurable')).toContain('qualitative check');
  });
});

describe('the verdict', () => {
  it('shows the change ± its band and names the breached guardrail', async () => {
    const judged = identity({
      status: 'judged', verifiedBy: 'git', verifiedAt: '2026-08-11T12:00:00Z',
      outcomes: [{
        windowDays: 28, verdict: 'hindered', deltaPct: 0.25, intervalPct: [0.1, 0.4],
        rationale: 'conversion to signup_complete went 10.0% to 12.5% over 28 days (+25%). But the guardrail bounce rate rose.',
        confounders: [], judgedAt: '2026-09-10T03:00:00Z', primaryVerdict: 'helped',
        guardrails: [{
          metric: 'bounce_rate', label: 'bounce_rate', mustNot: 'rise', before: 0.5, after: 0.7,
          deltaPct: 0.4, thresholdPct: 0.08, breached: true, informative: true,
        }],
      }],
    });
    await act(async () => {
      root.render(<ActionVerify projectId="p1" action={action(judged)} colors={colors} onChanged={() => {}} />);
    });
    expect(container.textContent).toContain('conversion to signup_complete should go up');
    expect(text('outcome-change')).toBe('+25% (+10% to +40%)');
    expect(text('outcome-guardrail-breach')).toContain('bounce rate rose 50% → 70%');
    expect(text('outcome-guardrail-breach')).toContain('“helped”');
  });

  it("offers the plan's own event metric when the action has no prediction yet", async () => {
    const bare = identity({ status: 'suggested', targetMetric: null, targetDir: null, tracking: null });
    const planned = action(bare, {
      measurementPlan: {
        metric: 'conversion_rate', event: 'signup_complete', windows: [14, 28], notes: [],
        trackedMetric: 'conversion_rate:signup_complete', trackedDir: 'up',
      },
    });
    await act(async () => {
      root.render(<ActionVerify projectId="p1" action={planned} colors={colors} onChanged={() => {}} />);
    });
    const select = container.querySelector('select[aria-label="Target metric"]') as HTMLSelectElement;
    const options = Array.from(select.options).map((o) => [o.value, o.textContent]);
    expect(options).toContainEqual(['conversion_rate:signup_complete', 'conversion to signup_complete']);
  });
});

describe('the card', () => {
  it('leads a judged card with helped or hindered', async () => {
    const judged = identity({
      status: 'judged', verifiedBy: 'git', verifiedAt: '2026-08-11T12:00:00Z',
      outcomes: [
        { windowDays: 7, verdict: 'inconclusive', deltaPct: 0.3, rationale: 'r', confounders: [], judgedAt: '2026-08-19' },
        { windowDays: 28, verdict: 'helped', deltaPct: 0.12, rationale: 'r', confounders: [], judgedAt: '2026-09-10' },
      ],
    });
    await act(async () => {
      root.render(<ActionCard project={project} action={action(judged)} colors={colors} lane="tracking" onChanged={() => {}} />);
    });
    expect(text('action-verdict-badge')).toBe('Helped +12%');
  });

  it('warns before shipping on pages already being measured', async () => {
    const suggested = action(identity({ status: 'suggested', tracking: null, startedAt: null }), {
      overlap: [{ actionId: 'a2', title: 'Social proof on signup', until: '2026-12-08', scope: 'sessions viewing /signup' }],
    });
    await act(async () => {
      root.render(<ActionCard project={project} action={suggested} colors={colors} lane="actions" onChanged={() => {}} />);
    });
    expect(text('action-overlap')).toContain('Measuring “Social proof on signup” on the same pages until');
    expect(text('action-overlap')).toContain('shipping this now will confound both');
    expect(container.querySelector('[data-testid="tracking-state"]')).toBeNull();
  });

  it('shows what a started action is tracked on, on the Actions lane', async () => {
    await act(async () => {
      root.render(<ActionCard project={project} action={action(identity())} colors={colors} lane="actions" onChanged={() => {}} />);
    });
    expect(container.querySelector('[data-testid="tracking-state"]')).not.toBeNull();
    expect(text('tracking-started')).toContain('baseline frozen at Start');
  });
});

describe('results', () => {
  function row(id: string, verdict: string | null, deltaPct: number | null): GrowthResultRow {
    return {
      actionId: id, projectId: 'p1', projectName: 'Evntally', title: `Action ${id}`,
      category: 'conversion', status: verdict ? 'judged' : 'measuring', verdict, deltaPct,
      windowDays: verdict ? 28 : null, judgedAt: verdict ? '2026-09-10' : null,
      targetMetric: 'conversion_rate:signup_complete', targetDir: 'up',
    };
  }

  it('groups judged actions by what they did', () => {
    const g = groupByVerdict([
      row('a', 'helped', 0.2), row('b', 'hindered', -0.1), row('c', 'no_effect', 0.01),
      row('d', 'not_measurable', null), row('e', 'inconclusive', 0.4), row('f', null, null),
    ]);
    expect([g.helped.length, g.hindered.length, g.noChange.length, g.notMeasurable.length, g.undecided.length])
      .toEqual([1, 1, 1, 1, 1]);
  });

  it("answers whether Grow's advice worked, with its own predictions graded", async () => {
    apiFetch.mockResolvedValue({
      project: {
        projectId: 'p1', name: 'Evntally', segmentLabel: 'app', implemented: 4, measuring: 0,
        judged: 4, helped: 1, hindered: 1, noEffect: 1, inconclusive: 0, notMeasurable: 1, started: 2,
        actions: [row('a', 'helped', 0.2), row('b', 'hindered', -0.1), row('c', 'no_effect', 0.01),
          row('d', 'not_measurable', null)],
      },
      fleet: {
        projects: 1, helped: 1, hindered: 1, noEffect: 1, inconclusive: 0, notMeasurable: 1,
        calibration: {
          overall: { key: 'all', kind: 'all', n: 3, meanPredicted: 0.15, meanObserved: 0.03, within: 1, factor: 0.71 },
          categories: [{ key: 'conversion', kind: 'category', n: 3, meanPredicted: 0.15, meanObserved: 0.03, within: 1, factor: 0.71 }],
          plays: [],
        },
        categories: [], recent: [], trend: [], byProject: [],
      },
    });
    await act(async () => { root.render(<GrowResults project={project} colors={colors} />); });
    await act(async () => { await Promise.resolve(); await Promise.resolve(); });
    expect(text('results-history')).toContain('1 helped · 1 hindered · 1 no detectable change');
    expect(text('results-history')).toContain('1 not measurable');
    expect(text('history-helped')).toContain('Action a');
    expect(text('history-hindered')).toContain('Action b');
    expect(text('history-no-change')).toContain('Action c');
    expect(text('results-calibration')).toContain('+15% predicted on average, +3% measured; 1 of 3');
    expect(text('results-calibration')).toContain('conversion ×0.71');
  });
});
