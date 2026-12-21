import { useEffect, useMemo, useState } from 'react';
import { apiFetch } from '../../lib/api';
import { layoutHasTool, useCommandCenter } from '../../lib/store';
import { radius, space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import type { BuilderStep, FunnelData, FunnelIdentity } from '../grow/FunnelPanel';

type Saved = { wire: string; identity: FunnelIdentity };
type Step = BuilderStep & { reached: number; dropped: number; median: string | null };
type Drop = { from: Step; to: Step; ties: number };
type Reading = { funnel: FunnelData; steps: Step[]; drop: Drop | null } | 'loading' | 'invalid' | 'unavailable';

// Grow persists the last successful sequence and identity per project. Neither
// field defines currency or a revenue property. Never infer money from value.
function savedFunnel(projectId: string): Saved | 'invalid' | null {
  try {
    const wire = localStorage.getItem(`permagent-funnel-steps-${projectId}`);
    if (!wire) return null;
    const identity = localStorage.getItem(`permagent-funnel-identity-${projectId}`) ?? 'session';
    if (wire.length > 2048 || (identity !== 'session' && identity !== 'visitor')) return 'invalid';
    return { wire, identity };
  } catch {
    return 'invalid';
  }
}

function matches(f: FunnelData, steps: BuilderStep[], identity: FunnelIdentity) {
  if (!f || f.identity !== identity || !Array.isArray(f.steps) || f.steps.length !== steps.length) return false;
  if (!f.steps.every((s, index) => s?.label === steps[index].value && Number.isSafeInteger(s.sessions)
      && s.sessions >= 0 && (!index || s.sessions <= f.steps[index - 1].sessions))) return false;
  const entered = f.steps[0].sessions;
  const completed = f.steps[f.steps.length - 1].sessions;
  return Number.isFinite(f.conversionRate) && f.conversionRate >= 0 && f.conversionRate <= 1
    && Math.abs(f.conversionRate - (entered ? completed / entered : 0)) < 1e-9
    && [f.excludedNoIdentity, f.excludedBots].every(n => Number.isSafeInteger(n) && n >= 0);
}

async function readFunnel(projectId: string, saved: Saved, signal: AbortSignal): Promise<Reading> {
  // Use Grow's parser and legacy bare-path support without loading its builder
  // on every Home visit. A single-step funnel would always report 100%.
  const { MAX_STEPS, parseSteps, serializeSteps, formatDuration } = await import('../grow/FunnelPanel');
  const steps = parseSteps(saved.wire);
  if (steps.length < 2 || steps.length > MAX_STEPS || steps.length !== saved.wire.split(',').length
    || new Set(steps.map(step => serializeSteps([step]))).size !== steps.length) return 'invalid';
  if (signal.aborted) return 'unavailable';
  const funnel = await apiFetch<FunnelData>(
    `/api/projects/${encodeURIComponent(projectId)}/analytics/first_party/funnel`
      + `?steps=${encodeURIComponent(serializeSteps(steps))}&days=30&identity=${saved.identity}&includeBots=false`,
    { signal, cache: 'no-store' },
  );
  if (!matches(funnel, steps, saved.identity)) return 'unavailable';
  // Derive losses from the displayed counts, including ties. Grow's optional
  // biggestDropStep names the first maximum using one-based numbering.
  const measured = steps.map((step, i) => {
    const { sessions: reached, medianSecondsFromPrev: seconds } = funnel.steps[i];
    const dropped = i ? funnel.steps[i - 1].sessions - reached : 0;
    const median = i && reached && seconds != null && seconds >= 0 ? formatDuration(seconds) : null;
    return { ...step, reached, dropped, median };
  });
  if (funnel.steps.some((s, i) => s.dropped !== undefined && s.dropped !== measured[i].dropped)) return 'unavailable';
  const largest = Math.max(...measured.map(s => s.dropped));
  const first = measured.findIndex(s => s.dropped === largest);
  const drop = largest > 0 ? {
    from: measured[first - 1], to: measured[first], ties: measured.filter(s => s.dropped === largest).length,
  } : null;
  if (funnel.biggestDropStep !== undefined && funnel.biggestDropStep !== (drop ? first + 1 : null)) return 'unavailable';
  return { funnel, steps: measured, drop };
}

function measuredRate(rate: number) {
  if (rate > 0 && rate < 0.0001) return '<0.01%';
  if (rate < 1 && rate > 0.9999) return '>99.99%';
  return rate.toLocaleString(undefined, { style: 'percent', maximumFractionDigits: 2 });
}

function OpenGrow({ projectId }: { projectId: string }) {
  const { colors } = useTheme();
  const workspaces = useCommandCenter(s => s.workspaces);
  if (!workspaces.some(w => layoutHasTool(w.layoutJson, 'grow'))) return null;
  return <Button colors={colors} onClick={() => useCommandCenter.getState().growProject(projectId)}>Open Grow</Button>;
}

export function VoiceFunnel({ projectId, expanded }: { projectId: string; expanded: boolean }) {
  const { colors } = useTheme();
  const [visible, setVisible] = useState(() => !document.hidden);
  const [reading, setReading] = useState<Reading>('loading');
  const saved = useMemo(() => savedFunnel(projectId), [projectId, expanded, visible]);

  useEffect(() => {
    const changed = () => setVisible(!document.hidden);
    document.addEventListener('visibilitychange', changed);
    return () => document.removeEventListener('visibilitychange', changed);
  }, []);

  useEffect(() => {
    if (!expanded || !visible || !saved || saved === 'invalid') return;
    const request = new AbortController();
    const timeout = setTimeout(() => {
      request.abort();
      setReading('unavailable');
    }, 12_000);
    setReading('loading');
    void readFunnel(projectId, saved, request.signal)
      .then(value => { if (!request.signal.aborted) setReading(value); })
      .catch(() => { if (!request.signal.aborted) setReading('unavailable'); })
      .finally(() => clearTimeout(timeout));
    return () => { request.abort(); clearTimeout(timeout); };
  }, [projectId, saved, visible, expanded]);

  const openGrow = expanded && visible && <OpenGrow projectId={projectId} />;
  if (!saved) return <span>Conversion and revenue data aren’t included in this report. Save a funnel in Grow to measure conversion. {openGrow}</span>;
  if (saved === 'invalid' || reading === 'invalid') return <span>Choose two to eight distinct steps in Grow to measure conversion. {openGrow}</span>;
  if (reading === 'loading') return <span role="status">Checking the saved funnel…</span>;
  if (reading === 'unavailable') return <span role="status">Couldn’t confirm the saved funnel. Reopen the report to retry. {openGrow}</span>;

  const { funnel, steps, drop } = reading;
  const entered = steps[0].reached;
  const completed = steps[steps.length - 1].reached;
  const visitors = funnel.identity === 'visitor';
  const units = (count: number) => (visitors ? 'visitor signature' : 'session') + (count === 1 ? '' : 's');
  return (
    <section aria-label="Conversion" style={{ marginBottom: space.lg, overflowWrap: 'anywhere' }}>
      <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', flexWrap: 'wrap', gap: space.xs }}>
        <span><strong style={{ color: colors.text }}>30-day funnel</strong> · refreshed on open</span>
        {openGrow}
      </div>
      <div>{entered
        ? <><strong style={{ color: colors.accentText }}>{measuredRate(completed / entered)}</strong>
          {' · '}{completed.toLocaleString()} of {entered.toLocaleString()} {units(entered)} completed all steps</>
        : <>No {units(entered)} entered this funnel. The conversion rate is unavailable.</>}
      </div>
      {drop && <div>
        <strong style={{ color: colors.text }}>Largest drop</strong> · {drop.to.dropped.toLocaleString()}{' '}
        {drop.ties > 1
          ? <>{units(drop.to.dropped)} at each of {drop.ties} transitions</>
          : <>of {drop.from.reached.toLocaleString()} {units(drop.from.reached)}
            {' · '}<bdi>{drop.from.value}</bdi> → <bdi>{drop.to.value}</bdi></>}
      </div>}
      <details>
        <summary style={{ cursor: 'pointer', color: colors.accentText }}>
          {steps.length} steps
          {(!drop || steps.length > 2) && <> · <bdi>{steps[0].value}</bdi> → <bdi>{steps[steps.length - 1].value}</bdi></>}
        </summary>
        <ol aria-label="Funnel steps" style={{ marginBlock: space.md, paddingInlineStart: space.xxl }}>
          {steps.map((step, i) => <li key={i} style={{ marginBlock: space.md }}>
            <div style={{ display: 'flex', flexWrap: 'wrap', justifyContent: 'space-between', columnGap: space.sm }}>
              <span>{step.type === 'event' ? 'Event' : 'Page'} · <bdi>{step.value}</bdi></span>
              <span style={{ color: colors.text }}>{step.reached.toLocaleString()}
                {i > 0 && <> of {steps[i - 1].reached.toLocaleString()}</>}
                {step.dropped > 0 && <> · −{step.dropped.toLocaleString()}</>}
                {step.median && <> · {step.median} median</>}
              </span>
            </div>
            {entered > 0 && <div aria-hidden style={{ background: colors.border, borderRadius: radius.xxs, marginTop: space.xxs }}>
              <div style={{
                width: `${100 * step.reached / entered}%`, height: space.xs, borderRadius: radius.xxs,
                background: `linear-gradient(90deg, ${colors.cyan}, ${colors.purpleBright})`,
              }} />
            </div>}
          </li>)}
        </ol>
        <div style={{ fontSize: textSize.caption }}>
          Traffic was saved with the request. This funnel refreshes when you open the report.{' '}
          {steps.some(s => s.median) && 'Times include only those who advanced from the previous step. '}
          {visitors && 'Visitor signatures reset daily and can represent multiple people. '}
          Excluded {funnel.excludedBots.toLocaleString()} bot events and {funnel.excludedNoIdentity.toLocaleString()} events without an identity.
        </div>
      </details>
    </section>
  );
}
