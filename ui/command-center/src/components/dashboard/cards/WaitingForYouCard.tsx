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
 * Replaces `DecisionsCard` in the Home registry (that file stays, with its
 * tests, for the other entry points). The cell keeps its saved geometry, so
 * Customize, Layouts and focus mode are unchanged.
 */
import { useCallback, useEffect, useRef, useState } from 'react';
import { font, radius, space, tabularNums, textSize, type } from '../../../styles/tokens';
import { useTheme } from '../../../styles/useTheme';
import { useCommandCenter } from '../../../lib/store';
import { toast } from '../../../lib/notifications';
import { Button } from '../../common/Button';
import { useDecisions } from '../decisions/useDecisions';
import { DecisionInbox } from '../decisions/DecisionInbox';
import { decisionPlan, type VerdictAction } from '../decisions/decisionEffects';
import { ageLabel, kindLabel, plainCause } from '../decisions/decisionEvidence';
import { summarizeDecisions } from '../decisions/summary';
import type { Decision } from '../decisions/types';
import { usePersona } from '../../settings/useSettings';
import { useOrchestratorName } from '../../world/shared/useOrchestratorName';
import { cardAttrs, cardSurface } from '../../common/Card';
import { EmptyNote } from '../atoms';

/** The Undo window for an inline approval. */
export const INLINE_HOLD_MS = 5000;
const MAX_TILES = 3;

