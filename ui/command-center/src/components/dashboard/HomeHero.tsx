/**
 * The Home hero: ONE task's story, honestly (live containers, 2026-11-24).
 *
 * It answers what changed, why it matters, and what the choices do, for the
 * task that leads right now, in whichever phase it is in:
 *
 *   a decision is waiting -> the reason, scope and consequences IN FULL (never
 *                            truncated: this is where a permission is read),
 *                            plus the verified result the hub holds for it
 *   work is running       -> what is running, since when, and whether the hub
 *                            can still confirm it. There is no percentage: the
 *                            dashboard does not carry a real one.
 *   work stopped          -> "no longer active", not "done"; absence proves
 *                            nothing
 *   something finished    -> opened from the daemon's own digest
 *
 * The strongest glass on Home is this slab and "Waiting for you"; the rows
 * inside are flat fills. Motion is a signal on a state the data already
 * proved (work started, work went stale, work came back) and nothing else:
 * the dot and the words are the truth, the strip is only the moment it changed.
 */
import { memo, type CSSProperties, type ReactNode } from 'react';
import { font, radius, space, tabularNums, textSize, type } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Slab } from '../common/Slab';
import { Button } from '../common/Button';
import { SurfaceSignal } from '../common/SurfaceSignal';
import { AskAriaButton } from '../common/AskAriaButton';
import { useSurfaceMotion } from '../common/useSurfaceMotion';
import type { ActivityTransition } from '../../lib/surfaceActivity';
import { ageLabel } from './decisions/decisionEvidence';
import { elapsedShort } from './homeBriefing';
import { evidenceLines, workerSummary, type HeroEvidence, type HeroLead } from './heroFacts';

const HERO_SURFACE = 'home-hero';
const heroAccepts = (t: ActivityTransition) => t.source === 'sessions';

export interface HomeHeroViewProps {
  lead: HeroLead;
  agentName: string;
  evidence: HeroEvidence | null;
  /** The evidence read is still out (a skeleton line, never an empty claim). */
  evidenceLoading?: boolean;
  /** The hub stopped confirming: what we show is the last thing it said. */
  stale: boolean;
  lastOkAt: number | null;
  now: number;
  /** A REAL progress value 0..1, when the source has one. Today none does. */
  progress?: number | null;
  onReview: (decisionId: string) => void;
  /** Open the decision's Review on its conversation. Absent: no Ask button. */
  onAsk?: (decisionId: string) => void;
  onOpenSession: (id: string) => void;
  onOpenGoal: (projectId: string, goalId: string) => void;
}

const Label = ({ children }: { children: ReactNode }) => {
  const { colors } = useTheme();
  return <div style={{ ...type.label, fontFamily: font.body, color: colors.textDim, marginBottom: space.sm }}>{children}</div>;
};

function Eyebrow({ live, dim, children }: { live: boolean; dim?: boolean; children: ReactNode }) {
  const { colors } = useTheme();
  return (
    <div data-live-state style={{ display: 'flex', alignItems: 'center', gap: space.md, marginBottom: space.md }}>
      <span data-live-dot aria-hidden style={{
        width: 7, height: 7, borderRadius: radius.pill, flexShrink: 0,
        background: live && !dim ? colors.cyan : colors.textDim,
      }} />
      <span style={{ ...type.label, fontFamily: font.body, color: colors.textDim }}>{children}</span>
    </div>
  );
}

const headline = (colors: { text: string }): CSSProperties => ({
  fontFamily: font.display, fontSize: textSize.title, fontWeight: 600, lineHeight: 1.25,
  letterSpacing: '-0.015em', color: colors.text, overflowWrap: 'anywhere', margin: 0,
});

/** A flat plate inside the glass slab: no glass on glass. */
function Plate({ children, testId, style }: { children: ReactNode; testId?: string; style?: CSSProperties }) {
  const { colors } = useTheme();
  return (
    <div data-testid={testId} style={{
      padding: `${space.lg}px ${space.xl}px`, borderRadius: radius.md, background: colors.fillSubtle,
      fontFamily: font.body, fontSize: textSize.small, lineHeight: 1.45, color: colors.text,
      overflowWrap: 'anywhere', ...style,
    }}>{children}</div>
  );
}

function ProgressFill({ value }: { value: number }) {
  const { colors } = useTheme();
  const v = Math.min(1, Math.max(0, value));
  return (
    <div data-testid="home-hero-progress" role="progressbar" aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(v * 100)}
      style={{ height: 3, borderRadius: radius.pill, background: colors.fillSubtle, overflow: 'hidden', marginTop: space.lg }}>
      <div data-live-progress style={{ height: '100%', width: '100%', background: colors.cyan, transform: `scaleX(${v})` }} />
    </div>
  );
}

