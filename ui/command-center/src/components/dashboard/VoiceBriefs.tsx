import { memo, useEffect, useRef, useState } from 'react';
import { apiFetch } from '../../lib/api';
import { useCommandCenter } from '../../lib/store';
import { useToolOnScreen } from '../../lib/useToolOnScreen';
import { font, space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { Slab } from '../common/Slab';
import { DecisionInbox } from './decisions/DecisionInbox';
import { useDecisions } from './decisions/useDecisions';
import { useUsageRead } from './HomeUsagePoll';
import { VoiceTraffic, type TrafficReport } from './VoiceTraffic';

const path = '/api/voice/briefs';
const statusText = {
  pending: 'Review request', running: 'In progress', completed: 'Request handled',
  stopped: 'Stopped', failed: 'Needs attention',
};

interface Brief {
  id: string;
  source: 'phone' | 'watch';
  transcript: string;
  plan: {
    kind: 'project' | 'guard';
    project: string | null;
    create: boolean;
    note: string | null;
    research: string | null;
    goal: string | null;
    analytics: boolean;
  };
  status: keyof typeof statusText;
  expires_at: number;
  steps: string[];
  project_id: string | null;
  site_url: string | null;
  goal_id: string | null;
  approval_id: string | null;
  analytics: TrafficReport | null;
}

function current(b: Brief) {
  return b.status === 'running' || b.expires_at * 1000 > Date.now();
}

function readList(result: { briefs: Brief[] }) {
  if (!Array.isArray(result.briefs) || result.briefs.some(b =>
    !b.id || !b.plan || !['project', 'guard'].includes(b.plan.kind) || !Object.prototype.hasOwnProperty.call(statusText, b.status) ||
    !['phone', 'watch'].includes(b.source) || (b.approval_id !== null && !b.approval_id?.trim()) ||
    !Number.isFinite(b.expires_at) || !Array.isArray(b.steps))) throw new Error('Invalid voice requests');
  return result.briefs.filter(current);
}

// Never apply a tap to a changed project, URL, approval route or plan. The
// daemon independently binds the project, checks scope again and claims once.
function samePreview(before: Brief, after: Brief) {
  return before.status === after.status && before.id === after.id && before.project_id === after.project_id
    && before.site_url === after.site_url && before.approval_id === after.approval_id
    && before.expires_at === after.expires_at && before.source === after.source
    && before.transcript === after.transcript && JSON.stringify(before.plan) === JSON.stringify(after.plan);
}

function Plan({ brief: { plan, site_url } }: { brief: Brief }) {
  const { colors } = useTheme();
  if (plan.kind === 'guard') return plan.project
    ? <div>Read local Guard reports and 30 days of traffic. {site_url
      ? <>Open <bdi dir="ltr" style={{ color: colors.text }}>{site_url}</bdi> in the Mac app’s browser and time one page load.</>
      : 'No site is available to measure.'} This audit won’t queue fixes. Existing Guard automation stays active.</div>
    : <div>Refresh local Guard reports across all active projects with a configured source.
      Eligible fixes can enter the goal queue under existing policy. Each still needs tests and a separate recheck.</div>;
  return (
    <ul style={{ display: 'grid', gap: space.sm, margin: 0, paddingInlineStart: space.xxl }}>
      {plan.create && <li>Create this project.</li>}
      {plan.note && <li>Save a project note<br /><bdi style={{ color: colors.text }}>{plan.note}</bdi></li>}
      {plan.analytics && <li>Report first-party traffic for the last 30 days.</li>}
      {(plan.goal || plan.research) && <li>
        Submit one goal under the project’s dispatch and review rules.
        {plan.research && <div>Research with sources · <bdi style={{ color: colors.text }}>{plan.research}</bdi></div>}
        {plan.goal && <div>Outcome · <bdi style={{ color: colors.text }}>{plan.goal}</bdi></div>}
      </li>}
    </ul>
  );
}

function AuditDecision({ id, close }: { id: string; close: () => void }) {
  const inbox = useDecisions();
  const { showAll } = inbox;
  useEffect(() => { void showAll(); }, [showAll]);
  const { colors } = useTheme();
  if (!inbox.data?.decisions.some(d => d.id === id && d.status === 'open')) return (
    <div role="status">
      {inbox.loading ? 'Loading the approval…' : 'This approval is unavailable. Check Decisions.'}{' '}
      <Button colors={colors} variant="ghost" onClick={close} flashSuccess={false}>Back</Button>
    </div>
  );
  return <DecisionInbox inbox={inbox} focusId={id} onClose={close} />;
}

export const VoiceBriefs = memo(function VoiceBriefs() {
  const { colors } = useTheme();
  const visible = useToolOnScreen('dashboard');
  const openGoal = useCommandCenter(s => s.openGoalDetail);
  const [briefs, setBriefs] = useState<Brief[]>([]);
  const [selected, setSelected] = useState<string>();
  const [decision, setDecision] = useState<string>();
  const [notice, setNotice] = useState<{ id: string; text: string }>();
  const [busy, setBusy] = useState(false);
  const inflight = useRef<AbortController | null>(null);
  const running = briefs.find(b => b.status === 'running');
  const { failed, refresh } = useUsageRead<{ briefs: Brief[] }>(
    path, running ? 1200 : 4000, visible, response => {
      const next = readList(response);
      setBriefs(previous => previous.length || next.length ? next : previous);
      if (!inflight.current) setBusy(false);
    },
  );

  useEffect(() => {
    if (!visible) {
      setBriefs([]);
      setDecision(undefined);
      setBusy(false);
      setNotice(undefined);
    }
    return () => {
      inflight.current?.abort();
      inflight.current = null;
    };
  }, [visible]);

  const brief = briefs.find(b => b.id === selected) ?? running ?? briefs.find(b => b.status === 'pending') ?? briefs[0];
  if (!visible || !brief) return null;
  if (failed) return <p role="status" style={{ color: colors.warningText }}>Couldn’t refresh voice requests.{' '}
    <Button colors={colors} variant="ghost" flashSuccess={false} onClick={refresh}>Retry</Button>
  </p>;

  const pending = brief.status === 'pending';
  const active = brief.status === 'running';
  const expired = !current(brief);
  const viaInbox = pending && brief.approval_id != null;
  const index = briefs.indexOf(brief);
  const latest = brief.steps[brief.steps.length - 1];
  const message = notice?.id === brief.id ? notice.text : '';
  const notify = (text: string) => setNotice({ id: brief.id, text });
  const move = (offset: number) => {
    setSelected(briefs[(index + offset + briefs.length) % briefs.length].id);
    setNotice(undefined);
  };

  const act = async (action: 'approve' | 'dismiss') => {
    if (inflight.current || busy || expired || viaInbox || !current(brief) || document.hidden) return;
    const request = new AbortController();
    inflight.current = request;
    const timeout = setTimeout(() => request.abort(), 12_000);
    setBusy(true);
    setNotice(undefined);
    try {
      // Recheck both operations. A dismiss on a pending draft must never
      // silently become a request to stop a newly running job.
      const latest = readList(await apiFetch<{ briefs: Brief[] }>(path, { signal: request.signal, cache: 'no-store' }));
      if (request.signal.aborted || document.hidden || !latest.some(b => samePreview(brief, b))) {
        if (inflight.current === request) notify('This request changed. Review the latest status.');
        return;
      }
      const query = action === 'dismiss' ? `?expected_status=${encodeURIComponent(brief.status)}` : '';
      await apiFetch<void>(`${path}/${encodeURIComponent(brief.id)}/${action}${query}`, {
        method: 'POST', signal: request.signal,
      });
      if (inflight.current === request) {
        setSelected(action === 'approve' || active ? brief.id : undefined);
        if (active) notify('Stop requested. Work already submitted stays on the board.');
      }
    } catch {
      if (inflight.current === request) notify('Couldn’t confirm that action. Check the current status before trying again.');
    } finally {
      clearTimeout(timeout);
      if (inflight.current === request) {
        inflight.current = null;
        // Keep controls locked until the read after the mutation completes.
        refresh();
      }
    }
  };

  return (
    <Slab as="section" aria-label="Voice requests" style={{
      display: 'grid', gap: space.lg, marginBottom: space.xl, color: colors.textMuted,
      fontFamily: font.body, fontSize: textSize.small, lineHeight: 1.5, overflowWrap: 'anywhere',
    }}>
      <div style={{ display: 'flex', gap: space.md, alignItems: 'center', flexWrap: 'wrap' }}>
        <span style={{ color: brief.status === 'failed' ? colors.warningText : colors.accentText }}>
          {brief.source === 'phone' ? 'Phone' : 'Watch'} · {expired ? 'Expired' : statusText[brief.status]}
        </span>
        {pending && !expired && <span>Until {new Date(brief.expires_at * 1000).toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' })}</span>}
        {briefs.length > 1 && <div style={{ display: 'flex', gap: space.sm, marginInlineStart: 'auto', alignItems: 'center' }}>
          <Button colors={colors} size="small" flashSuccess={false} disabled={busy} onClick={() => move(-1)}>Previous</Button>
          {index + 1} of {briefs.length}
          <Button colors={colors} size="small" flashSuccess={false} disabled={busy} onClick={() => move(1)}>Next</Button>
        </div>}
      </div>
      <h2 style={{ margin: 0, fontFamily: font.display, color: colors.text, fontSize: textSize.title }}>
        {brief.plan.kind === 'guard' && 'Guard · '}<bdi>{brief.plan.project ?? 'All active projects'}</bdi>
      </h2>
      {pending && <Plan brief={brief} />}
      {(latest || message) && <div role="status">{latest && <bdi>{latest}</bdi>}{message && <div>{message}</div>}</div>}
      <details key={brief.id}>
        <summary style={{ cursor: 'pointer' }}>{pending ? 'Voice transcript' : 'Transcript and activity'}</summary>
        <blockquote style={{ margin: 0, paddingBlock: space.md }}><bdi>{brief.transcript}</bdi></blockquote>
        {!pending && <Plan brief={brief} />}
        {brief.steps.length > 0 && <ol style={{ paddingInlineStart: space.xxl }}>
          {brief.steps.map((step, i) => <li key={i}><bdi>{step}</bdi></li>)}
        </ol>}
      </details>
      {brief.analytics && <VoiceTraffic report={brief.analytics} projectId={brief.project_id} />}
      {active && <span>Stopping skips future steps. Saved changes and submitted goals remain.</span>}
      {pending && running && !viaInbox && <span>Another request is in progress.</span>}
      <div style={{ display: 'flex', flexWrap: 'wrap', gap: space.md }}>
        {pending && <Button colors={colors} variant="primary" flashSuccess={false} disabled={busy || expired || (!!running && !viaInbox)}
          onClick={() => viaInbox ? setDecision(brief.approval_id!) : void act('approve')}>
          {viaInbox ? 'Review in Decisions' : 'Approve request'}
        </Button>}
        {brief.project_id && brief.goal_id && <Button colors={colors} variant="ghost" flashSuccess={false}
          onClick={() => openGoal(brief.project_id!, brief.goal_id!)}>Track goal</Button>}
        {!viaInbox && <Button colors={colors} variant="ghost" flashSuccess={false} disabled={busy || expired} onClick={() => void act('dismiss')}>
          {active ? 'Stop after this step' : 'Dismiss'}
        </Button>}
      </div>
      {decision && <AuditDecision id={decision} close={() => { setDecision(undefined); refresh(); }} />}
    </Slab>
  );
});
