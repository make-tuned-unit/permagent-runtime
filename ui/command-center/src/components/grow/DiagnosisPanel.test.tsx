/**
 * @vitest-environment jsdom
 *
 * The Diagnosis panel: the evidence a review read, by bucket, with the
 * bottleneck named — and the goal control, which overrides Grow's inference
 * without ever being a step the panel waits on.
 */

import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import React from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

import { parseRequestBody } from '../../test/parseRequestBody';

const { apiFetch } = vi.hoisted(() => ({ apiFetch: vi.fn<typeof import('../../lib/api').apiFetch>() }));

vi.mock('../../lib/api', () => ({
  apiFetch,
  getApiBaseUrl: vi.fn(() => 'http://localhost:1234'),
}));

import { DiagnosisPanel, goalLine } from './DiagnosisPanel';
import { GrowActions } from './GrowActions';
import { getThemedColors } from '../../styles/tokens';
import type { Diagnosis, GrowthGoalView } from './growTypes';
import type { Project } from '../projects/types';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const colors = getThemedColors();

function diagnosis(over: Partial<Diagnosis> = {}): Diagnosis {
  return {
    version: 1,
    windowStart: '2026-10-12T14:00:00.000Z',
    windowEnd: '2026-11-09T14:00:00.000Z',
    priorStart: '2026-09-14T14:00:00.000Z',
    dataThrough: '2026-11-09T13:58:00.000Z',
    sessions: 2202,
    priorSessions: 828,
    goal: { event: 'signup_complete', source: 'inferred', confidence: 'medium', conversions: 39 },
    bottleneck: {
      bucket: 'conversion',
      rule: 'R4_conversion_concentrated',
      summary: 'One funnel step loses most of the people who start it.',
      evidence: ['D-FUNNEL-signup-2', 'D-TREND-conversion'],
      secondary: ['traffic'],
    },
    findings: [
      {
        key: 'D-TREND-sessions', bucket: 'traffic', title: 'Sessions, last 28 days vs the 28 before',
        detail: '2,202 sessions vs 828 before: +166%.', plays: [], opportunity: null, blocking: false,
      },
      {
        key: 'D-FUNNEL-signup-2', bucket: 'conversion', title: 'Biggest drop in the signup funnel',
        detail: 'Of 88 sessions at `signup_view`, 39 reached `signup_complete`.', plays: ['QUAL-SESSION-REPLAY'],
        opportunity: 49, blocking: false,
      },
      {
        key: 'D-GATE-identity', bucket: 'measurement', title: 'Retention not measurable',
        detail: 'Retention not measurable: the visitor hash rotates daily, so returning visitors cannot be recognised across days. Send `identify`.',
        plays: ['MEAS-IDENTITY-FOR-RETENTION'], opportunity: null, blocking: false,
      },
    ],
    power: [
      { key: 'D-POWER-conversion', metric: 'conversion_rate:signup_complete', scope: 'site', n: 2202, baseline: 0.018, mdeRel: 0.62 },
      { key: 'D-POWER-entry', metric: 'bounce_rate', scope: 'entry /tiny', n: 12, baseline: 0.9, mdeRel: null },
    ],
    omitted: 2,
    ...over,
  };
}

const inferred: GrowthGoalView = {
  event: 'signup_complete', source: 'inferred', confidence: 'medium', alternatives: [], inferredAt: '2026-11-09T14:00:00Z',
};

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  apiFetch.mockReset();
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

function button(text: string): HTMLButtonElement {
  const found = Array.from(container.querySelectorAll('button')).find((b) => b.textContent?.includes(text));
  expect(found, `no button matching "${text}"`).toBeTruthy();
  return found as HTMLButtonElement;
}

async function render(ui: React.ReactElement) {
  await act(async () => root.render(ui));
}