/** The verdict a tile may send itself: a plain, reversible primary. */
export function inlineAction(d: Decision, agentName: string): VerdictAction | null {
  if (d.approveStartsReview) return null;
  const plan = decisionPlan(d, agentName);
  if (!plan.answerable) return null;
  const primary = plan.actions.find(a => a.role === 'primary');
  if (!primary || !primary.body || primary.field || primary.confirm) return null;
  return primary;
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
  useEffect(() => {
    if (!pendingOpen) return;
    setOpen(true);
    clearPendingDecisionInbox();
  }, [pendingOpen, clearPendingDecisionInbox]);

  // Inline approvals held for Undo: id -> what will be sent.
  const [held, setHeld] = useState<Record<string, VerdictAction>>({});
  const holds = useRef(new Map<string, { action: VerdictAction; timer: ReturnType<typeof setTimeout> }>());
  const answerRef = useRef(inbox.answer);
  answerRef.current = inbox.answer;

  const send = useCallback(async (id: string, action: VerdictAction, keepalive = false) => {
    holds.current.delete(id);
    try {
      const r = await answerRef.current(id, action.body!, keepalive ? { keepalive: true } : undefined);
      if (!r.ok) {
        const why = 'refused' in r ? r.reason : 'conflict' in r ? r.reason : null;
        toast(
          'reviewing' in r ? 'Review started' : 'Not sent',
          'reviewing' in r ? 'An independent review is running first.' : (why ?? 'It changed elsewhere. Open it to see where it stands.'),
          undefined, { force: true },
        );
      }
    } catch {
      toast('Not sent', 'The answer could not be sent. Try again from Review.', undefined, { force: true });
    }
    setHeld(h => { const { [id]: _gone, ...rest } = h; return rest; });
  }, []);

  const hold = (d: Decision, action: VerdictAction) => {
    setHeld(h => ({ ...h, [d.id]: action }));
    holds.current.set(d.id, { action, timer: setTimeout(() => { void send(d.id, action); }, INLINE_HOLD_MS) });
  };
  const undo = (id: string) => {
    const h = holds.current.get(id);
    if (h) clearTimeout(h.timer);
    holds.current.delete(id);
    setHeld(prev => { const { [id]: _gone, ...rest } = prev; return rest; });
  };
  // Leaving with an approval still held sends it now rather than dropping it.
  useEffect(() => () => {
    for (const [id, h] of holds.current) { clearTimeout(h.timer); void send(id, h.action, true); }
  }, [send]);

  const tiles = (data?.decisions ?? []).filter(d => d.status === 'open').slice(0, MAX_TILES);
  // One primary in the card: the first tile's inline verdict, else its Review.
  const primaryId = tiles[0]?.id;

  return (
    <>
      <section data-testid="waiting-card" aria-label="Waiting for you" {...cardAttrs} style={{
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
              {summary.count} {summary.count === 1 ? 'decision' : 'decisions'}{summary.oldestLabel ? ` · ${summary.oldestLabel}` : ''}
            </span>
          )}
          <span style={{ marginLeft: 'auto' }}>
            {error ? (
              <Button colors={colors} type="button" size="regular" flashSuccess={false} onClick={() => void inbox.refresh()}>Retry</Button>
            ) : data ? (
              <Button colors={colors} type="button" size="regular" variant="ghost" flashSuccess={false}
                aria-label="Open the decision inbox" onClick={() => { setFocusId(null); setOpen(true); }}>
                {summary.count > 0 ? `Review all ${summary.count}` : 'Open inbox'}
              </Button>
            ) : null}
          </span>
        </div>

        {error ? (
          <EmptyNote>Couldn't load decisions</EmptyNote>
        ) : !data ? (
          <EmptyNote>Checking decisions…</EmptyNote>
        ) : tiles.length === 0 ? (
          <div data-testid="waiting-empty" style={{ paddingInline: space.xs }}>
            <div style={{ fontFamily: font.body, fontSize: textSize.body, color: colors.text }}>Nothing is waiting for you.</div>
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
            {tiles.map(d => {
              const action = inlineAction(d, agentName);
              const holding = held[d.id];
              const isPrimary = d.id === primaryId;
              return (
                <article key={d.id} data-testid={`waiting-tile-${d.id}`} style={{
                  minWidth: 0, minHeight: 0, boxSizing: 'border-box', display: 'flex', flexDirection: 'column',
                  gap: space.sm, padding: space.xl, borderRadius: radius.lg, background: colors.fillSubtle,
                  overflow: 'hidden',
                }}>
                  <div style={{ display: 'flex', gap: space.md, ...type.caption, fontFamily: font.body, color: colors.textMuted, minWidth: 0 }}>
                    <span style={{ fontWeight: 600, flexShrink: 0 }}>{kindLabel(d)}</span>
                    <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{ageLabel(d.created_at)}</span>
                  </div>
                  <div style={{
                    fontFamily: font.display, fontSize: textSize.body, fontWeight: 600, lineHeight: 1.3, color: colors.text,
                    overflow: 'hidden', display: '-webkit-box', WebkitLineClamp: 2, WebkitBoxOrient: 'vertical', overflowWrap: 'anywhere',
                  }}>{d.headline}</div>
                  <div style={{
                    flex: 1, minHeight: 0, fontFamily: font.body, ...type.caption, lineHeight: 1.35, color: colors.textMuted,
                    overflow: 'hidden', display: '-webkit-box', WebkitLineClamp: 1, WebkitBoxOrient: 'vertical', overflowWrap: 'anywhere',
                  }}>{plainCause(d, agentName)}</div>
                  <div style={{ display: 'flex', gap: space.md, alignItems: 'center', flexShrink: 0 }}>
                    {holding ? (
                      <>
                        <span role="status" style={{ fontFamily: font.body, ...type.caption, color: colors.textMuted, flex: 1 }}>
                          {holding.doneLabel}
                        </span>
                        <Button colors={colors} type="button" size="regular" variant="ghost" flashSuccess={false} onClick={() => undo(d.id)}>Undo</Button>
                      </>
                    ) : (
                      <>
                        {action && (
                          <Button colors={colors} type="button" size="regular" variant={isPrimary ? 'primary' : 'ghost'}
                            flashSuccess={false} aria-label={`${action.label}: ${d.headline}`} onClick={() => hold(d, action)}>
                            {action.label}
                          </Button>
                        )}
                        <Button colors={colors} type="button" size="regular"
                          variant={!action && isPrimary ? 'primary' : 'ghost'} flashSuccess={false}
                          aria-label={`Review: ${d.headline}`} onClick={() => { setFocusId(d.id); setOpen(true); }}>
                          Review
                        </Button>
                      </>
                    )}
                  </div>
                </article>
              );
            })}
          </div>
        )}
      </section>
      {open && <DecisionInbox inbox={inbox} focusId={focusId} onClose={() => { setOpen(false); setFocusId(null); }} />}
    </>
  );
}
