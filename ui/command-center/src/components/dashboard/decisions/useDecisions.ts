/**
 * Decision Inbox — data hook (Lane L4).
 *
 * Event-driven via the daemon /events stream (#302): decision_created /
 * decision_resolved trigger an immediate refresh so the board reacts within
 * a frame instead of waiting up to 15s. The 15s poll stays as a backstop for
 * missed events / reconnect gaps.
 */

import { useState, useEffect, useRef, useCallback } from 'react';
import { eventsWsUrl } from '../../../lib/api';
import { wireEventType } from '../../../lib/wireEvent';
import { decisionsClient } from './client';
import { nextOrphanDueIn, sendOrphanedHolds } from './DecisionReview.heldStore';
import { emitActivity } from '../../../lib/emitActivity';
import { useCommandCenter } from '../../../lib/store';
import { safeHeadline } from './mobileReview';
import type { AnswerBody, AnswerOptions, Decision, DecisionsResponse, HistoryItem, OwnerReviewView } from './types';
import { DecisionConflictError, reviewIsActive } from './types';
import { toast } from '../../../lib/notifications';

export type AnswerResult =
  | { ok: true; decision: Decision; effect: string | null; effect_error: string | null }
  /** 409 — resolved elsewhere or a conflict. `reason`: the daemon's own
   *  sentence, when it sent one. */
  | { ok: false; conflict: true; reason?: string | null }
  /** 202 — approving started (or found running) an independent review. The
   *  decision is still open and nothing has landed. */
  | { ok: false; reviewing: true; decision: Decision | null; review: OwnerReviewView | null }
  /** 422 — refused with the daemon's reason; the decision is still open. */
  | { ok: false; refused: true; decision: Decision | null; reason: string | null };

/** Review states already notified, so the many useDecisions() instances on
 *  screen send ONE notification per outcome (HIG: never several for the same
 *  thing). Keyed by job and state. */
const notifiedReviews = new Set<string>();

/**
 * Tell the user a review finished — but only when the window is NOT focused
 * (HIG Notifications: an app's own notifications don't appear while it is in
 * front; the card shows the result in place). Uses the existing notification
 * path (the tray, plus the OS notification when the user enabled it).
 */
function notifyReviewFinished(review: OwnerReviewView, headline: string | null) {
  const key = `${review.jobId}:${review.state}`;
  if (notifiedReviews.has(key)) return;
  notifiedReviews.add(key);
  if (typeof document !== 'undefined' && typeof document.hasFocus === 'function' && document.hasFocus()) return;
  const what = headline ?? 'A goal';
  const title = review.state === 'approved' ? 'Independent review approved'
    : review.state === 'cancelled' ? 'Independent review stopped'
      : 'Independent review did not approve';
  toast(title, review.state === 'approved' ? `${what} — landing now.` : `${what}: ${review.reason ?? 'see the decision for why.'}`, undefined, { force: true });
}

export type { AnswerOptions } from './types';

/** Every `useDecisions()` instance on screen (the hero, the card, the inbox) reads its own copy;
 *  an answer made in one tells the others at once, so none keeps showing a decision that is gone. */
const DECISIONS_CHANGED = 'pa-decisions-changed';

