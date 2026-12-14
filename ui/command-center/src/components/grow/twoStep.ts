/**
 * Measure first, then change — the card's half of `growth::two_step`.
 *
 * An action whose main metric reads an event the site does not send yet used
 * to ship its change and that tracking together, so "did it help?" could only
 * come out inconclusive. Such an action now takes two steps: the tracking
 * first (no product change), then — once the new events have been arriving
 * for a week and give the plan's minimum sample — the change, measured against
 * that before-reading. Every figure here is the server's; these helpers only
 * decide which words and which controls a card shows.
 */

import { isRateMetric } from './growthWindows';
import type { ActionIdentity, MeasureFirstView, TwoStepView } from './growTypes';

/** Where a two-step action has got to, as the stepper shows it. */
export type TwoStepStage =
  | 'step1' // step 1 started: the tracking is being added
  | 'arriving' // step 1 shipped: the events are building a before-reading
  | 'ready' // the before-reading is frozen: the change may start
  | 'changing' // step 2 started: the change is being built
  | 'measuring' // the change shipped: phase 4's windows are open
  | 'verdict' // judged
  | 'ended'; // the tracking never arrived

export function twoStepStage(identity: ActionIdentity | null | undefined): TwoStepStage | null {
  const two = identity?.tracking?.twoStep;
  if (!identity || !two) return null;
  if (two.phase === 'not_measurable') return 'ended';
  // Shipped is read from the verification, not the record's own label: that
  // label is the last thing written, and a reopened change (verification
  // withdrawn) is being built again whatever the record last said.
  if (identity.verifiedAt) {
    return identity.status === 'judged' ? 'verdict' : 'measuring';
  }
  switch (two.phase) {
    case 'accruing': return 'arriving';
    case 'baseline_ready': return 'ready';
    case 'change_started':
    case 'shipped': return 'changing';
    default: return 'step1';
  }
}

/** What the card's prompt block and controls are for right now. */
export type CardFlow = 'one_step' | 'step1' | 'waiting' | 'step2' | 'ended';

export function cardFlow(args: {
  /** The server's hint on a suggestion not yet started. */
  hint: MeasureFirstView | null | undefined;
  /** The owner ticked "Ship together". */
  shipTogether: boolean;
  stage: TwoStepStage | null;
}): CardFlow {
  const { hint, shipTogether, stage } = args;
  if (hint && hint.events.length > 0) return shipTogether ? 'one_step' : 'step1';
  switch (stage) {
    case 'step1': return 'step1';
    case 'arriving': return 'waiting';
    case 'ready':
    case 'changing': return 'step2';
    case 'ended': return 'ended';
    default: return 'one_step';
  }
}

/** The stepper's four stops. */
export const TWO_STEP_STOPS = ['Tracking', 'Before-reading', 'Change', 'Verdict'] as const;

export type StopState = 'done' | 'current' | 'todo' | 'failed';

export function stopStates(stage: TwoStepStage): StopState[] {
  switch (stage) {
    case 'step1': return ['current', 'todo', 'todo', 'todo'];
    case 'arriving': return ['done', 'current', 'todo', 'todo'];
    case 'ready':
    case 'changing': return ['done', 'done', 'current', 'todo'];
    case 'measuring': return ['done', 'done', 'done', 'current'];
    case 'verdict': return ['done', 'done', 'done', 'done'];
    case 'ended': return ['done', 'failed', 'todo', 'todo'];
  }
}

/** How "Ship together" is labelled, before and after Start. */
export const SHIP_TOGETHER_LABEL =
  'No before-reading: the main metric can’t be judged; guardrails still are.';

/** `“a”, “b”` — event names as a sentence lists them. */
export function eventNames(events: string[]): string {
  return events.map((e) => `“${e}”`).join(', ');
}

/** `Aug 5` for a `YYYY-MM-DD` day or an RFC 3339 instant, in UTC. */
function day(iso: string | null | undefined): string | null {
  if (!iso) return null;
  const at = new Date(iso.length === 10 ? `${iso}T00:00:00Z` : iso);
  return Number.isNaN(at.getTime())
    ? null
    : at.toLocaleDateString(undefined, { month: 'short', day: 'numeric', timeZone: 'UTC' });
}

function approx(n: number): string {
  return Math.round(n).toLocaleString();
}

/** The one sentence under the stepper: what is happening, and what comes
 *  next. */
export function twoStepCaption(stage: TwoStepStage, two: TwoStepView, metric: string): string {
  const names = eventNames(two.events);
  switch (stage) {
    case 'step1':
      return `Step 1 of 2: add tracking for ${names}. The change itself waits until there is a before-reading.`;
    case 'arriving': {
      if (!two.arrivingFrom) {
        const by = day(two.givesUpOn);
        return `Step 1 shipped. Waiting for ${names} to arrive`
          + (by ? ` — if nothing has by ${by}, this ends “not measurable”.` : '.');
      }
      const minDays = two.minDays ?? 7;
      const toGo = two.daysToGo ?? 0;
      let text = `Step 1 shipped. ${names} arriving: ${(two.eventsSoFar ?? 0).toLocaleString()} so far, `
        + `${Math.min(two.daysArriving ?? 0, minDays)} of ${minDays} days`
        + (toGo > 0 ? ` (${toGo} to go).` : '.');
      const sample = two.sample;
      if (sample && !sample.met) {
        const unit = isRateMetric(metric) ? 'sessions' : 'events';
        const by = day(two.readyBy);
        text += ` Sample so far ≈${approx(sample.per28Days)} ${unit} per 28 days`
          + (sample.neededPer28Days
            ? `; ≈${approx(sample.neededPer28Days)} needed to see a ${Math.round(sample.neededRel * 100)}% change`
            : '')
          + (by ? `. The before-reading is frozen by ${by} either way.` : '.');
      }
      return text;
    }
    case 'ready': {
      const from = day(two.arrivingFrom);
      return 'Step 2 of 2: ship the change.'
        + (from ? ` Before-reading frozen from ${from}.` : ' The before-reading is frozen.')
        + (two.belowMinimumSample
          ? ' It is below the minimum sample, so the main metric will likely read inconclusive.'
          : '');
    }
    case 'changing': {
      const started = day(two.step2StartedAt);
      return `Step 2 of 2: the change is being built${started ? ` (started ${started})` : ''}. `
        + 'Verify it once it ships; measurement starts the day after.';
    }
    case 'measuring':
      return 'The change shipped. It is measured against the step-1 before-reading.';
    case 'verdict':
      return 'Measured against the step-1 before-reading.';
    case 'ended': {
      const reason = (two.endedReason ?? '').replace(/^tracking never arrived:\s*/i, '');
      return `Tracking never arrived${reason ? `: ${reason}` : ''}. There was no before-reading, so nothing could be judged.`;
    }
  }
}
