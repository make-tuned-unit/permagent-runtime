/**
 * GoalDetailModal (#503) — the single goal-detail view, reachable from every
 * goal surface (Kanban card, Decision Inbox row, dashboard "in flight" item).
 *
 * It is self-contained: given a {projectId, cardId} it fetches the full card
 * (GET /api/projects/{pid}/cards/{cid}) plus the project columns (to resolve the
 * card's column into a human goal state), renders title / description / state /
 * proof-of-work / worker session / attempts, and offers an immediate Cancel.
 *
 * Cancel calls the existing POST /api/projects/{pid}/cards/{cid}/cancel (#500):
 * the worker is SIGKILLed via its process group, the goal moves to the terminal
 * Cancelled state, and its open decisions are superseded. The cancelling
 * transition emits `goal_state_changed`, so the live surfaces (useGoalEvents /
 * useLiveGoals) refresh themselves — the modal only reflects the new state and
 * lets the user close.
 *
 * GoalDetailModalHost is mounted once at the app root and renders the modal
 * whenever the store's `goalDetail` target is set (mirrors the discussDecision
 * deep-link seam). Built on the generic DetailModal shell so the CRM People
 * modal (epic slice 2) can reuse the same chrome.
 */

import { useEffect, useState, type CSSProperties, type ReactNode } from 'react';
import { apiFetch } from '../../lib/api';
import { autonomyChip, goalHoldDetail, goalStateLabel } from '../../lib/goalStateLabel';
import { removeRoadmapGoal, setGoalAutoApprove, setGoalDependencies } from '../../lib/roadmapClient';
import { useCommandCenter } from '../../lib/store';
import type { ActiveGoal } from '../../lib/useLiveGoals';
import { control, font, radius, space, textSize, alpha } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { MarkdownContent } from '../chat/MarkdownContent';
import { AsOf } from '../common/AsOf';
import { Button } from '../common/Button';
import { Chip } from '../common/Chip';
import { DetailModal } from '../common/DetailModal';
import { EvidenceDigest } from '../dashboard/decisions/EvidenceDigest';

interface CardResponse {
  id: string;
  projectId: string;
  cardType: string;
  title: string;
  description: string;
  columnId: string;
  assignedTo: string | null;
  metadataJson: Record<string, unknown> | null;
  createdAt: string;
  updatedAt: string;
}

interface BoardColumn {
  id: string;
  name: string;
  stateBinding?: string | null;
}

/** Goal lifecycle states a goal can still be cancelled from (mirrors #490);
 *  Failed goals (#250) can be abandoned too. */
const CANCELLABLE_STATES = ['triage', 'ready', 'in_progress', 'review', 'failed'];

/** Goal states whose roadmap dependency wiring may still be edited (#251) —
 *  mirrors the daemon's DEP_EDITABLE_STATES. */
const DEP_EDITABLE_STATES = ['triage', 'ready', 'failed'];

function fmtTime(iso: string): string {
  const t = Date.parse(iso);
  return Number.isFinite(t) ? new Date(t).toLocaleString() : iso;
}

/** Mirrors goal_a2a.rs's `A2aMessage` (from_goal, to_goal, body, ts) — the
 *  shape appended to a card's `a2a_inbox` / `a2a_sent` metadata arrays. */
interface A2aMessage {
  from_goal: string;
  to_goal: string;
  body: string;
  ts: string;
}
type A2aMessageEntry = A2aMessage & { direction: 'in' | 'out' };

/** Metadata is an untrusted, server-written JSON blob — validate shape before
 *  rendering rather than trusting `unknown` fields into JSX. */
function parseA2aMessages(value: unknown): A2aMessage[] {
  if (!Array.isArray(value)) return [];
  return value.filter((m): m is A2aMessage =>
    !!m && typeof m === 'object'
    && typeof (m as A2aMessage).from_goal === 'string'
    && typeof (m as A2aMessage).to_goal === 'string'
    && typeof (m as A2aMessage).body === 'string'
    && typeof (m as A2aMessage).ts === 'string');
}

