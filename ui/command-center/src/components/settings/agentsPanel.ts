/**
 * Honesty helpers for Settings → Agents.
 * Every tri-state API tag maps to distinct copy here so the panel cannot
 * accidentally render unavailable as idle or not_declared as "needs no secrets".
 */

import type {
  AgentHealthFields,
  Availability,
  DispatchPersona,
  LiveState,
  RequiredSecret,
  RequiredSecrets,
  SecretPresence,
} from '../../lib/agentsApi';

export type LabelTone = 'ok' | 'unknown' | 'error';

export interface StatusLabel {
  text: string;
  tone: LabelTone;
}

/**
 * The one boolean config key that switches an agent on, as the daemon serialises
 * it on a worker row and on a dispatch persona.
 */
export type AgentGate = { config_key: string; enabled: boolean };

/**
 * The daemon may be OLDER than this app, so the switch is validated rather than
 * typed. A missing or malformed gate must read as "no switch known" and render
 * nothing — never as a switch that is off, which would invite the user to flip a
 * control writing a key that nothing on that daemon reads.
 *
 * It takes the whole row rather than a typed `gate`, so the one cast lives at a
 * single validated boundary. `lib/agentsApi.ts` declares the field too — that is
 * what catches a daemon-side RENAME at build time — but a type is a claim about
 * a daemon we have not spoken to yet, so it cannot be the check.
 */
export function readAgentGate(row: unknown): AgentGate | null {
  if (typeof row !== 'object' || row === null) return null;
  const gate = (row as { gate?: unknown }).gate;
  if (typeof gate !== 'object' || gate === null) return null;
  const { config_key, enabled } = gate as { config_key?: unknown; enabled?: unknown };
  if (typeof config_key !== 'string' || config_key.length === 0) return null;
  if (typeof enabled !== 'boolean') return null;
  return { config_key, enabled };
}

/**
 * Names the key, because the whole point of the switch living here is that it
 * is the ONLY one. There used to be two more surfaces writing these keys — the
 * Settings → Features board and the Models pane's Guard block — and both are
 * gone; this hint used to point at Features, which no longer exists.
 */
export function gateRowHint(gate: AgentGate): string {
  return `Writes ${gate.config_key} — the one key that switches this on, and this is the only place it is written. Takes effect at the daemon's next tick, no restart.`;
}

/**
 * "No secrets set" would be an answer to a question nobody asked. The honest
 * answer to "what am I supposed to put here?" is that nothing in the runtime
 * reads a per-agent secret at all, so the field had no consumer to serve.
 */
export const NO_AGENT_SECRETS_NOTE =
  'This agent declares no secrets, and nothing in the runtime reads a per-agent secret. The Guard, for instance, scans on the model and provider key already stored under API keys. There is nothing to enter here.';

/** Stored values stay listed and removable — presence only, never the value. */
export const STORED_SECRETS_NOTE =
  'These values are stored, but nothing in the runtime reads a per-agent secret today. Presence is shown, values never are; Remove deletes.';

/** Empty activity must never read as "this agent did nothing". */
export const EMPTY_ACTIVITY_NOTE =
  'No activity is attributed to this agent. Rows written before attribution landed carry a different actor, so this is not proof the agent did nothing.';

export const EMPTY_GOALS_NOTE =
  'No goals are attributed to this agent. Absence here is not proof the agent did nothing.';

export const EMPTY_SPEND_NOTE =
  'No spend is attributed to this agent via its goals. Absence here is not proof the agent spent nothing.';

export const EMPTY_JOBS_NOTE =
  'No scheduled jobs are attributed to this agent. Absence here is not proof the agent has never run on a schedule.';

export const NOT_DECLARED_SECRETS =
  'this capability declares no secret metadata';

export const NO_DEFAULT_DECLARED = 'no default declared';

/**
 * Why grants are not enforced depends on the engine, and the difference is not
 * cosmetic: a CLI engine hands work to a separate process the runtime cannot
 * restrict, while a `pending` persona is registered with no runnable engine at
 * all. Telling a pending persona it "runs an external CLI process" would be a
 * false statement on a page whose whole point is not making them.
 */
