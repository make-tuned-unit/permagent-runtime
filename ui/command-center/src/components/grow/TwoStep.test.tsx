/**
 * @vitest-environment jsdom
 *
 * Measure first, then change. An action whose main metric reads an event the
 * site does not send yet ships that tracking first (step 1, no product
 * change), waits for a before-reading, and only then ships the change (step
 * 2). These pin what the card says and offers at each stage, the step-1
 * prompt's contents, and that "Ship together" keeps the one-step flow.
 */

import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

import { parseRequestBody } from '../../test/parseRequestBody';

const { apiFetch } = vi.hoisted(() => ({ apiFetch: vi.fn<typeof import('../../lib/api').apiFetch>() }));

vi.mock('../../lib/api', () => ({
  apiFetch,
  getApiBaseUrl: vi.fn(() => 'http://localhost:1234'),
}));

import { ActionCard } from './ActionCard';
import { ActionVerify } from './ActionVerify';
import { TrackingRail } from './TrackingRail';
import { TwoStepStepper } from './TwoStepStepper';
import { GrowResults } from './GrowResults';
import { NEVER_SHIPPED_LABEL, groupByVerdict, type GrowthResultRow } from './growthResults';
import { codingAgentDirective, instrumentationDirective } from './codingAgentDirective';
import {
  SHIP_TOGETHER_LABEL,
  cardFlow,
  stopStates,
  twoStepCaption,
  twoStepStage,
} from './twoStep';
import { getThemedColors } from '../../styles/tokens';
import type { ActionIdentity, GrowthAction, TrackingView, TwoStepView } from './growTypes';
import type { Project } from '../projects/types';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const colors = getThemedColors();

const project: Project = {
  id: 'p1', slug: 'p1', name: 'Evntally', description: '', status: 'active',
  rootPath: null, siteUrl: null, repoUrl: null, tags: [], metadataJson: {},
  createdAt: '2026-08-01T00:00:00Z', updatedAt: '2026-08-01T00:00:00Z',
  lastOpenedAt: '2026-08-01T00:00:00Z',
};

const STEP1_PROMPT = 'Step 1 of 2: add measurement only. Make no product or behaviour change.\n\n'
  + 'Events to add:\n- `plan_selected` — fire it when a plan is chosen\n';
const CHANGE_PROMPT = 'In this repo, collapse the plan picker to two plans.\n\nThe tracking for '
  + '`plan_selected` was added in step 1 and is already arriving.';

function two(overrides: Partial<TwoStepView> = {}): TwoStepView {
  return {
    phase: 'instrumenting',
    events: ['plan_selected'],
    step1Prompt: STEP1_PROMPT,
    changePrompt: CHANGE_PROMPT,
    minDays: 7,
    daysToGo: 7,
    eventsSoFar: 0,
    ...overrides,
  };
}

function tracking(stepper: TwoStepView | null, overrides: Partial<TrackingView> = {}): TrackingView {
  return {
    metric: 'conversion_rate:plan_selected',
    metricLabel: 'conversion to plan_selected',
    dir: 'up',
    startedAt: '2026-08-01T09:00:00Z',
    frozenAtStart: false,
    twoStep: stepper,
    ...overrides,
  };
}

function identity(overrides: Partial<ActionIdentity> = {}): ActionIdentity {
  return {
    id: 'act-1',
    status: 'in_progress',
    targetMetric: 'conversion_rate:plan_selected',
    targetDir: 'up',
    verifiedBy: null,
    verifiedAt: null,
    outcomes: [],
    startedAt: '2026-08-01T09:00:00Z',
    tracking: tracking(two()),
    ...overrides,
  };
}

