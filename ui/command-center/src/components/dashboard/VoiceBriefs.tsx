import { memo, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { FiSmartphone, FiWatch } from 'react-icons/fi';
import { apiFetch } from '../../lib/api';
import { useCommandCenter } from '../../lib/store';
import { useToolOnScreen } from '../../lib/useToolOnScreen';
import { font, radius, space, tabularNums, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { Tooltip } from '../common/Tooltip';
import { Slab } from '../common/Slab';
import { DecisionInbox } from './decisions/DecisionInbox';
import { useDecisions } from './decisions/useDecisions';
import { useUsageRead } from './HomeUsagePoll';
import { revealFollowHeading, useFollowTarget } from './HenryFollow';
import { VoiceTraffic, type TrafficReport } from './VoiceTraffic';

const path = '/api/voice/briefs';
const statusText = {
  pending: 'Review request', running: 'In progress', completed: 'Request handled',
  stopped: 'Stopped', failed: 'Needs attention',
};

const stageText = {
  queued: 'Queued', running: 'Running', review: 'In review', complete: 'Marked complete on the board',
  stopped: 'Stopped', blocked: 'Blocked', unknown: 'Status unavailable',
};
interface Goal {
  id: string;
  stage: keyof typeof stageText;
  verified_commit?: string | null;
  landed_commit?: string | null;
  live_commit?: string | null;
  guard_recheck?: 'pending' | 'passed' | null;
}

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
  fix_decision_id?: string | null;
  fix_goal_ids?: string[];
  goals?: Goal[];
  analytics: TrafficReport | null;
  /** What a code goal may change once approved. Only the daemon knows. */
  scope?: string | null;
}

function current(b: Brief) {
  return b.status === 'running' || b.expires_at * 1000 > Date.now();
}

function validId(value: unknown): value is string {
  return typeof value === 'string' && /^[\w-]+$/.test(value);
}

function validGoal(goal: Goal) {
  const commits = [goal.verified_commit, goal.landed_commit, goal.live_commit];
  return validId(goal.id) && Object.prototype.hasOwnProperty.call(stageText, goal.stage) &&
    commits.every(value => value == null || typeof value === 'string') &&
    (goal.guard_recheck == null || goal.guard_recheck === 'pending' || goal.guard_recheck === 'passed');
}

function validBrief(b: Brief) {
  const { plan } = b;
  if (!plan || !['project', 'guard'].includes(plan.kind)) return false;
  if (typeof plan.create !== 'boolean' || typeof plan.analytics !== 'boolean') return false;
  const fields = [b.site_url, plan.project, plan.note, plan.research, plan.goal];
  if (fields.some(v => v !== null && typeof v !== 'string')) return false;
  if (b.scope != null && (typeof b.scope !== 'string' || !b.scope.trim())) return false;
  if (plan.kind === 'project' && !plan.project?.trim()) return false;
  if (b.fix_decision_id != null && (!validId(b.fix_decision_id) || !b.project_id ||
    plan.kind !== 'guard' || !plan.project || b.status === 'pending')) return false;
  if (b.fix_goal_ids != null && (!Array.isArray(b.fix_goal_ids) || !b.fix_goal_ids.every(validId))) return false;
  if (b.goals != null && (!Array.isArray(b.goals) || !b.goals.every(validGoal) ||
    new Set(b.goals.map(g => g.id)).size !== b.goals.length)) return false;
  return validId(b.id) && Object.prototype.hasOwnProperty.call(statusText, b.status) &&
    (b.source === 'phone' || b.source === 'watch') && typeof b.transcript === 'string' &&
    Number.isFinite(b.expires_at) && Array.isArray(b.steps) && b.steps.every(step => typeof step === 'string') &&
    [b.approval_id, b.project_id, b.goal_id].every(id => id === null || validId(id));
}

function readList({ briefs }: { briefs: Brief[] }) {
  if (!Array.isArray(briefs) || !briefs.every(validBrief) || new Set(briefs.map(b => b.id)).size !== briefs.length) {
    throw new Error('Invalid mobile requests');
  }
  // The daemon keeps queue order, oldest first. A recent, handled request
  // should never crowd out one still running or waiting for a decision.
  return briefs.filter(current).reverse();
}

function needsAction(b: Brief) {
  return b.status === 'pending' || b.status === 'running' || !!b.fix_decision_id;
}

function inFlight(b: Brief) {
  return b.goals?.some(goal => ['queued', 'running', 'review', 'blocked'].includes(goal.stage));
}

// Never apply a tap to a changed project, URL, approval route or plan. The
// daemon independently binds the project, checks scope again and claims once.
function samePreview(before: Brief, after: Brief) {
  return before.status === after.status && before.id === after.id && before.project_id === after.project_id
    && before.site_url === after.site_url && before.approval_id === after.approval_id && before.fix_decision_id === after.fix_decision_id
    && before.goal_id === after.goal_id && JSON.stringify(before.fix_goal_ids) === JSON.stringify(after.fix_goal_ids)
    && before.scope === after.scope
    && before.expires_at === after.expires_at && before.source === after.source
    && before.transcript === after.transcript && JSON.stringify(before.plan) === JSON.stringify(after.plan);
}

function Plan({ brief: { plan, site_url, scope } }: { brief: Brief }) {
  const { colors } = useTheme();
  if (plan.kind === 'guard') return plan.project
    ? <div>Read local Guard reports and 30 days of traffic. {site_url
      ? <>Open <bdi dir="ltr" style={{ color: colors.text }}>{site_url}</bdi> in the Mac app’s browser and time one page load.</>
      : 'No site is available to measure.'} Review any proposed fixes separately. Existing Guard automation stays active.</div>
    : <div>Refresh local Guard reports across all active projects with a configured source.
      Eligible fixes can enter the goal queue under existing policy. Each still needs tests and a separate recheck.</div>;
  return (
    <ul style={{ display: 'grid', gap: space.sm, margin: 0, paddingInlineStart: space.xxl, whiteSpace: 'pre-wrap' }}>
      {plan.create && <li>Create this project.</li>}
      {plan.note && <li>Save a project note<br /><bdi style={{ color: colors.text }}>{plan.note}</bdi></li>}
      {plan.analytics && <li>Report first-party traffic for the last 30 days.</li>}
      {(plan.goal || plan.research) && <li>
        Submit one goal under the project’s dispatch and review rules.
        {plan.research && <div>Research with sources · <bdi style={{ color: colors.text }}>{plan.research}</bdi></div>}
        {plan.goal && <div>Outcome · <bdi style={{ color: colors.text }}>{plan.goal}</bdi></div>}
        {scope && <div style={{ color: colors.text }}>{scope}</div>}
      </li>}
    </ul>
  );
}

type Gate = {
  id: string;
  request: string;
  project: string | null;
  action: 'voice_project_audit' | 'voice_project_work' | 'voice_guard_fixes';
};

function reviewGate(brief: Brief): Gate | undefined {
  if (brief.status === 'pending' && brief.approval_id) return {
    id: brief.approval_id, request: brief.id, project: brief.project_id,
    action: brief.plan.kind === 'guard' ? 'voice_project_audit' : 'voice_project_work',
  };
  if (brief.fix_decision_id) return {
    id: brief.fix_decision_id, request: brief.id, project: brief.project_id, action: 'voice_guard_fixes',
  };
}

function AuditDecision({ gate, close }: { gate: Gate; close: () => void }) {
  const inbox = useDecisions();
  const { showAll } = inbox;
  useEffect(() => { void showAll(); }, [showAll]);
  const { colors } = useTheme();
  const matches = inbox.data?.decisions.filter(d => d.id === gate.id) ?? [];
  const decision = matches[0];
  if (matches.length !== 1 || decision.status !== 'open' || decision.kind !== 'risk_gate' || decision.tier !== 2
    || decision.project_id !== gate.project || decision.payload?.action_class !== gate.action
    || !decision.detail?.trim() || decision.payload.description !== decision.detail) return (
    <div role="status">
      {inbox.loading ? 'Loading the approval…' : 'This approval is unavailable. Check Decisions.'}{' '}
      <Button colors={colors} variant="ghost" onClick={close} flashSuccess={false}>Back</Button>
    </div>
  );
  return <DecisionInbox inbox={inbox} focusId={gate.id} onClose={close} />;
}

function RequestMark({ color, source }: { color: string; source: Brief['source'] }) {
  const Icon = source === 'phone' ? FiSmartphone : FiWatch;
  return <Icon size={28} color={color} style={{ flex: 'none' }} aria-hidden="true" focusable="false" />;
}

// Trust only agreement between complete revision IDs. A board status or
// successful browser load alone says nothing about the version in production.
function proofForGoal(goal: Goal | undefined, guard: boolean) {
  const verified = goal?.verified_commit;
  const landed = goal?.landed_commit;
  const live = goal?.live_commit;
  const recheck = goal?.guard_recheck;
  const ids = [verified, landed, live].filter((s): s is string => s != null);
  const complete = goal?.stage === 'complete';
  const reviewable = complete || goal?.stage === 'review';
  const mismatch = ids.some(id => !/^(?:[0-9a-f]{40}|[0-9a-f]{64})$/i.test(id)) ||
    new Set(ids).size > 1 || (ids.length > 0 && !reviewable) ||
    (landed != null && !complete) || (recheck === 'passed' && (!reviewable || (!verified && !landed))) ||
    (live != null && (!verified || !landed || !complete));
  if (mismatch) return { mismatch: true } as const;
  const deployed = !!live && (!(guard || recheck != null) || recheck === 'passed');
  return {
    mismatch: false,
    commit: verified ?? landed,
    evidence: [verified && ((guard || recheck != null) && recheck !== 'passed' ? 'Tests passed' : 'Verified'), landed && 'Landed', deployed && 'Live'].filter(Boolean).join(' · '),
    missing: [landed && !verified && 'Verification unconfirmed', landed && !deployed && 'Deployment unconfirmed'].filter(Boolean).join(' · '),
    recheck,
  } as const;
}

function GoalLinks({ brief }: { brief: Brief }) {
  const { colors } = useTheme();
  const openGoal = useCommandCenter(s => s.openGoalDetail);
  const { project_id: project, goal_id, fix_goal_ids = [], goals = [] } = brief;
  const linked = [...(goal_id ? [goal_id] : []), ...fix_goal_ids];
  const ids = [...new Set(linked)];
  if (!project || !ids.length) return null;
  const links = ids.map((id, index) => {
    const goal = goals.find(g => g.id === id);
    const proof = proofForGoal(goal, brief.plan.kind === 'guard' || fix_goal_ids.includes(id));
    return <div key={id} style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: space.md }}>
      <Button colors={colors} variant="ghost" flashSuccess={false} onClick={() => openGoal(project, id)}>
        {ids.length === 1 ? 'Track goal' : `Track goal ${index + 1}`}
      </Button>
      {goal && <span style={{ color: goal.stage === 'blocked' ? colors.warningText : colors.text }}>{stageText[goal.stage]}</span>}
      {proof.mismatch ? <span style={{ color: colors.warningText }}>Revision evidence does not match</span> : <>
        {proof.commit && <Tooltip content={<bdi dir="ltr" style={{ overflowWrap: 'anywhere' }}>{proof.commit}</bdi>}>
          <span role="group" tabIndex={0} aria-label={`${proof.evidence} · ${proof.commit}`} style={{ display: 'inline-flex', alignItems: 'baseline', gap: space.xs }}>
          {proof.evidence}
          <bdi dir="ltr" style={{ color: colors.text, fontFamily: font.mono, fontSize: textSize.caption }}>
            {proof.commit.slice(0, 9)}
          </bdi>
        </span></Tooltip>}
        {proof.recheck && <span style={{ color: proof.recheck === 'passed' ? colors.successText : colors.textMuted }}>
          Guard recheck {proof.recheck}
        </span>}
        {proof.missing && <span>{proof.missing}</span>}
      </>}
    </div>;
  });
  if (ids.length === 1) return links[0];
  const blocked = goals.filter(g => g.stage === 'blocked').length;
  const running = goals.filter(g => g.stage === 'running').length;
  const review = goals.filter(g => g.stage === 'review').length;
  return (
    <details className="pa-home-fold">
      <summary style={{ color: colors.accentText, paddingBlock: space.xs }}>
        {ids.length} goals{running > 0 && ` · ${running} running`}{review > 0 && ` · ${review} in review`}
        {blocked > 0 && ` · ${blocked} blocked`}
      </summary>
      <div style={{ display: 'grid', gap: space.md, paddingTop: space.sm }}>{links}</div>
    </details>
  );
}