describe('the diagnosis panel', () => {
  it('names the bottleneck bucket, its summary, and what else limits growth', async () => {
    await render(<DiagnosisPanel projectId="p1" diagnosis={diagnosis()} goal={inferred} colors={colors} onChanged={() => {}} />);
    const line = container.querySelector('[data-testid="diagnosis-bottleneck"]')?.textContent ?? '';
    expect(line).toContain('Bottleneck: Activation / conversion');
    expect(line).toContain('One funnel step loses most');
    expect(line).toContain('Also limiting: Traffic.');
    expect(container.textContent).toContain('Oct 12 – Nov 9 vs the 28 days before');
  });

  it('groups findings by the four buckets, marks the bottleneck, and keeps every key', async () => {
    await render(<DiagnosisPanel projectId="p1" diagnosis={diagnosis()} goal={inferred} colors={colors} onChanged={() => {}} />);
    const conversion = container.querySelector('[data-testid="diagnosis-bucket-conversion"]') as HTMLDetailsElement;
    expect(conversion.open).toBe(false);
    expect(conversion.querySelector('summary')?.textContent).toBe('Activation / conversion (1) · bottleneck');
    expect(conversion.textContent).toContain('D-FUNNEL-signup-2');
    expect(container.querySelector('[data-testid="diagnosis-bucket-traffic"] summary')?.textContent)
      .toBe('Traffic (1)');
    expect(container.querySelector('[data-testid="diagnosis-bucket-measurement"]')?.textContent)
      .toContain('Retention not measurable: the visitor hash rotates daily');
  });

  it('explains an empty bucket instead of leaving it blank', async () => {
    await render(<DiagnosisPanel projectId="p1" diagnosis={diagnosis()} goal={inferred} colors={colors} onChanged={() => {}} />);
    expect(container.querySelector('[data-testid="diagnosis-bucket-retention"]')?.textContent)
      .toContain('Not measurable yet: the site sends no user id');
  });

  it('says conversion is not diagnosable when there is no goal', async () => {
    const noGoal = diagnosis({
      goal: { event: null, source: null, confidence: null, conversions: 0 },
      findings: [],
    });
    await render(<DiagnosisPanel projectId="p1" diagnosis={noGoal} goal={{ ...inferred, event: null, confidence: 'none' }} colors={colors} onChanged={() => {}} />);
    expect(container.querySelector('[data-testid="diagnosis-goal"]')?.textContent)
      .toContain('Goal: none found — conversion cannot be diagnosed');
    expect(container.querySelector('[data-testid="diagnosis-bucket-conversion"]')?.textContent)
      .toContain('Not diagnosable yet: no conversion goal event');
  });

  it('states the power floor, including when nothing is detectable', async () => {
    await render(<DiagnosisPanel projectId="p1" diagnosis={diagnosis()} goal={inferred} colors={colors} onChanged={() => {}} />);
    const power = container.querySelector('[data-testid="diagnosis-power"]')?.textContent ?? '';
    expect(power).toContain('a change under 62% will not show in your numbers');
    expect(power).toContain('bounce rate (entry /tiny): no change is detectable at this volume');
  });

  it('describes who chose the goal', () => {
    expect(goalLine(inferred)).toBe('Goal: signup_complete · inferred, medium confidence');
    expect(goalLine({ ...inferred, source: 'owner' })).toBe('Goal: signup_complete · chosen by you');
    expect(goalLine(null)).toContain('none found');
  });
});