export const HomeHeroView = memo(function HomeHeroView(p: HomeHeroViewProps) {
  const { colors } = useTheme();
  const ref = useSurfaceMotion(HERO_SURFACE, heroAccepts);
  const { lead } = p;
  const body = (() => {
    switch (lead.kind) {
      case 'decision': return <DecisionLead {...p} lead={lead} />;
      case 'working': return <WorkingLead {...p} lead={lead} />;
      case 'stopped': return (
        <>
          <Eyebrow live={false}>No longer active</Eyebrow>
          <h3 data-testid="home-hero-headline" style={headline(colors)}>{lead.title}</h3>
          <p data-testid="home-hero-detail" style={{ margin: `${space.md}px 0 0`, fontFamily: font.body, fontSize: textSize.body, lineHeight: 1.5, color: colors.textMuted, maxWidth: 760 }}>
            The hub stopped reporting activity for this session. That does not say it finished, so check its result before relying on it.
          </p>
          <Row><Button colors={colors} type="button" variant="ghost" size="regular" flashSuccess={false} onClick={() => p.onOpenSession(lead.id)}>Open session</Button></Row>
        </>
      );
      case 'finished': return (
        <>
          <Eyebrow live={false}>Finished while you were away</Eyebrow>
          <h3 data-testid="home-hero-headline" style={headline(colors)}>{lead.items[0].title}</h3>
          <p style={{ margin: `${space.md}px 0 0`, fontFamily: font.body, fontSize: textSize.body, color: colors.textMuted }}>
            {lead.items.length > 1 ? `${lead.items.length - 1} more finished too. ` : ''}Open it to see what it produced.
          </p>
          <Row><Button colors={colors} type="button" variant="ghost" size="regular" flashSuccess={false} onClick={() => p.onOpenSession(lead.items[0].id)}>Open</Button></Row>
        </>
      );
      case 'stalled': return (
        <>
          <Eyebrow live={false}>Stalled</Eyebrow>
          <h3 data-testid="home-hero-headline" style={headline(colors)}>{lead.items[0].title}</h3>
          <p style={{ margin: `${space.md}px 0 0`, fontFamily: font.body, fontSize: textSize.body, color: colors.warning }}>
            {lead.items.length === 1 ? 'This goal has stalled.' : `${lead.items.length} goals have stalled.`}
          </p>
          {lead.items[0].projectId && (
            <Row><Button colors={colors} type="button" variant="ghost" size="regular" flashSuccess={false} onClick={() => p.onOpenGoal(lead.items[0].projectId!, lead.items[0].id)}>Open goal</Button></Row>
          )}
        </>
      );
      case 'memories': return (
        <>
          <Eyebrow live={false}>New memories</Eyebrow>
          <h3 data-testid="home-hero-headline" style={headline(colors)}>
            {lead.count === 1 ? 'One new memory saved' : `${lead.count} new memories saved`}
          </h3>
        </>
      );
    }
  })();
  return (
    <Slab as="section" aria-label="Agent briefing" data-testid="home-briefing" padding={space.huge}
      style={{ position: 'relative' }}>
      <div ref={ref as (el: HTMLDivElement | null) => void} data-testid="home-hero-surface" style={{ position: 'static' }}>
        {/* The signal layer is positioned against the slab itself. */}
        <SurfaceSignal radius={`var(--pa-glass-slab-radius, ${radius.xl}px)`} />
        {body}
      </div>
    </Slab>
  );
});

function Row({ children }: { children: ReactNode }) {
  return <div style={{ display: 'flex', gap: space.md, alignItems: 'center', marginTop: space.xl, flexWrap: 'wrap' }}>{children}</div>;
}

/** "Last confirmed just now" / "Last confirmed 3m ago". */
function lastConfirmed(lastOkAt: number | null, now: number): string {
  if (!lastOkAt) return 'It has not been confirmed in a while';
  const when = elapsedShort(new Date(lastOkAt).toISOString(), now);
  return `Last confirmed ${when === 'just now' ? when : `${when} ago`}`;
}

