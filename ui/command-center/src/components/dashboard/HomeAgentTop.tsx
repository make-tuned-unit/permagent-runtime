/**
 * The agent-first top of Home (glass facelift, lane A; live containers 2026-11-24).
 *
 *   greeting row  -> a greeting and ONE compact count line (not three)
 *   the hero      -> one task's story: what changed, why it matters, what the
 *                    choices do, with the verified result (HomeHero.tsx)
 *   also          -> flat rows for the other running / finished / stalled items
 *   (empty hero)  -> a new install's honest first screen
 *
 * "Waiting for you" is the Decisions card in the grid below (cards/
 * WaitingForYouCard.tsx), so it stays movable in Customize; this block is the
 * fixed part. Everything shown is a real row: `/api/dashboard` (running turns,
 * recent sessions, stats), `/api/dashboard/insights` (overnight digest, the
 * daemon's top pick, decision count), `/api/decisions` and the evidence the hub
 * holds for the leading decision's goal, `/api/owner` (the name) and
 * `/api/governance/spend` (model spend). A source that has not answered adds
 * nothing; with nothing to brief the hero does not render.
 *
 * Motion: the hero's work-start / stale / recovered signals are fed from the
 * dashboard poll through the pure reducer (lib/surfaceActivity), so the first
 * read, an identical poll and a remount are all silent. The entrance stagger
 * plays on the first reveal in this window only (module flag). Reduce Motion
 * turns `.pa-enter` into a static state in index.css.
 */
import { useEffect, useMemo, useRef, useState, type CSSProperties, type ReactNode } from 'react';
import { FiMessageCircle } from 'react-icons/fi';
import { font, radius, shape, space, surfaceMotion, tabularNums, textSize, type } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Slab } from '../common/Slab';
import { Button } from '../common/Button';
import { apiFetch, type SpendSnapshot } from '../../lib/api';
import { useCommandCenter } from '../../lib/store';
import { useOwner } from '../settings/useOwner';
import { usePersona } from '../settings/useSettings';
import { useOrchestratorName } from '../world/shared/useOrchestratorName';
import { useDashboardInsights } from './cards/useDashboardInsights';
import { useDecisions } from './decisions/useDecisions';
import { DecisionInbox } from './decisions/DecisionInbox';
import { useHeldElsewhere } from './decisions/DecisionReview.heldStore';
import { decisionsClient } from './decisions/client';
import { feedActivity } from '../common/useSurfaceMotion';
import { pressable } from '../common/pressable';
import type { Decision } from './decisions/types';
import type { DashboardData } from './useDashboard';
import type { DashboardInsights } from './cards/useDashboardInsights';
import {
  briefingFacts, elapsedShort, firstName, greetingFor, hasBriefing, usableInsights,
  type BriefingInput,
} from './homeBriefing';
import { HomeHeroView } from './HomeHero';
import { usePublishHeroDecision } from './heroDecision';
import { runViewTransition } from '../../lib/viewTransition';
import { countSummary, leadOf, pickLeadDecision, type DecisionBrief, type HeroEvidence } from './heroFacts';

/** Played once per window. Module state, so a remount (Home is revisited) is quiet. */
let revealed = false;
/** Test hook: a fresh window. */
export function resetHomeReveal() { revealed = false; }

function useFirstReveal(): boolean {
  const first = useRef(!revealed).current;
  useEffect(() => { revealed = true; }, []);
  return first;
}

const enterStyle = (first: boolean, index: number): CSSProperties | undefined =>
  first ? ({ '--pa-enter-delay': `${index * surfaceMotion.enterStagger}ms` } as CSSProperties) : undefined;
const enterClass = (first: boolean) => (first ? 'pa-enter' : undefined);

export interface HomeSpend { totalUsd: number; sessions: number }

