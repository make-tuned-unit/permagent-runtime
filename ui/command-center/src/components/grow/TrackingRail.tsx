/**
 * The measurement rail on a Tracking card: the frozen baseline, and how far
 * through the 7/14/28-day windows this action is.
 *
 * Split out of GrowView.tsx (R9), unchanged.
 */

import type { CSSProperties } from 'react';
import { font, radius, space, textSize } from '../../styles/tokens';
import type { ThemeColors } from '../../styles/tokens';
import {
  metricDenominator,
  metricLabel,
  metricValue,
  verdictMeta,
  verifiedByMeta,
  windowProgress,
} from './growthWindows';
import type { ActionIdentity, TrackingView } from './growTypes';
import { growLabel } from './growChrome';
import { CARD_INNER_R } from './growGeometry';
import { TwoStepStepper } from './TwoStepStepper';
import { SHIP_TOGETHER_LABEL, eventNames } from './twoStep';

/**
 * The measurement rail on a Tracking card: the frozen baseline, and how far
 * through the 7/14/28-day windows this action is.
 *
 * `ActionVerify` already renders the verdicts themselves, so this deliberately
 * does not repeat them — it renders what the card was missing, which is the
 * "before" every verdict is computed against and the windows that have not
 * reported yet. An empty outcome list with no rail reads as "the measurement
 * found nothing"; the truth is almost always "it is not due until the 26th".
 */
export function TrackingRail({
  identity, colors, stepper = true,
}: {
  identity: ActionIdentity;
  colors: ThemeColors;
  /** Render the two-step stepper here. False where the card face already
   *  shows it, so an open card does not say the same thing twice. */
  stepper?: boolean;
}) {
  const metric = identity.targetMetric ?? identity.baseline?.metric ?? null;
  const progress = windowProgress(identity);
  const shipped = !!identity.verifiedBy;
  const baselineByWindow = new Map(
    (identity.baseline?.windows ?? []).map((w) => [w.windowDays, w]),
  );

  const label: CSSProperties = growLabel(colors);

  return (
    <div style={{
      marginTop: space.lg, background: colors.bgDeeper, border: `1px solid ${colors.border}`,
      borderRadius: CARD_INNER_R, padding: space.lg,
      display: 'flex', flexDirection: 'column', gap: space.md,
    }}>
      {/* The receipt for "this shipped". A commit chip only when the check
          that passed was `git` — `verifiedCommit` is omitted from the JSON
          for every other strategy (routes/growth_actions.rs), so its absence
          here falls back to naming the strategy itself (`verifiedByMeta`)
          rather than rendering nothing, which would read as "we don't know
          how this was confirmed" when the truth is "not from a commit". */}
      {identity.verifiedBy && (
        <div style={{ display: 'flex', alignItems: 'baseline', gap: space.md, flexWrap: 'wrap' }}>
          {identity.verifiedCommit ? (
            <span style={{
              fontFamily: font.mono, fontSize: textSize.micro, color: colors.text,
              border: `1px solid ${colors.border}`, borderRadius: radius.sm,
              padding: `1px ${space.sm}px`,
            }}>commit {identity.verifiedCommit.slice(0, 8)}</span>
          ) : (
            <span style={{ fontSize: textSize.micro, color: colors.textDim }}>
              {verifiedByMeta(identity.verifiedBy).label}
            </span>
          )}
          {identity.verifiedAt && (
            <span style={{ fontSize: textSize.micro, color: colors.textDim }}>
              verified {new Date(identity.verifiedAt).toLocaleDateString()}
            </span>
          )}
        </div>
      )}
      {/* Stored, not recomputed — see `verifiedDetail` on `ActionIdentity`. */}
      {identity.verifiedDetail && (
        <span style={{ fontSize: textSize.micro, color: colors.textDim, lineHeight: 1.5 }}>
          {identity.verifiedDetail}
        </span>
      )}

      {stepper && identity.tracking?.twoStep && (
        <TwoStepStepper identity={identity} colors={colors} />
      )}

      {identity.tracking && (
        <TrackingState tracking={identity.tracking} shipped={shipped} colors={colors} />
      )}

      {/* Before it ships there are no windows to show: the after-windows
          start the day after it is verified. */}
      {shipped && (
      <>
      <span style={label}>Measuring against</span>
      {identity.baseline ? (
        <span style={{ fontSize: textSize.micro, color: colors.textDim, lineHeight: 1.5 }}>
          Baseline frozen {new Date(identity.baseline.takenAt).toLocaleDateString()}. Windows
          start {identity.baseline.pivot} — the change day itself is in neither half.
        </span>
      ) : (
        // Never a zero. A baseline of nought would render as "there was no
        // traffic before the change", which is a claim nothing here can make.
        <span style={{ fontSize: textSize.micro, color: colors.textDim, lineHeight: 1.5 }}>
          No baseline was frozen for this action, so its windows cannot be compared.
        </span>
      )}

      <div style={{ display: 'flex', flexDirection: 'column', gap: space.xs }}>
        {progress.map((w) => {
          const before = baselineByWindow.get(w.days) ?? null;
          return (
            <div key={w.days} style={{
              display: 'flex', alignItems: 'baseline', gap: space.md, flexWrap: 'wrap',
              fontSize: textSize.micro, color: colors.textDim,
            }}>
              <span style={{ ...label, minWidth: 52 }}>{w.days}-day</span>
              <span style={{
                color: w.state === 'judged' ? colors.text : colors.textDim,
              }}>
                {w.state === 'judged'
                  ? `read ${new Date(w.outcome!.judgedAt).toLocaleDateString()} — ${verdictMeta(w.outcome!.verdict, colors).label.toLowerCase()}`
                  : w.state === 'due'
                    // The sweep is nightly, so "due" is a real state and saying
                    // so is honest. Silence here reads as a stuck experiment.
                    ? 'window closed — the next nightly sweep will read it'
                    : `closes ${w.dueAt ? w.dueAt.toLocaleDateString() : 'once verified'}`}
              </span>
              {before && metric && (
                <span style={{ fontFamily: font.mono, color: colors.textDim }}>
                  before: {metricValue(metric, before.value)}
                  {metricDenominator(metric, before.denominator)}
                </span>
              )}
            </div>
          );
        })}
      </div>
      </>
      )}
    </div>
  );
}

