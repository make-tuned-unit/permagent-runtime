/**
 * The agent-first top of Home (glass facelift, lane A).
 *
 *   greeting row  -> a greeting, ONE honest line about today, "N agents running"
 *   briefing hero -> what the agents are doing and did, and what needs you
 *   (empty hero)  -> a new install's honest first screen
 *
 * "Waiting for you" is the Decisions card in the grid below (cards/
 * WaitingForYouCard.tsx), so it stays movable in Customize; this block is the
 * fixed part. Everything shown is a real row: `/api/dashboard` (running turns,
 * recent sessions, stats), `/api/dashboard/insights` (overnight digest, the
 * daemon's top pick, decision count), `/api/owner` (the name) and
 * `/api/governance/spend` (model spend). A source that has not answered adds
 * nothing; with nothing to brief the hero does not render.
 *
 * Motion: the entrance stagger plays on the first reveal in this window only
 * (module flag), never on a poll refresh or a return to Home. Reduce Motion
 * turns `.pa-enter` into a static state in index.css.
 */
import { useEffect, useMemo, useRef, useState, type CSSProperties, type ReactNode } from 'react';
import { FiMessageCircle } from 'react-icons/fi';
import { font, radius, shape, space, tabularNums, textSize, type } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Slab } from '../common/Slab';
import { Button } from '../common/Button';
import { apiFetch, type SpendSnapshot } from '../../lib/api';
import { useCommandCenter } from '../../lib/store';
import { useOwner } from '../settings/useOwner';
import { usePersona } from '../settings/useSettings';
import { useOrchestratorName } from '../world/shared/useOrchestratorName';
import { useDashboardInsights } from './cards/useDashboardInsights';
import { pressable } from '../common/pressable';
import type { DashboardData } from './useDashboard';
import type { DashboardInsights } from './cards/useDashboardInsights';
import {
  briefingCopy, briefingFacts, elapsedShort, firstName, greetingFor, hasBriefing, todayLine, usableInsights,
  type BriefingInput,
} from './homeBriefing';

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
  first ? ({ '--pa-enter-delay': `${index * 60}ms` } as CSSProperties) : undefined;
const enterClass = (first: boolean) => (first ? 'pa-enter' : undefined);

export interface HomeSpend { totalUsd: number; sessions: number }