export interface HomeAgentTopViewProps {
  data: DashboardData;
  insights: DashboardInsights | null;
  watcherInsightFailed?: boolean;
  ownerName: string | null;
  agentName: string;
  spend: HomeSpend | null;
  /** Local hour 0-23; injectable for tests. */
  hour?: number;
  now?: number;
  /** The open decision the hero leads with, when there is one. */
  decision?: Decision | null;
  evidence?: HeroEvidence | null;
  evidenceLoading?: boolean;
  /** Parked goals requiring attention; null until the decisions read answers. */
  attentionGoals?: number | null;
  /** Current open decision count from the decisions read; null while unavailable. */
  pendingDecisions?: number | null;
  /** Whether the insights read is failed or the Watcher field is unavailable. */
  watcherInsightFailed?: boolean;
  /** The dashboard poll is failing: what is shown is the last thing confirmed. */
  stale?: boolean;
  lastOkAt?: number | null;
  /** A session that left the running list and was not confirmed finished. */
  stopped?: { id: string; title: string } | null;
  onOpenSession: (id: string) => void;
  onOpenGoal: (projectId: string, goalId: string) => void;
  onReviewDecision?: (id: string) => void;
  onAskDecision?: (id: string) => void;
  onChat: () => void;
}

function Dot({ live }: { live?: boolean }) {
  const { colors } = useTheme();
  return (
    <span aria-hidden style={{
      width: 7, height: 7, borderRadius: radius.pill, flexShrink: 0,
      background: live ? colors.cyan : colors.textDim,
    }} />
  );
}

function ColumnTitle({ children }: { children: ReactNode }) {
  const { colors } = useTheme();
  return <div style={{ ...type.label, fontFamily: font.body, color: colors.textDim, marginBottom: space.md }}>{children}</div>;
}

function Row({ onActivate, label, children }: { onActivate?: () => void; label?: string; children: ReactNode }) {
  const { colors } = useTheme();
  const control = onActivate ? pressable(onActivate, { label }) : undefined;
  return (
    <div
      {...control}
      style={{
        display: 'flex', alignItems: 'center', gap: space.lg, minWidth: 0,
        padding: `${space.lg}px ${space.xl}px`, borderRadius: radius.md,
        background: colors.fillSubtle, fontFamily: font.body, fontSize: textSize.small, color: colors.text,
      }}
    >
      {children}
    </div>
  );
}

const ellipsis: CSSProperties = { overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', minWidth: 0 };
const formatWatcherDate = (value: string) => new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeZone: 'UTC' }).format(new Date(value));

