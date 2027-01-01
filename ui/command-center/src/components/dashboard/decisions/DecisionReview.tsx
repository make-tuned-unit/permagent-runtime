/**
 * Decision Review — one decision at a time, read top to bottom (D1, U6/U7).
 *
 *   ② eyebrow   human kind name · age                 [Henry suggests …]
 *   ③ title     the goal's full title (2-line clamp, Tooltip when cut)
 *   ④ cause     ≤2 plain sentences, or the exact scope of a mobile request
 *   ⑤ If you choose   one row per button, from the same record as ⑨
 *   ⑥ Evidence  inline digest + "Open full evidence…"
 *   ⑦ Technical details   verbatim detail, ids, raw error (collapsed)
 *   ⑧ Ask Henry  inline composer, thread above it
 *
 * The header (①) and the action bar (⑨) are rendered by DecisionInbox into the
 * shell's header and footer slots; all three read `useDecisionReviewState`,
 * which lives above the shell so a body remount keeps drafts and holds.
 *
 * A reversible verdict is held for the Undo toast's lifetime, the queue
 * auto-advances, and Z (or the toast's Undo) brings it back. Once the hold is
 * sent (timer, close, page exit) or undone with Z, the toast keeps its place
 * but loses its Undo, so it never offers a button that can do nothing.
 * Irreversible actions go through ConfirmDialog instead (U12/U13, R4).
 */
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import type { CSSProperties } from 'react';
import { apiFetch, type CouncilLatest } from '../../../lib/api';
import { useCommandCenter } from '../../../lib/store';
import { retireToastAction, toast } from '../../../lib/notifications';
import { concentric, duration, ease, font, radius, readingLeading, space, tabularNums, textSize, type } from '../../../styles/tokens';
import { useTheme } from '../../../styles/useTheme';
import { AnimatedNumber } from '../../common/AnimatedNumber';
import { Button } from '../../common/Button';
import { SectionLabel } from '../../common/Card';
import { Chip } from '../../common/Chip';
import { ConfirmDialog } from '../../common/ConfirmDialog';
import { Skeleton, SkeletonText } from '../../common/Skeleton';
import { Tooltip } from '../../common/Tooltip';
import { DecisionActionBar } from './DecisionItem';
import { DiscussionPane } from './DiscussionPane';
import { EvidenceDigest, type LeadFacts } from './EvidenceDigest';
import {
  approveHiddenByReview, decisionPlan, effectRows, planForReview, pushedRejectWarning, recommendedLabel, returnTarget, stagedCommit, toolArgumentsText,
  type VerdictAction,
} from './decisionEffects';
import {
  absoluteTime, ageLabel, decisionTitle, evidenceTargetFor, humanDuration, kindLabel,
  plainCause, technicalDetails, unblockReason,
} from './decisionEvidence';
import { decisionsClient } from './client';
import { hasMobileScope, isMobileGate, MobileReview, safeHeadline } from './mobileReview';
import { commandForKey } from './DecisionReview.keymap';
import { useHeldElsewhere } from './DecisionReview.heldStore';
import { UNDO_MS, useHeldAnswers } from './DecisionReview.undo';
import { useDecisionQueue } from './useDecisionQueue';
import type { useDecisions } from './useDecisions';
import type { AnswerBody, Decision } from './types';
import { approveStartsReview, checkApprovalOf, draftText, reviewIsActive, stagedSummary } from './types';
import { OwnerReviewPanel, ApprovalNote } from './OwnerReviewPanel';

/** Horizontal body padding; the technical block's corner is concentric with it. */
export const REVIEW_PAD_X = space.xxxl;

interface FieldState { decisionId: string; actionId: string; text: string }
interface ConfirmState { decision: Decision; action: VerdictAction; body: AnswerBody | null }

/**
 * Owned by DecisionInbox: DetailModal remounts its body when placement
 * changes for goal evidence, and the review must keep identity, drafts and
 * held answers across that.
 */
