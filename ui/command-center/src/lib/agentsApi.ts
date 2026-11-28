import { readWithDeadline } from './readWithDeadline';
/**
 * Settings → Agents API client.
 * Wire shapes mirror crates/goose-server/src/routes/agents_surface.rs — do not
 * invent fields or collapse tagged unions (unavailable must stay distinct from idle).
 */

import { apiFetch } from './api';

export type LiveState =
  | { status: 'ok'; value: string }
  | { status: 'not_queryable' }
  | { status: 'unavailable'; reason: string };

/**
 * The one boolean config key that switches an agent on. PRESENT AND NULL, never
 * omitted, for every worker row and every dispatch persona: a client must be
 * able to tell "this agent has no switch" from "the switch is off", and an
 * omitted field reads as `undefined`, which renders as a toggle claiming off.
 *
 * Declared here because this file is the wire mirror — but a daemon OLDER than
 * this app serialises no gate at all, so the panel still reads it through the
 * validating `readAgentGate` rather than trusting the type.
 */
export interface AgentGateWire {
  config_key: string;
  enabled: boolean;
}

/** The derived health of one agent. `never_run` is distinct from `healthy`:
 *  an agent that has produced nothing must not read as working. */
export type AgentHealthState = 'healthy' | 'late' | 'failing' | 'disabled' | 'paused' | 'never_run';

/**
 * Health fields the daemon flattens onto every roster row and pipeline (see
 * `agent_health.rs`). All optional: a daemon OLDER than this app sends none of
 * them, and the row must then show no health line at all rather than a
 * made-up "never run".
 */
export interface AgentHealthFields {
  health_state?: AgentHealthState;
  last_success_at?: string | null;
  last_attempt_at?: string | null;
  /** Closed vocabulary on the daemon (`refused`, `over_budget`, ...), never raw error text. */
  last_error_class?: string | null;
  /** Plain words for `last_error_class`, e.g. "refused: over budget". */
  last_error_label?: string | null;
  consecutive_failures?: number;
  /** When the current failure streak began. */
  failing_since?: string | null;
  paused_at?: string | null;
  paused_reason?: string | null;
  /** "weekly", "daily", ... or null for an event-driven agent. */
  expected_cadence?: string | null;
  expected_cadence_secs?: number | null;
  /** What the last success produced ("hints", "feature hint offered"). */
  last_artifact?: string | null;
  /** Why a disabled agent is off when it is not a plain switch ("not connected"). */
  off_reason?: string | null;
}

/** A pipeline that fails like an agent but is not a roster worker. */
export interface PipelineHealth extends AgentHealthFields {
  id: string;
  display_name: string;
}

export interface BackgroundWorker extends AgentHealthFields {
  id: string;
  display_name: string;
  /** One plain sentence, what this does for the user — the roster row's
   *  default line. Added alongside `what_it_does`/`why_it_matters` (dagK
   *  settings pass, ST1 round 2): those two are written for the agent's own
   *  system prompt and are full engineering paragraphs, never meant to be the
   *  only sentence a human reads before deciding whether a row is theirs.
   *  `undefined` on a daemon that predates this field — callers should fall
   *  back to `firstSentence(what_it_does)` (see `agentsPanel.ts`). */
  summary?: string;
  what_it_does: string;
  why_it_matters: string;
  state_source: 'queryable' | 'static';
  live_state: LiveState;
  dispatchable: boolean;
  gate: AgentGateWire | null;
}

export type Availability =
  | { status: 'available' }
  | { status: 'unavailable'; reason: string }
  | { status: 'probe_failed'; reason: string };

export type Grants =
  | { mode: 'inherit_global' }
  | { mode: 'explicit'; extensions: string[]; truncated: boolean };

/** Externally tagged: string for unit variants, object for Unreadable(reason). */
export type SecretPresence =
  | 'present'
  | 'absent'
  | { unreadable: string };

export interface SecretItem {
  name: string;
  presence: SecretPresence;
}

export type Secrets =
  | { status: 'ok'; items: SecretItem[]; truncated: boolean }
  | { status: 'unavailable'; reason: string };

export interface DispatchPersona {
  key: string;
  display_name: string;
  role: string;
  cost_tier: string;
  engine: 'internal_subagent' | 'external_cli' | 'supervised_cli' | 'pending' | string;
  workflow_role: string | null;
  availability: Availability;
  grants: Grants;
  grants_enforced: boolean;
  secrets: Secrets;
  gate: AgentGateWire | null;
}