export function HomeAgentTopView(props: HomeAgentTopViewProps) {
  const { data, insights, ownerName, agentName, spend, onOpenSession, onOpenGoal, onChat } = props;
  const watcherInsightFailed = props.watcherInsightFailed ?? false;
  const { colors } = useTheme();
  const first = useFirstReveal();
  const watcherInsightFailed = props.watcherInsightFailed ?? false;
  const hour = props.hour ?? new Date().getHours();
  const now = props.now ?? Date.now();
  const rawWatcherLatest = insights?.watcherInsight?.latest ?? null;
  const candidateTimestamp = rawWatcherLatest ? new Date(rawWatcherLatest.createdAt) : null;
  const timestampIsValid = candidateTimestamp !== null && Number.isFinite(candidateTimestamp.getTime())
    && candidateTimestamp.getTime() <= now;
  const watcherLatest = timestampIsValid ? rawWatcherLatest : null;
  const watcherInvalid = rawWatcherLatest !== null && !timestampIsValid;
  const watcherIsToday = candidateTimestamp !== null && timestampIsValid
    && candidateTimestamp.toISOString().slice(0, 10) === new Date(now).toISOString().slice(0, 10);
  const input: BriefingInput = useMemo(() => ({ data, insights, agentName }), [data, insights, agentName]);
  const facts = briefingFacts(input);
  const decision = props.decision ?? null;
  const pendingDecisions = props.pendingDecisions ?? facts.needYou;
  const needYou = decision ? Math.max(pendingDecisions ?? 0, 1) : pendingDecisions;
  const counts = countSummary({ needYou, attention: props.attentionGoals ?? null, running: facts.running, finished: insights ? facts.finished : null });
  const lead = leadOf({ decision, agentName, inFlight: data.in_flight, stopped: props.stopped ?? null, insights });
  const showHero = lead !== null || hasBriefing(input);
  const digest = insights?.overnightDigest;
  // The other things going on, flat: whatever the hero is NOT about.
  const also = [
    ...(lead?.kind === 'working' ? data.in_flight.slice(1) : decision ? data.in_flight : []).slice(0, 2)
      .map(s => ({ key: `run-${s.id}`, kind: 'Running' as const, id: s.id, title: s.title, projectId: null as string | null, extra: elapsedShort(s.started_at, now) })),
    ...(lead?.kind === 'finished' ? (digest?.finished ?? []).slice(1) : digest?.finished ?? []).slice(0, 2)
      .map(i => ({ key: `fin-${i.id}`, kind: 'Finished' as const, id: i.id, title: i.title, projectId: i.projectId, extra: null as string | null })),
    ...(lead?.kind === 'stalled' ? [] : digest?.stalledNew ?? []).slice(0, 1)
      .map(i => ({ key: `stl-${i.id}`, kind: 'Stalled' as const, id: i.id, title: i.title, projectId: i.projectId, extra: null as string | null })),
  ];
  const name = firstName(ownerName);
  // A new install: nothing running, nothing finished, nothing ever said.
  const brandNew = !showHero && data.stats.sessions_total === 0 && insights !== null
    && insights.fleetKpis.activeGoalCount === 0;

  return (
    <section aria-label="Today" data-testid="home-agent-top" style={{ marginBottom: space.xxl }}>
      <div data-testid="home-greeting" className={enterClass(first)} style={{
        ...enterStyle(first, 0), marginBottom: showHero || brandNew ? space.xl : 0,
      }}>
        <h2 style={{
          margin: 0, fontFamily: font.display, fontSize: textSize.display, fontWeight: 600,
          letterSpacing: '-0.02em', lineHeight: 1.15, color: colors.text,
        }}>
          {greetingFor(hour)}{name ? `, ${name}` : ''}
        </h2>
        {counts && (
          <p data-testid="home-counts" style={{
            margin: `${space.md}px 0 0`, fontFamily: font.body, fontSize: textSize.body,
            lineHeight: 1.45, color: colors.textMuted, ...tabularNums,
          }}>{counts}</p>
        )}
      </div>

      {(insights?.watcherInsight || watcherInsightFailed) && (
        <Slab
          as="section"
          aria-label="Daily Watcher insight"
          data-testid="home-watcher-insight"
          padding={space.lg}
          className={enterClass(first)}
          style={{ ...enterStyle(first, 1), marginBottom: space.xl, borderRadius: shape.card }}
        >
          <div style={{ display: 'flex', alignItems: 'baseline', gap: space.md, marginBottom: space.xs }}>
            <span aria-hidden style={{ color: colors.purpleBright }}>◆</span>
            <strong style={{ fontFamily: font.display, fontSize: textSize.body, color: colors.text }}>The Watcher</strong>
            <span style={{ fontSize: textSize.caption, color: colors.textMuted }}>Daily insight</span>
          </div>
          {watcherInvalid ? (
            <p data-testid="home-watcher-error" role="status" style={{ margin: 0, fontFamily: font.body, fontSize: textSize.caption, lineHeight: 1.5, color: colors.textMuted }}>
              Couldn’t verify the latest Watcher insight timestamp.
            </p>
          ) : watcherInsightFailed ? (
            <>
              <p data-testid="home-watcher-error" role="status" style={{ margin: 0, fontFamily: font.body, fontSize: textSize.caption, lineHeight: 1.5, color: colors.textMuted }}>
                {watcherLatest
                  ? `Couldn’t refresh today’s Watcher insight. Showing the last confirmed observation from ${formatWatcherDate(watcherLatest.createdAt)}.`
                  : 'Couldn’t load today’s Watcher insight. No confirmed observation is available.'}
              </p>
              {watcherLatest && (
                <p data-testid="home-watcher-stale-text" style={{ margin: `${space.xs}px 0 0`, fontFamily: font.body, fontSize: textSize.caption, lineHeight: 1.5, color: colors.textMuted }}>
                  {watcherLatest.text}
                </p>
              )}
            </>
          ) : watcherIsToday && watcherLatest ? (
            <>
              <p data-testid="home-watcher-text" style={{ margin: `0 0 ${space.xs}px`, fontFamily: font.body, fontSize: textSize.body, lineHeight: 1.5, color: colors.text }}>
                {watcherLatest.text}
              </p>
              <div style={{ fontSize: textSize.caption, color: colors.textMuted }}>
                {`${watcherLatest.projectName} · ${formatWatcherDate(watcherLatest.createdAt)}`}
              </div>
            </>
          ) : watcherLatest ? (
            <p data-testid="home-watcher-quiet" style={{ margin: 0, fontFamily: font.body, fontSize: textSize.caption, lineHeight: 1.5, color: colors.textMuted }}>
              No new insight today. Last insight: {formatWatcherDate(watcherLatest.createdAt)}.
            </p>
          ) : (
            <p data-testid="home-watcher-quiet" style={{ margin: 0, fontFamily: font.body, fontSize: textSize.caption, lineHeight: 1.5, color: colors.textMuted }}>
              No Watcher insight yet.
            </p>
          )}
        </Slab>
      )}

      {showHero && lead && (
        <div className={enterClass(first)} style={enterStyle(first, 1)}>
          <HomeHeroView
            lead={lead}
            agentName={agentName}
            evidence={props.evidence ?? null}
            evidenceLoading={props.evidenceLoading}
            stale={props.stale ?? false}
            lastOkAt={props.lastOkAt ?? null}
            now={now}
            onReview={props.onReviewDecision ?? (() => {})}
            onAsk={props.onAskDecision}
            onOpenSession={onOpenSession}
            onOpenGoal={onOpenGoal}
          />
        </div>
      )}

      {showHero && (also.length > 0 || (spend && spend.totalUsd > 0)) && (
        <div className={enterClass(first)} style={{ ...enterStyle(first, 2), marginTop: space.lg }}>
          {also.length > 0 && (
            <div data-testid="home-also">
              <ColumnTitle>Also</ColumnTitle>
              <div style={{ display: 'grid', gap: space.md, gridTemplateColumns: 'repeat(auto-fit, minmax(260px, 1fr))' }}>
                {also.map(item => (
                  <Row
                    key={item.key}
                    onActivate={() => (item.kind === 'Stalled' && item.projectId ? onOpenGoal(item.projectId, item.id) : item.kind === 'Stalled' ? undefined : onOpenSession(item.id))}
                    label={`Open ${item.title}`}
                  >
                    {item.kind === 'Running' ? <Dot live /> : (
                      <span style={{ ...type.caption, fontWeight: 600, color: item.kind === 'Stalled' ? colors.warning : colors.textMuted, flexShrink: 0 }}>
                        {item.kind}
                      </span>
                    )}
                    <span style={{ ...ellipsis, flex: 1 }}>{item.title}</span>
                    {item.extra && <span style={{ color: colors.textMuted, ...type.caption, ...tabularNums, flexShrink: 0 }}>{item.extra}</span>}
                  </Row>
                ))}
              </div>
            </div>
          )}
          {spend && spend.totalUsd > 0 && (
            <div data-testid="home-spend" style={{
              marginTop: also.length > 0 ? space.lg : 0,
              fontFamily: font.body, ...type.caption, color: colors.textMuted, ...tabularNums,
            }}>
              Model spend to date: ${spend.totalUsd.toFixed(2)} across {spend.sessions} {spend.sessions === 1 ? 'session' : 'sessions'}
            </div>
          )}
        </div>
      )}

      {brandNew && (
        <Slab
          as="section"
          aria-label="Nothing yet"
          data-testid="home-empty"
          padding={space.huge * 1.5}
          className={enterClass(first)}
          style={{ ...enterStyle(first, 1), display: 'flex', alignItems: 'center', gap: space.xxl, flexWrap: 'wrap', borderRadius: shape.card }}
        >
          <div style={{ flex: '1 1 320px', minWidth: 0 }}>
            <div style={{ display: 'flex', alignItems: 'center', gap: space.md, color: colors.textMuted, marginBottom: space.md }}>
              <FiMessageCircle size={16} aria-hidden />
            </div>
            <div style={{ fontFamily: font.display, fontSize: textSize.title, fontWeight: 600, letterSpacing: '-0.015em', color: colors.text }}>
              {agentName} will report here
            </div>
            <p style={{ margin: `${space.md}px 0 0`, fontFamily: font.body, fontSize: textSize.body, lineHeight: 1.5, color: colors.textMuted, maxWidth: 520 }}>
              Ask for something and hand it off. What your agents did, found and need from you shows up on this page.
            </p>
          </div>
          <Button colors={colors} variant="primary" size="large" flashSuccess={false} onClick={onChat}>
            Chat with {agentName}
          </Button>
        </Slab>
      )}
    </section>
  );
}

