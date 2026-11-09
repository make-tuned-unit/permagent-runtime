/**
 * The pure rules of the action → verify → measure loop: what a verdict is
 * called, how a change was confirmed, when a window closes, and what a metric
 * value reads as.
 *
 * Split out of GrowView.tsx (R9). No JSX and no fetches — every one of these is
 * a fact about the backend's own vocabulary (metrics.rs, growth_actions.rs), so
 * they live where the cards, the rail and the verify control can all reach the
 * same copy. Two copies of `categoryColor` drifting apart is the kind of
 * difference a reader would read as meaning.
 */

import type { ThemeColors } from '../../styles/tokens';
import type { ActionIdentity, ActionOutcome } from './growTypes';

/** The closed set an action may pre-register against (metrics.rs:41-47). Kept
 *  in the same order and spelling the backend parses, so a select can only ever
 *  produce a value `TargetMetric::parse` accepts. */
export const TARGET_METRICS: { value: string; label: string }[] = [
  { value: 'pageviews', label: 'pageviews' },
  { value: 'sessions', label: 'sessions' },
  { value: 'aeo_visits', label: 'answer-engine visits' },
  { value: 'bounce_rate', label: 'bounce rate' },
];

/**
 * A pre-registered metric in words, for every string the backend accepts —
 * the four traffic metrics and the event-carrying ones phase 4 added
 * (`conversion_rate:signup_complete`, `funnel_step_rate:a>b`, `retention_d7`,
 * `event_count:cta_clicked`). An unknown string is shown as itself rather
 * than hidden: a claim the card cannot name is still the claim.
 */
export function metricLabel(metric: string | null | undefined): string {
  if (!metric) return '';
  const fixed = TARGET_METRICS.find((m) => m.value === metric);
  if (fixed) return fixed.label;
  if (metric === 'retention_d7') return 'day-7 retention';
  const colon = metric.indexOf(':');
  if (colon > 0) {
    const head = metric.slice(0, colon);
    const rest = metric.slice(colon + 1);
    // The script-error guardrail is a session share, not a conversion.
    if (head === 'conversion_rate' && rest === 'js_error') return 'sessions with a script error';
    if (head === 'conversion_rate') return `conversion to ${rest}`;
    if (head === 'event_count') return `${rest} events`;
    if (head === 'funnel_step_rate') {
      const [from, to] = rest.split('>');
      return to ? `${from} → ${to} step rate` : metric;
    }
  }
  return metric;
}

/** Is this metric a rate in [0,1] (rendered as a percentage)? */
export function isRateMetric(metric: string | null | undefined): boolean {
  if (!metric) return false;
  return metric === 'bounce_rate'
    || metric === 'retention_d7'
    || metric.startsWith('conversion_rate:')
    || metric.startsWith('funnel_step_rate:');
}

/**
 * Verdict → label and colour.
 *
 * `inconclusive` is the one case that must NOT be tinted like a problem. The
 * proposal makes it the expected outcome at this traffic — "≲100 views/week —
 * per-project verdicts stay `inconclusive` essentially always" — and states the
 * rule directly: "It must be the visually neutral default, not a sad grey
 * state, or there is pressure to manufacture verdicts"
 * (docs/proposals/grow-action-outcome-loop.md:46-48, :173-175). So it borrows
 * the same `textMuted` the body copy uses rather than `danger` or a dimmer grey
 * than the settled `no_effect`.
 */
export function verdictMeta(verdict: string, colors: ThemeColors): { label: string; color: string } {
  switch (verdict) {
    case 'helped': return { label: 'Helped', color: colors.success };
    case 'hindered': return { label: 'Hindered', color: colors.danger };
    case 'no_effect': return { label: 'No detectable change', color: colors.textDim };
    case 'confounded': return { label: 'Overlapped another change', color: colors.textDim };
    case 'not_measurable': return { label: 'Not measurable', color: colors.textDim };
    default: return { label: 'Not enough data to say', color: colors.textMuted };
  }
}