export const VoiceBriefs = memo(function VoiceBriefs() {
  const { colors } = useTheme();
  const home = useToolOnScreen('dashboard');
  const target = useFollowTarget();
  const [foreground, setForeground] = useState(() => !document.hidden);
  const visible = foreground && home;
  const [briefs, setBriefs] = useState<Brief[]>([]);
  const [selected, setSelected] = useState<{ id: string; status: Brief['status']; newest: string }>();
  const [decision, setDecision] = useState<Gate>();
  const [notice, setNotice] = useState<{ id: string; text: string }>();
  const [busy, setBusy] = useState(false);
  const inflight = useRef<AbortController | null>(null);
  const heading = useRef<HTMLHeadingElement>(null);
  const opener = useRef<HTMLButtonElement>(null);
  const restore = useRef<string>();
  const running = briefs.some(b => b.status === 'running');
  const { failed, refresh } = useUsageRead<{ briefs: Brief[] }>(
    path, running ? 1200 : 4000, visible, response => {
      const next = readList(response);
      setBriefs(previous => {
        if (!previous.length && !next.length) return previous;
        if (previous.length === next.length && JSON.stringify(previous) === JSON.stringify(next)) {
          return previous;
        }
        return next;
      });
      if (!inflight.current) setBusy(false);
    },
  );

  useEffect(() => {
    const change = () => setForeground(!document.hidden);
    document.addEventListener('visibilitychange', change);
    return () => document.removeEventListener('visibilitychange', change);
  }, []);
  useEffect(() => {
    if (!visible) {
      setBriefs([]);
      setSelected(undefined);
      setDecision(undefined);
      setBusy(false);
      setNotice(undefined);
      restore.current = undefined;
    }
    return () => {
      inflight.current?.abort();
      inflight.current = null;
    };
  }, [visible]);

  // A manual look back lasts until a new request arrives or its work ends.
  // Never swap a live approval dialog to another decision during a poll.
  const reviewing = decision && briefs.find(b => {
    const gate = reviewGate(b);
    return gate && gate.id === decision.id && gate.request === decision.request &&
      gate.project === decision.project && gate.action === decision.action;
  });
  const chosen = selected && selected.newest === briefs[0]?.id &&
    briefs.find(b => b.id === selected.id && (b.status === selected.status || needsAction(b)));
  const focus = !decision && !busy ? target : undefined;
  const followed = focus && briefs.find(b => b.id === focus.id);
  const brief = reviewing || (focus ? followed : chosen || briefs.find(needsAction) || briefs.find(inFlight) || briefs[0]);
  const gate = brief && reviewGate(brief);
  const newest = briefs[0]?.id;
  const followedStatus = followed?.status;
  const catchingUp = !!focus && (!followedStatus ||
    (followedStatus === 'pending' && focus.status !== 'pending') ||
    (followedStatus === 'running' && !['pending', 'running'].includes(focus.status)));
  useEffect(() => {
    // The lightweight Follow stream may be ahead of the Home details poll.
    // Request the actual preview once instead of offering an unrelated action.
    if (visible && catchingUp) refresh();
  }, [visible, catchingUp, focus?.id, focus?.status, refresh]);
  useLayoutEffect(() => {
    if (!visible || !focus || !followedStatus || !newest || catchingUp || failed) return;
    // Pointer-down pauses Follow before the click. Keep the same controls
    // under the pointer through that pause, including on an older request.
    setSelected({ id: focus.id, status: followedStatus, newest });
    if (heading.current && focus.reveal) revealFollowHeading(heading.current);
  }, [visible, focus, followedStatus, newest, catchingUp, failed]);
  useEffect(() => {
    if (decision && (!reviewing || failed)) setDecision(undefined);
    if (!decision && restore.current) {
      const same = restore.current === gate?.id;
      restore.current = undefined;
      if (visible && !failed) {
        const target = same && opener.current && !opener.current.disabled ? opener.current : heading.current;
        target?.focus({ preventScroll: true });
      }
    }
  }, [decision, reviewing, gate?.id, failed, visible]);

  if (!visible || (!brief && !focus)) return null;
  if (failed) return <p role="status" style={{ color: colors.warningText }}>Couldn’t refresh requests.{' '}
    <Button colors={colors} variant="ghost" flashSuccess={false} onClick={refresh}>Retry</Button>
  </p>;

  if (!brief || catchingUp) return <p role="status" style={{ color: colors.textMuted }}>Loading the current request…</p>;

  const pending = brief.status === 'pending';
  const active = brief.status === 'running';
  const expired = !current(brief);
  const viaInbox = pending && !!gate;
  const index = briefs.indexOf(brief);
  const latest = brief.steps[brief.steps.length - 1];
  const message = notice?.id === brief.id ? notice.text : '';
  const notify = (text: string) => setNotice({ id: brief.id, text });
  const move = (offset: number) => {
    const next = briefs[(index + offset + briefs.length) % briefs.length];
    setSelected({ id: next.id, status: next.status, newest: briefs[0].id });
    setNotice(undefined);
  };

  const act = async (action: 'approve' | 'dismiss' | 'review') => {
    if (inflight.current || busy || expired || !current(brief) || document.hidden || decision) return;
    if (action === 'review' && !gate) return;
    if (action === 'approve' && (!pending || running || viaInbox)) return;
    if (action === 'dismiss' && gate && !active) return;
    const request = new AbortController();
    inflight.current = request;
    const timeout = setTimeout(() => request.abort(), 12_000);
    setBusy(true);
    setNotice(undefined);
    try {
      // Recheck the target and approval path, including the transition from
      // audit to fix review. A stale dismiss must never become a stop.
      const fresh = readList(await apiFetch<{ briefs: Brief[] }>(path, { signal: request.signal, cache: 'no-store' }));
      if (request.signal.aborted || document.hidden || !fresh.some(b => samePreview(brief, b))) {
        if (inflight.current === request) notify('This request changed. Review the latest status.');
        return;
      }
      if (action === 'approve' && fresh.some(b => b.status === 'running')) {
        notify('A request just started. Review again when it finishes.');
        return;
      }
      if (action === 'review') {
        if (gate) {
          restore.current = gate.id;
          setDecision(gate);
        }
        return;
      }
      const query = action === 'dismiss' ? `?expected_status=${encodeURIComponent(brief.status)}` : '';
      await apiFetch<void>(`${path}/${encodeURIComponent(brief.id)}/${action}${query}`, {
        method: 'POST', signal: request.signal,
      });
      if (inflight.current === request) {
        if (action === 'dismiss' && !active) setSelected(undefined);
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

  const accent = brief.status === 'failed' || expired ? colors.warningText :
    active || pending || gate ? colors.accentText : colors.textMuted;
  const anchor = { id: 'henry-requests', 'data-request-id': brief.id };
  const status = expired ? 'Expired' : brief.fix_decision_id ? 'Review fixes' :
    brief.status === 'completed' && brief.plan.kind === 'guard' ? 'Report ready' : statusText[brief.status];
  return (
    <Slab {...anchor} as="section" aria-label="Mobile requests" padding={space.xxl} style={{
      display: 'flex', flexDirection: 'column', gap: space.md, marginBottom: 'var(--home-request-bottom, var(--pa-space-xl))',
      minHeight: 'var(--home-request-height, auto)', scrollMarginBlock: space.huge, color: colors.textMuted, fontFamily: font.body,
      fontSize: textSize.small, lineHeight: 1.5, overflowWrap: 'anywhere',
      backgroundImage: `radial-gradient(ellipse 140px 90px at 0% 0%, ${colors.cyanSoft}, transparent)`,
    }}>
      <header style={{ display: 'flex', gap: space.xl, flexWrap: 'wrap', alignItems: 'center' }}>
        <div style={{ display: 'flex', alignItems: 'center', gap: space.lg, flex: '1 1 220px', minWidth: 0 }}>
          <RequestMark color={accent} source={brief.source} />
          <div style={{ minWidth: 0 }}>
            <div style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'baseline', gap: space.sm, fontSize: textSize.caption }}>
              <span>{brief.source === 'phone' ? 'Phone request' : 'Watch request'}</span>
              <span aria-hidden="true">·</span>
              <span style={{ color: accent, fontWeight: 600 }}>{status}</span>
              {pending && !expired && <span style={tabularNums}>until{' '}
                {new Date(brief.expires_at * 1000).toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' })}
              </span>}
            </div>
            <h2 ref={heading} tabIndex={-1} style={{ margin: 0, fontFamily: font.display, fontWeight: 550,
              letterSpacing: '-0.02em', lineHeight: 1.25, color: colors.text, fontSize: textSize.title, scrollMarginBlock: space.huge }}>
              {brief.plan.kind === 'guard' && 'Guard · '}<bdi>{brief.plan.project ?? 'All active projects'}</bdi>
            </h2>
          </div>
        </div>
        {briefs.length > 1 && <nav aria-label="Browse requests" style={{
          display: 'flex', alignItems: 'center', gap: space.sm, fontSize: textSize.caption, ...tabularNums,
        }}>
          <Button colors={colors} variant="bare" flashSuccess={false} disabled={busy || !!decision}
            aria-label="Previous request" onClick={() => move(-1)}>‹</Button>
          <span aria-live="polite">{index + 1} of {briefs.length}</span>
          <Button colors={colors} variant="bare" flashSuccess={false} disabled={busy || !!decision}
            aria-label="Next request" onClick={() => move(1)}>›</Button>
        </nav>}
      </header>

      {pending && <div style={{
        padding: space.xl, borderRadius: radius.md, background: colors.fillSubtle, fontSize: textSize.body,
      }}><Plan brief={brief} /></div>}
      {(latest || active || message || brief.fix_decision_id) && (
        <div role="status" aria-atomic="true" style={{ fontSize: textSize.body, color: colors.text }}>
          {latest ? <bdi>{latest}</bdi> : active && 'Checking the project scope…'}
          {brief.fix_decision_id && <div style={{ color: colors.accentText }}>Guard fixes are ready for review.</div>}
          {message && <div style={{ color: colors.warningText }}>{message}</div>}
        </div>
      )}
      {!pending && <GoalLinks key={'goals-' + brief.id} brief={brief} />}
      {brief.analytics && <VoiceTraffic key={'traffic-' + brief.id} report={brief.analytics} projectId={brief.project_id} />}
      {active && !message && <div style={{ display: 'flex', gap: space.sm, alignItems: 'center', flexWrap: 'wrap', fontSize: textSize.caption }}>
        <span aria-hidden="true" style={{ width: 6, height: 6, borderRadius: radius.pill, background: colors.cyan }} />
        <span>If you stop, saved work and submitted goals remain.</span>
      </div>}
      {pending && running && !viaInbox && <span>Another request is in progress.</span>}
      <div style={{ display: 'flex', alignItems: 'flex-start', flexWrap: 'wrap', gap: space.md, marginTop: 'auto' }}>
        <details key={brief.id} className="pa-home-fold" style={{ flex: '1 1 140px', minWidth: 0 }}>
          <summary style={{ paddingBlock: space.xs, fontSize: textSize.caption }}>
            {pending ? 'Original request' : 'Request and activity'}
          </summary>
          <blockquote style={{ margin: 0, paddingBlock: space.md, whiteSpace: 'pre-wrap' }}>
            <bdi>{brief.transcript}</bdi>
          </blockquote>
          {!pending && <Plan brief={brief} />}
          {brief.steps.length > 0 && <ol style={{ paddingInlineStart: space.xxl }}>
            {brief.steps.map((step, i) => <li key={i}><bdi>{step}</bdi></li>)}
          </ol>}
        </details>
        <div key={brief.id + brief.status} style={{ display: 'flex', alignItems: 'center', gap: space.sm, flexWrap: 'wrap' }}>
          {gate && <Button ref={opener} colors={colors} variant="primary" size="large" flashSuccess={false}
            disabled={busy || expired || !!decision} onClick={() => void act('review')}>
            {viaInbox ? 'Review in Decisions' : 'Review fixes'}
          </Button>}
          {pending && !viaInbox && <Button colors={colors} variant="primary" size="large" flashSuccess={false}
            disabled={busy || expired || running} onClick={() => void act('approve')}>Approve request</Button>}
          {(!gate || active) && <Button colors={colors} variant={active ? 'ghost' : 'bare'} flashSuccess={false}
            disabled={busy || expired || !!decision} onClick={() => void act('dismiss')}>
            {active ? 'Stop after this step' : 'Dismiss'}
          </Button>}
        </div>
      </div>
      {decision && reviewing && <AuditDecision key={decision.id} gate={decision} close={() => {
        setDecision(undefined);
        refresh();
      }} />}
    </Slab>
  );
});
