import { describe, expect, it } from 'vitest';
import {
  bucketLabel, councilHeaderLine, councilLine, detectabilityLine, guardrailLine,
  instrumentationLine, metricValue, modelLine, planSummary, spendLine, validationDropLine,
} from './recommendationFormat';
import type { MeasurementPlanView, ReviewSummary } from './growTypes';

function plan(over: Partial<MeasurementPlanView> = {}): MeasurementPlanView {
  return {
    metric: 'bounce_rate',
    dir: 'down',
    baseline: { value: 0.62, denominator: 2000, source: 'D-POWER-bounce' },
    target: 0.55,
    windows: [14, 28],
    notes: [],
    ...over,
  };
}

function review(over: Partial<ReviewSummary> = {}): ReviewSummary {
  return {
    id: 'r1', startedAt: '2026-11-09T10:00:00Z', finishedAt: '2026-11-09T10:02:00Z',
    windowStart: null, windowEnd: null, dataThrough: null, drainStatus: null, drainDetail: null,
    outcome: 'ok', reason: null, supersededCount: 0, mintedCount: 2,
    ...over,
  };
}

describe('the measurement plan in words', () => {
  it('names the metric, its baseline from the diagnosis, the target and the windows', () => {
    expect(planSummary(plan())).toBe(
      'Measures bounce rate, down: 62% [D-POWER-bounce] → 55%, over 14 and 28 days.',
    );
    expect(planSummary(plan({
      metric: 'funnel_step_rate', fromEvent: 'plan_view', toEvent: 'signup_complete',
      dir: 'up', baseline: null, target: null, windows: [],
    }))).toBe('Measures the step plan_view → signup_complete, up.');
    expect(metricValue('conversion_rate', 0.021)).toBe('2.1%');
    expect(metricValue('sessions', 1234.4)).toBe('1,234');
  });

  it('states the guardrail and whether the change can be seen at this traffic', () => {
    expect(guardrailLine(plan({
      guardrail: { metric: 'conversion_rate', event: 'signup_complete', mustNot: 'fall', defaulted: true },
    }))).toBe('Guardrail: conversion rate (signup_complete) must not fall (the default check).');
    expect(detectabilityLine(plan({ detectable: true, mdeRel: 0.06 })))
      .toBe('Detectable at this traffic (the smallest visible change is ±6%).');
    expect(detectabilityLine(plan({ detectable: false, likelyInconclusive: true, mdeRel: 0.75 })))
      .toBe('Likely inconclusive at this traffic (the smallest visible change is ±75%).');
    expect(detectabilityLine(plan({
      detectable: false, proxy: { metric: 'bounce_rate', dir: 'down' }, qualitativeCheck: 'watch 10 replays',
    }))).toBe('Too small to see in the numbers at this traffic; judged by bounce rate, down; checked by: watch 10 replays.');
    expect(detectabilityLine(plan({ detectable: null }))).toBeNull();
  });

  it('says which events are already collected', () => {
    expect(instrumentationLine({
      event: 'plan_view', properties: ['plan'], when: 'when the picker renders', side: 'client', collected: false,
    })).toBe('plan_view (plan) — fire it when the picker renders, client-side · not collected yet');
    expect(instrumentationLine({ event: 'signup_complete', properties: [], collected: true }))
      .toBe('signup_complete · already collected');
  });
});

describe('the Council and the cap', () => {
  it('gives each card its verdict, and says plainly when there was none', () => {
    expect(councilLine({ status: 'agreed', reason: 'the biggest leak', dissent: [], seats: 3 }))
      .toBe('Agreed by the Council (3 seats): the biggest leak');
    expect(councilLine({
      status: 'modified', originalTitle: 'Simplify the plan picker', dissent: [], seats: 2,
    })).toBe('Modified by the Council (2 seats) — was “Simplify the plan picker”');
    expect(councilLine({
      status: 'not_debated', reason: 'Not debated by the Council: the Council is off.', dissent: [], seats: 0,
    })).toBe('Not debated by the Council: the Council is off.');
    expect(councilLine(null)).toBeNull();
  });

  it('puts the model, the spend against the cap and the Council in the header', () => {
    const r = review({
      model: 'anthropic/claude-opus-5-5', spendUsd: 0.1834, capUsd: 1,
      council: {
        status: 'debated', chair: 'anthropic/claude-opus-5-5',
        seats: [
          { provider: 'anthropic', model: 'claude-sonnet-5', round1: 'ok' },
          { provider: 'openai', model: 'gpt-6', round1: 'ok' },
          { provider: 'google', model: 'gemini-3', round1: 'error' },
        ],
        dropped: [{ id: 'A2', verdict: 'drop', reason: 'cosmetic', dissent: [] }],
      },
    });
    expect(modelLine(r)).toBe('Analyst: anthropic/claude-opus-5-5');
    expect(spendLine(r)).toBe('Spent $0.18 of the $1.00 cap');
    expect(councilHeaderLine(r)).toBe(
      'Debated by the Council: 2 seats, chaired by anthropic/claude-opus-5-5; 1 candidate not agreed.',
    );
    expect(councilHeaderLine(review({
      council: { status: 'not_debated', reason: 'the $0.10 left of this review’s cap cannot seat two members and a chair' },
    }))).toBe('Not debated by the Council: the $0.10 left of this review’s cap cannot seat two members and a chair.');
    expect(spendLine(review())).toBeNull();
  });

  it('breaks down what validation dropped', () => {
    expect(validationDropLine(review({
      validation: {
        parsed: true, proposed: 5, kept: 2, droppedMalformed: 0, droppedBadEvidence: 1,
        droppedBadCitation: 2, droppedNoMeasurement: 0, refsRemoved: 1, flaggedInconclusive: 0,
        notes: [], batched: 0, overCap: 0,
      },
    }))).toBe('1 cited no diagnosis finding that exists, 2 cited no play the playbook holds');
    expect(bucketLabel('conversion')).toBe('Activation / conversion');
  });
});