/**
 * How the change was confirmed, in words that say what was actually checked.
 *
 * The proposal's requirement, and the reason `verified_by` is a column at all:
 * "'Verified from a commit' and 'you told me so' are different claims and must
 * not look identical" (proposal:107-109). `checked` drives the styling apart as
 * well as the wording — self-attestation gets a dashed rule and the warning
 * tint, so the two are distinguishable at a glance and not only on a careful
 * read.
 */
export function verifiedByMeta(how: string | null | undefined): { label: string; checked: boolean } {
  switch (how) {
    case 'git': return { label: 'Verified from a commit in this project’s repo', checked: true };
    case 'content': return { label: 'Verified on the live page', checked: true };
    case 'event': return { label: 'Verified from a traffic source that was not there before', checked: true };
    case 'self': return { label: 'You told me it landed — your word, not a check', checked: false };
    default: return { label: 'Not verified', checked: false };
  }
}

/**
 * When a window can first be judged.
 *
 * The pivot is the day AFTER verification, and the window completes once `days`
 * have fully elapsed from it (`pivot_date` at metrics.rs:156-157,
 * `window_is_complete` at :191-192). Rendering the date is what stops an empty
 * outcome list reading as "it found nothing" when the truth is "it is not due
 * yet".
 */
export function windowDueAt(verifiedAt: string | null, days: number): Date | null {
  if (!verifiedAt) return null;
  const at = new Date(verifiedAt);
  if (Number.isNaN(at.getTime())) return null;
  const due = new Date(at);
  due.setUTCDate(due.getUTCDate() + 1 + days);
  return due;
}

/** The measurement windows, in the order and spelling the sweep uses
 *  (`metrics.rs` WINDOW_DAYS). The Tracking view walks all three; anything that
 *  shows only the first tells the user a 28-day verdict is not coming. */
export const WINDOW_DAYS = [7, 14, 28];
/** The shortest window is 7 days (metrics.rs WINDOW_DAYS), the longest 28. */
export const FIRST_WINDOW_DAYS = WINDOW_DAYS[0];
export const FINAL_WINDOW_DAYS = WINDOW_DAYS[WINDOW_DAYS.length - 1];

/** Where one measurement window has got to.
 *
 *  `judged` — the sweep has written an outcome for it.
 *  `due`    — the window has fully elapsed but no outcome exists yet (the sweep
 *             runs nightly, so this is a real and honest state, not an error).
 *  `open`   — still accumulating; `dueAt` says when it closes.
 */
export type WindowState = 'judged' | 'due' | 'open';

export interface WindowProgress {
  days: number;
  state: WindowState;
  dueAt: Date | null;
  outcome: ActionOutcome | null;
}

/**
 * How far through the 7/14/28-day windows an action is.
 *
 * Derived here rather than sent by the server because every input is already on
 * the wire — `verifiedAt` and the outcomes — and a second source for the same
 * fact is a second thing that can disagree with the sweep. The boundary is the
 * same one `metrics::window_is_complete` uses: the pivot is the day AFTER
 * verification, and the window closes once `days` have fully elapsed from it.
 */
export function windowProgress(
  identity: ActionIdentity,
  now: Date = new Date(),
): WindowProgress[] {
  // Day-7 retention has no 7-day reading: its cohort needs a week of
  // follow-up inside the window (metrics.rs `min_window_days`).
  const metric = identity.tracking?.metric ?? identity.targetMetric ?? '';
  const windows = metric === 'retention_d7' ? WINDOW_DAYS.filter((d) => d >= 14) : WINDOW_DAYS;
  // The after-windows start on the server's own pivot when it is on the wire.
  const pivot = identity.tracking?.measuringFrom
    ? new Date(`${identity.tracking.measuringFrom}T00:00:00Z`)
    : null;
  return windows.map((days) => {
    const outcome = identity.outcomes.find((o) => o.windowDays === days) ?? null;
    const dueAt = pivot && !Number.isNaN(pivot.getTime())
      ? new Date(pivot.getTime() + days * 86_400_000)
      : windowDueAt(identity.verifiedAt, days);
    const state: WindowState = outcome
      ? 'judged'
      : dueAt && dueAt.getTime() <= now.getTime()
        ? 'due'
        : 'open';
    return { days, state, dueAt, outcome };
  });
}