export function grantsNotEnforcedNote(engine: string): string {
  switch (engine) {
    case 'external_cli':
    case 'supervised_cli':
      return 'This engine hands work to a separate CLI process that the runtime cannot restrict, so grants here are recorded and not enforced.';
    case 'pending':
      return 'This persona is registered but has no runnable engine yet, so grants here are recorded and nothing enforces them.';
    default:
      return `Grants are not enforced for the ${engineLabel(engine)} engine — they are recorded only.`;
  }
}

export function liveStateLabel(s: LiveState): StatusLabel {
  switch (s.status) {
    case 'ok':
      return { text: s.value, tone: 'ok' };
    case 'not_queryable':
      // Property of the worker, not a failure.
      return { text: 'no live state to query', tone: 'unknown' };
    case 'unavailable':
      return {
        text: `state could not be read — ${s.reason}`,
        tone: 'error',
      };
  }
}

/** A worker's live status narrows the raw daemon value without inferring work
 *  from a count, an enabled flag, or an unrecognized string. Raw values are
 *  with the raw string (a config key, a reason, whatever the daemon actually
 *  said) available only as the caller's tooltip content, never in the chip
 *  itself (ruling 2026-09-25's 1440px review: "off (strix_enabled=false)" and "no live
 *  state to query" were leaking straight onto the row). */
export interface LiveStatusChip {
  label: string;
  tone: LabelTone;
  /** The raw daemon text — a tooltip's content, never rendered directly. */
  detail: string;
}

export function liveStatusChip(s: LiveState, gate: AgentGate | null = null): LiveStatusChip {
  const detail = liveStateLabel(s).text;
  if (s.status === 'unavailable') return { label: 'Unknown', tone: 'error', detail };
  if (s.status === 'not_queryable') return { label: 'No live signal', tone: 'unknown', detail };
  const raw = s.value.trim();
  if (/^running\b/i.test(raw)) return { label: 'Running', tone: 'ok', detail };
  if (gate?.enabled === false || /^off\b/i.test(raw)) return { label: 'Off', tone: 'unknown', detail };
  if (/^idle$/i.test(raw)) return { label: 'Idle', tone: 'unknown', detail };
  if (/^on\b/i.test(raw)) return { label: 'Enabled', tone: 'unknown', detail };
  const jobs = raw.match(/^(\d+)\s*(?:jobs?|job\(s\) scheduled)$/i);
  if (jobs) {
    const n = Number(jobs[1]);
    return { label: `${n} job${n === 1 ? '' : 's'} configured`, tone: 'unknown', detail };
  }
  return { label: 'Status reported', tone: 'unknown', detail };
}

export function availabilityLabel(a: Availability): StatusLabel {
  switch (a.status) {
    case 'available':
      return { text: 'available', tone: 'ok' };
    case 'unavailable':
      return { text: `unavailable — ${a.reason}`, tone: 'error' };
    case 'probe_failed':
      // Distinct from unavailable: we could not check, not that it is down.
      return { text: `could not check — ${a.reason}`, tone: 'error' };
  }
}

/** Availability probes cover configured prerequisites, not completed tasks.
 * The internal subagent's default "always" check does not probe its model. */
export function dispatchAvailabilityLabel(persona: Pick<DispatchPersona, 'engine' | 'availability'>): StatusLabel {
  if (persona.engine === 'pending') {
    const prerequisite = persona.availability.status === 'available' ? '' : `; ${availabilityLabel(persona.availability).text}`;
    return { text: `Not dispatchable — no runnable engine${prerequisite}`, tone: persona.availability.status === 'available' ? 'unknown' : 'error' };
  }
  if (persona.engine === 'internal_subagent' && persona.availability.status === 'available') {
    return { text: 'Registered; model and task unverified', tone: 'unknown' };
  }
  if (persona.availability.status === 'available') {
    return { text: 'Availability check passed; task unverified', tone: 'unknown' };
  }
  return availabilityLabel(persona.availability);
}

export function presenceLabel(p: SecretPresence): StatusLabel {
  if (p === 'present') return { text: 'present', tone: 'ok' };
  if (p === 'absent') return { text: 'absent', tone: 'unknown' };
  return { text: `unreadable — ${p.unreadable}`, tone: 'error' };
}