/** One declared secret. `impact`/`unlocks` are serialised only for platform
 *  extensions (registry declarations); configured-transport entries omit
 *  both, mirroring `#[serde(skip_serializing_if = "Option::is_none")]`. */
export interface RequiredSecret {
  name: string;
  present: boolean;
  /** "degraded" = still works with gaps; "unavailable" = cannot do its job. */
  impact?: 'degraded' | 'unavailable' | string;
  /** Human sentence for what the secret unlocks. */
  unlocks?: string;
}

export type RequiredSecrets =
  | { status: 'declared'; items: RequiredSecret[]; truncated: boolean }
  | { status: 'not_declared' };

export interface Capability {
  key: string;
  display_name: string;
  description: string;
  enabled: boolean;
  /** null = source declares no default, not "off". */
  default_enabled: boolean | null;
  source: 'platform' | 'configured';
  required_secrets: RequiredSecrets;
}

export type RosterRecentActivity =
  | { status: 'ok'; by_worker: Record<string, { ts: string; title: string }> }
  | { status: 'unavailable' };

export interface RosterResponse {
  /** Absent from older daemons. A successful empty map means no worker activity is attributed. */
  recent_activity?: RosterRecentActivity;
  workers: BackgroundWorker[];
  dispatch_roster: DispatchPersona[];
  capabilities: Capability[];
  /** Absent from a daemon older than agent health. */
  pipelines?: PipelineHealth[];
}

export type AgentDetail =
  | ({ kind: 'worker' } & BackgroundWorker)
  | ({ kind: 'dispatch_persona' } & DispatchPersona);

export type ListSection<T> =
  | { status: 'ok'; items: T[]; truncated: boolean }
  | { status: 'unavailable'; reason: string };

export interface JournalItem {
  id: string;
  ts: string;
  kind: string;
  actor: string;
  title: string;
  detail: string | null;
  ref_kind: string | null;
  ref_id: string | null;
  goal_project_id: string | null;
}

/** Activity flattens ListSection beside attribution. */
export type ActivitySection =
  | { attribution: string; status: 'ok'; items: JournalItem[]; truncated: boolean }
  | { attribution: string; status: 'unavailable'; reason: string };

export interface ReviewDecision {
  answer: string | null;
  acted_by: string | null;
}

export interface GoalItem {
  id: string;
  title: string;
  project_id: string;
  state: string;
  updated_at: string;
  review_decisions: ListSection<ReviewDecision>;
}

export interface SpendItem {
  cost_usd: number;
  call_count: number;
  estimated_call_count: number;
  attribution: 'via_goal_id' | string;
  note: string | null;
}

export interface ScheduledJobItem {
  id: string;
  cron: string;
  at: string | null;
  every: number | null;
  paused: boolean;
  run_count: number;
  last_run: string | null;
  last_status: string | null;
  last_error: string | null;
  consecutive_failures: number;
}

export interface WorkReview {
  activity: ActivitySection;
  goals: ListSection<GoalItem>;
  spend: ListSection<SpendItem>;
  scheduled_jobs: ListSection<ScheduledJobItem>;
}

export interface SecretWriteResponse {
  name: string;
  presence: 'present' | 'absent';
}

export function fetchRoster(): Promise<RosterResponse> {
  return readWithDeadline(signal => apiFetch<RosterResponse>('/api/agents/roster', { signal }));
}

export function fetchAgentDetail(id: string, kind?: AgentDetail['kind']): Promise<AgentDetail> {
  const query = kind ? `?kind=${kind}` : '';
  return readWithDeadline(signal => apiFetch<AgentDetail>(`/api/agents/${encodeURIComponent(id)}${query}`, { signal }));
}

export function fetchAgentWork(id: string, limit?: number): Promise<WorkReview> {
  const q = limit !== undefined ? `?limit=${encodeURIComponent(String(limit))}` : '';
  return apiFetch<WorkReview>(`/api/agents/${encodeURIComponent(id)}/work${q}`);
}

/** null = inherit global; [] = grant nothing; [k,…] = narrowed. */
export function saveGrants(id: string, extensions: string[] | null): Promise<DispatchPersona> {
  return apiFetch<DispatchPersona>(`/api/agents/${encodeURIComponent(id)}/grants`, {
    method: 'POST',
    body: JSON.stringify({ extensions }),
  });
}

/** value null deletes. Never log or echo the value after write. */
export function saveSecret(
  id: string,
  name: string,
  value: string | null,
): Promise<SecretWriteResponse> {
  return apiFetch<SecretWriteResponse>(`/api/agents/${encodeURIComponent(id)}/secrets`, {
    method: 'POST',
    body: JSON.stringify({ name, value }),
  });
}
