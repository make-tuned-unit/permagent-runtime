/**
 * Phase 3's recommendation fields, in words.
 *
 * Every Grow action now carries the diagnosis findings it rests on, the
 * research plays it follows, how it will be measured, the events that
 * measurement needs, and what the Council made of it; the review header says
 * which model ran, what it cost against the cap, and whether the Council sat.
 * These are the sentences the card and the header show. Pure, so the copy is
 * tested without rendering.
 */

import type {
  CouncilVerdict, InstrumentationItem, MeasurementPlanView, ReviewSummary,
} from './growTypes';

const METRIC_LABELS: Record<string, string> = {
  pageviews: 'pageviews',
  sessions: 'sessions',
  aeo_visits: 'answer-engine visits',
  bounce_rate: 'bounce rate',
  conversion_rate: 'conversion rate',
  funnel_step_rate: 'funnel step rate',
  retention_d7: 'day-7 retention',
  event_count: 'event count',
  qualitative: 'a qualitative check',
};

const RATES = new Set(['bounce_rate', 'conversion_rate', 'funnel_step_rate', 'retention_d7']);

/** "conversion rate (signup_complete)". */
export function metricLabel(metric: string, event?: string | null): string {
  const label = METRIC_LABELS[metric] ?? metric.replace(/_/g, ' ');
  return event ? `${label} (${event})` : label;
}

/** A metric's value as a person reads it: a rate as a percentage. */
export function metricValue(metric: string, value: number): string {
  if (RATES.has(metric)) {
    const pct = value * 100;
    return `${pct < 10 ? pct.toFixed(1) : pct.toFixed(0)}%`;
  }
  return Math.round(value).toLocaleString('en-US');
}

/** "Measures bounce rate, down: 62% [D-POWER-bounce] → 55%, over 14 and 28 days." */
export function planSummary(plan: MeasurementPlanView): string {
  const what = plan.metric === 'funnel_step_rate' && plan.fromEvent && plan.toEvent
    ? `the step ${plan.fromEvent} → ${plan.toEvent}`
    : metricLabel(plan.metric, plan.event);
  const dir = plan.dir ? `, ${plan.dir}` : '';
  const scope = plan.scope ? ` on ${plan.scope}` : '';
  let movement = '';
  if (plan.baseline && plan.target != null) {
    movement = `: ${metricValue(plan.metric, plan.baseline.value)}`
      + `${plan.baseline.source ? ` [${plan.baseline.source}]` : ''}`
      + ` → ${metricValue(plan.metric, plan.target)}`;
  } else if (plan.baseline) {
    movement = `: from ${metricValue(plan.metric, plan.baseline.value)}`
      + `${plan.baseline.source ? ` [${plan.baseline.source}]` : ''}`;
  } else if (plan.target != null) {
    movement = `: target ${metricValue(plan.metric, plan.target)}`;
  }
  const windows = plan.windows.length > 0
    ? `, over ${plan.windows.join(' and ')} days`
    : '';
  return `Measures ${what}${scope}${dir}${movement}${windows}.`;
}

/** "Guardrail: conversion rate (signup_complete) must not fall." */
export function guardrailLine(plan: MeasurementPlanView): string | null {
  const g = plan.guardrail;
  if (!g) return null;
  return `Guardrail: ${metricLabel(g.metric, g.event)} must not ${g.mustNot}`
    + `${g.defaulted ? ' (the default check)' : ''}.`;
}

/** Whether the change can be seen at this traffic, and if not, how it is judged. */
export function detectabilityLine(plan: MeasurementPlanView): string | null {
  const floor = plan.mdeRel != null ? ` (the smallest visible change is ±${Math.round(plan.mdeRel * 100)}%)` : '';
  if (plan.detectable === true) return `Detectable at this traffic${floor}.`;
  const parts: string[] = [];
  if (plan.likelyInconclusive) {
    parts.push(`Likely inconclusive at this traffic${floor}`);
  } else if (plan.detectable === false) {
    parts.push(`Too small to see in the numbers at this traffic${floor}`);
  }
  if (plan.proxy) parts.push(`judged by ${metricLabel(plan.proxy.metric)}, ${plan.proxy.dir}`);
  if (plan.qualitativeCheck) parts.push(`checked by: ${plan.qualitativeCheck}`);
  return parts.length > 0 ? `${parts.join('; ')}.` : null;
}