function action(id: ActionIdentity | null, overrides: Partial<GrowthAction> = {}): GrowthAction {
  return {
    evidenceStatus: 'verified',
    actionMode: 'implementation',
    title: 'Simplify the plan picker',
    evidence: '1,200 sessions reach /pricing; 3% pick a plan',
    recommendation: 'Collapse the plan picker to two plans',
    steps: ['Remove the third tier'],
    artifactKind: 'prompt',
    artifact: 'In this repo, collapse the plan picker to two plans.',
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

function button(label: string): HTMLButtonElement {
  const found = Array.from(container.querySelectorAll('button')).find((b) => b.textContent?.includes(label));
  expect(found, `no button "${label}"`).toBeTruthy();
  return found as HTMLButtonElement;
}

function maybeButton(label: string): HTMLButtonElement | undefined {
  return Array.from(container.querySelectorAll('button')).find((b) => b.textContent?.includes(label));
}

function prompt(): string {
  return container.querySelector('pre')?.textContent ?? '';
}

function statusPosts(): unknown[] {
  return apiFetch.mock.calls
    .filter(([u]) => u.includes('/status'))
    .map(([, init]) => parseRequestBody(init));
}

describe('the stage a two-step action is at', () => {
  it('is read from the server phase, with the verification winning once the change shipped', () => {
    expect(twoStepStage(identity({ tracking: tracking(null) }))).toBeNull();
    expect(twoStepStage(identity())).toBe('step1');
    expect(twoStepStage(identity({ tracking: tracking(two({ phase: 'accruing' })) }))).toBe('arriving');
    expect(twoStepStage(identity({ tracking: tracking(two({ phase: 'baseline_ready' })) }))).toBe('ready');
    expect(twoStepStage(identity({ tracking: tracking(two({ phase: 'change_started' })) }))).toBe('changing');
    // Verified before the record's own label caught up: shipped all the same.
    expect(twoStepStage(identity({
      status: 'verified', verifiedAt: '2026-08-15T14:00:00Z',
      tracking: tracking(two({ phase: 'change_started' })),
    }))).toBe('measuring');
    expect(twoStepStage(identity({
      status: 'judged', verifiedAt: '2026-08-15T14:00:00Z', tracking: tracking(two({ phase: 'shipped' })),
    }))).toBe('verdict');
    // Reopened: the verification was withdrawn, so the change is being built again.
    expect(twoStepStage(identity({ status: 'suggested', tracking: tracking(two({ phase: 'shipped' })) })))
      .toBe('changing');
    expect(twoStepStage(identity({ status: 'judged', tracking: tracking(two({ phase: 'not_measurable' })) })))
      .toBe('ended');
  });

  it('lights the stepper stop by stop', () => {
    expect(stopStates('step1')).toEqual(['current', 'todo', 'todo', 'todo']);
    expect(stopStates('arriving')).toEqual(['done', 'current', 'todo', 'todo']);
    expect(stopStates('ready')).toEqual(['done', 'done', 'current', 'todo']);
    expect(stopStates('measuring')).toEqual(['done', 'done', 'done', 'current']);
    expect(stopStates('verdict')).toEqual(['done', 'done', 'done', 'done']);
    expect(stopStates('ended')).toEqual(['done', 'failed', 'todo', 'todo']);
  });

  it('decides the prompt the card offers: step 1, nothing yet, step 2, or the one-step prompt', () => {
    const hint = { events: ['plan_selected'], metricLabel: 'conversion to plan_selected', step1Prompt: STEP1_PROMPT };
    expect(cardFlow({ hint, shipTogether: false, stage: null })).toBe('step1');
    expect(cardFlow({ hint, shipTogether: true, stage: null })).toBe('one_step');
    expect(cardFlow({ hint: null, shipTogether: false, stage: 'step1' })).toBe('step1');
    expect(cardFlow({ hint: null, shipTogether: false, stage: 'arriving' })).toBe('waiting');
    expect(cardFlow({ hint: null, shipTogether: false, stage: 'ready' })).toBe('step2');
    expect(cardFlow({ hint: null, shipTogether: false, stage: 'changing' })).toBe('step2');
    expect(cardFlow({ hint: null, shipTogether: false, stage: 'ended' })).toBe('ended');
    expect(cardFlow({ hint: null, shipTogether: false, stage: null })).toBe('one_step');
  });
});

describe('the caption under the stepper', () => {
  const metric = 'conversion_rate:plan_selected';

  it('says step 1 waits, then counts arrivals and the days to go', () => {
    expect(twoStepCaption('step1', two(), metric))
      .toBe('Step 1 of 2: add tracking for “plan_selected”. The change itself waits until there is a before-reading.');
    expect(twoStepCaption('arriving', two({ phase: 'accruing', givesUpOn: '2026-08-17' }), metric))
      .toBe('Step 1 shipped. Waiting for “plan_selected” to arrive — if nothing has by Aug 17, this ends “not measurable”.');
    expect(twoStepCaption('arriving', two({
      phase: 'accruing', arrivingFrom: '2026-08-05', eventsSoFar: 64, daysArriving: 4, daysToGo: 3,
    }), metric)).toBe('Step 1 shipped. “plan_selected” arriving: 64 so far, 4 of 7 days (3 to go).');
  });

  it('names the sample the before-reading still lacks, and when it is frozen anyway', () => {
    const caption = twoStepCaption('arriving', two({
      phase: 'accruing', arrivingFrom: '2026-08-05', eventsSoFar: 9, daysArriving: 14, daysToGo: 0,
      readyBy: '2026-09-02',
      sample: { days: 14, value: 0.1, denominator: 140, per28Days: 280, neededRel: 0.25, neededPer28Days: 2504, met: false },
    }), metric);
    expect(caption).toContain('9 so far, 7 of 7 days.');
    expect(caption).toContain('Sample so far ≈280 sessions per 28 days; ≈2,504 needed to see a 25% change.');
    expect(caption).toContain('frozen by Sep 2 either way');
  });

  it('says when step 2 may start, and how an ended action ended', () => {
    expect(twoStepCaption('ready', two({ phase: 'baseline_ready', arrivingFrom: '2026-08-05' }), metric))
      .toBe('Step 2 of 2: ship the change. Before-reading frozen from Aug 5.');
    expect(twoStepCaption('ready', two({ phase: 'baseline_ready', belowMinimumSample: true }), metric))
      .toContain('below the minimum sample');
    expect(twoStepCaption('ended', two({
      phase: 'not_measurable',
      endedReason: 'tracking never arrived: `plan_selected` has not fired in the 14 days since step 1 shipped (2026-08-03)',
    }), metric)).toBe(
      'Tracking never arrived: `plan_selected` has not fired in the 14 days since step 1 shipped (2026-08-03). '
      + 'There was no before-reading, so nothing could be judged.',
    );
  });
});

describe('the step-1 prompt', () => {
  it('carries the tracking brief and no product change', () => {
    const a = action(identity());
    const directive = instrumentationDirective({
      projectName: 'Evntally', projectRoot: '/src/evntally', projectSlug: 'evntally',
      action: a, prompt: STEP1_PROMPT, events: ['plan_selected'],
    });
    expect(directive).toContain('Step 1 of 2: add tracking for `plan_selected`');
    expect(directive).toContain('measurement-only task');
    expect(directive).toContain(STEP1_PROMPT.trim());
    expect(directive).toContain('GROW_ACTION_DONE act-1');
    for (const change of [a.title, a.recommendation, a.artifact!, ...a.steps, a.evidence]) {
      expect(directive, `"${change}" leaked into step 1`).not.toContain(change);
    }
    // The one-step prompt does carry the change — the difference is the point.
    expect(codingAgentDirective({ projectName: 'Evntally', action: a })).toContain(a.recommendation);
  });
});

describe('the stepper', () => {
  it('renders each stage on the card and in the Tracking rail', async () => {
    const stages: [Partial<ActionIdentity>, string][] = [
      [{}, 'step1'],
      [{ tracking: tracking(two({ phase: 'accruing', arrivingFrom: '2026-08-05', eventsSoFar: 12, daysArriving: 2, daysToGo: 5 })) }, 'arriving'],
      [{ tracking: tracking(two({ phase: 'baseline_ready', arrivingFrom: '2026-08-05' })) }, 'ready'],
      [{ status: 'verified', verifiedAt: '2026-08-15T14:00:00Z', verifiedBy: 'git', tracking: tracking(two({ phase: 'shipped' })) }, 'measuring'],
      [{ status: 'judged', verifiedAt: '2026-08-15T14:00:00Z', verifiedBy: 'git', tracking: tracking(two({ phase: 'shipped' })) }, 'verdict'],
    ];
    for (const [overrides, stage] of stages) {
      await act(async () => { root.render(<TwoStepStepper identity={identity(overrides)} colors={colors} />); });
      const el = container.querySelector('[data-testid="two-step"]') as HTMLElement;
      expect(el?.dataset.stage).toBe(stage);
      expect(Array.from(el.querySelectorAll('li')).map((li) => li.textContent))
        .toEqual(['Tracking', 'Before-reading', 'Change', 'Verdict']);
    }
    await act(async () => {
      root.render(<TrackingRail identity={identity({ tracking: tracking(two({ phase: 'accruing' })) })} colors={colors} />);
    });
    expect(container.querySelector('[data-testid="two-step"]')?.getAttribute('data-stage')).toBe('arriving');
    expect(text('two-step-caption')).toContain('Waiting for “plan_selected” to arrive');
    // No stepper on a one-step action.
    await act(async () => {
      root.render(<TrackingRail identity={identity({ tracking: tracking(null) })} colors={colors} />);
    });
    expect(container.querySelector('[data-testid="two-step"]')).toBeNull();
  });
});

describe('the card at each step', () => {
  const hint = { events: ['plan_selected'], metricLabel: 'conversion to plan_selected', step1Prompt: STEP1_PROMPT };
  const suggestion = () => action(identity({ status: 'suggested', startedAt: null, tracking: null }), { measureFirst: hint });

  it('offers step 1 by default', async () => {
    await act(async () => {
      root.render(<ActionCard project={project} action={suggestion()} colors={colors} lane="actions" onChanged={() => {}} />);
    });
    expect(text('action-measure-first')).toBe(
      'Measure first. Step 1 of 2: add tracking for “plan_selected”. The change itself waits until there is a before-reading.',
    );
    expect(container.textContent).toContain('Step 1 of 2 · Prompt for your coding agent');
    expect(prompt()).toContain('Step 1 of 2: add tracking for `plan_selected`');
    expect(prompt()).not.toContain('Collapse the plan picker');

    // Default Start: the server makes it two steps.
    await act(async () => { button('Start').click(); });
    expect(statusPosts()).toEqual([{ status: 'in_progress' }]);
  });

  it('ships together — the one-step prompt, labelled, and said at Start — only when ticked', async () => {
    await act(async () => {
      root.render(<ActionCard project={project} action={suggestion()} colors={colors} lane="actions" onChanged={() => {}} />);
    });
    const box = container.querySelector('[data-testid="ship-together"] button[role="switch"][aria-label="Ship together instead (one step)"]') as HTMLButtonElement;
    expect(box.getAttribute('aria-checked')).toBe('false');
    await act(async () => { box.click(); });
    expect(box.getAttribute('aria-checked')).toBe('true');
    expect(text('action-measure-first')).toBe(`Ship together. ${SHIP_TOGETHER_LABEL}`);
    expect(container.textContent).not.toContain('Step 1 of 2 · Prompt');
    expect(prompt()).toContain('Collapse the plan picker');
    await act(async () => { button('Start').click(); });
    expect(statusPosts()).toEqual([{ status: 'in_progress', shipTogether: true }]);
  });

  it('keeps today’s flow for an action that needs no new tracking', async () => {
    const plain = action(identity({ status: 'suggested', startedAt: null, tracking: null }));
    await act(async () => {
      root.render(<ActionCard project={project} action={plain} colors={colors} lane="actions" onChanged={() => {}} />);
    });
    expect(container.querySelector('[data-testid="action-measure-first"]')).toBeNull();
    expect(container.querySelector('[data-testid="ship-together"]')).toBeNull();
    expect(container.querySelector('[data-testid="two-step"]')).toBeNull();
    expect(prompt()).toContain('Collapse the plan picker');
    await act(async () => { button('Start').click(); });
    expect(statusPosts()).toEqual([{ status: 'in_progress' }]);
  });

  it('holds the change while the tracking builds a before-reading', async () => {
    const accruing = action(identity({
      tracking: tracking(two({ phase: 'accruing', arrivingFrom: '2026-08-05', eventsSoFar: 30, daysArriving: 3, daysToGo: 4 })),
    }));
    await act(async () => {
      root.render(<ActionCard project={{ ...project, rootPath: '/src/evntally' }} action={accruing} colors={colors} lane="actions" onChanged={() => {}} />);
    });
    expect(text('two-step-caption')).toBe('Step 1 shipped. “plan_selected” arriving: 30 so far, 3 of 7 days (4 to go).');
    expect(text('prompt-waits')).toContain('The change waits');
    expect(button('Send').disabled).toBe(true);
    expect(button('Copy').disabled).toBe(true);
    expect(text('verify-waits')).toContain('Nothing to verify yet');
    expect(maybeButton('I did this')).toBeUndefined();
    expect(maybeButton('Start step 2')).toBeUndefined();
  });

  it('offers step 2 with the change prompt once the before-reading is frozen', async () => {
    const ready = action(identity({ tracking: tracking(two({ phase: 'baseline_ready', arrivingFrom: '2026-08-05' })) }));
    await act(async () => {
      root.render(<ActionCard project={project} action={ready} colors={colors} lane="actions" onChanged={() => {}} />);
    });
    expect(text('two-step-caption')).toBe('Step 2 of 2: ship the change. Before-reading frozen from Aug 5.');
    expect(container.textContent).toContain('Step 2 of 2 · Prompt for your coding agent');
    expect(prompt()).toContain('collapse the plan picker to two plans');
    expect(prompt()).toContain('was added in step 1');
    expect(button('The change shipped — start measuring')).toBeTruthy();
    await act(async () => { button('Start step 2').click(); });
    expect(statusPosts()).toEqual([{ status: 'in_progress', step: 2 }]);
  });

  it('verifies step 1 against the code, not the change', async () => {
    await act(async () => {
      root.render(<ActionVerify projectId="p1" action={action(identity())} colors={colors} onChanged={() => {}} />);
    });
    expect(container.textContent).toContain('Step 1 adds tracking only');
    expect(button('Step 1 shipped — check the tracking')).toBeTruthy();
    expect(maybeButton('I did this')).toBeUndefined();
  });

  it('says an ended action ended, with its reason', async () => {
    const ended = action(identity({
      status: 'judged',
      tracking: tracking(two({ phase: 'not_measurable', endedReason: 'tracking never arrived: `plan_selected` has not fired' })),
      outcomes: [{
        windowDays: 28, verdict: 'not_measurable', deltaPct: null, confounders: [], judgedAt: '2026-08-17T03:00:00Z',
        rationale: 'Not measurable: tracking never arrived: `plan_selected` has not fired in the 14 days since step 1 shipped.',
      }],
    }));
    await act(async () => {
      root.render(<ActionCard project={project} action={ended} colors={colors} lane="tracking" onChanged={() => {}} />);
    });
    expect(container.querySelector('[data-testid="two-step"]')?.getAttribute('data-stage')).toBe('ended');
    expect(text('verify-waits')).toContain('Not measurable: tracking never arrived');
    expect(text('action-verdict-badge')).toContain('Not measurable');
  });

  it('labels a shipped-together action as having no before-reading', async () => {
    await act(async () => {
      root.render(<TrackingRail
        identity={identity({ tracking: tracking(null, { shipTogether: ['plan_selected'] }) })}
        colors={colors}
      />);
    });
    expect(text('tracking-ship-together')).toBe(
      `Shipped together with its tracking (“plan_selected”). ${SHIP_TOGETHER_LABEL}`,
    );
  });
});

describe('Results: tracking that never arrived', () => {
  function row(id: string, verdict: string | null, extra: Partial<GrowthResultRow> = {}): GrowthResultRow {
    return {
      actionId: id, projectId: 'p1', projectName: 'Evntally', title: `Action ${id}`,
      category: 'conversion', status: verdict ? 'judged' : 'measuring', verdict, deltaPct: null,
      windowDays: verdict ? 28 : null, judgedAt: verdict ? '2026-09-10' : null,
      targetMetric: 'conversion_rate:plan_selected', targetDir: 'up', ...extra,
    };
  }

  it('is grouped apart from a change that shipped but could not be judged', () => {
    const g = groupByVerdict([
      row('shipped', 'not_measurable'),
      row('never', 'not_measurable', { notShipped: true }),
      row('won', 'helped', { deltaPct: 0.2 }),
    ]);
    expect(g.notMeasurable.map((r) => r.actionId)).toEqual(['shipped']);
    expect(g.neverShipped.map((r) => r.actionId)).toEqual(['never']);
    expect(g.helped.map((r) => r.actionId)).toEqual(['won']);
  });

  it('is shown under its own label, never as taken, and the fleet line splits the two', async () => {
    apiFetch.mockResolvedValue({
      project: {
        projectId: 'p1', name: 'Evntally', segmentLabel: 'app', implemented: 2, measuring: 0,
        judged: 2, helped: 1, hindered: 0, noEffect: 0, inconclusive: 0,
        notMeasurable: 2, trackingNeverArrived: 1, started: 0,
        actions: [
          row('won', 'helped', { deltaPct: 0.2 }),
          row('shipped', 'not_measurable'),
          row('never', 'not_measurable', { notShipped: true }),
        ],
      },
      fleet: {
        projects: 1, helped: 1, hindered: 0, noEffect: 0, inconclusive: 0,
        notMeasurable: 2, trackingNeverArrived: 1,
        calibration: null, categories: [], recent: [], trend: [], byProject: [],
      },
    });
    await act(async () => { root.render(<GrowResults project={project} colors={colors} />); });
    await act(async () => { await Promise.resolve(); await Promise.resolve(); });
    const history = text('results-history');
    expect(history).toContain('1 not measurable (shipped, but the events they needed never arrived)');
    expect(history).toContain('1 tracking never arrived; the change was not shipped');
    expect(text('history-not-measurable')).toContain('Action shipped');
    expect(text('history-not-measurable')).not.toContain('Action never');
    expect(text('history-never-shipped')).toContain(`${NEVER_SHIPPED_LABEL} · 1`);
    expect(text('history-never-shipped')).toContain('Action never');
    // The tally's "Taken" is the server's implemented count, which excludes it.
    expect(text('results-tally')).toContain('Taken2');
    expect(text('fleet-not-measurable')).toBe(
      'Not measurable: 1 shipped but could not be judged · 1 tracking never arrived; the change was not shipped.',
    );
  });

  it('still shows the history when a never-shipped action is the only one', async () => {
    apiFetch.mockResolvedValue({
      project: {
        projectId: 'p1', name: 'Evntally', segmentLabel: 'app', implemented: 0, measuring: 0,
        judged: 0, helped: 0, hindered: 0, noEffect: 0, inconclusive: 0,
        notMeasurable: 1, trackingNeverArrived: 1, started: 0,
        actions: [row('never', 'not_measurable', { notShipped: true })],
      },
      fleet: {
        projects: 1, helped: 0, hindered: 0, noEffect: 0, inconclusive: 0,
        notMeasurable: 1, trackingNeverArrived: 1,
        calibration: null, categories: [], recent: [], trend: [], byProject: [],
      },
    });
    await act(async () => { root.render(<GrowResults project={project} colors={colors} />); });
    await act(async () => { await Promise.resolve(); await Promise.resolve(); });
    expect(text('history-never-shipped')).toContain('Action never');
    expect(container.textContent).toContain(NEVER_SHIPPED_LABEL);
  });
});
