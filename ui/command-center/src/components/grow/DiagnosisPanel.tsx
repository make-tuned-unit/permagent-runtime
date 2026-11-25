/**
 * The diagnosis a review read, compact and read-only.
 *
 * The owner asked Review to work out "where the user issues are, where the
 * drop offs are, why conversion is where it is". The daemon now computes that
 * deterministically from the site's own analytics before any model is asked
 * (growth::diagnosis), names the bottleneck bucket, and keys every finding so
 * the advice can cite it. This panel shows that evidence beside the advice, so
 * a card can be checked against the numbers it came from.
 *
 * The goal control lives here because the goal is what "conversion" means in
 * every figure below it. Grow infers it; the owner may override it. It is
 * never a question the panel asks before it will work.
 */

import { cardAttrs } from '../common/Card';
import { useCallback, useState } from 'react';
import { font, space, textSize } from '../../styles/tokens';
import type { ThemeColors } from '../../styles/tokens';
import { apiFetch } from '../../lib/api';
import { Button } from '../common/Button';
import { Select } from '../common/Field';
import { SUMMARY_CLASS, growCard, growLabel } from './growChrome';
import { CARD_PAD, CARD_R } from './growGeometry';
import { growSmall } from './growStyles';
import { formatDay } from './reviewFreshness';
import type {
  Diagnosis, DiagnosisBucket, GoalOption, GoalResponse, GrowthGoalView,
} from './growTypes';

export const BUCKET_ORDER: DiagnosisBucket[] = ['traffic', 'conversion', 'retention', 'measurement'];

export const BUCKET_LABELS: Record<DiagnosisBucket, string> = {
  traffic: 'Traffic',
  conversion: 'Activation / conversion',
  retention: 'Retention',
  measurement: 'Measurement',
};

/** Why an empty bucket is empty — never a blank section. */
function emptyBucketLine(bucket: DiagnosisBucket, d: Diagnosis): string {
  if (bucket === 'conversion' && !d.goal.event) {
    return 'Not diagnosable yet: no conversion goal event (see Measurement).';
  }
  if (bucket === 'retention' && d.findings.some((f) => f.key === 'D-GATE-identity')) {
    return 'Not measurable yet: the site sends no user id (see Measurement).';
  }
  return 'Nothing material.';
}

function pct(p: number): string {
  const v = p * 100;
  return Math.abs(v) < 10 ? `${v.toFixed(1)}%` : `${v.toFixed(0)}%`;
}

/** "Goal: signup_complete · inferred, medium confidence". */
export function goalLine(goal: GrowthGoalView | null | undefined): string {
  if (!goal || !goal.event) {
    return 'Goal: none found — conversion cannot be diagnosed until the site sends an outcome event';
  }
  const how = goal.source === 'owner'
    ? 'chosen by you'
    : `inferred, ${goal.confidence} confidence`;
  return `Goal: ${goal.event} · ${how}`;
}

