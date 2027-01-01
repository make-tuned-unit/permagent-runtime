/**
 * Active goal state — the source of truth for the dashboard's goal list and
 * count. This is lifecycle state (Ready or In Progress), not a running-worker
 * count; actual active turns come from `/api/dashboard` session state.
 *
 * Subscribes via the shared {@link useGoalEvents} primitive so it updates within
 * a frame of any goal transition, with a 15s poll as a reconnect-gap backstop
 * (matching useDecisions). Call this ONCE in the dashboard parent and pass the
 * result down to the cards — do not call it per card.
 *
 * The active-goal API excludes Triage, Review, Complete, parked, and archived
 * goals — enforced server-side by GoalState::ACTIVE_BINDINGS. Ready goals may
 * still be waiting for a worker.
 */

import { useCallback, useEffect, useRef, useState } from 'react';
import { getApiBaseUrl, loadDaemonToken } from './api';
import { useGoalEvents } from './useGoalEvents';

export interface ActiveGoal {
  id: string;
  title: string;
  project_id: string;
  /** ready | in_progress */
  state: string;
  assigned_to: string | null;
  created_at: string;
  updated_at: string;
  routing_note?: string | null;
  hold_note?: string | null;
  /** Coordinator ruling (dagK): the per-goal Review-skip opt-in, so Home's
   *  rows and the goal detail modal can show the identical Auto-approve /
   *  Needs review chip off one field (cards.rs's `list_active_goals`). */
  auto_approve: boolean;
  /** The session that created the goal (its coordinator). */
  created_by_session_id?: string | null;
}

interface ActiveGoalsResponse {
  count: number;
  goals: ActiveGoal[];
}

/**
 * True when two goal lists are field-for-field equal. Lets us keep the previous
 * array (and its element identities) when a refetch returns identical data, so
 * the active-goal cards don't re-render — and the animated Mobius logos don't
 * flicker — on every poll tick or goal event that didn't actually change them.
 */
function sameGoals(a: ActiveGoal[], b: ActiveGoal[]): boolean {
  if (a.length !== b.length) return false;
  return a.every((g, i) => {
    const o = b[i];
    return g.id === o.id && g.project_id === o.project_id && g.state === o.state && g.title === o.title
      && g.assigned_to === o.assigned_to && g.updated_at === o.updated_at
      && g.routing_note === o.routing_note && g.hold_note === o.hold_note
      && g.auto_approve === o.auto_approve;
  });
}

export function useLiveGoals() {
  const [goals, setGoals] = useState<ActiveGoal[]>([]);
  const [loaded, setLoaded] = useState(false);

  const [stale, setStale] = useState(false);
  const sequence = useRef(0);
  const fetchGoals = useCallback(async () => {
    const request = ++sequence.current;
    try {
      const token = await loadDaemonToken();
      const res = await fetch(`${getApiBaseUrl()}/api/goals/active`, {
        headers: token ? { Authorization: `Bearer ${token}` } : undefined,
      });
      if (!res.ok) throw new Error('Goals unavailable');
      const data: ActiveGoalsResponse = await res.json();
      if (request !== sequence.current) return;
      if (!Array.isArray(data.goals)) throw new Error('Missing goals');
      const next = data.goals;
      setStale(false);
      setGoals(prev => (sameGoals(prev, next) ? prev : next));
    } catch {
      if (request === sequence.current) setStale(true);
    } finally {
      if (request === sequence.current) setLoaded(true);
    }
  }, []);

  useEffect(() => {
    fetchGoals();
    const id = setInterval(fetchGoals, 15_000);
    return () => clearInterval(id);
  }, [fetchGoals]);

  useGoalEvents(fetchGoals);

  return { goals, activeCount: goals.length, loaded, stale, refresh: fetchGoals };
}