export function useDecisions() {
  const instanceId = useRef(Math.random().toString(36).slice(2));
  const [data, setData] = useState<DecisionsResponse | null>(null);
  const hasDataRef = useRef(false);
  const [loading, setLoading] = useState(true);
  // True when the last fetch failed AND we have nothing to show. With stale
  // data on screen the poll failure stays silent (useDashboard pattern), but
  // a cold failure must NOT render as the "No decisions needed" all-clear
  // (2026-07 wiring audit).
  const [error, setError] = useState(false);
  const showAllRef = useRef(false);
  const intervalRef = useRef<ReturnType<typeof setInterval>>();
  const requestGeneration = useRef(0);
  /** Approve-then-review: the latest review per decision id. Seeded from the
   *  list's ownerReviews (so a running review survives a reload), updated by
   *  a 202 answer and by decision_review_changed events. */
  const [reviews, setReviews] = useState<Record<string, OwnerReviewView>>({});
  const reviewsRef = useRef(reviews);
  reviewsRef.current = reviews;
  const headlines = useRef(new Map<string, string>());
  /** Decision id → when a 202 started a review HERE (a list fetched just
   *  after may not list it yet, so it must not drop it). */
  const startedHere = useRef(new Map<string, number>());
  const putReview = useCallback((review: OwnerReviewView) => {
    const prev = reviewsRef.current[review.decisionId];
    // An older job's late answer must not replace a newer job's state.
    if (prev && prev.jobId !== review.jobId && prev.createdAt && review.createdAt
      && Date.parse(review.createdAt) < Date.parse(prev.createdAt)) return;
    // A read that left before the job finished must not move it back to running.
    if (prev && prev.jobId === review.jobId && !reviewIsActive(prev) && reviewIsActive(review)) return;
    if (prev && reviewIsActive(prev) && !reviewIsActive(review) && prev.jobId === review.jobId) {
      notifyReviewFinished(review, headlines.current.get(review.decisionId) ?? null);
    }
    reviewsRef.current = { ...reviewsRef.current, [review.decisionId]: review };
    setReviews(r => ({ ...r, [review.decisionId]: review }));
  }, []);
  const dropReview = useCallback((id: string) => {
    if (!(id in reviewsRef.current)) return;
    const { [id]: _gone, ...rest } = reviewsRef.current;
    reviewsRef.current = rest;
    setReviews(rest);
  }, []);
  /** Re-read one decision's review; 404 means it has none (drop what we hold). */
  const readReview = useCallback(async (id: string): Promise<OwnerReviewView | null> => {
    const review = await decisionsClient.review(id);
    if (review) putReview(review); else dropReview(id);
    return review;
  }, [putReview, dropReview]);

  const fetchDecisions = useCallback(async () => {
    const generation = ++requestGeneration.current;
    try {
      const result = await decisionsClient.list(
        showAllRef.current ? { all: true } : undefined,
      );
      if (generation !== requestGeneration.current) return;
      if (!result || !Array.isArray(result.decisions)) throw new Error('Invalid decisions response');
      hasDataRef.current = true;
      setData(result);
      setError(false);
      for (const d of result.decisions) headlines.current.set(d.id, safeHeadline(d));
      const listed = new Set<string>();
      for (const review of result.owner_reviews ?? []) { listed.add(review.decisionId); putReview(review); }
      // An open decision the daemon lists no review for has none now, unless
      // one was started here in the last moments.
      for (const d of result.decisions) {
        if (listed.has(d.id) || !(d.id in reviewsRef.current)) continue;
        const at = startedHere.current.get(d.id);
        if (at !== undefined && Date.now() - at < 30_000) continue;
        dropReview(d.id);
      }
      // A decision that left the list keeps nothing here once its review is
      // over (a running one is still watched until it ends).
      const open = new Set(result.decisions.map(d => d.id));
      for (const [id, review] of Object.entries(reviewsRef.current)) {
        if (!open.has(id) && !reviewIsActive(review)) { dropReview(id); startedHere.current.delete(id); }
      }
      for (const id of [...startedHere.current.keys()]) {
        if (!open.has(id) && !(id in reviewsRef.current)) startedHere.current.delete(id);
      }
    } catch {
      if (generation !== requestGeneration.current) return;
      // Stale data stays (matching useDashboard); flag only the cold failure.
      if (!hasDataRef.current) setError(true);
    }
    if (generation === requestGeneration.current) setLoading(false);
  }, [putReview, dropReview]);

  useEffect(() => {
    const onChanged = (e: Event) => {
      if ((e as CustomEvent<string>).detail !== instanceId.current) void fetchDecisions();
    };
    window.addEventListener(DECISIONS_CHANGED, onChanged);
    return () => window.removeEventListener(DECISIONS_CHANGED, onChanged);
  }, [fetchDecisions]);

  useEffect(() => {
    fetchDecisions();
    const poll = () => {
      if (!document.hidden) void fetchDecisions();
    };
    const onVisibility = () => {
      if (!document.hidden) void fetchDecisions();
    };
    intervalRef.current = setInterval(poll, 15_000);
    document.addEventListener('visibilitychange', onVisibility);
    return () => {
      requestGeneration.current += 1;
      clearInterval(intervalRef.current);
      document.removeEventListener('visibilitychange', onVisibility);
    };
  }, [fetchDecisions]);

  // Event-driven refresh: react to decision_created / decision_resolved on the
  // daemon /events stream instead of waiting for the next 15s poll (#302).
  useEffect(() => {
    let ws: WebSocket | null = null;
    let retry: ReturnType<typeof setTimeout> | undefined;
    let closed = false;
    let attempt = 0;
    const mountedAt = Date.now();

    let generation = 0;

    const scheduleReconnect = () => {
      if (closed || document.hidden) return;
      if (retry) clearTimeout(retry);
      const base = Math.min(30_000, 3_000 * Math.pow(2, attempt));
      attempt = Math.min(attempt + 1, 4);
      const jitter = Math.round(base * (0.85 + Math.random() * 0.3));
      retry = setTimeout(start, jitter);
    };

    const connect = async () => {
      if (closed) return;
      // Only the newest attempt may open a socket; an older one is discarded.
      const mine = ++generation;
      // Daemon token rides the WS query (C1/C2 auth); re-check `closed` after
      // the await so a token load racing unmount never opens an orphan socket.
      let url: string;
      try {
        url = await eventsWsUrl();
      } catch (e) {
        // A superseded attempt's failure must not schedule a competing retry.
        if (mine !== generation) return;
        throw e;
      }
      if (closed || mine !== generation) return;
      let socket: WebSocket;
      try {
        socket = new WebSocket(url);
      } catch {
        scheduleReconnect();
        return;
      }
      ws = socket;
      const current = () => ws === socket;
      socket.onopen = () => {
        if (current()) attempt = 0;
      };
      socket.onmessage = (ev) => {
        if (!current()) return;
        let parsed: { type?: string; event_type?: string; timestamp?: string };
        try {
          parsed = JSON.parse(ev.data);
        } catch {
          return;
        }
        const type = wireEventType(parsed);
        const ts = Date.parse(parsed.timestamp ?? '');
        if (Number.isFinite(ts) && ts < mountedAt) return; // skip replayed buffer
        // decision_staged (D29): a spoken verdict is waiting for a tap. The
        // decision is still open — refreshing is what makes the confirm row
        // appear while the user is still looking at the screen.
        if (
          type === 'decision_created' ||
          type === 'decision_resolved' ||
          type === 'decision_staged'
        ) {
          fetchDecisions();
        }
        // Approve-then-review: a review's state changed. Re-read THAT
        // decision's review; once it is no longer running the decision itself
        // may have landed (or been sent back), so refresh the list too.
        if (type === 'decision_review_changed') {
          const payload = (parsed as { payload?: { decision_id?: unknown } }).payload;
          const id = typeof payload?.decision_id === 'string' ? payload.decision_id : null;
          if (!id) { fetchDecisions(); return; }
          void readReview(id).then(review => {
            if (!review || !reviewIsActive(review)) void fetchDecisions();
          }).catch(() => {});
        }
      };
      socket.onerror = () => socket.close();
      socket.onclose = () => {
        if (!current()) return;
        ws = null;
        scheduleReconnect();
      };
    };
    // A failed token load or URL build is a retry, not an unhandled rejection.
    const start = () => {
      if (closed || ws) return;
      void connect().catch(() => scheduleReconnect());
    };
    const onVisibility = () => {
      if (!document.hidden && !ws && !closed) {
        if (retry) { clearTimeout(retry); retry = undefined; }
        attempt = 0;
        start();
      }
    };
    document.addEventListener('visibilitychange', onVisibility);
    start();

    return () => {
      closed = true;
      document.removeEventListener('visibilitychange', onVisibility);
      if (retry) clearTimeout(retry);
      ws?.close();
      ws = null;
    };
  }, [fetchDecisions, readReview]);

  // Fallback to the event: while a review is active, re-read it every 15 s.
  const activeIds = Object.values(reviews).filter(reviewIsActive).map(r => r.decisionId).sort().join('|');
  useEffect(() => {
    if (!activeIds) return;
    const timer = setInterval(() => {
      if (document.hidden) return;
      for (const id of activeIds.split('|')) void readReview(id).catch(() => {});
    }, 15_000);
    return () => clearInterval(timer);
  }, [activeIds, readReview]);

  /** Expand past the 10-item cap ("+M more"). Sticky for subsequent polls. */
  const showAll = useCallback(async () => {
    showAllRef.current = true;
    await fetchDecisions();
  }, [fetchDecisions]);

  /**
   * Answer one decision. 409 (resolved elsewhere, or refused by a gate) is
   * reported as `{ ok: false, conflict: true, reason }` so the item can show
   * the daemon's reason in place; other errors propagate.
   */
  const answerOnce = useCallback(
    async (id: string, body: AnswerBody, opts?: AnswerOptions): Promise<AnswerResult> => {
      try {
        const outcome = await decisionsClient.answer(id, body, opts);
        // 202: approving started (or found running) an independent review.
        // NOT resolved: no decision_resolved, no refetch — the card stays.
        if (outcome.kind === 'review') {
          if (outcome.decision) headlines.current.set(id, safeHeadline(outcome.decision));
          startedHere.current.set(id, Date.now());
          if (outcome.review) putReview(outcome.review);
          else await readReview(id).catch(() => null);
          return { ok: false, reviewing: true, decision: outcome.decision, review: outcome.review };
        }
        // 422: refused with a reason; still open, nothing to refetch.
        if (outcome.kind === 'refused') {
          return { ok: false, refused: true, decision: outcome.decision, reason: outcome.reason };
        }
        // The user answered a decision — genuine engagement with the Decision
        // Inbox. Report it so the onboarding coach stops offering to teach it.
        emitActivity('decision_resolved', 'dashboard', {
          decision_id: id,
          resolution: body.answer,
          headline: safeHeadline(outcome.decision),
        });
        if (outcome.decision.kind === 'enrichment_proposal') {
          useCommandCenter.getState().bumpPeople();
        }
        startedHere.current.delete(id);
        await fetchDecisions();
        window.dispatchEvent(new CustomEvent(DECISIONS_CHANGED, { detail: instanceId.current }));
        // effect_error rides through (2026-07 wiring audit): the daemon
        // reports "answer committed but the gated effect failed" — dropping
        // it made partial failures invisible.
        return {
          ok: true,
          decision: outcome.decision,
          effect: outcome.effect,
          effect_error: outcome.effect_error,
        };
      } catch (e) {
        if (e instanceof DecisionConflictError) {
          return { ok: false, conflict: true, reason: e.reason };
        }
        throw e;
      }
    },
    [fetchDecisions, putReview, readReview],
  );

  // One POST per decision and verdict at a time: a double click (or a held
  // answer sent while its twin is in flight) shares the first request.
  const inflight = useRef(new Map<string, Promise<AnswerResult>>());
  const answer = useCallback((id: string, body: AnswerBody, opts?: AnswerOptions): Promise<AnswerResult> => {
    const key = `${id}:${body.answer}`;
    const running = inflight.current.get(key);
    if (running) return running;
    const p = answerOnce(id, body, opts).finally(() => { inflight.current.delete(key); });
    inflight.current.set(key, p);
    return p;
  }, [answerOnce]);

  // An answer held for Undo when the app quit (or its window closed) is still
  // stored: send it now that the daemon has answered a read. One still in its
  // page's own send time is checked again once that has passed.
  useEffect(() => {
    if (!data) return;
    const open = new Set(data.decisions.map(d => d.id));
    void sendOrphanedHolds({ open, complete: data.decisions.length >= data.total_pending }, answer);
    const due = nextOrphanDueIn();
    if (due === null) return;
    const timer = setTimeout(() => { void fetchDecisions(); }, due + 50);
    return () => clearTimeout(timer);
  }, [data, answer, fetchDecisions]);

  /**
   * Throw away a staged (spoken, uncommitted) verdict — D29's discard. The
   * decision stays open and answerable; only the proposal goes.
   */
  const discardStaged = useCallback(
    async (id: string): Promise<void> => {
      await decisionsClient.discardStaged(id);
      await fetchDecisions();
    },
    [fetchDecisions],
  );

  /** Resolved decisions + audit join for audit/history views. */
  const loadHistory = useCallback(async (): Promise<HistoryItem[]> => {
    const { items } = await decisionsClient.history();
    return items;
  }, []);

  /** Re-read one decision's review (GET /api/decisions/{id}/review). */
  const refreshReview = readReview;

  return {
    data,
    loading,
    error,
    refresh: fetchDecisions,
    showAll,
    answer,
    discardStaged,
    loadHistory,
    /** The latest independent review per open decision id. */
    reviews,
    refreshReview,
  };
}