export function DiagnosisPanel({
  projectId, diagnosis, goal, colors, onChanged,
}: {
  projectId: string;
  diagnosis: Diagnosis;
  goal: GrowthGoalView | null | undefined;
  colors: ThemeColors;
  /** Re-read the board: a new goal changes what the next review measures. */
  onChanged: () => void;
}) {
  const [editing, setEditing] = useState(false);
  const [options, setOptions] = useState<GoalOption[] | null>(null);
  const [choice, setChoice] = useState<string>('');
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const goalUrl = `/api/projects/${encodeURIComponent(projectId)}/growth-goal`;

  const openEditor = useCallback(() => {
    setEditing(true);
    setError(null);
    setChoice(goal?.event ?? '');
    apiFetch<GoalResponse>(goalUrl)
      .then((r) => {
        // Outcome-like events first, then the rest by volume, so the right
        // choice is near the top without hiding anything.
        const sorted = [...r.candidates].sort(
          (a, b) => Number(b.goalLike) - Number(a.goalLike) || b.sessions - a.sessions,
        );
        setOptions(sorted);
      })
      .catch((e) => setError(e instanceof Error ? e.message : String(e)));
  }, [goalUrl, goal?.event]);

  const save = useCallback((event: string | null) => {
    setSaving(true);
    setError(null);
    return apiFetch<GoalResponse>(goalUrl, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ event }),
    })
      .then(() => {
        setEditing(false);
        onChanged();
        return true;
      })
      // Resolving false withholds the button's success tick: the refusal is
      // shown below instead.
      .catch((e) => {
        setError(e instanceof Error ? e.message : String(e));
        return false;
      })
      .finally(() => setSaving(false));
  }, [goalUrl, onChanged]);

  const bottleneck = diagnosis.bottleneck;
  const smallBtn = growSmall(colors);
  const listed = options ?? [];
  // The current goal may not have fired this window; keep it selectable.
  const choices = goal?.event && !listed.some((o) => o.event === goal.event)
    ? [{ event: goal.event, sessions: 0, goalLike: true }, ...listed]
    : listed;

  return (
    <section
      data-testid="diagnosis-panel"
      {...cardAttrs} style={{
        ...growCard(colors, { r: CARD_R, pad: CARD_PAD }),
        marginBottom: space.lg,
        display: 'flex', flexDirection: 'column', gap: space.sm,
      }}
    >
      <div style={{ display: 'flex', alignItems: 'baseline', gap: space.md, flexWrap: 'wrap' }}>
        <h4 style={{ ...growLabel(colors), margin: 0 }}>Diagnosis</h4>
        <span style={{ fontSize: textSize.micro, color: colors.textDim, fontFamily: font.mono }}>
          {`${formatDay(diagnosis.windowStart) ?? ''} – ${formatDay(diagnosis.windowEnd) ?? ''}`}
          {' vs the 28 days before · computed from your analytics, no model'}
        </span>
      </div>

      <div data-testid="diagnosis-bottleneck" style={{ fontSize: textSize.small, color: colors.text, lineHeight: 1.5 }}>
        <strong>
          {bottleneck.bucket
            ? `Bottleneck: ${BUCKET_LABELS[bottleneck.bucket]}`
            : 'No single bottleneck'}
        </strong>
        {` — ${bottleneck.summary}`}
        {bottleneck.secondary.length > 0 && (
          <span style={{ color: colors.textDim }}>
            {` Also limiting: ${bottleneck.secondary.map((b) => BUCKET_LABELS[b]).join(', ')}.`}
          </span>
        )}
      </div>

      <div style={{ display: 'flex', alignItems: 'center', gap: space.md, flexWrap: 'wrap' }}>
        <span data-testid="diagnosis-goal" style={{ fontSize: textSize.micro, color: colors.textMuted }}>
          {goalLine(goal)}
          {goal?.event ? ` · ${diagnosis.goal.conversions} conversions in 28 days` : ''}
        </span>
        {!editing && (
          <Button colors={colors} onClick={openEditor} style={smallBtn}>Change goal</Button>
        )}
      </div>

      {editing && (
        <div
          role="group"
          aria-label="Choose the conversion goal"
          style={{ display: 'flex', alignItems: 'center', gap: space.md, flexWrap: 'wrap' }}
        >
          <Select
            size="regular"
            aria-label="Goal event"
            value={choice}
            onChange={(e) => setChoice(e.target.value)}
            style={{ fontSize: textSize.micro }}
            wrapperStyle={{ maxWidth: '100%' }}
          >
            <option value="" disabled>{options ? 'Choose an event' : 'Loading events…'}</option>
            {choices.map((o) => (
              <option key={o.event} value={o.event}>
                {`${o.event} (${o.sessions} sessions${o.goalLike ? ', outcome' : ''})`}
              </option>
            ))}
          </Select>
          <Button
            colors={colors}
            onClick={() => save(choice)}
            disabled={saving || !choice}
            style={smallBtn}
          >Use this goal</Button>
          {goal?.source === 'owner' && (
            <Button colors={colors} onClick={() => save(null)} disabled={saving} style={smallBtn}>
              Let Grow choose
            </Button>
          )}
          <Button colors={colors} variant="ghost" onClick={() => setEditing(false)} disabled={saving}>
            Cancel
          </Button>
        </div>
      )}
      {error && (
        <div style={{ fontSize: textSize.micro, color: colors.danger }}>{error}</div>
      )}

      {BUCKET_ORDER.map((bucket) => {
        const findings = diagnosis.findings.filter((f) => f.bucket === bucket);
        const isBottleneck = bottleneck.bucket === bucket;
        return (
          <details key={bucket} data-testid={`diagnosis-bucket-${bucket}`}>
            <summary
              className={SUMMARY_CLASS}
              style={growLabel(colors, isBottleneck ? colors.warning : undefined)}
            >
              {`${BUCKET_LABELS[bucket]} (${findings.length})${isBottleneck ? ' · bottleneck' : ''}`}
            </summary>
            <ul style={{ margin: `${space.xs}px 0 0`, paddingLeft: space.xxl, display: 'flex', flexDirection: 'column', gap: space.xs }}>
              {findings.length === 0 && (
                <li style={{ fontSize: textSize.micro, color: colors.textDim }}>
                  {emptyBucketLine(bucket, diagnosis)}
                </li>
              )}
              {findings.map((f) => (
                <li key={f.key} style={{ fontSize: textSize.micro, color: colors.textMuted, lineHeight: 1.5 }}>
                  <span style={{ color: colors.text }}>{f.title}</span>
                  {`: ${f.detail} `}
                  <span style={{ fontFamily: font.mono, color: colors.textDim }}>{f.key}</span>
                </li>
              ))}
            </ul>
          </details>
        );
      })}

      {diagnosis.power.length > 0 && (
        <details data-testid="diagnosis-power">
          <summary className={SUMMARY_CLASS} style={growLabel(colors)}>
            What your traffic can show
          </summary>
          <ul style={{ margin: `${space.xs}px 0 0`, paddingLeft: space.xxl, display: 'flex', flexDirection: 'column', gap: space.xs }}>
            {diagnosis.power.map((p) => (
              <li key={p.key} style={{ fontSize: textSize.micro, color: colors.textMuted }}>
                {`${p.metric === 'sessions' ? 'Sessions' : p.metric.replace(/_/g, ' ')} (${p.scope}): `}
                {p.mdeRel === null
                  ? 'no change is detectable at this volume'
                  : `a change under ${pct(p.mdeRel)} will not show in your numbers`}
              </li>
            ))}
          </ul>
        </details>
      )}
    </section>
  );
}