/** "plan_view (plan) — fire it when the plan picker renders · not collected yet". */
export function instrumentationLine(item: InstrumentationItem): string {
  const props = item.properties.length > 0 ? ` (${item.properties.join(', ')})` : '';
  const when = item.when ? ` — fire it ${item.when}` : '';
  const side = item.side ? `, ${item.side}-side` : '';
  return `${item.event}${props}${when}${side} · ${item.collected ? 'already collected' : 'not collected yet'}`;
}

/** The card's one-line Council verdict, always on screen. */
export function councilLine(council: CouncilVerdict | null | undefined): string | null {
  if (!council) return null;
  const seats = council.seats > 0 ? ` (${council.seats} seats)` : '';
  switch (council.status) {
    case 'agreed':
      return `Agreed by the Council${seats}${council.reason ? `: ${council.reason}` : ''}`;
    case 'modified':
      return `Modified by the Council${seats}`
        + `${council.originalTitle ? ` — was “${council.originalTitle}”` : ''}`
        + `${council.reason ? `: ${council.reason}` : ''}`;
    default:
      return council.reason ?? 'Not debated by the Council.';
  }
}

const usd = (n: number) => `$${n.toFixed(2)}`;

/** "Spent $0.18 of the $1.00 cap". */
export function spendLine(review: ReviewSummary | null | undefined): string | null {
  if (!review || review.spendUsd == null || review.capUsd == null) return null;
  return `Spent ${usd(review.spendUsd)} of the ${usd(review.capUsd)} cap`;
}

/** "Analyst: anthropic/claude-opus-5-5". */
export function modelLine(review: ReviewSummary | null | undefined): string | null {
  return review?.model ? `Analyst: ${review.model}` : null;
}

/** Whether the Council took part in the last review, in one sentence. */
export function councilHeaderLine(review: ReviewSummary | null | undefined): string | null {
  const council = review?.council;
  if (!council) return null;
  if (council.status === 'debated') {
    const seats = council.seats?.filter((s) => s.round1 === 'ok').length ?? 0;
    const dropped = council.dropped?.length ?? 0;
    return `Debated by the Council: ${seats} seat${seats === 1 ? '' : 's'}`
      + `${council.chair ? `, chaired by ${council.chair}` : ''}`
      + `${dropped > 0 ? `; ${dropped} candidate${dropped === 1 ? '' : 's'} not agreed` : ''}.`;
  }
  const why = (council.reason ?? 'the Council did not sit').replace(/\.$/, '');
  return `Not debated by the Council: ${why}.`;
}

/** "3 had no diagnosis finding behind them, 1 cited no real play". */
export function validationDropLine(review: ReviewSummary | null | undefined): string | null {
  const v = review?.validation;
  if (!v) return null;
  const parts = [
    v.droppedBadEvidence > 0 ? `${v.droppedBadEvidence} cited no diagnosis finding that exists` : null,
    v.droppedBadCitation > 0 ? `${v.droppedBadCitation} cited no play the playbook holds` : null,
    v.droppedNoMeasurement > 0 ? `${v.droppedNoMeasurement} had no measurement plan` : null,
    v.droppedMalformed > 0 ? `${v.droppedMalformed} were incomplete` : null,
  ].filter(Boolean);
  return parts.length > 0 ? parts.join(', ') : null;
}

const BUCKET_LABELS: Record<string, string> = {
  traffic: 'Traffic',
  conversion: 'Activation / conversion',
  retention: 'Retention',
  measurement: 'Measurement',
};

export function bucketLabel(bucket: string | null | undefined): string | null {
  if (!bucket) return null;
  return BUCKET_LABELS[bucket] ?? bucket;
}

const QUESTION_LABELS: Record<string, string> = {
  drop_off: 'Where users drop off',
  conversion: 'Why conversion is where it is',
  user_issues: 'What users run into',
  stickiness: 'What limits stickiness',
};

/** The heading for one of the analyst's answers to the owner's four questions. */
export function questionLabel(question: string): string {
  return QUESTION_LABELS[question] ?? question.replace(/_/g, ' ');
}