export function grantsSummary(
  persona: Pick<DispatchPersona, 'grants' | 'grants_enforced'>,
): string {
  const { grants, grants_enforced } = persona;
  let text: string;
  if (grants.mode === 'inherit_global') {
    text = 'Inherits globally enabled capabilities';
  } else if (grants.extensions.length === 0) {
    text = 'Grants nothing';
  } else {
    text = `Narrowed to ${grants.extensions.join(', ')}`;
    if (grants.truncated) text += ' (list truncated)';
  }
  if (!grants_enforced) {
    text +=
      ' — grants are recorded but not enforced for this engine';
  }
  return text;
}

export function truncatedNote(count: number): string {
  return `showing the first ${count} — there are more`;
}

export function requiredSecretsLabel(rs: RequiredSecrets): string {
  if (rs.status === 'not_declared') return NOT_DECLARED_SECRETS;
  if (rs.items.length === 0) {
    return rs.truncated
      ? truncatedNote(0)
      : 'declares no secrets';
  }
  const parts = rs.items.map(s => `${s.name}: ${s.present ? 'present' : 'absent'}`);
  let text = parts.join(', ');
  if (rs.truncated) text += ` (${truncatedNote(rs.items.length)})`;
  return text;
}

/** "degraded" / "unavailable" as the consequence of the secret being absent. */
export function secretImpactLabel(impact: string): string {
  switch (impact) {
    case 'degraded':
      return 'degraded without it';
    case 'unavailable':
      return 'unavailable without it';
    default:
      return `${impact} without it`;
  }
}

/**
 * One hint line per declared secret that ships an impact or unlocks sentence.
 * Configured-transport secrets carry neither and produce no line — the
 * absence of a hint is not a claim that the secret does nothing.
 */
export function requiredSecretHint(secret: RequiredSecret): string | null {
  const parts: string[] = [];
  if (secret.unlocks) parts.push(secret.unlocks);
  if (secret.impact) parts.push(secretImpactLabel(secret.impact));
  if (parts.length === 0) return null;
  return `${secret.name}: ${parts.join(' — ')}`;
}

export function requiredSecretHints(rs: RequiredSecrets): string[] {
  if (rs.status === 'not_declared') return [];
  return rs.items
    .map(requiredSecretHint)
    .filter((h): h is string => h !== null);
}

export function defaultEnabledLabel(value: boolean | null): string {
  if (value === null) return NO_DEFAULT_DECLARED;
  return value ? 'default on' : 'default off';
}

/**
 * First sentence of a longer description, trimmed and capped — the client-side
 * twin of the daemon's own fallback (`agents_surface.rs::first_sentence`). Used
 * only when a worker row arrives with no `summary` at all (an older daemon):
 * the daemon curates a real summary for every worker it knows about, so this
 * exists purely so a client talking to an old daemon degrades to "the first
 * sentence" rather than to the whole paragraph.
 */
export function firstSentence(text: string): string {
  const idx = text.indexOf('. ');
  const cut = idx === -1 ? text : text.slice(0, idx + 1);
  if (cut.length > 160) return `${cut.slice(0, 157)}...`;
  return cut.endsWith('.') ? cut : `${cut}.`;
}

/** The one-sentence line a worker row shows by default (R3 — plain language,
 *  not the agent-facing engineering paragraph). Prefers the daemon's curated
 *  `summary`; falls back to `firstSentence(what_it_does)` only for a daemon
 *  that predates the field. */
export function workerSummary(w: { summary?: string; what_it_does: string }): string {
  return w.summary && w.summary.trim().length > 0 ? w.summary : firstSentence(w.what_it_does);
}

export function engineLabel(engine: string): string {
  switch (engine) {
    case 'internal_subagent':
      return 'internal subagent';
    case 'external_cli':
      return 'external CLI';
    case 'supervised_cli':
      return 'supervised CLI';
    case 'pending':
      return 'pending';
    default:
      return engine;
  }
}

// ── Agent health: "is this agent actually working?" ─────────────────────────

const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];

/** "just now", "3 hours ago", "2 days ago". Plain words, unlike the compact
 *  `timeAgo` used elsewhere: this sentence is the whole point of the row.
 *  `now` is injected so the sentence is testable. Empty for an unparseable time. */