/** Mirrors `cards::set_goal_worker_plan`'s write shape (dagK Q2) — the
 *  worker's own first plan-shaped assistant turn, captured server-side by
 *  `goal_engine::worker_first_plan` / `worker_plan_from_message`. `attempt` /
 *  `session_id` / `captured_at` are best-effort context, not guaranteed. */
interface WorkerPlan {
  text: string;
  attempt: number | null;
  sessionId: string | null;
  capturedAt: string | null;
}

/** Metadata is an untrusted, server-written JSON blob — validate shape before
 *  rendering rather than trusting `unknown` fields into JSX. Absent or
 *  malformed reads as "no plan" (renders nothing) rather than guessing. */
function parseWorkerPlan(value: unknown): WorkerPlan | null {
  if (!value || typeof value !== 'object') return null;
  const v = value as Record<string, unknown>;
  if (typeof v.text !== 'string' || !v.text.trim()) return null;
  return {
    text: v.text,
    attempt: typeof v.attempt === 'number' ? v.attempt : null,
    sessionId: typeof v.session_id === 'string' ? v.session_id : null,
    capturedAt: typeof v.captured_at === 'string' ? v.captured_at : null,
  };
}

/**
 * Map a cancel failure to a clear, actionable message. The cancel endpoint
 * returns 409 Conflict for two distinct cases — the policy classes the action
 * as decision-required (Tier 2), or the goal is already in a terminal state —
 * and both carry an explanatory server message, which we surface verbatim when
 * present. We only replace the bare `Unknown error` / `HTTP <n>` fallbacks.
 */
function cancelErrorMessage(e: unknown): string {
  const status = (e as { status?: number } | null)?.status;
  const raw = e instanceof Error ? e.message : '';
  const hasServerText = raw && !/^Unknown error$|^HTTP \d+$/.test(raw);
  if (hasServerText) return raw;
  if (status === 409) {
    return 'Cancel was rejected — this goal needs approval or is already in a terminal state.';
  }
  if (status === undefined || (status >= 500 && status < 600)) {
    return "Couldn't reach the server to cancel. Please try again.";
  }
  return raw || 'Cancel failed.';
}