function day(iso: string | null | undefined): string | null {
  if (!iso) return null;
  const at = new Date(iso.length === 10 ? `${iso}T00:00:00Z` : iso);
  return Number.isNaN(at.getTime()) ? null : at.toLocaleDateString(undefined, { timeZone: 'UTC' });
}

/**
 * What the owner's "once I run it, track it" looks like on the card: when it
 * was started, what was frozen then, when it shipped and how long after,
 * which events it reads and whether they are arriving, what must not get
 * worse, and when the last window closes. Every line is a fact the server
 * stored or read — nothing here is inferred on the client.
 */
export function TrackingState({
  tracking, shipped, colors,
}: { tracking: TrackingView; shipped: boolean; colors: ThemeColors }) {
  const line: CSSProperties = { fontSize: textSize.micro, color: colors.textDim, lineHeight: 1.5 };
  const label: CSSProperties = growLabel(colors);
  const metric = tracking.metric;
  const started = day(tracking.startedAt);
  const frozen = day(tracking.baselineFrozenAt);
  const waiting = tracking.waitingFor ?? [];
  const guards = tracking.guardrails ?? [];
  const events = tracking.events ?? [];
  return (
    <div data-testid="tracking-state" style={{ display: 'flex', flexDirection: 'column', gap: space.xs }}>
      <span style={label}>Tracking</span>
      {tracking.notMeasurable && (
        <span data-testid="tracking-not-measurable" style={{ ...line, color: colors.textMuted }}>
          {tracking.notMeasurable}
        </span>
      )}
      {metric && (
        <span style={line}>
          Measures <strong style={{ color: colors.text }}>{tracking.metricLabel || metricLabel(metric)}</strong>
          {tracking.dir ? `, expected to go ${tracking.dir}` : ''}
          {' · '}{tracking.scope ?? 'site-wide'}
        </span>
      )}
      {(started || frozen) && (
        <span data-testid="tracking-started" style={line}>
          {started ? `Started ${started}` : ''}
          {started && frozen ? ' · ' : ''}
          {frozen
            ? `baseline frozen ${tracking.twoStep ? 'from the step-1 pre-period' : tracking.frozenAtStart ? 'at Start' : 'when verified'} (${frozen})`
            : ''}
        </span>
      )}
      {tracking.baseline && metric && (
        <span data-testid="tracking-baseline" style={{ ...line, fontFamily: font.mono }}>
          before: {metricValue(metric, tracking.baseline.value)}
          {metricDenominator(metric, tracking.baseline.denominator)}
          {` over ${tracking.baseline.windowDays} days (${tracking.baseline.start} – ${tracking.baseline.end})`}
        </span>
      )}
      <span data-testid="tracking-shipped" style={line}>
        {shipped && tracking.shippedAt
          ? `Shipped ${day(tracking.shippedAt)}`
            + (tracking.startGapDays && tracking.startGapDays > 0
              ? `, ${tracking.startGapDays} day${tracking.startGapDays === 1 ? '' : 's'} after Start — those days are in neither window`
              : '')
            + (tracking.finalWindowCloses ? `. Final reading due ${day(tracking.finalWindowCloses)}.` : '.')
          : 'Not shipped yet. The measurement windows start the day after it is verified as shipped.'}
      </span>
      {tracking.note && <span style={line}>{tracking.note}</span>}
      {(tracking.shipTogether ?? []).length > 0 && (
        // The escape hatch, said where the measurement is: the change and its
        // tracking shipped together, so the main metric has nothing to be
        // compared against.
        <span data-testid="tracking-ship-together" style={{ ...line, color: colors.warning ?? colors.textMuted }}>
          Shipped together with its tracking ({eventNames(tracking.shipTogether ?? [])}). {SHIP_TOGETHER_LABEL}
        </span>
      )}
      {waiting.length > 0 && (
        <span data-testid="tracking-waiting" style={{ ...line, color: colors.warning ?? colors.textMuted }}>
          Waiting for {waiting.map((e) => `“${e}”`).join(', ')} to arrive. Nothing is judged until
          {waiting.length === 1 ? ' it does' : ' they do'}; if {waiting.length === 1 ? 'it never does' : 'they never do'},
          this ends “not measurable” rather than with a guess.
        </span>
      )}
      {events.length > 0 && waiting.length === 0 && (
        <span data-testid="tracking-events" style={line}>
          Events:{' '}
          {events.map((e) => {
            const state = e.arriving == null
              ? (e.newWithChange ? 'added by this change' : 'already collected')
              : e.arriving
                ? `arriving (${e.count.toLocaleString()} since it shipped)`
                : 'not arriving yet';
            return `${e.event} — ${state}`;
          }).join(' · ')}
        </span>
      )}
      {guards.length > 0 && (
        <span data-testid="tracking-guardrails" style={line}>
          Must not get worse:{' '}
          {guards.map((g) => `${metricLabel(g.metric) || g.label} (must not ${g.mustNot})`).join(', ')}
        </span>
      )}
    </div>
  );
}