/** A metric value in the units the metric is actually in. A bounce rate is a
 *  proportion in [0,1] and rendering it as "0.99" beside a pageview count reads
 *  as a broken number rather than as 99%. */
export function metricValue(metric: string, value: number): string {
  if (isRateMetric(metric)) {
    // Conversion rates live in single digits, where "2%" hides a half-point.
    const pct = value * 100;
    return `${pct > 0 && pct < 10 ? pct.toFixed(1) : pct.toFixed(0)}%`;
  }
  return value.toLocaleString(undefined, { maximumFractionDigits: 1 });
}

/** " of 220 sessions": what a rate rests on, in its own unit. Empty for a
 *  count, whose value IS its denominator. "70% bounce over 8 sessions" and
 *  "over 800" are different claims, so a rate never renders without it. */
export function metricDenominator(metric: string | null | undefined, n: number): string {
  if (!metric || !isRateMetric(metric) || !(n > 0)) return '';
  const count = n.toLocaleString();
  if (metric === 'retention_d7') return ` of ${count} new identified users`;
  if (metric.startsWith('funnel_step_rate:')) return ` of ${count} sessions at the first step`;
  return ` of ${count} sessions`;
}

/** "+24% (+12% to +36%)": the change and the band the verdict was held to. */
export function formatChange(deltaPct: number | null | undefined, interval?: [number, number] | null): string | null {
  if (deltaPct == null || Number.isNaN(deltaPct)) return null;
  const pct = (x: number) => `${x > 0 ? '+' : x < 0 ? '−' : ''}${Math.abs(x * 100).toFixed(0)}%`;
  const head = pct(deltaPct);
  if (!interval) return head;
  return `${head} (${pct(interval[0])} to ${pct(interval[1])})`;
}

/** The verdict a card leads with: the longest judged window's, which is the
 *  most settled. `null` until a window is judged. */
export function settledVerdict(identity: ActionIdentity | null | undefined): ActionOutcome | null {
  const outcomes = identity?.outcomes ?? [];
  if (outcomes.length === 0) return null;
  return outcomes.reduce((a, b) => (b.windowDays > a.windowDays ? b : a));
}

/**
 * Category → tint, at module scope so the archived shelf and the active board
 * colour the same category identically. Two copies drifted apart is the kind of
 * difference a reader would read as meaning.
 */
export function categoryColor(category: string, colors: ThemeColors): string {
  const map: Record<string, string> = {
    conversion: colors.cyan,
    retention: colors.success,
    churn: colors.danger,
    ux: colors.purple,
    acquisition: colors.warning ?? colors.cyan,
    measurement: colors.textMuted,
    content: colors.cyan,
    seo: colors.success,
    aeo: colors.purple,
  };
  return map[category] ?? colors.textDim;
}

/**
 * The states an action may be filed away from.
 *
 * `suggested` is absent deliberately, and `reject_pointless_archive`
 * (growth_actions.rs) refuses it on the server for the same reason: archiving
 * is what releases an action's text for re-proposal, so filing away something
 * that was never acted on would hand the identical advice straight back on the
 * next review. Dismissal is the control for advice the user does not want, and
 * it keeps the text off the board.
 */
export const ARCHIVABLE = ['done', 'verified', 'measuring', 'judged', 'dismissed'];

/** Which list a card is in. See `ActionCard`'s `lane` prop. */
export type ActionLane = 'actions' | 'tracking' | 'shelf';