export interface HomeAgentTopViewProps {
  data: DashboardData;
  insights: DashboardInsights | null;
  ownerName: string | null;
  agentName: string;
  spend: HomeSpend | null;
  /** Local hour 0-23; injectable for tests. */
  hour?: number;
  now?: number;
  onOpenSession: (id: string) => void;
  onOpenGoal: (projectId: string, goalId: string) => void;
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

function RunningPill({ count }: { count: number }) {
  const { colors } = useTheme();
  return (
    <span data-testid="home-agents-running" style={{
      display: 'inline-flex', alignItems: 'center', gap: space.md, flexShrink: 0,
      padding: `${space.sm}px ${space.xl}px`, borderRadius: radius.pill,
      background: colors.fillSubtle, border: `1px solid ${colors.border}`,
      fontFamily: font.body, ...type.caption, fontWeight: 600, color: colors.text, ...tabularNums,
    }}>
      <Dot live />
      {count} {count === 1 ? 'agent' : 'agents'} running
    </span>
  );
}

function StatPlate({ value, label }: { value: number; label: string }) {
  const { colors } = useTheme();
  return (
    <div style={{ minWidth: 88, padding: `${space.lg}px ${space.xl}px`, borderRadius: radius.lg, background: colors.fillSubtle }}>
      <div style={{
        fontFamily: font.display, fontSize: textSize.display, fontWeight: 600, lineHeight: 1.05,
        letterSpacing: '-0.02em', color: colors.text, ...tabularNums,
      }}>{value}</div>
      <div style={{ marginTop: space.xs, fontFamily: font.body, ...type.caption, color: colors.textMuted, whiteSpace: 'nowrap' }}>{label}</div>
    </div>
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

export function HomeAgentTopView(props: HomeAgentTopViewProps) {
  const { data, insights, ownerName, agentName, spend, onOpenSession, onOpenGoal, onChat } = props;
  const { colors } = useTheme();
  const first = useFirstReveal();
  const hour = props.hour ?? new Date().getHours();
  const now = props.now ?? Date.now();
  const input: BriefingInput = useMemo(() => ({ data, insights, agentName }), [data, insights, agentName]);
  const facts = briefingFacts(input);
  const line = todayLine(input);
  const copy = briefingCopy(input);
  const showHero = hasBriefing(input);
  const digest = insights?.overnightDigest;
  const away = [
    ...(digest?.finished ?? []).slice(0, 2).map(i => ({ ...i, kind: 'Finished' as const })),
    ...(digest?.stalledNew ?? []).slice(0, 1).map(i => ({ ...i, kind: 'Stalled' as const })),
  ];
  const name = firstName(ownerName);
  // A new install: nothing running, nothing finished, nothing ever said.
  const brandNew = !showHero && data.stats.sessions_total === 0 && insights !== null
    && insights.fleetKpis.activeGoalCount === 0;

  return (
    <section aria-label="Today" data-testid="home-agent-top" style={{ marginBottom: space.xxxl }}>
      <div data-testid="home-greeting" className={enterClass(first)} style={{
        ...enterStyle(first, 0), display: 'flex', alignItems: 'flex-end', gap: space.xxl,
        flexWrap: 'wrap', marginBottom: showHero || brandNew ? space.xxl : 0,
      }}>
        <div style={{ flex: '1 1 320px', minWidth: 0 }}>
          <h2 style={{
            margin: 0, fontFamily: font.display, fontSize: textSize.display, fontWeight: 600,
            letterSpacing: '-0.02em', lineHeight: 1.15, color: colors.text,
          }}>
            {greetingFor(hour)}{name ? `, ${name}` : ''}
          </h2>
          {line && (
            <p data-testid="home-today-line" style={{
              margin: `${space.md}px 0 0`, fontFamily: font.body, fontSize: textSize.body,
              lineHeight: 1.45, color: colors.textMuted,
            }}>{line}</p>
          )}
        </div>
        {facts.running > 0 && <RunningPill count={facts.running} />}
      </div>

      {showHero && (
        <Slab
          as="section"
          aria-label="Agent briefing"
          data-testid="home-briefing"
          padding={space.huge}
          style={{ display: 'flex', flexDirection: 'column', gap: space.xl }}
        >
          <div className={enterClass(first)} style={{ ...enterStyle(first, 1), display: 'flex', gap: space.xxl, alignItems: 'flex-start', flexWrap: 'wrap' }}>
            <div style={{ flex: '1 1 380px', minWidth: 0 }}>
            <div style={{ display: 'flex', alignItems: 'center', gap: space.md, marginBottom: space.md }}>
              <Dot live={facts.running > 0} />
              <span style={{ ...type.label, fontFamily: font.body, color: colors.textDim }}>Briefing</span>
            </div>
            {copy ? (
              <>
                <div data-testid="home-briefing-headline" style={{
                  fontFamily: font.display, fontSize: textSize.title, fontWeight: 600, lineHeight: 1.25,
                  letterSpacing: '-0.015em', color: colors.text, overflowWrap: 'anywhere',
                }}>{copy.headline}</div>
                {copy.detail && (
                  <p data-testid="home-briefing-detail" style={{
                    margin: `${space.md}px 0 0`, fontFamily: font.body, fontSize: textSize.body,
                    lineHeight: 1.5, color: colors.textMuted, maxWidth: 760, overflowWrap: 'anywhere',
                  }}>{copy.detail}</p>
                )}
              </>
            ) : (
              <div style={{ fontFamily: font.display, fontSize: textSize.title, fontWeight: 600, color: colors.text }}>
                {facts.newMemories === 1 ? 'One new memory' : `${facts.newMemories} new memories`}
              </div>
            )}
            </div>
            {(facts.needYou !== null || facts.running > 0 || facts.finished > 0) && (
            <div data-testid="home-briefing-stats" style={{ display: 'flex', gap: space.lg, flexWrap: 'wrap', flexShrink: 0 }}>
              {facts.needYou !== null && <StatPlate value={facts.needYou} label="Need you" />}
              <StatPlate value={facts.running} label="Running now" />
              {insights && <StatPlate value={facts.finished} label="Finished lately" />}
            </div>
          )}

          </div>

          {(data.in_flight.length > 0 || away.length > 0 || facts.newMemories > 0) && (
            <div className={enterClass(first)} style={{
              ...enterStyle(first, 3), display: 'grid', gap: space.xxl,
              gridTemplateColumns: 'repeat(auto-fit, minmax(260px, 1fr))',
            }}>
              {data.in_flight.length > 0 && (
                <div data-testid="home-running-now">
                  <ColumnTitle>Running now</ColumnTitle>
                  <div style={{ display: 'flex', flexDirection: 'column', gap: space.md }}>
                    {data.in_flight.slice(0, 2).map(s => (
                      <Row key={s.id} onActivate={() => onOpenSession(s.id)} label={`Open ${s.title}`}>
                        <Dot live />
                        <span style={{ ...ellipsis, flex: 1 }}>{s.title}</span>
                        <span style={{ color: colors.textMuted, ...type.caption, ...tabularNums, flexShrink: 0 }}>
                          {elapsedShort(s.started_at, now)}
                        </span>
                      </Row>
                    ))}
                  </div>
                </div>
              )}
              {(away.length > 0 || facts.newMemories > 0) && (
                <div data-testid="home-while-away">
                  <ColumnTitle>While you were away</ColumnTitle>
                  <div style={{ display: 'flex', flexDirection: 'column', gap: space.md }}>
                    {away.map(item => (
                      <Row
                        key={`${item.kind}-${item.id}`}
                        onActivate={() => (item.kind === 'Stalled' && item.projectId ? onOpenGoal(item.projectId, item.id) : item.kind === 'Finished' ? onOpenSession(item.id) : undefined)}
                        label={`Open ${item.title}`}
                      >
                        <span style={{ ...type.caption, fontWeight: 600, color: item.kind === 'Stalled' ? colors.warning : colors.textMuted, flexShrink: 0 }}>
                          {item.kind}
                        </span>
                        <span style={{ ...ellipsis, flex: 1 }}>{item.title}</span>
                      </Row>
                    ))}
                    {facts.newMemories > 0 && (
                      <Row>
                        <span style={{ color: colors.textMuted }}>
                          {facts.newMemories === 1 ? '1 new memory saved' : `${facts.newMemories} new memories saved`}
                        </span>
                      </Row>
                    )}
                  </div>
                </div>
              )}
            </div>
          )}

          {spend && spend.totalUsd > 0 && (
            <div data-testid="home-spend" style={{
              fontFamily: font.body, ...type.caption, color: colors.textMuted, ...tabularNums,
            }}>
              Model spend to date: ${spend.totalUsd.toFixed(2)} across {spend.sessions} {spend.sessions === 1 ? 'session' : 'sessions'}
            </div>
          )}
        </Slab>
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

/** The wired block: owns the reads the view needs beyond `/api/dashboard`. */
export function HomeAgentTop({ data }: { data: DashboardData }) {
  const { data: rawInsights } = useDashboardInsights();
  const insights = usableInsights(rawInsights);
  const { data: owner } = useOwner();
  const { data: persona } = usePersona();
  const configured = useOrchestratorName();
  const agentName = persona?.display_name ?? configured ?? 'Your agent';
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
  const switchToSession = useCommandCenter(s => s.switchToSession);
  const openChatDock = useCommandCenter(s => s.openChatDock);
  const openGoalDetail = useCommandCenter(s => s.openGoalDetail);
  return (
    <HomeAgentTopView
      data={data}
      insights={insights}
      ownerName={owner?.linked_person_name ?? owner?.display_name ?? null}
      agentName={agentName}
      spend={spend}
      onOpenSession={id => {
        switchToSession(id).catch(err => console.error('[home] open session failed:', err));
        openChatDock();
      }}
      onOpenGoal={(projectId, goalId) => openGoalDetail(projectId, goalId)}
      onChat={() => openChatDock()}
    />
  );
}
