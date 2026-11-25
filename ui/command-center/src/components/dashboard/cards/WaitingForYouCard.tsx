/**
 * "Waiting for you": the Home decisions card, agent-first.
 *
 * Each open decision is a tile with its context and the verdict inline: one
 * primary action (the first tile's), Review for everything else. A reversible
 * approval is held for five seconds with Undo before it is sent, the same
 * contract the inbox gives (a click is not yet a commit). Anything that needs
 * a field, a confirmation, or starts an independent review is NOT answerable
 * from a tile: it only offers Review, which opens the same DecisionInbox.
 *
 * Decision continuity (live containers, 2026-11-24). A verdict walks an
 * honest path and the tile says where it is, in words, at every step:
 *
 *   held       "<Action>, not sent yet. Undo within 5 seconds." Undo is real:
 *              nothing has been sent. The tile stays where it is.
 *   sending    the answer is on its way.
 *   receipt    ONLY when the hub confirmed it resolved the decision.
 *   effect     the hub took the answer but the follow-up failed
 *              (`effect_error`): shown as a failure with its reason, never
 *              as a receipt.
 *   reviewing  approving started an independent review (202): nothing has
 *              landed, the decision stays open.
 *   refused    the hub refused it (422) with its reason; open again.
 *   conflict   resolved elsewhere or changed (409); open again, list re-read.
 *   failed     the request itself failed; open again.
 *
 * Repeated clicks send ONE answer (a second click on a held or sending tile
 * is ignored before any state exists). Focus that was inside a tile follows
 * it to the tile's status line, and to the card when the tile leaves. A newly
 * confirmed decision arrives with a single 0.97 -> 1 entrance and an edge
 * emphasis (a signal from the pure reducer: initial load, polls and remounts
 * never replay it).
 *
 * Replaces `DecisionsCard` in the Home registry (that file stays, with its
 * tests, for the other entry points). The cell keeps its saved geometry, so
 * Customize, Layouts and focus mode are unchanged.
 */
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { font, radius, space, surfaceMotion, tabularNums, textSize, type } from '../../../styles/tokens';
import { useTheme } from '../../../styles/useTheme';
import { useCommandCenter } from '../../../lib/store';
import { toast } from '../../../lib/notifications';
import type { ActivityEntity, ActivityTransition } from '../../../lib/surfaceActivity';
import { Button } from '../../common/Button';
import { runViewTransition } from '../../../lib/viewTransition';
import { ShakeAlert } from '../../common/ShakeAlert';
import { SurfaceSignal } from '../../common/SurfaceSignal';
import { feedActivity, useSurfaceMotion } from '../../common/useSurfaceMotion';
import { useDecisions, type AnswerResult } from '../decisions/useDecisions';
import { useHeroDecisionId } from '../heroDecision';
import { DecisionInbox } from '../decisions/DecisionInbox';
import { decisionPlan, toolArgumentsText, type VerdictAction } from '../decisions/decisionEffects';
import { ageLabel, kindLabel, plainCause } from '../decisions/decisionEvidence';
import { summarizeDecisions } from '../decisions/summary';
import type { Decision } from '../decisions/types';
import { usePersona } from '../../settings/useSettings';
import { useOrchestratorName } from '../../world/shared/useOrchestratorName';
import { cardAttrs, cardSurface } from '../../common/Card';
import { EmptyNote } from '../atoms';

/** The Undo window for an inline approval. */
export const INLINE_HOLD_MS = 5000;
/** How long a confirmed receipt stays before it leaves. */
export const RECEIPT_MS = 6000;
const MAX_TILES = 3;

/** Kinds that grant a permission. The tile cannot show what they would run, so it never sends them. */
const PERMISSION_KINDS: ReadonlySet<string> = new Set(['tool_approval', 'session_gate', 'risk_gate']);

/** The verdict a tile may send itself: a plain, reversible primary on a
 *  decision whose whole consequence the tile can state. A permission request
 *  (a tool call, a session gate, a risk gate), anything carrying a security
 *  note, and anything with tool arguments is Review only: the owner reads the
 *  command before allowing it. */