describe('overriding the goal', () => {
  const candidates = {
    goal: inferred,
    candidates: [
      { event: 'recipe_view', sessions: 900, goalLike: false },
      { event: 'signup_complete', sessions: 39, goalLike: true },
      { event: 'newsletter_subscribed', sessions: 12, goalLike: true },
    ],
  };

  it('lists outcome-like events first and posts the owner’s choice', async () => {
    const onChanged = vi.fn();
    apiFetch.mockImplementation((_url: string, opts?: { method?: string }) =>
      Promise.resolve(opts?.method === 'POST' ? { goal: { ...inferred, event: 'newsletter_subscribed', source: 'owner' }, candidates: [] } : candidates));
    await render(<DiagnosisPanel projectId="p1" diagnosis={diagnosis()} goal={inferred} colors={colors} onChanged={onChanged} />);
    // Nothing is fetched or asked until the owner chooses to change it.
    expect(apiFetch).not.toHaveBeenCalled();

    await act(async () => { button('Change goal').click(); });
    const select = container.querySelector('select[aria-label="Goal event"]') as HTMLSelectElement;
    const values = Array.from(select.options).map((o) => o.value).filter(Boolean);
    expect(values).toEqual(['signup_complete', 'newsletter_subscribed', 'recipe_view']);

    await act(async () => {
      select.value = 'newsletter_subscribed';
      select.dispatchEvent(new Event('change', { bubbles: true }));
    });
    await act(async () => { button('Use this goal').click(); });

    const post = apiFetch.mock.calls.find(([, o]) => o?.method === 'POST');
    expect(post?.[0]).toBe('/api/projects/p1/growth-goal');
    expect(parseRequestBody(post?.[1])).toEqual({ event: 'newsletter_subscribed' });
    expect(onChanged).toHaveBeenCalled();
  });

  it('hands an owner’s choice back to Grow', async () => {
    apiFetch.mockResolvedValue(candidates);
    const owner = { ...inferred, source: 'owner' };
    await render(<DiagnosisPanel projectId="p1" diagnosis={diagnosis()} goal={owner} colors={colors} onChanged={() => {}} />);
    await act(async () => { button('Change goal').click(); });
    await act(async () => { button('Let Grow choose').click(); });
    const post = apiFetch.mock.calls.find(([, o]) => o?.method === 'POST');
    expect(parseRequestBody(post?.[1])).toEqual({ event: null });
  });

  it('shows the server’s refusal and stays open', async () => {
    apiFetch.mockImplementation((_url: string, opts?: { method?: string }) =>
      opts?.method === 'POST'
        ? Promise.reject(new Error('That is not an event name a site can send'))
        : Promise.resolve(candidates));
    await render(<DiagnosisPanel projectId="p1" diagnosis={diagnosis()} goal={inferred} colors={colors} onChanged={() => {}} />);
    await act(async () => { button('Change goal').click(); });
    await act(async () => { button('Use this goal').click(); });
    expect(container.textContent).toContain('That is not an event name a site can send');
    expect(container.querySelector('select[aria-label="Goal event"]')).toBeTruthy();
  });
});

describe('on the board', () => {
  const project: Project = {
    id: 'p1', slug: 'p1', name: 'GetLadle', description: '', status: 'active',
    rootPath: null, siteUrl: null, repoUrl: null, tags: [], metadataJson: {},
    createdAt: '2026-08-01T00:00:00Z', updatedAt: '2026-08-01T00:00:00Z',
    lastOpenedAt: '2026-08-01T00:00:00Z',
  };

  it('shows the last review’s diagnosis above the actions, with the goal', async () => {
    apiFetch.mockImplementation((url: string) => {
      if (url.includes('/growth-actions')) {
        return Promise.resolve({
          actions: [], tracking: [], archived: [], dismissed: [],
          generatedAt: null, reason: null, periodDays: 28,
          droppedForNoTarget: 0, droppedAsRestatement: 0, droppedAsAlreadyPresent: 0,
          generating: false,
          lastReview: {
            id: 'rev-1', startedAt: '2026-11-09T14:00:00Z', finishedAt: '2026-11-09T14:01:00Z',
            windowStart: '2026-10-12T14:00:00Z', windowEnd: '2026-11-09T14:00:00Z',
            dataThrough: '2026-11-09T13:58:00Z', drainStatus: 'drained', drainDetail: null,
            outcome: 'ok', reason: null, supersededCount: 0, mintedCount: 0,
            bottleneck: 'conversion', diagnosis: diagnosis(),
          },
          goal: inferred,
        });
      }
      return Promise.resolve({ moves: [], wins: [], signal: { posts: 0, shipped: 0, activeGoals: 0, daysSinceLastPost: null } });
    });
    await render(<GrowActions project={project} colors={colors} />);
    for (let i = 0; i < 3; i++) await act(async () => { await Promise.resolve(); });
    const panel = container.querySelector('[data-testid="diagnosis-panel"]');
    expect(panel).toBeTruthy();
    expect(panel?.textContent).toContain('Bottleneck: Activation / conversion');
    expect(panel?.textContent).toContain('Goal: signup_complete · inferred, medium confidence');
  });
});