export function GoalDetailModal({
  projectId,
  cardId,
  onClose,
}: {
  projectId: string;
  cardId: string;
  onClose: () => void;
}) {
  const { colors } = useTheme();
  const switchToSession = useCommandCenter(s => s.switchToSession);
  const openChatDock = useCommandCenter(s => s.openChatDock);
  const [card, setCard] = useState<CardResponse | null>(null);
  const [columns, setColumns] = useState<BoardColumn[]>([]);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState(false);
  const [confirming, setConfirming] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [cancelError, setCancelError] = useState<string | null>(null);
  const [cancelledState, setCancelledState] = useState<string | null>(null);
  // #251 roadmap editing state
  const [projectGoals, setProjectGoals] = useState<CardResponse[]>([]);
  const [editingDeps, setEditingDeps] = useState(false);
  const [draftDeps, setDraftDeps] = useState<string[]>([]);
  const [savingDeps, setSavingDeps] = useState(false);
  const [depsError, setDepsError] = useState<string | null>(null);
  const [confirmingRemove, setConfirmingRemove] = useState(false);
  const [removing, setRemoving] = useState(false);
  const [removed, setRemoved] = useState(false);
  // #252 per-goal auto-approve toggle state
  const [togglingAutoApprove, setTogglingAutoApprove] = useState(false);
  const [autoApproveError, setAutoApproveError] = useState<string | null>(null);
  // GM4: the one place this goal's hold state is read, from the SAME
  // `/api/goals/active` query the "In flight" cards use — not recomputed from
  // raw metadata client-side, so the two surfaces cannot drift apart again.
  const [activeGoal, setActiveGoal] = useState<ActiveGoal | null>(null);

  useEffect(() => {
    let live = true;
    setLoading(true);
    setLoadError(false);
    Promise.all([
      apiFetch<CardResponse>(`/api/projects/${encodeURIComponent(projectId)}/cards/${encodeURIComponent(cardId)}`),
      apiFetch<BoardColumn[]>(`/api/projects/${encodeURIComponent(projectId)}/columns`).catch(() => [] as BoardColumn[]),
      apiFetch<CardResponse[]>(`/api/projects/${encodeURIComponent(projectId)}/cards?card_type=goal`).catch(() => [] as CardResponse[]),
      apiFetch<{ goals: ActiveGoal[] }>('/api/goals/active').catch(() => ({ goals: [] as ActiveGoal[] })),
    ])
      .then(([c, cols, goals, active]) => {
        if (!live) return;
        setCard(c);
        setColumns(cols);
        setProjectGoals(goals);
        setActiveGoal(active.goals.find(g => g.id === cardId) ?? null);
      })
      .catch(() => { if (live) setLoadError(true); })
      .finally(() => { if (live) setLoading(false); });
    return () => { live = false; };
  }, [projectId, cardId]);

  const column = columns.find(c => c.id === card?.columnId) ?? null;
  const stateBinding = cancelledState ?? column?.stateBinding ?? null;
  const holdNote = cancelledState ? null : activeGoal?.hold_note ?? null;
  const stateLabel = cancelledState
    ? 'Cancelled'
    : goalStateLabel({ columnName: column?.name, stateBinding, holdNote });
  const holdDetail = goalHoldDetail({ holdNote });
  const cancellable =
    !cancelledState && !!stateBinding && CANCELLABLE_STATES.includes(stateBinding);

  const meta = card?.metadataJson ?? {};
  const workerSessionId = typeof meta.worker_session_id === 'string' ? meta.worker_session_id : null;
  const workerPlan = parseWorkerPlan(meta.worker_plan);
  const attemptCount = typeof meta.attempt_count === 'number' ? meta.attempt_count : null;
  const isGoal = card?.cardType === 'goal';
  const dependsOn: string[] = Array.isArray(meta.depends_on)
    ? (meta.depends_on as unknown[]).filter((d): d is string => typeof d === 'string')
    : [];
  const depsEditable =
    isGoal && !removed && !cancelledState && !!stateBinding && DEP_EDITABLE_STATES.includes(stateBinding);
  const goalTitle = (id: string) => projectGoals.find(g => g.id === id)?.title ?? id;

  // GM7: goal_a2a.rs writes every delivered agent-to-agent message onto the
  // target's `a2a_inbox` metadata (and the sender's `a2a_sent`) — data the
  // daemon already returns on this same card fetch, that the UI never read.
  // Without this, an agent could steer another agent's goal and nothing on
  // screen would ever say so (R5: nothing the agent did may be hidden).
  const a2aInbox = parseA2aMessages(meta.a2a_inbox);
  const a2aSent = parseA2aMessages(meta.a2a_sent);
  const a2aMessages: Array<A2aMessageEntry> = [
    ...a2aInbox.map(m => ({ ...m, direction: 'in' as const })),
    ...a2aSent.map(m => ({ ...m, direction: 'out' as const })),
  ].sort((a, b) => Date.parse(a.ts) - Date.parse(b.ts));

  // GM1: every worker session id rendered anywhere in this modal must be one
  // click from its transcript (R5, agent transparency) — the pattern used by
  // Automate's run rows (AutomateView.tsx RunDetail.openConversation).
  const openTranscript = (sessionId: string) => {
    switchToSession(sessionId).catch(err => console.error('[goal-detail] open session failed:', err));
    openChatDock();
  };

  const startEditDeps = () => {
    setDraftDeps(dependsOn);
    setDepsError(null);
    setEditingDeps(true);
  };

  const saveDeps = async () => {
    setSavingDeps(true);
    setDepsError(null);
    try {
      const updated = await setGoalDependencies(projectId, cardId, draftDeps);
      setCard(prev => (prev ? { ...prev, metadataJson: updated.metadataJson, columnId: updated.columnId } : prev));
      setEditingDeps(false);
      return true;
    } catch (e) {
      setDepsError(e instanceof Error ? e.message : 'Saving dependencies failed.');
      // `false` is the Button primitive's "it failed" — the error is on screen,
      // so the button must not also tick success over it.
      return false;
    } finally {
      setSavingDeps(false);
    }
  };

  const autoApprove = meta.auto_approve === true;
  const autoApproveTogglable = isGoal && !removed && !cancelledState;

  const toggleAutoApprove = async () => {
    setTogglingAutoApprove(true);
    setAutoApproveError(null);
    try {
      const updated = await setGoalAutoApprove(projectId, cardId, !autoApprove);
      setCard(prev => (prev ? { ...prev, metadataJson: updated.metadataJson } : prev));
    } catch (e) {
      setAutoApproveError(e instanceof Error ? e.message : 'Updating auto-approve failed.');
    } finally {
      setTogglingAutoApprove(false);
    }
  };

  const doRemove = async () => {
    setRemoving(true);
    setDepsError(null);
    try {
      const res = await removeRoadmapGoal(projectId, cardId);
      setRemoved(true);
      if (res.cancelled) setCancelledState('cancelled');
      setConfirmingRemove(false);
      return true;
    } catch (e) {
      setDepsError(e instanceof Error ? e.message : 'Removing from roadmap failed.');
      return false;
    } finally {
      setRemoving(false);
    }
  };

  const badge = cancelledState
    ? { label: 'Cancelled', color: colors.danger, bg: alpha(colors.danger, 0.141) }
    : column
      ? { label: stateLabel, color: colors.accentText, bg: colors.cyanSoft }
      : null;

  const doCancel = async () => {
    setCancelling(true);
    setCancelError(null);
    try {
      const res = await apiFetch<{ cancelled: boolean; state: string }>(
        `/api/projects/${encodeURIComponent(projectId)}/cards/${encodeURIComponent(cardId)}/cancel`,
        { method: 'POST' },
      );
      setCancelledState(res.state || 'cancelled');
      setConfirming(false);
      return true;
    } catch (e) {
      setCancelError(cancelErrorMessage(e));
      return false;
    } finally {
      setCancelling(false);
    }
  };

  const footer = cancellable || (isGoal && !removed && !cancelledState) ? (
    confirming ? (
      <>
        <span style={{ flex: 1, fontSize: textSize.caption, color: colors.textMuted }}>
          Cancel this goal? Its worker is killed immediately.
        </span>
        <Button size="regular"
          colors={colors}
          type="button"
          onClick={() => setConfirming(false)}
          disabled={cancelling}
          style={ghostVars(colors)}
        >
          Keep running
        </Button>
        <Button size="regular"
          colors={colors}
          type="button"
          onClick={doCancel}
          disabled={cancelling}
          style={dangerVars(colors)}
        >
          {cancelling ? 'Cancelling…' : 'Confirm cancel'}
        </Button>
      </>
    ) : confirmingRemove ? (
      <>
        <span style={{ flex: 1, fontSize: textSize.caption, color: colors.textMuted }}>
          Remove from roadmap? Dependents are rewired onto this goal's own dependencies
          {cancellable ? ' and the goal is cancelled' : ''}.
        </span>
        <Button size="regular"
          colors={colors}
          type="button"
          onClick={() => setConfirmingRemove(false)}
          disabled={removing}
          style={ghostVars(colors)}
        >
          Keep it
        </Button>
        <Button size="regular"
          colors={colors}
          type="button"
          onClick={doRemove}
          disabled={removing}
          style={dangerVars(colors)}
        >
          {removing ? 'Removing…' : 'Confirm remove'}
        </Button>
      </>
    ) : (
      <>
        {isGoal && !removed && !cancelledState && (
          <Button size="regular"
            colors={colors}
            type="button"
            onClick={() => setConfirmingRemove(true)}
            style={ghostVars(colors)}
          >
            Remove from roadmap
          </Button>
        )}
        {cancellable && (
          <Button size="regular"
            colors={colors}
            type="button"
            onClick={() => setConfirming(true)}
            style={dangerVars(colors)}
          >
            Cancel goal
          </Button>
        )}
      </>
    )
  ) : null;

  return (
    <DetailModal
      title={card?.title ?? 'Goal'}
      badge={badge}
      onClose={onClose}
      footer={footer}
      align="top"
      // Benchmark ask (dagK, Microsoft HAX G16/"automation vs augmentation"):
      // autonomy must be visible at the interaction level, not only inside the
      // Auto-approve section further down — a chip you'd have to scroll to
      // find is not "visible". Shares `autonomyChip` with Home's "In flight"
      // row (InFlightCard.tsx) so the same boolean reads as the same words in
      // both places.
      headerRight={isGoal && !loading && card && (() => {
        const chip = autonomyChip(autoApprove);
        return <Chip kind="static" tone={chip.tone}>{chip.label}</Chip>;
      })()}
    >
      {loading ? (
        <div style={{ padding: '32px 0', textAlign: 'center', fontSize: textSize.caption, color: colors.textDim }}>
          Loading…
        </div>
      ) : loadError || !card ? (
        <div style={{ padding: '32px 0', textAlign: 'center', fontSize: textSize.caption, color: colors.textMuted }}>
          Couldn't load this goal.
        </div>
      ) : (
        <div style={{ display: 'flex', flexDirection: 'column', gap: space.xxl }}>
          {card.description && (
            <div>
              {/* Benchmark follow-up (dagK, Devin plan-first pattern): ruling
                  2026-09-25 — don't invent a "Plan" from data that isn't one. This
                  IS the goal's brief, so it gets the section label the rest of
                  the modal uses; the separate "Worker's plan" section (below)
                  shows the worker's OWN stated approach when it captured one
                  (dagK Q2), never a guess when it didn't. */}
              <div style={{
                fontSize: textSize.micro, color: colors.textDim, fontFamily: font.mono,
                textTransform: 'uppercase', letterSpacing: '0.04em',
              }}>
                Goal
              </div>
              <div style={{
                marginTop: space.sm, fontSize: textSize.small, color: colors.textMuted, lineHeight: 1.5,
                whiteSpace: 'pre-wrap', wordBreak: 'break-word', userSelect: 'text',
              }}>
                {card.description}
              </div>
            </div>
          )}

          {/* dagK Q2: the worker's own first plan-shaped assistant turn,
              captured server-side (goal_engine::worker_first_plan /
              worker_plan_from_message) and written to `meta.worker_plan` by
              cards::set_goal_worker_plan. Renders only when the server
              actually captured one — a plan that was never stated is
              honestly absent, never a client-side guess (see
              GoalEvidence::worker_plan's doc comment). The full transcript is
              one click away via "Open transcript" in the meta grid below. */}
          {workerPlan && (
            <div>
              <div style={{
                fontSize: textSize.micro, color: colors.textDim, fontFamily: font.mono,
                textTransform: 'uppercase', letterSpacing: '0.04em',
              }}>
                Worker's plan
              </div>
              {(workerPlan.attempt != null || workerPlan.capturedAt) && (
                <div style={{
                  marginTop: space.xs, display: 'flex', gap: space.md,
                  fontSize: textSize.micro, color: colors.textDim,
                }}>
                  {workerPlan.attempt != null && <span>Attempt {workerPlan.attempt}</span>}
                  {workerPlan.capturedAt && <AsOf asOf={workerPlan.capturedAt} prefix="Captured" />}
                </div>
              )}
              <div style={{
                marginTop: space.sm, fontSize: textSize.small, color: colors.textMuted, lineHeight: 1.5,
              }}>
                <MarkdownContent content={workerPlan.text} />
              </div>
            </div>
          )}

          <MetaGrid colors={colors} rows={[
            ['State', stateLabel],
            ['Assigned to', card.assignedTo || '—'],
            ['Worker session', workerSessionId
              ? (
                <Button
                  colors={colors}
                  variant="bare"
                  type="button"
                  flashSuccess={false}
                  onClick={() => openTranscript(workerSessionId)}
                  // C8: the small box (as C2's EvidenceDigest '0 4px' text
                  // link); its optical pull-back follows the small pad.
                  size="small"
                  style={{
                    '--pa-btn-fg': colors.accentText,
                    '--pa-btn-fg-hover': colors.accentText,
                    '--pa-btn-bg-hover': colors.cyanSoft,
                    '--pa-btn-bg-active': colors.cyanGlow,
                    marginLeft: -control.small.padX,
                    fontFamily: font.body,
                  } as CSSProperties}
                >
                  Open transcript
                </Button>
              )
              : '—'],
            ['Attempts', attemptCount != null ? String(attemptCount) : '—'],
            ['Created', fmtTime(card.createdAt)],
            ['Updated', fmtTime(card.updatedAt)],
          ]} />

          {/* GM4: the SAME sentence the "In flight" list's tooltip shows for
              a held goal (cost_router::hold_done::hold_user_note) — the badge
              above only says "Held"; this says why. */}
          {holdDetail && (
            <div style={{
              fontSize: textSize.caption, color: colors.text,
              borderRadius: radius.md, border: `1px solid ${colors.warning}`,
              background: alpha(colors.warning, 0.078), padding: `${space.md}px ${space.xl}px`,
            }}>
              {holdDetail}
            </div>
          )}

          {/* #252: per-goal auto-approve opt-in — a verified PASS skips the
              manual Review answer for THIS goal only. Fail-closed: a FAIL or
              Uncertain verdict (or a Tier-2 approval dial) still holds. */}
          {isGoal && (
            <div>
              <div style={{
                fontSize: textSize.micro, color: colors.textDim, fontFamily: font.mono,
                textTransform: 'uppercase', letterSpacing: '0.04em',
              }}>
                Auto-approve
              </div>
              <label style={{
                marginTop: space.sm, display: 'flex', alignItems: 'center', gap: space.md,
                fontSize: textSize.caption, color: colors.text,
                cursor: autoApproveTogglable ? 'pointer' : 'default',
                opacity: autoApproveTogglable ? 1 : 0.6,
              }}>
                <input
                  type="checkbox"
                  checked={autoApprove}
                  disabled={!autoApproveTogglable || togglingAutoApprove}
                  onChange={toggleAutoApprove}
                />
                <span>
                  Skip manual Review when the verifier passes
                  {togglingAutoApprove ? ' — saving…' : ''}
                </span>
              </label>
              <div style={{ marginTop: space.xs, fontSize: textSize.micro, color: colors.textDim }}>
                Only a verified pass auto-approves; failures still wait for you.
              </div>
              {autoApproveError && (
                <div style={{
                  marginTop: space.sm, fontSize: textSize.caption, color: colors.danger,
                  borderRadius: radius.md, border: `1px solid ${colors.danger}`,
                  background: alpha(colors.danger, 0.078), padding: `${space.md}px ${space.xl}px`,
                }}>
                  {autoApproveError}
                </div>
              )}
            </div>
          )}

          {/* #251: roadmap dependency wiring — read view + validated editor. */}
          {isGoal && (
            <div>
              <div style={{
                display: 'flex', alignItems: 'center', gap: space.md,
                fontSize: textSize.micro, color: colors.textDim, fontFamily: font.mono,
                textTransform: 'uppercase', letterSpacing: '0.04em',
              }}>
                <span>Dependencies</span>
                {depsEditable && !editingDeps && (
                  // A bare text affordance: the horizontal padding it gains is
                  // pulled back out with a matching negative margin, so the
                  // word sits exactly where it did and the hover fill has a box.
                  <Button
                    colors={colors}
                    variant="bare"
                    type="button"
                    onClick={startEditDeps}
                    // C8: the small box; the pull-back follows its pad.
                    size="small"
                    style={{
                      '--pa-btn-fg': colors.accentText,
                      '--pa-btn-fg-hover': colors.accentText,
                      '--pa-btn-bg-hover': colors.cyanSoft,
                      '--pa-btn-bg-active': colors.cyanGlow,
                      fontFamily: font.mono,
                      marginLeft: -control.small.padX,
                    } as CSSProperties}
                  >
                    Edit
                  </Button>
                )}
              </div>
              {editingDeps ? (
                <div style={{ marginTop: space.sm, display: 'flex', flexDirection: 'column', gap: space.sm }}>
                  {projectGoals.filter(g => g.id !== cardId).length === 0 ? (
                    <span style={{ fontSize: textSize.caption, color: colors.textDim }}>
                      No other goals in this project to depend on.
                    </span>
                  ) : (
                    projectGoals.filter(g => g.id !== cardId).map(g => (
                      <label key={g.id} style={{
                        display: 'flex', alignItems: 'center', gap: space.md,
                        fontSize: textSize.caption, color: colors.text, cursor: 'pointer',
                      }}>
                        <input
                          type="checkbox"
                          checked={draftDeps.includes(g.id)}
                          onChange={e => setDraftDeps(prev =>
                            e.target.checked ? [...prev, g.id] : prev.filter(d => d !== g.id))}
                        />
                        <span style={{ wordBreak: 'break-word' }}>{g.title}</span>
                      </label>
                    ))
                  )}
                  <div style={{ display: 'flex', gap: space.md, marginTop: space.xs }}>
                    <Button size="regular"
                      colors={colors}
                      type="button"
                      onClick={() => setEditingDeps(false)}
                      disabled={savingDeps}
                      style={ghostVars(colors)}
                    >
                      Discard
                    </Button>
                    <Button size="regular"
                      colors={colors}
                      variant="ghostOn"
                      type="button"
                      onClick={saveDeps}
                      disabled={savingDeps}
                      style={{
                        ...ghostVars(colors),
                        '--pa-btn-fg': colors.accentText,
                        '--pa-btn-fg-hover': colors.accentText,
                        '--pa-btn-border': colors.cyan,
                        '--pa-btn-border-hover': colors.cyan,
                        '--pa-btn-weight': 500,
                      } as CSSProperties}
                    >
                      {savingDeps ? 'Saving…' : 'Save dependencies'}
                    </Button>
                  </div>
                </div>
              ) : (
                <div style={{ marginTop: space.sm, fontSize: textSize.caption, color: colors.text }}>
                  {dependsOn.length === 0
                    ? <span style={{ color: colors.textDim }}>None — this is a root goal.</span>
                    : dependsOn.map(d => (
                      <div key={d} style={{ wordBreak: 'break-word' }}>• {goalTitle(d)}</div>
                    ))}
                </div>
              )}
              {depsError && (
                <div style={{
                  marginTop: space.sm, fontSize: textSize.caption, color: colors.danger,
                  borderRadius: radius.md, border: `1px solid ${colors.danger}`,
                  background: alpha(colors.danger, 0.078), padding: `${space.md}px ${space.xl}px`,
                }}>
                  {depsError}
                </div>
              )}
            </div>
          )}

          {removed && (
            <div style={{
              fontSize: textSize.caption, color: colors.text,
              borderRadius: radius.md, border: `1px solid ${colors.border}`,
              background: colors.cyanSoft, padding: `${space.md}px ${space.xl}px`,
            }}>
              Removed from the roadmap — dependents were rewired onto this goal's dependencies.
            </div>
          )}

          {/*
            GM7: Prime A2A (goal_a2a.rs) lets one goal's worker steer another's
            mid-run — real work the agent did that had no surface anywhere in
            the UI before this. `a2a_inbox`/`a2a_sent` are already returned on
            this same card fetch; nothing server-side had to change.
          */}
          {isGoal && a2aMessages.length > 0 && (
            <div>
              <div style={{
                fontSize: textSize.micro, color: colors.textDim, fontFamily: font.mono,
                textTransform: 'uppercase', letterSpacing: '0.04em',
              }}>
                Messages
              </div>
              <div style={{ marginTop: space.sm, display: 'flex', flexDirection: 'column', gap: space.sm }}>
                {a2aMessages.map((m, i) => (
                  <div key={i} style={{
                    fontSize: textSize.caption, color: colors.text,
                    borderRadius: radius.sm, border: `1px solid ${colors.border}`,
                    padding: `${space.sm}px ${space.md}px`,
                  }}>
                    <div style={{
                      display: 'flex', gap: space.sm, alignItems: 'baseline',
                      fontSize: textSize.micro, color: colors.textDim, fontFamily: font.mono,
                    }}>
                      <span>{m.direction === 'in' ? 'From' : 'To'} {goalTitle(m.direction === 'in' ? m.from_goal : m.to_goal)}</span>
                      <span>·</span>
                      <span>{fmtTime(m.ts)}</span>
                    </div>
                    <div style={{ marginTop: space.xs, whiteSpace: 'pre-wrap', wordBreak: 'break-word', userSelect: 'text' }}>
                      {m.body}
                    </div>
                  </div>
                ))}
              </div>
            </div>
          )}

          {/*
            #524: the layered Evidence panel — the same component the Decision
            Inbox uses, keyed on this goal's card. It self-fetches the deterministic
            dispatch evidence plus the L2 verifier digest, rendering "No verification
            evidence…" when none has been recorded yet. Supersedes the lighter,
            dispatch-only proof-of-work block this modal used to show.
          */}
          <div>
            <div style={{
              fontSize: textSize.micro, color: colors.textDim, fontFamily: font.mono,
              textTransform: 'uppercase', letterSpacing: '0.04em',
            }}>
              Evidence
            </div>
            <EvidenceDigest projectId={projectId} goalId={cardId} />
          </div>

          {cancelledState && (
            <div style={{
              fontSize: textSize.caption, color: colors.text,
              borderRadius: radius.md, border: `1px solid ${colors.danger}`,
              background: alpha(colors.danger, 0.078), padding: `${space.md}px ${space.xl}px`,
            }}>
              Goal cancelled — the worker was stopped.
            </div>
          )}
          {cancelError && (
            <div style={{
              fontSize: textSize.caption, color: colors.danger,
              borderRadius: radius.md, border: `1px solid ${colors.danger}`,
              background: alpha(colors.danger, 0.078), padding: `${space.md}px ${space.xl}px`,
            }}>
              {cancelError}
            </div>
          )}
        </div>
      )}
    </DetailModal>
  );
}