export function inlineAction(d: Decision, agentName: string): VerdictAction | null {
  if (d.approveStartsReview) return null;
  if (PERMISSION_KINDS.has(d.kind)) return null;
  const payload = d.payload as { security_message?: unknown } | null;
  if (payload && payload.security_message !== undefined && payload.security_message !== null && payload.security_message !== '') return null;
  if (toolArgumentsText(d) !== null) return null;
  const plan = decisionPlan(d, agentName);
  if (!plan.answerable) return null;
  const primary = plan.actions.find(a => a.role === 'primary');
  if (!primary || !primary.body || primary.field || primary.confirm) return null;
  return primary;
}

/** What happened to a verdict the owner sent, in the hub's own terms. */
export type TileOutcome =
  | { kind: 'receipt'; detail: string | null }
  | { kind: 'effect_error'; error: string }
  | { kind: 'reviewing' }
  | { kind: 'refused'; reason: string | null }
  | { kind: 'conflict'; reason: string | null }
  | { kind: 'failed' };

/** Map the answer's result to a tile outcome. Pure: the one place the branches are decided. */
export function outcomeOf(r: AnswerResult): TileOutcome {
  if (r.ok) {
    if (r.effect_error) return { kind: 'effect_error', error: r.effect_error };
    return { kind: 'receipt', detail: r.effect && r.effect.trim() ? r.effect.trim() : null };
  }
  if ('reviewing' in r) return { kind: 'reviewing' };
  if ('refused' in r) return { kind: 'refused', reason: r.reason };
  return { kind: 'conflict', reason: r.reason ?? null };
}

interface TileState {
  /** The decision as the owner saw it: what a receipt is a receipt OF. */
  snapshot: Decision;
  /** Where it sat among the tiles, so a receipt takes its place. */
  index: number;
  action: VerdictAction;
  phase: 'held' | 'sending' | 'done';
  outcome?: TileOutcome;
  leaving?: boolean;
}

interface Props { activeCount?: number }