function WorkingLead({ lead, stale, lastOkAt, now, progress, onOpenSession, agentName }: HomeHeroViewProps & { lead: Extract<HeroLead, { kind: 'working' }> }) {
  const { colors } = useTheme();
  const first = lead.sessions[0];
  const more = lead.sessions.length - 1;
  return (
    <>
      <Eyebrow live dim={stale}>{stale ? "Can't confirm" : 'Working'}</Eyebrow>
      <h3 data-testid="home-hero-headline" style={headline(colors)}>{first.title}</h3>
      <p data-testid="home-hero-detail" style={{ margin: `${space.md}px 0 0`, fontFamily: font.body, fontSize: textSize.body, lineHeight: 1.5, color: stale ? colors.warning : colors.textMuted, maxWidth: 760, ...tabularNums }}>
        {stale
          ? `${agentName}'s hub is not answering. ${lastConfirmed(lastOkAt, now)}, so I can't say whether this is still running.`
          : `Started ${elapsedShort(first.started_at, now)} ago. The hub has seen it active within the last 2 minutes.`}
        {more > 0 && !stale ? ` ${more} more ${more === 1 ? 'is' : 'are'} running too.` : ''}
      </p>
      {typeof progress === 'number' && !stale && <ProgressFill value={progress} />}
      <Row>
        <Button colors={colors} type="button" variant="ghost" size="regular" flashSuccess={false} onClick={() => onOpenSession(first.id)}>Open</Button>
      </Row>
    </>
  );
}

function DecisionLead({ lead, evidence, evidenceLoading, now, onReview, onAsk }: HomeHeroViewProps & { lead: Extract<HeroLead, { kind: 'decision' }> }) {
  const { colors } = useTheme();
  const b = lead.brief;
  const lines = evidenceLines(evidence);
  const said = workerSummary(evidence);
  return (
    <>
      <Eyebrow live={false}>Needs your decision · {b.kind} · {ageLabel(b.ageIso, now)}</Eyebrow>
      <h3 data-testid="home-hero-headline" style={headline(colors)}>{b.headline}</h3>
      <div style={{ marginTop: space.lg }}>
        <div>
          <p data-testid="home-hero-cause" style={{ margin: 0, fontFamily: font.body, fontSize: textSize.body, lineHeight: 1.5, color: colors.text, overflowWrap: 'anywhere' }}>{b.cause}</p>
          {(b.scope.length > 0 || b.consequences.length > 0) && (
          <details key={b.id} className="pa-home-fold" style={{ color: colors.textMuted }}>
            <summary>Scope and consequences</summary>
          {b.scope.length > 0 && (
            <Plate testId="home-hero-scope" style={{ marginTop: space.lg, maxHeight: 160, overflow: 'auto', whiteSpace: 'pre-wrap' }}>
              {b.scope.map((l, i) => <div key={i}>{l}</div>)}
            </Plate>
          )}
          {b.consequences.length > 0 && (
            <div data-testid="home-hero-consequences" style={{ marginTop: space.lg }}>
              <Label>If you choose</Label>
              <div style={{ display: 'grid', gap: space.sm }}>
                {b.consequences.map(c => (
                  <div key={c.label} style={{ fontFamily: font.body, fontSize: textSize.small, lineHeight: 1.45, color: colors.textMuted, overflowWrap: 'anywhere' }}>
                    <span style={{ color: colors.text, fontWeight: 600 }}>{c.label}</span> {c.effect}
                  </div>
                ))}
              </div>
            </div>
          )}
          </details>)}
          <div style={{ display: 'flex', gap: space.md, alignItems: 'center', marginTop: space.lg, flexWrap: 'wrap' }}>
            <Button colors={colors} type="button" variant="primary" size="large" flashSuccess={false}
              aria-label={`Review: ${b.headline}`} onClick={() => onReview(b.id)}>Review</Button>
            {onAsk && (
              <AskAriaButton
                subject={b.headline}
                question=""
                hint="Opens the review on its conversation. Nothing is sent until you send it."
                onAsk={() => onAsk(b.id)}
              />
            )}
            {b.recommended && (
              <span data-testid="home-hero-recommended" style={{ fontFamily: font.body, ...type.caption, color: colors.textMuted }}>Recommended: {b.recommended}</span>
            )}
          </div>
        </div>
        {b.goalId && <div style={{ marginTop: space.xl }}>
          <Label>Verification</Label>
          {lines.length > 0 ? (
            <Plate testId="home-hero-evidence">
              {lines.map((l, i) => <div key={i}>{l}</div>)}
              {said && <div data-testid="home-hero-worker" style={{ marginTop: space.md, color: colors.textMuted, whiteSpace: 'pre-wrap', maxHeight: 120, overflow: 'auto' }}>{said}</div>}
            </Plate>
          ) : evidenceLoading ? (
            <Plate testId="home-hero-evidence-loading" style={{ color: colors.textMuted }}>Reading the checks…</Plate>
          ) : (
            <Plate testId="home-hero-evidence-none" style={{ color: colors.textMuted }}>
              {said ?? 'No check results are attached to this yet.'}
            </Plate>
          )}
        </div>}
      </div>
    </>
  );
}