function MetaGrid({ colors, rows }: {
  colors: ReturnType<typeof useTheme>['colors'];
  rows: [string, ReactNode][];
}) {
  return (
    <div style={{ display: 'grid', gridTemplateColumns: 'auto 1fr', gap: '6px 14px' }}>
      {rows.map(([k, v]) => (
        <div key={k} style={{ display: 'contents' }}>
          <span style={{ fontSize: textSize.micro, color: colors.textDim, fontFamily: font.mono, whiteSpace: 'nowrap' }}>
            {k}
          </span>
          <span style={{
            fontSize: textSize.caption, color: colors.text, wordBreak: 'break-word', userSelect: 'text',
          }}>
            {v}
          </span>
        </div>
      ))}
    </div>
  );
}

/**
 * The footer's two button shapes, moved from inline `CSSProperties` onto the
 * primitive's custom properties. The resting boxes are the ones that were here
 * — same padding, radius, border, fill and type — what is new is that pressing
 * one now shows it: an inline style cannot express `:hover` or `:active`, so
 * "Confirm cancel" looked identical pressed, unpressed and disabled.
 */
function ghostVars(colors: ReturnType<typeof useTheme>['colors']): CSSProperties {
  return {
    '--pa-btn-fg': colors.textMuted,
    '--pa-btn-fg-hover': colors.text,
    // C8: colours only — the box (24px, 13px; was '6px 14px' with a 12px
    // label) is the caller's size="regular".
    fontFamily: font.body,
  } as CSSProperties;
}

function dangerVars(colors: ReturnType<typeof useTheme>['colors']): CSSProperties {
  return {
    '--pa-btn-bg': alpha(colors.danger, 0.078),
    '--pa-btn-fg': colors.danger,
    '--pa-btn-border': colors.danger,
    '--pa-btn-bg-hover': alpha(colors.danger, 0.149),
    '--pa-btn-border-hover': colors.danger,
    '--pa-btn-bg-active': alpha(colors.danger, 0.078),
    '--pa-btn-weight': 500,
    fontFamily: font.body,
  } as CSSProperties;
}

/** Mounted once at the app root — renders the modal for the active target. */
export function GoalDetailModalHost() {
  const goalDetail = useCommandCenter(s => s.goalDetail);
  const closeGoalDetail = useCommandCenter(s => s.closeGoalDetail);
  if (!goalDetail) return null;
  return (
    <GoalDetailModal
      projectId={goalDetail.projectId}
      cardId={goalDetail.cardId}
      onClose={closeGoalDetail}
    />
  );
}