/** The evidence the hub holds for a decision's goal, read once per decision. */
const evidenceCache = new Map<string, HeroEvidence>();
export function useHeroEvidence(brief: DecisionBrief | null): { evidence: HeroEvidence | null; loading: boolean } {
  const key = brief?.goalId && brief.projectId ? `${brief.projectId}/${brief.goalId}` : null;
  const [state, setState] = useState<{ key: string | null; evidence: HeroEvidence | null; loading: boolean }>({ key: null, evidence: null, loading: false });
  useEffect(() => {
    if (!key || !brief?.goalId || !brief.projectId) { setState({ key: null, evidence: null, loading: false }); return; }
    const cached = evidenceCache.get(key);
    if (cached) { setState({ key, evidence: cached, loading: false }); return; }
    let live = true;
    setState({ key, evidence: null, loading: true });
    void Promise.all([
      decisionsClient.evidence(brief.projectId, brief.goalId),
      decisionsClient.dispatchEvidence(brief.projectId, brief.goalId),
    ]).then(([digest, dispatch]) => {
      const evidence: HeroEvidence = { digest, dispatch };
      if (evidenceCache.size > 20) evidenceCache.clear();
      evidenceCache.set(key, evidence);
      if (live) setState({ key, evidence, loading: false });
    }).catch(() => { if (live) setState({ key, evidence: null, loading: false }); });
    return () => { live = false; };
  }, [key, brief?.goalId, brief?.projectId]);
  return { evidence: state.key === key ? state.evidence : null, loading: key !== null && (state.key !== key || state.loading) };
}