export function useDecisionReviewState(inbox: ReturnType<typeof useDecisions>, agentName: string, focusId?: string | null) {
  const all = useMemo(() => inbox.data?.decisions ?? [], [inbox.data]);
  const [announcement, setAnnouncement] = useState('');
  const [refocus, setRefocus] = useState<string | null>(null);
  const titles = useRef(new Map<string, string>());
  for (const d of all) titles.current.set(d.id, safeHeadline(d, decisionTitle(d)));
  const titleOf = (id: string) => titles.current.get(id) ?? 'This decision';
  /** Decision id → the toast offering its Undo, while that Undo can work. */
  const undoToasts = useRef(new Map<string, string>());
  const retireUndo = (id: string, text: { title?: string; body?: string }) => {
    const toastId = undoToasts.current.get(id);
    if (!toastId) return;
    undoToasts.current.delete(id);
    retireToastAction(toastId, text);
  };
  /** Ids the user just resolved through ConfirmDialog (not held): they leave
   *  the queue by the user's own hand, not "elsewhere". */
  const resolvedHere = useRef(new Set<string>());
  /** C8: the daemon refused an answer (409) and said why. The decision is
   *  still open, so the reason is shown ON its card, where the next answer
   *  is made, instead of in a toast that says it "may have been answered
   *  elsewhere". Cleared by the next verdict on that decision. */
  const [refusal, setRefusal] = useState<{ id: string; reason: string } | null>(null);
  const refuse = (id: string, reason: string) => {
    setRefusal({ id, reason });
    setRefocus(id);
    setAnnouncement(`That answer wasn't accepted. ${reason}`);
  };
  // If the refresh shows the decision really is gone (it WAS answered
  // elsewhere), there is no card to carry the reason: say it in a toast.
  useEffect(() => {
    if (!refusal || inbox.loading || all.some(item => item.id === refusal.id)) return;
    toast("That answer wasn't accepted", `${titleOf(refusal.id)}: ${refusal.reason}`, undefined, { force: true });
    setRefusal(null);
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [all, refusal, inbox.loading]);

  const held = useHeldAnswers({
    send: inbox.answer,
    onCommit: id => retireUndo(id, { body: `${titleOf(id)}: sending now, so it can no longer be undone.` }),
    onSent: (_id, result) => {
      if (result.effect_error) {
        toast('Answer recorded — but the follow-through failed', result.effect_error, undefined, { tone: 'danger', force: true });
      }
    },
    onConflict: (id, _label, reason) => {
      held.release(id);
      void inbox.refresh();
      if (reason) { refuse(id, reason); return; }
      toast("That answer wasn't accepted", `${titleOf(id)}: it may have been answered elsewhere, or verification isn't ready yet. The inbox has been refreshed.`, undefined, { force: true });
    },
    onReviewing: (id) => {
      setRefocus(id);
      setAnnouncement(`Independent review started: ${titleOf(id)}.`);
    },
    onRefused: (id, reason) => {
      refuse(id, reason ?? "The daemon refused this answer and didn't say why.");
    },
    onFailed: (id, error) => {
      setRefocus(id);
      const why = error instanceof Error && error.message ? `${error.message}. ` : '';
      toast("Couldn't send your answer", `${why}${titleOf(id)} is back in your queue.`, undefined, { tone: 'danger', force: true });
    },
  });
  const { hidden, settle } = held;
  useEffect(() => { settle(new Set(all.map(d => d.id))); }, [all, settle]);

  // Answered in another window, or by a page that closed inside its Undo
  // window and is being sent for it now: not this queue's to offer again.
  const heldElsewhere = useHeldElsewhere();
  const visible = useMemo(() => all.filter(d => !hidden.has(d.id) && !heldElsewhere.has(d.id)), [all, hidden, heldElsewhere]);
  const queue = useDecisionQueue({ decisions: visible, focusedId: focusId });
  const d = queue.ordered.find(item => item.id === queue.focusedId);
  // `focusId` is where the inbox OPENS (a tile's Review). Honoured once, also
  // when the decision arrives after the first render; later the reviewer is free.
  const focusApplied = useRef(false);
  useEffect(() => {
    if (!focusId || focusApplied.current || !queue.ordered.some(item => item.id === focusId)) return;
    focusApplied.current = true;
    queue.focus(focusId);
  }, [focusId, queue.ordered, queue.focus]);
  useEffect(() => {
    if (refocus && queue.ordered.some(item => item.id === refocus)) {
      queue.focus(refocus);
      setRefocus(null);
    }
  }, [refocus, queue.ordered, queue.focus]);
  useEffect(() => {
    if (!d && queue.ordered.length > 0) queue.focus(queue.ordered[0].id);
  }, [d, queue.ordered, queue.focus]);

  const [field, setField] = useState<FieldState | null>(null);
  const [confirm, setConfirm] = useState<ConfirmState | null>(null);
  const [shortcutsOpen, setShortcutsOpen] = useState(false);
  const [report, setReport] = useState<{ id: string; data?: CouncilLatest; error?: string } | null>(null);
  const reportRequest = useRef(0);
  const [evidenceGoal, setEvidenceGoal] = useState(false);
  const fieldRef = useRef<HTMLTextAreaElement>(null);
  const askRef = useRef<HTMLTextAreaElement>(null);

  // Approve-then-review: the decision's latest independent review, if any —
  // from the list's ownerReviews (survives a reload), a 202 answer, or a
  // decision_review_changed event (useDecisions).
  const review = d ? inbox.reviews?.[d.id] ?? null : null;
  const [approving, setApproving] = useState<string | null>(null);
  const plan = useMemo(() => {
    if (!d) return null;
    const actions = planForReview(decisionPlan(d, agentName), review);
    // The sticky bar, number keys and Return all draw from this list.
    return isMobileGate(d)
      ? { ...actions, actions: actions.actions.filter(a => a.body?.answer !== 'approve') }
      : actions;
  }, [d, agentName, review]);
  const fieldAction = d && plan && field?.decisionId === d.id
    ? plan.actions.find(a => a.id === field.actionId) ?? null
    : null;

  // External resolution: say so (live region) instead of piling up <p>s (U11).
  const previous = useRef<Decision | undefined>(d);
  useEffect(() => {
    const old = previous.current;
    if (old && !all.some(item => item.id === old.id) && !hidden.has(old.id) && !heldElsewhere.has(old.id) && !resolvedHere.current.has(old.id)) {
      setAnnouncement(`${decisionTitle(old)} is no longer pending.`);
    }
    if (old?.id !== d?.id) {
      reportRequest.current++;
      setReport(null);
    }
    previous.current = d;
  }, [d, all, hidden, heldElsewhere]);

  // Focus the field when it OPENS, never on a refresh: every poll or decision
  // event rebuilds `d`, `plan` and so `fieldAction`, and keying on the object
  // pulled the caret out of whatever the user was typing in.
  const openField = fieldAction && field ? `${field.decisionId}:${fieldAction.id}` : null;
  useEffect(() => { if (openField) fieldRef.current?.focus(); }, [openField]);

  // A Send back that was held for Undo when a review started would cancel it
  // unseen: bring it back so the user is asked with the cancel note.
  useEffect(() => {
    for (const [id, r] of Object.entries(inbox.reviews ?? {})) {
      if (!reviewIsActive(r) || held.heldBody(id)?.answer !== 'reject') continue;
      const restored = held.undo(id);
      if (!restored) continue;
      retireUndo(restored, { title: 'Send back not sent', body: `${titleOf(restored)}: a review started, so it is back in your queue.` });
      setRefocus(restored);
      setAnnouncement(`An independent review started on ${titleOf(restored)} while your Send back was waiting. It is back in your queue; send it back again to stop the review.`);
    }
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [inbox.reviews]);

  const undo = useCallback((id?: string) => {
    const restored = held.undo(id);
    if (restored) {
      retireUndo(restored, { title: 'Undone', body: `${titleOf(restored)} is back in your queue.` });
      setRefocus(restored);
      setAnnouncement(`${titleOf(restored)} is back in your queue.`);
    }
    return restored;
  }, [held]);

  const hold = (target: Decision, action: VerdictAction, body: AnswerBody) => {
    if (refusal?.id === target.id) setRefusal(null);
    // Only an approval the server says starts the paid review is worded and
    // held as one (and discarded, not flushed, when the page closes).
    const startsReview = approveStartsReview(target) && body.answer === 'approve';
    const title = safeHeadline(target, decisionTitle(target));
    held.hold(target.id, body, action.doneLabel, title, startsReview);
    setField(null);
    setShortcutsOpen(false);
    setAnnouncement(startsReview ? `Starting independent review in ${UNDO_MS / 1000} seconds. Press Z to undo.` : `${action.doneLabel}. Press Z to undo.`);
    const toastId = toast(startsReview ? `Starting independent review in ${UNDO_MS / 1000} s` : action.doneLabel, title, undefined, {
      force: true,
      // The toast closes itself after firing this, so its entry goes first.
      action: { label: 'Undo', onAction: () => { undoToasts.current.delete(target.id); undo(target.id); } },
    });
    if (toastId) undoToasts.current.set(target.id, toastId);
  };

  /** A verdict was chosen (click, key or Return). */
  const choose = (action: VerdictAction, text?: string) => {
    if (!d || approving === d.id || (isMobileGate(d) && action.body?.answer === 'approve')) return;
    if (action.id === 'cancel_goal') { setConfirm({ decision: d, action, body: null }); return; }
    // Approve & Land goes through the same Undo hold as every answer: an
    // accidental click must not start a paid review at once.
    // The same test hides it from the bar, so this also stops a staged
    // (spoken) approval's commit and any key from approving past a review.
    if (d.kind === 'approve_review' && action.body?.answer === 'approve' && approveHiddenByReview(review)) return;
    if (action.field && text === undefined) {
      setField({ decisionId: d.id, actionId: action.id, text: action.field === 'edit' ? draftText(d) ?? '' : '' });
      return;
    }
    if (!action.body) return;
    const body: AnswerBody = { ...action.body };
    const trimmed = text?.trim() ?? '';
    if (action.field === 'input' || action.field === 'edit') {
      if (!trimmed) return;
      body.input_text = trimmed;
    } else if (trimmed) {
      body.note = trimmed;
    }
    const staged = d.staged_answer;
    if (!isMobileGate(d) && !body.note && staged?.note && staged.answer === body.answer) body.note = staged.note;
    if (action.confirm) {
      // Declining a security fix stops its review too; its question says so.
      const stops = !body.end_goal || !review ? null
        : reviewIsActive(review) ? `This also stops the independent review. ${review.cancelNote ?? ''}`.trim()
          : review.state === 'approved' ? 'The review approved and landing is under way. It may already have landed, and declining will not undo that.'
            : null;
      setConfirm({
        decision: d, body,
        action: stops ? { ...action, confirm: { ...action.confirm, consequence: `${action.confirm.consequence} ${stops}` } } : action,
      });
      return;
    }
    // Send back while a review runs is its cancel. The reason field has been
    // filled (or skipped) by now; the confirm says what stopping means.
    if (d.kind === 'approve_review' && body.answer === 'reject' && review && (reviewIsActive(review) || review.state === 'approved')) {
      const landing = review.state === 'approved';
      const note = review.cancelNote ?? 'This stops the review.';
      setConfirm({
        decision: d, body,
        action: { ...action, confirm: landing ? {
          title: 'Send back while it is landing?',
          consequence: 'The review approved and landing is under way. It may already have landed, and sending it back will not undo that.',
          confirmLabel: 'Send back',
        } : {
          title: 'Send back and stop the review?',
          consequence: `Sends the work back and stops the independent review. ${note}`,
          confirmLabel: 'Send back',
        } },
      });
      return;
    }
    hold(d, action, body);
  };

  const submitField = () => {
    if (fieldAction && field) choose(fieldAction, field.text);
  };

  /** Exactly what the bar's button for `action` does on a click: an open
   *  field's button sends the field, every other one chooses. */
  const activate = (action: VerdictAction) => {
    if (fieldAction && action.id === fieldAction.id) submitField(); else choose(action);
  };

  const later = () => {
    setField(null);
    queue.later();
  };

  // The scope is private and short-lived. Send only from this tap, without
  // creating a persisted Undo, a staged approval or a page-exit retry.
  const approveMobile = async (button: HTMLButtonElement) => {
    if (!d || approving || confirm || report || shortcutsOpen) return;
    const reviewed = MobileReview.begin(d, button);
    if (!reviewed) return;
    setApproving(d.id);
    setRefusal(null);
    resolvedHere.current.add(d.id);
    try {
      const result = await inbox.answer(d.id, { answer: 'approve' }, { reviewed });
      if (!result.ok) {
        resolvedHere.current.delete(d.id);
        if ('reviewing' in result) setAnnouncement('Independent review started.');
        else refuse(d.id, result.reason || 'Review the latest request before approving.');
        void inbox.refresh();
        return false;
      }
      if (result.effect_error) {
        toast('Approval recorded, but the request failed', result.effect_error, undefined, { tone: 'danger', force: true });
        return false;
      }
      setAnnouncement('Approval recorded.');
      toast('Approval recorded', 'Follow progress in Home.', undefined, { force: true });
      return true;
    } catch {
      resolvedHere.current.delete(d.id);
      refuse(d.id, 'Could not confirm approval. Check the request status in Home before trying again.');
      void inbox.refresh();
      return false;
    } finally {
      setApproving(null);
    }
  };

  const runConfirm = async () => {
    if (!confirm) return;
    const { decision: target, action, body } = confirm;
    // Marked before the send: the answer's own refetch drops the decision
    // before the send resolves, and that is not an outside resolution.
    resolvedHere.current.add(target.id);
    if (refusal?.id === target.id) setRefusal(null);
    try {
      if (action.id === 'cancel_goal') {
        await decisionsClient.cancelGoal(target.project_id!, target.goal_id!);
        await inbox.refresh();
        setAnnouncement(`Goal cancelled: ${decisionTitle(target)}.`);
        toast('Goal cancelled', decisionTitle(target), undefined, { force: true });
      } else if (body) {
        const result = await inbox.answer(target.id, body);
        if (!result.ok && 'reviewing' in result) {
          // 202 on a confirmed answer: a review started; the card stays.
          resolvedHere.current.delete(target.id);
          setAnnouncement(`Independent review running: ${decisionTitle(target)}.`);
        } else if (!result.ok && 'refused' in result) {
          // 422: refused with a reason; still open, no refetch needed.
          resolvedHere.current.delete(target.id);
          refuse(target.id, result.reason ?? "The daemon refused this answer and didn't say why.");
        } else if (!result.ok) {
          // Refused: the daemon's own reason goes on the card; without one,
          // someone else did resolve it and the refresh may say so.
          resolvedHere.current.delete(target.id);
          await inbox.refresh();
          if (result.reason) refuse(target.id, result.reason);
          else toast("That answer wasn't accepted", 'It may have been answered elsewhere. The inbox has been refreshed.', undefined, { force: true });
        } else if (result.effect_error) {
          setAnnouncement(`Answer recorded. ${result.effect_error}`);
          toast('Answer recorded — but the follow-through failed', result.effect_error, undefined, { tone: 'danger', force: true });
        } else if (body.end_goal && target.kind === 'approve_review'
          && result.effect !== 'security fix declined: archived, and it will not be offered again') {
          // The answer can win while the effect is pending or no longer applies.
          const detail = result.effect || 'Your Mac hasn’t confirmed the decline yet. Check Decisions.';
          setAnnouncement(detail);
          toast('Answer recorded', detail, undefined, { force: true });
        } else {
          setAnnouncement(`${action.doneLabel}: ${decisionTitle(target)}.`);
          toast(action.doneLabel, decisionTitle(target), undefined, { force: true });
        }
      }
    } catch (error) {
      resolvedHere.current.delete(target.id);
      throw error;
    }
    setConfirm(null);
    return true;
  };

  const openReport = async (id: string) => {
    const request = ++reportRequest.current;
    setReport({ id });
    try {
      const data = await apiFetch<CouncilLatest>(`/api/council/${encodeURIComponent(id)}`);
      if (request === reportRequest.current) setReport({ id, data });
    } catch {
      if (request === reportRequest.current) setReport({ id, error: 'Could not load this Council report.' });
    }
  };
  const closeReport = () => { reportRequest.current++; setReport(null); };

  const complete = (inbox.data?.total_pending ?? 0) <= all.length;
  return {
    all, queue, d, plan, complete, announcement, held, undo, refusal, review,
    field, setField, fieldAction, fieldRef, askRef,
    confirm, setConfirm, runConfirm,
    shortcutsOpen, setShortcutsOpen,
    report, openReport, closeReport,
    evidenceGoal, setEvidenceGoal,
    choose, submitField, activate, later, approveMobile, approving,
    discardStaged: inbox.discardStaged,
  };
}

export type DecisionReviewState = ReturnType<typeof useDecisionReviewState>;

// ── ① Header ────────────────────────────────────────────────────────────

const quietBare = (colors: ReturnType<typeof useTheme>['colors']): CSSProperties => ({
  '--pa-btn-fg': colors.textMuted,
  '--pa-btn-fg-hover': colors.text,
  '--pa-btn-bg-hover': colors.fillHover,
  '--pa-btn-bg-active': colors.fillActive,
  '--pa-btn-pad': `${space.xs}px ${space.md}px`,
  fontFamily: font.body,
} as CSSProperties);

export function ReviewHeader({ state }: { state: DecisionReviewState }) {
  const { colors } = useTheme();
  const { queue, complete, report } = state;
  const position = complete ? queue.position : null;
  return (
    <div tabIndex={-1} style={{ display: 'flex', alignItems: 'center', gap: space.md, minWidth: 0, outline: 'none' }}>
      <h2 style={{ margin: 0, ...type.heading, fontFamily: font.display, color: colors.text, whiteSpace: 'nowrap' }}>Needs you</h2>
      {position && (
        <>
          <span style={{ ...type.small, ...tabularNums, color: colors.textMuted, whiteSpace: 'nowrap' }}>
            <AnimatedNumber value={position.index + 1} /> of <AnimatedNumber value={position.total} />
          </span>
          <span style={{ display: 'inline-flex', gap: space.xxs }}>
            <Tooltip content="Previous" shortcut="K">
              <Button size="legacy" colors={colors} variant="bare" aria-label="Previous decision" aria-keyshortcuts="K"
                disabled={!!report || position.index === 0} onClick={queue.prev} style={quietBare(colors)}>‹</Button>
            </Tooltip>
            <Tooltip content="Next" shortcut="J">
              <Button size="legacy" colors={colors} variant="bare" aria-label="Next decision" aria-keyshortcuts="J"
                disabled={!!report || position.index === position.total - 1} onClick={queue.next} style={quietBare(colors)}>›</Button>
            </Tooltip>
          </span>
        </>
      )}
    </div>
  );
}

// ── ⑨ Action bar ────────────────────────────────────────────────────────

export function ReviewActionBar({ state }: { state: DecisionReviewState }) {
  const { d, plan, fieldAction, field, setField, fieldRef, choose, submitField, later, shortcutsOpen, setShortcutsOpen, confirm } = state;
  const [pushTarget, setPushTarget] = useState<string | null>(null);
  const reviewGoal = d?.kind === 'approve_review' && d.project_id && d.goal_id ? [d.project_id, d.goal_id] as const : null;
  useEffect(() => {
    setPushTarget(null);
    if (!reviewGoal) return;
    let cancelled = false;
    decisionsClient.dispatchEvidence(reviewGoal[0], reviewGoal[1])
      .then(ev => { if (!cancelled) setPushTarget(ev?.push_target ?? null); })
      .catch(() => {});
    return () => { cancelled = true; };
  }, [reviewGoal?.[0], reviewGoal?.[1]]); // eslint-disable-line react-hooks/exhaustive-deps
  if (!d || !plan) return null;
  return (
    <DecisionActionBar
      plan={plan}
      fieldAction={fieldAction}
      fieldText={field?.text ?? ''}
      fieldRef={fieldRef}
      onFieldText={text => setField(f => (f ? { ...f, text } : f))}
      onCloseField={() => setField(null)}
      onSubmitField={submitField}
      onAction={action => choose(action)}
      onLater={later}
      shortcutsOpen={shortcutsOpen}
      onToggleShortcuts={() => setShortcutsOpen(o => !o)}
      fieldWarning={fieldAction?.body?.answer === 'reject' ? pushedRejectWarning(d.kind, pushTarget) : null}
      disabled={!!confirm || state.approving === d.id}
    />
  );
}

// ── Body ────────────────────────────────────────────────────────────────

/** Whether a 2-line clamp is actually cutting the text (R3: Tooltip only then). */
function useClamped(text: string) {
  const ref = useRef<HTMLHeadingElement>(null);
  const [clamped, setClamped] = useState(false);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const measure = () => {
      const next = el.scrollHeight - el.clientHeight > 1;
      setClamped(prev => (prev === next ? prev : next));
    };
    measure();
    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, [text]);
  return { ref, clamped };
}

export function DecisionReview({ inbox, agentName, state, active = true }: {
  inbox: ReturnType<typeof useDecisions>;
  agentName: string;
  state: DecisionReviewState;
  active?: boolean;
}) {
  const { colors } = useTheme();
  const { queue, d, plan, complete, report, confirm, shortcutsOpen, evidenceGoal } = state;
  const host = useRef<HTMLDivElement>(null);
  const goalDetail = useCommandCenter(s => s.goalDetail);

  const handleKey = (event: KeyboardEvent) => {
    if (!active || !complete || report || confirm || (evidenceGoal && goalDetail)) return;
    const command = commandForKey(event);
    if (!command) return;
    // Undo still works once the last decision has been answered.
    if (command.type === 'undo') { event.preventDefault(); state.undo(); return; }
    if (!d || !plan) return;
    if (shortcutsOpen && command.type !== 'shortcuts') state.setShortcutsOpen(false);
    // A key does what the control wearing its keycap does on a click; with a
    // field open, ↩ (and the field action's own number) are on its send.
    switch (command.type) {
      case 'verdict': {
        const action = plan.actions.find(a => a.key === command.key);
        if (!action) return;
        event.preventDefault();
        state.activate(action);
        return;
      }
      case 'default': {
        const action = returnTarget(plan, state.fieldAction);
        if (!action) return;
        event.preventDefault();
        state.activate(action);
        return;
      }
      case 'later': event.preventDefault(); state.later(); return;
      case 'next': event.preventDefault(); queue.next(); return;
      case 'prev': event.preventDefault(); queue.prev(); return;
      case 'ask': event.preventDefault(); state.askRef.current?.focus(); return;
      case 'shortcuts': event.preventDefault(); state.setShortcutsOpen(o => !o); return;
    }
  };
  const keyRef = useRef(handleKey);
  keyRef.current = handleKey;
  useEffect(() => {
    const listener = (event: KeyboardEvent) => {
      const element = host.current;
      if (!element) return;
      // The whole panel, not just the body: focus lands on a header control
      // when the sheet opens, and the action bar lives in the footer.
      const scope = element.closest('[role="dialog"]');
      const target = event.target;
      const inScope = target instanceof Node && !!scope?.contains(target);
      const unfocused = target === document.body || target === document.documentElement;
      if (inScope || unfocused) keyRef.current(event);
    };
    document.addEventListener('keydown', listener);
    return () => document.removeEventListener('keydown', listener);
  }, []);

  if (!active) return null;
  const position = complete ? queue.position : null;
  return (
    // tabIndex -1 + no outline: a click on plain text focuses THIS box rather
    // than the shell panel, which would otherwise draw the global keyboard
    // ring round the whole sheet the moment J/K are pressed. Not a Tab stop.
    <div ref={host} data-testid="decision-review" tabIndex={-1} style={{ color: colors.text, fontFamily: font.body, minWidth: 0, outline: 'none' }}>
      <div role="status" aria-live="polite" className="sr-only">
        {position ? `Decision ${position.index + 1} of ${position.total}. ` : ''}{state.announcement}
      </div>
      {!complete && <LoadingShape onRetry={() => { void inbox.showAll(); }} />}
      {complete && d && plan && (report
        ? <CouncilReport state={state} />
        : <DecisionBody key={d.id} d={d} agentName={agentName} state={state} />)}
      {confirm && (
        <ConfirmDialog
          title={confirm.action.confirm?.title ?? confirm.action.label}
          consequence={confirm.action.confirm?.consequence ?? confirm.action.effect}
          confirmLabel={confirm.action.confirm?.confirmLabel ?? confirm.action.label.replace(/…$/, '')}
          cancelLabel="Keep it"
          failureLabel="That didn't go through"
          onConfirm={state.runConfirm}
          onCancel={() => state.setConfirm(null)}
        />
      )}
    </div>
  );
}

/** R2: the loading state is the final layout, shimmering. */
export function LoadingShape({ onRetry }: { onRetry?: () => void }) {
  const { colors } = useTheme();
  return (
    <div data-testid="decision-loading" style={{ display: 'flex', flexDirection: 'column', gap: space.huge }}>
      <span className="sr-only" role="status">Loading all pending decisions…</span>
      <div style={{ display: 'flex', flexDirection: 'column', gap: space.md }}>
        <Skeleton width={180} height={type.label.fontSize} />
        <Skeleton width="85%" height={type.title.fontSize} />
        <SkeletonText lines={2} lastLineWidth="55%" />
      </div>
      <div style={{ display: 'flex', flexDirection: 'column', gap: space.md }}>
        <Skeleton width={110} height={type.label.fontSize} />
        <SkeletonText lines={3} lastLineWidth="70%" />
      </div>
      <div style={{ display: 'flex', flexDirection: 'column', gap: space.md }}>
        <Skeleton width={90} height={type.label.fontSize} />
        <Skeleton width="45%" />
      </div>
      {onRetry && (
        <div style={{ ...type.caption, color: colors.textDim }}>
          Still loading?{' '}
          <Button size="legacy" colors={colors} variant="bare" flashSuccess={false} onClick={onRetry} style={quietBare(colors)}>Retry</Button>
        </div>
      )}
    </div>
  );
}

function CouncilReport({ state }: { state: DecisionReviewState }) {
  const { colors } = useTheme();
  const report = state.report!;
  return (
    <section aria-label="Council report" className="pa-enter" style={{ display: 'flex', flexDirection: 'column', gap: space.xl }}>
      <div>
        <Button size="legacy" colors={colors} variant="bare" onClick={state.closeReport} style={quietBare(colors)}>← Back to decision</Button>
      </div>
      {report.error ? (
        <div role="alert" style={{ display: 'flex', gap: space.md, alignItems: 'center', ...type.small, color: colors.danger }}>
          {report.error}
          <Button size="legacy" colors={colors} variant="ghost" onClick={() => state.openReport(report.id)}>Retry</Button>
        </div>
      ) : !report.data ? (
        <SkeletonText lines={4} />
      ) : report.data.report ? (
        <>
          <h3 style={{ margin: 0, ...type.heading, fontFamily: font.display }}>{report.data.report.headline}</h3>
          <p style={{ margin: 0, ...type.body, lineHeight: readingLeading, color: colors.textMuted, whiteSpace: 'pre-wrap' }}>{report.data.report.markdown}</p>
        </>
      ) : (
        <p style={{ margin: 0, ...type.small, color: colors.textMuted }}>No report exists for this Council session.</p>
      )}
    </section>
  );
}

function DecisionBody({ d, agentName, state }: { d: Decision; agentName: string; state: DecisionReviewState }) {
  const { colors, reduceMotion } = useTheme();
  const [techOpen, setTechOpen] = useState(false);
  const openGoalDetail = useCommandCenter(s => s.openGoalDetail);
  const goalDetail = useCommandCenter(s => s.goalDetail);
  const closeGoalDetail = useCommandCenter(s => s.closeGoalDetail);
  const plan = state.plan!;
  const mobileScope = isMobileGate(d);
  const title = mobileScope ? d.headline : decisionTitle(d);
  const { ref: titleRef, clamped } = useClamped(title);
  const target = evidenceTargetFor(d);
  const suggestion = recommendedLabel(d);
  const check = checkApprovalOf(d);
  const toolArgs = toolArgumentsText(d);
  // The hub's own note on a request (e.g. a prompt-injection finding): the owner reads it before allowing.
  const securityNote = typeof d.payload?.security_message === 'string' && d.payload.security_message.trim() ? d.payload.security_message.trim() : null;
  const technical = technicalDetails(d);
  const staged = d.staged_answer ?? null;
  // A spoken "approve" is not offered for commit while the review rules
  // approving out (the bar hides Approve for the same reason).
  const commit = d.kind === 'approve_review' && d.staged_answer?.answer === 'approve' && approveHiddenByReview(state.review)
    ? null : mobileScope && staged?.answer === 'approve'
      ? { barAction: null, rowAction: null } : stagedCommit(d, plan);
  const intelItems = d.kind === 'project_intel_proposal' && Array.isArray(d.payload?.items)
    ? (d.payload!.items as unknown[]).filter((item): item is Record<string, unknown> => typeof item === 'object' && item !== null)
    : [];
  // What the decision itself knows; each replaces the digest's own figure for
  // the same thing, so the one fact row never says it twice.
  const leadFacts: LeadFacts = {};
  const spent = typeof d.payload?.spent === 'number' ? d.payload.spent : null;
  if (unblockReason(d) === 'wallclock_cap' && spent !== null) leadFacts.timeUsed = humanDuration(spent);
  if (unblockReason(d) === 'attempt_cap' && spent !== null) leadFacts.attempts = spent;

  const hasEvidence = target.kind === 'dispatch' || target.kind === 'council_report' || target.kind === 'budget'
    || !!check || !!toolArgs || !!securityNote || intelItems.length > 0;
  const titleEl = (
    <h2
      ref={titleRef}
      tabIndex={clamped ? 0 : undefined}
      style={{
        margin: 0, ...type.title, fontFamily: font.display, color: colors.text,
        ...(mobileScope ? { whiteSpace: 'pre-wrap' } :
          { display: '-webkit-box', WebkitLineClamp: 2, WebkitBoxOrient: 'vertical', overflow: 'hidden' }),
        overflowWrap: 'anywhere',
      } as CSSProperties}
    >
      {title}
    </h2>
  );
  const pre: CSSProperties = {
    margin: 0, borderRadius: concentric(radius.lg, REVIEW_PAD_X), background: colors.codeBg, color: colors.codeText,
    padding: `${space.lg}px ${space.xl}px`, fontFamily: font.mono, fontSize: textSize.caption, lineHeight: '18px',
    maxHeight: 240, overflow: 'auto', whiteSpace: 'pre-wrap', wordBreak: 'break-word', userSelect: 'text',
  };

  return (
    <article data-testid={`decision-${d.id}`} className="pa-enter" style={{ display: 'flex', flexDirection: 'column', gap: space.huge, minWidth: 0 }}>
      {/* ②–④ The question */}
      <header data-mobile-review={mobileScope ? d.id : undefined} style={{ display: 'flex', flexDirection: 'column', gap: space.md }}>
        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: space.xl, minHeight: type.label.fontSize + space.md }}>
          <SectionLabel>
            {kindLabel(d)}
            {' · '}
            <Tooltip content={absoluteTime(d.created_at)}>
              <span tabIndex={0}>{ageLabel(d.created_at)}</span>
            </Tooltip>
          </SectionLabel>
          {suggestion && (
            <Chip kind="static" tone="accent" title={`${agentName}'s recommended option`}>
              {`${agentName} suggests: ${suggestion}`}
            </Chip>
          )}
        </div>
        {clamped ? <Tooltip content={title}>{titleEl}</Tooltip> : titleEl}
        <p data-testid="decision-cause" style={{ margin: 0, ...type.body, lineHeight: readingLeading, color: colors.textMuted, maxWidth: '64ch' }}>
          {mobileScope ? <bdi data-testid="mobile-action-scope" data-mobile-scope="" style={{ display: 'block', whiteSpace: 'pre-wrap', overflowWrap: 'anywhere', color: colors.text }}>{d.detail}</bdi> : plainCause(d, agentName)}
        </p>
        {mobileScope && (hasMobileScope(d) ? (
          <div style={{ display: 'flex', alignItems: 'center', gap: space.md, flexWrap: 'wrap' }}>
            <Button type="button" variant="primary" colors={colors} flashSuccess={false}
              disabled={!!goalDetail || !!state.approving || !!state.confirm || state.shortcutsOpen}
              onClick={e => state.approveMobile(e.currentTarget)}>
              Approve request
            </Button>
            <span style={{ ...type.small, color: colors.textMuted }}>Sends immediately.</span>
          </div>
        ) : (
          <span role="status" style={{ ...type.small, color: colors.textMuted }}>
            Approval needs a complete, current preview. Reopen this request on your phone or Mac.
          </span>
        ))}
      </header>

      {/* C8: the daemon refused the last answer (409) and said why. Plain
          text from the response body (conflictReasonFrom), never markup; the
          live region above announces it. */}
      {state.refusal?.id === d.id && (
        <div
          data-testid={`refusal-${d.id}`}
          style={{
            display: 'flex', flexDirection: 'column', gap: space.xs,
            padding: `${space.md}px ${space.xl}px`, borderRadius: radius.md,
            background: colors.fillSubtle, border: `1px solid ${colors.border}`, ...type.small, color: colors.text,
            maxWidth: '64ch', overflowWrap: 'anywhere',
          }}
        >
          <strong style={{ fontWeight: 600 }}>That answer wasn&apos;t accepted</strong>
          <span>{state.refusal.reason}</span>
        </div>
      )}

      {approveStartsReview(d) && <ApprovalNote />}
      {d.kind === 'approve_review' && (
        <OwnerReviewPanel review={state.review} declinesFix={d.reject_ends_goal === true} />
      )}

      {staged && commit && (
        <div data-testid={`staged-${d.id}`} style={{ display: 'flex', alignItems: 'center', gap: space.md, flexWrap: 'wrap', ...type.small, color: colors.textMuted }}>
          <span>
            <strong style={{ color: colors.text, fontWeight: 600 }}>{stagedSummary(staged)}</strong>
            {` · ${ageLabel(staged.staged_at)}. Nothing has happened yet`}
            {commit.barAction
              ? ` — press ${commit.barAction.label} to commit it${commit.barAction.confirm ? '; it asks you to confirm first' : ''}.`
              : commit.rowAction
                ? `. Committing it: ${commit.rowAction.effect}`
                : ". It can't be committed here yet; discard it to clear it."}
            {staged.note ? ` Said with it: ${staged.note}` : ''}
          </span>
          {commit.rowAction && (
            <Button size="legacy" colors={colors} variant="ghost" flashSuccess={false} onClick={() => state.choose(commit.rowAction!)} style={{ fontFamily: font.body }}>
              {commit.rowAction.label}
            </Button>
          )}
          <Button size="legacy" colors={colors} variant="bare" onClick={async () => { await state.discardStaged(d.id); }} style={quietBare(colors)}>
            Discard
          </Button>
        </div>
      )}

      {/* ⑤ Consequences — the same record the buttons read */}
      <section aria-label="If you choose" style={{ display: 'flex', flexDirection: 'column', gap: space.md }}>
        <SectionLabel>If you choose</SectionLabel>
        <div data-testid="effect-rows" style={{ display: 'grid', gridTemplateColumns: 'minmax(max-content, 160px) minmax(0, 1fr)', columnGap: space.xl, rowGap: space.sm, ...type.small }}>
          {effectRows(plan).map(row => (
            <div key={row.label} style={{ display: 'contents' }}>
              <span style={{ fontWeight: 600, color: colors.text }}>{row.label}</span>
              <span style={{ color: colors.textMuted }}>{row.effect}</span>
            </div>
          ))}
        </div>
      </section>

      {/* ⑥ Evidence */}
      {hasEvidence && (
        <section aria-label="Evidence" style={{ display: 'flex', flexDirection: 'column', gap: space.md }}>
          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: space.md }}>
            <SectionLabel>Evidence</SectionLabel>
            {target.kind === 'dispatch' && (
              <Button size="legacy" colors={colors} variant="ghost" onClick={() => { state.setEvidenceGoal(true); openGoalDetail(target.projectId, target.goalId); }}>
                {target.label}
              </Button>
            )}
            {target.kind === 'council_report' && (
              <Button size="legacy" colors={colors} variant="ghost" onClick={() => state.openReport(target.councilSessionId)}>{target.label}</Button>
            )}
          </div>
          {state.evidenceGoal && goalDetail && (
            <Button size="legacy" colors={colors} variant="bare" onClick={() => { closeGoalDetail(); state.setEvidenceGoal(false); }}>← Back to decision</Button>
          )}
          {target.kind === 'dispatch' && (
            <EvidenceDigest compact projectId={target.projectId} goalId={target.goalId} leadFacts={leadFacts} />
          )}
          {target.kind === 'budget' && <div style={{ ...type.small, color: colors.textMuted }}>{target.detail}</div>}
          {check && (
            <div style={{ display: 'flex', flexDirection: 'column', gap: space.sm }}>
              <pre style={pre}>{check.command}</pre>
              <div style={{ ...type.caption, color: colors.textMuted }}>
                in <span style={{ fontFamily: font.mono, overflowWrap: 'anywhere' }}>{check.cwd}</span>
              </div>
              {check.reason && <div style={{ ...type.small, color: colors.textMuted }}>{check.reason}</div>}
            </div>
          )}
          {securityNote && (
            <div role="note" aria-label="Security note" data-testid="security-note" style={{ ...type.small, color: colors.warning, overflowWrap: 'anywhere', whiteSpace: 'pre-wrap' }}>{securityNote}</div>
          )}
          {toolArgs && <pre aria-label="Tool arguments" style={pre}>{toolArgs}</pre>}
          {intelItems.map((item, index) => (
            <div key={index} style={{ ...type.small, color: colors.textMuted }}>
              <span style={{ color: colors.text, fontWeight: 600 }}>{typeof item.name === 'string' ? item.name : 'Unnamed'}</span>
              {typeof item.note === 'string' ? ` — ${item.note}` : ''}
            </div>
          ))}
        </section>
      )}

      {/* ⑦ Technical details — level 2 */}
      {(technical.detail || technical.ids.length > 0 || technical.lastError) && (
        <details data-testid="technical-details" onToggle={e => setTechOpen(e.currentTarget.open)} style={{ ...type.small }}>
          <summary
            className="pa-btn"
            style={{
              listStyle: 'none', justifyContent: 'flex-start', gap: space.sm,
              '--pa-btn-fg': colors.textMuted, '--pa-btn-fg-hover': colors.text,
              '--pa-btn-bg-hover': colors.fillHover, '--pa-btn-bg-active': colors.fillActive,
              '--pa-btn-pad': `${space.xs}px ${space.sm}px`, marginLeft: -space.sm,
              fontSize: textSize.small, fontFamily: font.body,
            } as CSSProperties}
          >
            <span aria-hidden="true" style={{ display: 'inline-block', transform: techOpen ? 'rotate(90deg)' : 'none', transition: reduceMotion ? 'none' : `transform ${duration.snappy}ms ${ease.snappy}` }}>▸</span>
            Technical details
          </summary>
          <div style={{ ...pre, maxHeight: 'none', marginTop: space.md, color: colors.codeText, display: 'flex', flexDirection: 'column', gap: space.md }}>
            {technical.detail && <div>{technical.detail}</div>}
            {technical.lastError && <div>Last error: {technical.lastError}</div>}
            {technical.ids.length > 0 && (
              <div style={{ display: 'grid', gridTemplateColumns: 'max-content minmax(0, 1fr)', columnGap: space.xl, color: colors.textMuted }}>
                {technical.ids.map(id => (
                  <div key={`${id.label}:${id.value}`} style={{ display: 'contents' }}>
                    <span>{id.label}</span>
                    <span style={{ color: colors.codeText, overflowWrap: 'anywhere' }}>{id.value}</span>
                  </div>
                ))}
              </div>
            )}
          </div>
        </details>
      )}

      {/* ⑧ Ask Henry */}
      <DiscussionPane decisionId={d.id} headline={safeHeadline(d)} agentName={agentName} inputRef={state.askRef} />
    </article>
  );
}