export function WaitingForYouCard({ activeCount }: Props = {}) {
  const { colors } = useTheme();
  const inbox = useDecisions();
  const { data, error } = inbox;
  const { data: persona } = usePersona();
  const configured = useOrchestratorName();
  const agentName = persona?.display_name ?? configured ?? 'Your agent';
  const [open, setOpen] = useState(false);
  // Which tile's Review opened the inbox, so it opens on THAT decision.
  const [focusId, setFocusId] = useState<string | null>(null);
  const summary = summarizeDecisions(data, agentName, activeCount);
  const pendingOpen = useCommandCenter(s => s.pendingDecisionInbox);
  const clearPendingDecisionInbox = useCommandCenter(s => s.clearPendingDecisionInbox);
  const sectionRef = useRef<HTMLElement>(null);
  useEffect(() => {
    if (!pendingOpen) return;
    setOpen(true);
    clearPendingDecisionInbox();
  }, [pendingOpen, clearPendingDecisionInbox]);

  // Verdicts the owner has sent from a tile: id -> where it is on its path.
  const [tiles, setTiles] = useState<Record<string, TileState>>({});
  const tilesRef = useRef(tiles);
  tilesRef.current = tiles;
  // The Undo timers. Presence here is the synchronous "already held" guard,
  // so a second click before React re-renders cannot start a second send.
  const holds = useRef(new Map<string, { action: VerdictAction; timer: ReturnType<typeof setTimeout> }>());
  const sending = useRef(new Set<string>());
  const exits = useRef(new Set<ReturnType<typeof setTimeout>>());
  const answerRef = useRef(inbox.answer);
  answerRef.current = inbox.answer;
  const refreshRef = useRef(inbox.refresh);
  refreshRef.current = inbox.refresh;
  const mounted = useRef(true);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);

  const patch = useCallback((id: string, next: Partial<TileState> | null) => {
    setTiles(t => {
      if (next === null) { const { [id]: _gone, ...rest } = t; return rest; }
      const cur = t[id];
      return cur ? { ...t, [id]: { ...cur, ...next } } : t;
    });
  }, []);

  const scheduleExit = useCallback((id: string) => {
    const leave = setTimeout(() => {
      exits.current.delete(leave);
      if (!mounted.current) return;
      patch(id, { leaving: true });
      const gone = setTimeout(() => { exits.current.delete(gone); if (mounted.current) patch(id, null); }, surfaceMotion.receiptExit + 40);
      exits.current.add(gone);
    }, RECEIPT_MS);
    exits.current.add(leave);
  }, [patch]);

  const send = useCallback(async (id: string, action: VerdictAction, keepalive = false) => {
    holds.current.delete(id);
    if (sending.current.has(id)) return;
    sending.current.add(id);
    if (mounted.current) patch(id, { phase: 'sending' });
    try {
      const r = await answerRef.current(id, action.body!, keepalive ? { keepalive: true } : undefined);
      const outcome = outcomeOf(r);
      if (!mounted.current) {
        // Leaving with an approval held: the page is gone, so say how it went by toast.
        if (outcome.kind === 'receipt') toast(action.doneLabel, 'The hub confirmed it.', undefined, { force: true });
        else if (outcome.kind === 'effect_error') toast('Approved, follow-up failed', outcome.error, undefined, { force: true });
        else toast(outcome.kind === 'reviewing' ? 'Review started' : 'Not sent',
          outcome.kind === 'reviewing' ? 'An independent review is running first.' : ('reason' in outcome && outcome.reason ? outcome.reason : 'It changed elsewhere. Open it to see where it stands.'),
          undefined, { force: true });
        return;
      }
      if (outcome.kind === 'conflict') void refreshRef.current();
      patch(id, { phase: 'done', outcome });
      if (outcome.kind === 'receipt') scheduleExit(id);
    } catch {
      if (!mounted.current) toast('Not sent', 'The answer could not be sent. Try again from Review.', undefined, { force: true });
      else patch(id, { phase: 'done', outcome: { kind: 'failed' } });
    } finally {
      sending.current.delete(id);
    }
  }, [patch, scheduleExit]);

  const hold = useCallback((d: Decision, action: VerdictAction, index: number) => {
    // One mutation: a held, sending or already-resolved tile ignores further clicks.
    if (holds.current.has(d.id) || sending.current.has(d.id)) return;
    const cur = tilesRef.current[d.id];
    if (cur && cur.phase !== 'done') return;
    if (cur?.outcome && (cur.outcome.kind === 'receipt' || cur.outcome.kind === 'effect_error')) return;
    setTiles(t => ({ ...t, [d.id]: { snapshot: d, index, action, phase: 'held' } }));
    holds.current.set(d.id, { action, timer: setTimeout(() => { void send(d.id, action); }, INLINE_HOLD_MS) });
  }, [send]);

  const undo = useCallback((id: string) => {
    const h = holds.current.get(id);
    if (!h) return;
    clearTimeout(h.timer);
    holds.current.delete(id);
    patch(id, null);
  }, [patch]);

  // Leaving with an approval still held sends it now rather than dropping it.
  useEffect(() => () => {
    for (const [id, h] of holds.current) { clearTimeout(h.timer); void send(id, h.action, true); }
    for (const t of exits.current) clearTimeout(t);
    exits.current.clear();
  }, [send]);

  const open_ = useMemo(() => (data?.decisions ?? []).filter(d => d.status === 'open'), [data]);
  // The hero already tells one decision in full: it is not repeated as a tile.
  // (One the owner already answered from a tile stays until its receipt leaves.)
  const heroId = useHeroDecisionId();
  const heroOpen = heroId !== null && open_.some(d => d.id === heroId) && !tiles[heroId];
  const listed = useMemo(() => (heroOpen ? open_.filter(d => d.id !== heroId) : open_), [open_, heroOpen, heroId]);

  // A decision the hub confirms as open is the only thing that arrives. The
  // first read is the silent baseline; identical polls, reconnects and
  // remounts yield nothing. `ok` is false only when the card has nothing to
  // show (a cold failure): stale data on screen is not a claim.
  const feedKey = open_.map(d => `${d.id}:${d.status}:${d.staged_answer?.staged_at ?? ''}`).join('|');
  const loaded = data !== null;
  useEffect(() => {
    if (!loaded && !error) return;
    const entities: ActivityEntity[] | null = loaded
      ? open_.map(d => ({ id: d.id, revision: `${d.status}|${d.staged_answer?.staged_at ?? ''}` }))
      : null;
    feedActivity({ source: 'decisions', entities, ok: !error });
  }, [feedKey, error, loaded]); // eslint-disable-line react-hooks/exhaustive-deps

  // Rows: the open decisions, with each confirmed receipt (or failed effect)
  // standing where its tile was.
  const rows = useMemo(() => {
    const live = listed.slice(0, MAX_TILES).map(d => ({ d, ghost: false }));
    const ghosts = Object.values(tiles).filter(t => t.phase === 'done' && t.outcome
      && (t.outcome.kind === 'receipt' || t.outcome.kind === 'effect_error')
      && !live.some(r => r.d.id === t.snapshot.id));
    for (const g of ghosts.sort((a, b) => a.index - b.index)) {
      live.splice(Math.min(g.index, live.length), 0, { d: g.snapshot, ghost: true });
    }
    return live.slice(0, Math.max(MAX_TILES, ghosts.length));
  }, [listed, tiles]);
  // One primary in the card: the first tile's inline verdict, else its Review.
  const primaryId = rows.find(r => !r.ghost)?.d.id;

  return (
    <>
      <section ref={sectionRef} tabIndex={-1} data-focus-sink="" data-testid="waiting-card" aria-label="Waiting for you" {...cardAttrs} style={{
        height: '100%', minHeight: 0, boxSizing: 'border-box',
        ...cardSurface(colors),
        padding: space.xl, display: 'flex', flexDirection: 'column', overflow: 'hidden', gap: space.lg,
      }}>
        <div style={{ display: 'flex', alignItems: 'baseline', gap: space.md, flexShrink: 0, paddingInlineStart: space.xs, paddingInlineEnd: space.huge + space.xl }}>
          <h3 style={{ margin: 0, fontFamily: font.display, fontSize: textSize.heading, fontWeight: 600, letterSpacing: '-0.01em', color: colors.text }}>
            Waiting for you
          </h3>
          {data && summary.count > 0 && (
            <span style={{ fontFamily: font.body, ...type.caption, color: colors.textMuted, ...tabularNums }}>
              {heroOpen
                ? (listed.length > 0 ? `${listed.length} more waiting` : 'No others waiting')
                : `${summary.count} ${summary.count === 1 ? 'decision' : 'decisions'}`}{!heroOpen && summary.oldestLabel ? ` · ${summary.oldestLabel}` : ''}
            </span>
          )}
          <span style={{ marginLeft: 'auto' }}>
            {error ? (
              <Button colors={colors} type="button" size="regular" flashSuccess={false} onClick={() => void inbox.refresh()}>Retry</Button>
            ) : data ? (
              <Button colors={colors} type="button" size="regular" variant="ghost" flashSuccess={false}
                aria-label="Open the decision inbox" onClick={() => { setFocusId(null); setOpen(true); }}>
                {summary.count > 1 ? `Review all ${summary.count}` : 'Open inbox'}
              </Button>
            ) : null}
          </span>
        </div>

        {error ? (
          <EmptyNote>Couldn't load decisions</EmptyNote>
        ) : !data ? (
          <EmptyNote>Checking decisions…</EmptyNote>
        ) : rows.length === 0 ? (
          <div data-testid="waiting-empty" style={{ paddingInline: space.xs }}>
            <div style={{ fontFamily: font.body, fontSize: textSize.body, color: colors.text }}>
              {heroOpen ? 'Nothing else is waiting. The decision above is the only one.' : 'Nothing is waiting for you.'}
            </div>
            <div style={{ marginTop: space.sm, fontFamily: font.body, ...type.caption, color: summary.attention > 0 ? colors.warning : colors.textMuted }}>
              {summary.attention > 0
                ? `${summary.attention} ${summary.attention === 1 ? 'goal needs' : 'goals need'} your attention. Details are in the inbox.`
                : `${agentName} will bring decisions here when it needs your say.`}
            </div>
          </div>
        ) : (
          // One row of tiles; any that do not fit fall into zero-height rows
          // and are clipped (the "Review all" button has the rest).
          <div data-testid="waiting-tiles" style={{
            flex: 1, minHeight: 0, display: 'grid', overflow: 'hidden', gap: space.lg,
            gridTemplateColumns: 'repeat(auto-fit, minmax(260px, 1fr))',
            gridTemplateRows: 'minmax(0, 1fr)', gridAutoRows: 0,
          }}>
            {rows.map(({ d }) => (
              <DecisionTile
                key={d.id}
                d={d}
                agentName={agentName}
                state={tiles[d.id]}
                isPrimary={d.id === primaryId}
                onHold={(action, index) => hold(d, action, index)}
                index={rows.findIndex(r => r.d.id === d.id)}
                onUndo={() => undo(d.id)}
                onReview={() => runViewTransition(() => { setFocusId(d.id); setOpen(true); }, { shared: {
                  from: sectionRef.current?.querySelector<HTMLElement>(`[data-testid="waiting-tile-${d.id}"]`),
                  to: () => document.querySelector<HTMLElement>('[role="dialog"][aria-label="Decisions that need you"]'),
                } })}
                onFocusLost={() => sectionRef.current?.focus()}
              />
            ))}
          </div>
        )}
      </section>
      {open && <DecisionInbox inbox={inbox} focusId={focusId} onClose={() => { setOpen(false); setFocusId(null); }} />}
    </>
  );
}