export function agoLabel(iso: string | null | undefined, now: number): string {
  if (!iso) return '';
  const t = Date.parse(iso);
  if (Number.isNaN(t)) return '';
  const secs = Math.max(0, Math.floor((now - t) / 1000));
  if (secs < 90) return 'just now';
  const mins = Math.floor(secs / 60);
  if (mins < 60) return mins === 1 ? '1 minute ago' : `${mins} minutes ago`;
  const hrs = Math.floor(mins / 60);
  if (hrs < 24) return hrs === 1 ? '1 hour ago' : `${hrs} hours ago`;
  const days = Math.floor(hrs / 24);
  return days === 1 ? '1 day ago' : `${days} days ago`;
}

function shortDate(iso: string | null | undefined): string {
  if (!iso) return '';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return '';
  // The owner's own calendar day, not UTC: "since Nov 12" must be THEIR Nov 12.
  return `${MONTHS[d.getMonth()]} ${d.getDate()}`;
}

export interface HealthLine extends StatusLabel {
  state: NonNullable<AgentHealthFields['health_state']>;
}

/**
 * The one plain sentence a row shows about whether the agent works.
 *
 *   healthy   -> "Last worked 2 days ago"   ("Last offered a hint 2 days ago" for the coach)
 *   late      -> "Late — last worked 9 days ago"
 *   failing   -> "Stopped 6 days ago — refused: over budget"   (never worked: "Not working since 6 days ago — …")
 *   disabled  -> "Off"                      ("Off — not connected" / "not set up" / "sovereign mode")
 *   paused    -> "Paused since Nov 12 after 3 failures"
 *   never_run -> "No result yet"
 *
 * `null` when the daemon sent no health at all (an older daemon): silence, not
 * an invented state. `tone` keeps the panel's three-tone vocabulary for callers
 * that want it; the ROW colours the line with [`healthInkKey`] instead, because
 * the shared `ok` tone is cyan and fails contrast as small text on glass.
 */
export function healthStatusLine(h: AgentHealthFields, now: number): HealthLine | null {
  const state = h.health_state;
  if (!state) return null;
  switch (state) {
    case 'healthy': {
      const when = agoLabel(h.last_success_at, now);
      // An agent whose "success" is something it OFFERED must not claim it worked.
      const verb = h.last_artifact === 'feature hint offered' ? 'Last offered a hint' : 'Last worked';
      return { state, tone: 'ok', text: when ? `${verb} ${when}` : 'Checked — no result yet' };
    }
    case 'late': {
      const when = agoLabel(h.last_success_at, now);
      return {
        state,
        tone: 'error',
        text: when ? `Late — last worked ${when}` : 'Late — has not worked on its schedule',
      };
    }
    case 'failing': {
      const since = agoLabel(h.failing_since ?? h.last_attempt_at, now);
      const why = h.last_error_label?.trim();
      // "Stopped" claims it worked before. Only say it when it did.
      const verb = h.last_success_at ? 'Stopped' : 'Not working since';
      const head = since ? `${verb} ${since}` : 'Not working';
      return { state, tone: 'error', text: why ? `${head} — ${why}` : head };
    }
    case 'disabled': {
      const why = h.off_reason?.trim();
      return { state, tone: 'unknown', text: why ? `Off — ${why}` : 'Off' };
    }
    case 'paused': {
      const on = shortDate(h.paused_at);
      const n = h.consecutive_failures ?? 0;
      const after = n > 0 ? ` after ${n} failure${n === 1 ? '' : 's'}` : '';
      return { state, tone: 'error', text: `Paused${on ? ` since ${on}` : ''}${after}` };
    }
    case 'never_run':
      return { state, tone: 'unknown', text: 'No result yet' };
  }
}

/** The colour token a health line is set in. Only a problem is coloured; healthy,
 *  off and no-result are told apart by their words, in the neutral on-glass ink.
 *  Both tokens are asserted at AA on every glass tier in every theme
 *  (`semanticContrast.test.ts`). The shared `toneColor` is deliberately not used:
 *  its `ok` is cyan (about 2:1 on silver glass). */
export type HealthInkKey = 'textMutedOnGlass' | 'dangerOnGlass';
export function healthInkKey(state: NonNullable<AgentHealthFields['health_state']>): HealthInkKey {
  return state === 'failing' || state === 'late' || state === 'paused' ? 'dangerOnGlass' : 'textMutedOnGlass';
}

/** A row that needs the owner's eye (drives the row's `problem` tone). */
export function healthNeedsAttention(h: AgentHealthFields): boolean {
  return h.health_state === 'failing' || h.health_state === 'late' || h.health_state === 'paused';
}
