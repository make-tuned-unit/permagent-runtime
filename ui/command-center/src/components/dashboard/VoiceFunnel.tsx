import { useEffect, useMemo, useState } from 'react';
import { apiFetch } from '../../lib/api';
import { space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import type { BuilderStep, FunnelData, FunnelIdentity } from '../grow/FunnelPanel';

type Saved = { wire: string; identity: FunnelIdentity };
type Reading = { funnel: FunnelData; steps: BuilderStep[] } | 'loading' | 'invalid' | 'unavailable';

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
  if (f.identity !== identity || !Array.isArray(f.steps) || f.steps.length !== steps.length) return false;
  if (!f.steps.every((s, index) => s.label === steps[index].value && Number.isSafeInteger(s.sessions)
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
  const { MAX_STEPS, parseSteps, serializeSteps } = await import('../grow/FunnelPanel');
  const steps = parseSteps(saved.wire);
  if (steps.length < 2 || steps.length > MAX_STEPS || steps.length !== saved.wire.split(',').length
    || new Set(steps.map(step => serializeSteps([step]))).size !== steps.length) return 'invalid';
  if (signal.aborted) return 'unavailable';
  const funnel = await apiFetch<FunnelData>(
    `/api/projects/${encodeURIComponent(projectId)}/analytics/first_party/funnel`
      + `?steps=${encodeURIComponent(serializeSteps(steps))}&days=30&identity=${saved.identity}&includeBots=false`,
    { signal, cache: 'no-store' },
  );
  return matches(funnel, steps, saved.identity) ? { funnel, steps } : 'unavailable';
}

function measuredRate(rate: number) {
  if (rate > 0 && rate < 0.0001) return '<0.01%';
  if (rate < 1 && rate > 0.9999) return '>99.99%';
  return rate.toLocaleString(undefined, { style: 'percent', maximumFractionDigits: 2 });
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

  if (!saved) return <span>Conversion and revenue data aren’t included in this report. Save a funnel in Grow to measure conversion.</span>;
  if (saved === 'invalid' || reading === 'invalid') return <span>Choose two to eight distinct steps in Grow to measure conversion.</span>;
  if (reading === 'loading') return <span role="status">Checking the saved funnel…</span>;
  if (reading === 'unavailable') return <span role="status">Couldn’t confirm the saved funnel. Reopen the report to retry.</span>;

  const { funnel, steps } = reading;
  const entered = funnel.steps[0].sessions;
  const completed = funnel.steps[funnel.steps.length - 1].sessions;
  const visitors = funnel.identity === 'visitor';
  const unit = visitors ? 'visitor signatures' : 'sessions';
  return (
    <section aria-label="Conversion" style={{ marginBottom: space.lg }}>
      <strong style={{ color: colors.text }}>Saved funnel · 30 days</strong>
      <div>{entered
        ? <><strong style={{ color: colors.accentText }}>{measuredRate(funnel.conversionRate)}</strong>
          {' · '}{completed.toLocaleString()} of {entered.toLocaleString()} {unit} completed all steps</>
        : <>No {unit} entered this funnel. The conversion rate is unavailable.</>}
      </div>
      <details>
        <summary style={{ cursor: 'pointer' }}>
          <bdi>{steps[0].value}</bdi> → <bdi>{steps[steps.length - 1].value}</bdi>
        </summary>
        <ol style={{ marginBlock: space.md, paddingInlineStart: space.xxl }}>
          {funnel.steps.map((step, index) => <li key={index}>
            {steps[index].type === 'event' ? 'Event' : 'Page'} · <bdi>{step.label}</bdi> · {step.sessions.toLocaleString()}
          </li>)}
        </ol>
        <div style={{ fontSize: textSize.caption }}>
          {visitors && 'Visitor signatures reset daily and can represent multiple people. '}
          Excluded {funnel.excludedBots.toLocaleString()} bot events and {funnel.excludedNoIdentity.toLocaleString()} events without an identity.
        </div>
      </details>
    </section>
  );
}