interface TileProps {
  d: Decision;
  index: number;
  agentName: string;
  state: TileState | undefined;
  isPrimary: boolean;
  onHold: (action: VerdictAction, index: number) => void;
  onUndo: () => void;
  onReview: () => void;
  onFocusLost: () => void;
}

const decisionArrives = (id: string) => (t: ActivityTransition) => t.source === 'decisions' && t.type === 'start' && t.id === id;

function DecisionTile({ d, index, agentName, state, isPrimary, onHold, onUndo, onReview, onFocusLost }: TileProps) {
  const { colors } = useTheme();
  const accepts = useMemo(() => decisionArrives(d.id), [d.id]);
  const ref = useSurfaceMotion(`waiting-tile-${d.id}`, accepts);
  const action = inlineAction(d, agentName);
  const status = useRef<HTMLDivElement>(null);
  const hadFocus = useRef(false);
  const root = useRef<HTMLElement | null>(null);
  const phase = state?.phase;
  const outcome = state?.outcome;
  const settled = outcome?.kind === 'receipt' || outcome?.kind === 'effect_error';

  // Focus that was inside the tile follows it to the status line when the
  // control it was on is replaced, so keyboard users are never dropped on <body>.
  useLayoutEffect(() => {
    if (!hadFocus.current) return;
    const active = document.activeElement;
    if (!root.current?.contains(active) || active === document.body) {
      (status.current ?? root.current?.querySelector<HTMLElement>('button:not([disabled])'))?.focus();
    }
  }, [phase, outcome?.kind]);
  useEffect(() => () => {
    if (hadFocus.current && (document.activeElement === document.body || document.activeElement === null)) onFocusLost();
  }, [onFocusLost]);

  const statusText = (() => {
    if (phase === 'held') return `${state!.action.label}, not sent yet. Undo within ${INLINE_HOLD_MS / 1000} seconds.`;
    if (phase === 'sending') return 'Sending…';
    switch (outcome?.kind) {
      case 'receipt': return `${state!.action.doneLabel}. The hub confirmed it.${outcome.detail ? ` ${outcome.detail}` : ''}`;
      case 'effect_error': return `Approved, but the follow-up failed: ${outcome.error}`;
      case 'reviewing': return 'Review started. An independent review is running first; nothing has landed.';
      case 'refused': return `Not sent: ${outcome.reason ?? 'the hub refused it.'}`;
      case 'conflict': return `Not sent: ${outcome.reason ?? 'it changed elsewhere. Open it to see where it stands.'}`;
      case 'failed': return 'Not sent: the answer could not be sent. Try again.';
      default: return null;
    }
  })();
  const bad = outcome?.kind === 'effect_error' || outcome?.kind === 'refused' || outcome?.kind === 'conflict' || outcome?.kind === 'failed';
  const shakeSignal = outcome?.kind === 'refused' ? `refused:${outcome.reason ?? ''}` : outcome?.kind === 'failed' ? 'failed' : null;

  return (
    <article
      ref={el => { root.current = el; ref(el); }}
      data-testid={`waiting-tile-${d.id}`}
      data-pa-light=""
      data-outcome={outcome?.kind ?? (phase ?? 'open')}
      className={state?.leaving ? 'pa-receipt-out' : outcome?.kind === 'receipt' ? 'pa-receipt-in' : undefined}
      onFocus={() => { hadFocus.current = true; }}
      onBlur={e => { if (e.relatedTarget && !e.currentTarget.contains(e.relatedTarget as Node)) hadFocus.current = false; }}
      style={{
        minWidth: 0, minHeight: 0, boxSizing: 'border-box', display: 'flex', flexDirection: 'column',
        gap: space.sm, padding: space.xl, borderRadius: radius.lg, background: colors.fillSubtle,
        overflow: 'hidden',
      }}
    >
      <SurfaceSignal radius={`${radius.lg}px`} />
      <div style={{ display: 'flex', gap: space.md, ...type.caption, fontFamily: font.body, color: colors.textMuted, minWidth: 0 }}>
        <span style={{ fontWeight: 600, flexShrink: 0 }}>{kindLabel(d)}</span>
        <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{ageLabel(d.created_at)}</span>
      </div>
      <div style={{
        fontFamily: font.display, fontSize: textSize.body, fontWeight: 600, lineHeight: 1.3, color: colors.text,
        overflow: 'hidden', display: '-webkit-box', WebkitLineClamp: 2, WebkitBoxOrient: 'vertical', overflowWrap: 'anywhere',
      }}>{d.headline}</div>
      {!settled && (
        <div style={{
          flex: 1, minHeight: 0, fontFamily: font.body, ...type.caption, lineHeight: 1.35, color: colors.textMuted,
          overflow: 'hidden', display: '-webkit-box', WebkitLineClamp: 1, WebkitBoxOrient: 'vertical', overflowWrap: 'anywhere',
        }}>{plainCause(d, agentName)}</div>
      )}
      {statusText && (
        <ShakeAlert
          signal={shakeSignal}
          live="polite"
          data-testid={`waiting-status-${d.id}`}
          style={{
            fontFamily: font.body, ...type.caption, lineHeight: 1.35, flex: settled ? 1 : undefined,
            color: bad ? colors.warning : colors.textMuted, overflowWrap: 'anywhere',
          }}
        >
          <div ref={status} tabIndex={-1} data-focus-sink="">{statusText}</div>
        </ShakeAlert>
      )}
      {phase === 'held' && (
        <div aria-hidden className="pa-hold-bar" style={{ ['--pa-hold-ms' as string]: `${INLINE_HOLD_MS}ms`, height: 2, borderRadius: radius.pill, background: colors.textDim, opacity: 0.5 }} />
      )}
      <div style={{ display: 'flex', gap: space.md, alignItems: 'center', flexShrink: 0 }}>
        {phase === 'held' ? (
          <Button colors={colors} type="button" size="regular" variant="ghost" flashSuccess={false} onClick={onUndo}>Undo</Button>
        ) : phase === 'sending' ? null : settled ? (
          outcome?.kind === 'effect_error' ? (
            <Button colors={colors} type="button" size="regular" variant="ghost" flashSuccess={false}
              aria-label={`Review: ${d.headline}`} onClick={onReview}>Open in Review</Button>
          ) : null
        ) : (
          <>
            {action && (
              <Button colors={colors} type="button" size="regular" variant={isPrimary ? 'primary' : 'ghost'}
                flashSuccess={false} aria-label={`${action.label}: ${d.headline}`} onClick={() => onHold(action, index)}>
                {action.label}
              </Button>
            )}
            <Button colors={colors} type="button" size="regular"
              variant={!action && isPrimary ? 'primary' : 'ghost'} flashSuccess={false}
              aria-label={`Review: ${d.headline}`} onClick={onReview}>
              Review
            </Button>
          </>
        )}
      </div>
    </article>
  );
}