/** The wired block: owns the reads the view needs beyond `/api/dashboard`. */
export function HomeAgentTop({ data, failing = false, lastOkAt = null }: { data: DashboardData; failing?: boolean; lastOkAt?: number | null }) {
  const { data: rawInsights, refreshError: insightsFailed, watcherUnavailable } = useDashboardInsights();
  const watcherFailed = insightsFailed || watcherUnavailable;
  const insights = usableInsights(rawInsights);
  const { data: owner } = useOwner();
  const { data: persona } = usePersona();
  const configured = useOrchestratorName();
  const agentName = persona?.display_name ?? configured ?? 'Your agent';
  const decisions = useDecisions();
  // A decision a tile is holding (or sending) an answer for is not offered again here.
  const heldOnPage = useHeldElsewhere();
  const decision = pickLeadDecision(decisions.data?.decisions.filter(d => !heldOnPage.has(d.id)), insights);
  usePublishHeroDecision(decision?.id ?? null);
  const brief = useMemo(() => (decision ? { id: decision.id, goalId: decision.goal_id, projectId: decision.project_id } as DecisionBrief : null), [decision?.id, decision?.goal_id, decision?.project_id]); // eslint-disable-line react-hooks/exhaustive-deps
  const { evidence, loading: evidenceLoading } = useHeroEvidence(brief);
  const [spend, setSpend] = useState<HomeSpend | null>(null);
  useEffect(() => {
    let live = true;
    const read = async () => {
      try {
        const s = await apiFetch<SpendSnapshot>('/api/governance/spend?limit=1');
        if (live && typeof s?.runningTotalUsd === 'number') setSpend({ totalUsd: s.runningTotalUsd, sessions: s.sessionCount });
      } catch { /* spend is optional: the line just stays out */ }
    };
    void read();
    const id = setInterval(read, 60_000);
    return () => { live = false; clearInterval(id); };
  }, []);

  // Work starts / goes stale / comes back: the dashboard poll, through the
  // pure reducer. The first read is a silent baseline; an identical poll is
  // nothing. A running session has no real progress figure (the dashboard's
  // `progress` is elapsed-time arithmetic), so none is passed.
  const known = useRef(new Map<string, string>());
  const [stopped, setStopped] = useState<{ id: string; title: string } | null>(null);
  const sessionsKey = data.in_flight.map(s => `${s.id}:${s.state}`).join('|');
  useEffect(() => {
    for (const s of data.in_flight) known.current.set(s.id, s.title);
    // No `terminalIds`, on purpose: the dashboard's `recent` rows say "completed"
    // for any session idle for two minutes (dashboard.rs: "we have no explicit
    // pause/stop events"), which is an inference, not a confirmation. Passing
    // them would turn "stopped answering" into "finished". When the hub serves a
    // real terminal state, its ids belong here.
    const transitions = feedActivity({
      source: 'sessions',
      entities: data.in_flight.map(s => ({ id: s.id, revision: s.state })),
      ok: !failing,
    });
    for (const t of transitions) {
      if (t.type === 'stop' && !t.confirmed) setStopped({ id: t.id, title: known.current.get(t.id) ?? 'A session' });
      if (t.type === 'start' && t.source === 'sessions') setStopped(null);
    }
  }, [sessionsKey, failing]); // eslint-disable-line react-hooks/exhaustive-deps

  const switchToSession = useCommandCenter(s => s.switchToSession);
  const openChatDock = useCommandCenter(s => s.openChatDock);
  const openGoalDetail = useCommandCenter(s => s.openGoalDetail);
  const [reviewId, setReviewId] = useState<string | null>(null);
  const openReview = (id: string, discuss: boolean) => {
    runViewTransition(() => setReviewId(id), { shared: {
      from: document.querySelector<HTMLElement>('[data-testid="home-briefing"]'),
      to: () => document.querySelector<HTMLElement>('[role="dialog"][aria-label="Decisions that need you"]'),
    } });
    if (discuss) focusDiscussion();
  };
  return (
    <>
    <HomeAgentTopView
      data={data}
      insights={insights}
      watcherInsightFailed={watcherFailed}
      ownerName={owner?.linked_person_name ?? owner?.display_name ?? null}
      agentName={agentName}
      spend={spend}
      decision={decision}
      attentionGoals={decisions.data?.goals_needing_attention ?? null}
      pendingDecisions={decisions.data ? Math.max(
        decisions.data.total_pending,
        decisions.data.decisions.filter(d => d.status === 'open').length,
      ) : null}
      evidence={evidence}
      evidenceLoading={evidenceLoading}
      stale={failing}
      lastOkAt={lastOkAt}
      stopped={stopped}
      onOpenSession={id => {
        switchToSession(id).catch(err => console.error('[home] open session failed:', err));
        openChatDock();
      }}
      onOpenGoal={(projectId, goalId) => openGoalDetail(projectId, goalId)}
      // The hero opens into its evidence: the slab the owner acted on morphs into the review.
      onReviewDecision={id => openReview(id, false)}
      onAskDecision={id => openReview(id, true)}
      onChat={() => openChatDock()}
    />
    {reviewId && <DecisionInbox inbox={decisions} focusId={reviewId} onClose={() => setReviewId(null)} />}
    </>
  );
}

/** Put the caret in the review's own conversation composer once it has mounted (a few frames at most). */
function focusDiscussion(tries = 40) {
  const box = document.querySelector<HTMLTextAreaElement>('section[aria-label^="Ask "][aria-label$="about this decision"] textarea');
  if (box) { box.focus(); return; }
  if (tries > 0) requestAnimationFrame(() => focusDiscussion(tries - 1));
}
