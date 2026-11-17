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
import type { AnswerBody, Decision, DecisionsResponse, HistoryItem } from './types';
import { DecisionConflictError } from './types';

export type AnswerResult =
  | { ok: true; decision: Decision; effect: string | null; effect_error: string | null }
  /** `reason`: the daemon's own sentence for the 409, when it sent one. */
  | { ok: false; conflict: true; reason?: string | null };

export interface AnswerOptions {
  /** Send as a request that survives the page closing (the hold's exit flush). */
  keepalive?: boolean;
}

export function useDecisions() {
  const [data, setData] = useState<DecisionsResponse | null>(null);
  const [loading, setLoading] = useState(true);
  // True when the last fetch failed AND we have nothing to show. With stale
  // data on screen the poll failure stays silent (useDashboard pattern), but
  // a cold failure must NOT render as the "No decisions needed" all-clear
  // (2026-07 wiring audit).
  const [error, setError] = useState(false);
  const showAllRef = useRef(false);
  const intervalRef = useRef<ReturnType<typeof setInterval>>();
  const requestGeneration = useRef(0);

  const fetchDecisions = useCallback(async () => {
    const generation = ++requestGeneration.current;
    try {
      const result = await decisionsClient.list(
        showAllRef.current ? { all: true } : undefined,
      );
      if (generation !== requestGeneration.current) return;
      if (!result || !Array.isArray(result.decisions)) throw new Error('Invalid decisions response');
      setData(result);
      setError(false);
    } catch {
      if (generation !== requestGeneration.current) return;
      // Stale data stays (matching useDashboard); flag only the cold failure.
      setData(prev => {
        if (prev === null) setError(true);
        return prev;
      });
    }
    if (generation === requestGeneration.current) setLoading(false);
  }, []);

  useEffect(() => {
    fetchDecisions();
    intervalRef.current = setInterval(fetchDecisions, 15_000);
    return () => clearInterval(intervalRef.current);
  }, [fetchDecisions]);

  // Event-driven refresh: react to decision_created / decision_resolved on the
  // daemon /events stream instead of waiting for the next 15s poll (#302).
  useEffect(() => {
    let ws: WebSocket | null = null;
    let retry: ReturnType<typeof setTimeout> | undefined;
    let closed = false;
    const mountedAt = Date.now();

    const connect = async () => {
      if (closed) return;
      // Daemon token rides the WS query (C1/C2 auth); re-check `closed` after
      // the await so a token load racing unmount never opens an orphan socket.
      const url = await eventsWsUrl();
      if (closed) return;
      try {
        ws = new WebSocket(url);
      } catch {
        return;
      }
      ws.onmessage = (ev) => {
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
      };
      ws.onerror = () => ws?.close();
      ws.onclose = () => {
        if (!closed) retry = setTimeout(connect, 3000);
      };
    };
    connect();

    return () => {
      closed = true;
      if (retry) clearTimeout(retry);
      ws?.close();
      ws = null;
    };
  }, [fetchDecisions]);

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
  const answer = useCallback(
    async (id: string, body: AnswerBody, opts?: AnswerOptions): Promise<AnswerResult> => {
      try {
        const outcome = await decisionsClient.answer(id, body, opts);
        // The user answered a decision — genuine engagement with the Decision
        // Inbox. Report it so the onboarding coach stops offering to teach it.
        emitActivity('decision_resolved', 'dashboard', {
          decision_id: id,
          resolution: body.answer,
          headline: outcome.decision.headline,
        });
        if (outcome.decision.kind === 'enrichment_proposal') {
          useCommandCenter.getState().bumpPeople();
        }
        await fetchDecisions();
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
    [fetchDecisions],
  );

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

  return {
    data,
    loading,
    error,
    refresh: fetchDecisions,
    showAll,
    answer,
    discardStaged,
    loadHistory,
  };
}
