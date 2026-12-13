/**
 * The words on the agent-first top of Home, in one place and pure.
 *
 * Everything here is derived from real rows the hub already serves
 * (`/api/dashboard`, `/api/dashboard/insights`, `/api/owner`): a count, a
 * title the daemon wrote, a reason the daemon computed. Nothing is invented,
 * and a source that has not answered yet contributes nothing, so a partly
 * loaded Home says less rather than guessing.
 */
import type { DashboardData } from './useDashboard';
import type { DashboardInsights } from './cards/useDashboardInsights';

export interface BriefingInput {
  data: DashboardData;
  /** Null until `/api/dashboard/insights` has answered (or when it failed). */
  insights: DashboardInsights | null;
  agentName: string;
}

export interface BriefingFacts {
  /** Chat turns running right now. */
  running: number;
  /** Open decisions; null while unknown. */
  needYou: number | null;
  /** Sessions that ended inside the digest window (the daemon's, ~8h). */
  finished: number;
  stalled: number;
  newDecisions: number;
  newMemories: number;
}

export function briefingFacts({ data, insights }: BriefingInput): BriefingFacts {
  const digest = insights?.overnightDigest;
  return {
    running: data.agent.active_count > 0 ? data.agent.active_count : data.in_flight.length,
    needYou: insights ? insights.fleetKpis.pendingDecisionCount : null,
    finished: digest?.finished.length ?? 0,
    stalled: digest?.stalledNew.length ?? 0,
    newDecisions: digest?.newDecisions.length ?? 0,
    newMemories: digest?.newMemories ?? 0,
  };
}

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

/** "Good morning" by the local hour. */
export function greetingFor(hour: number): string {
  if (hour < 5) return 'Good evening';
  if (hour < 12) return 'Good morning';
  if (hour < 18) return 'Good afternoon';
  return 'Good evening';
}

/** First word of the owner's name, or null. */
export function firstName(displayName: string | null | undefined): string | null {
  const word = displayName?.trim().split(/\s+/)[0];
  return word ? word : null;
}

/**
 * ONE honest line about today. Null when nothing is known yet: an absent line
 * is better than "all quiet" said before the hub has answered.
 */
export function todayLine(input: BriefingInput): string | null {
  const f = briefingFacts(input);
  const parts: string[] = [];
  if (f.needYou !== null && f.needYou > 0) {
    parts.push(`${plural(f.needYou, 'decision is', 'decisions are')} waiting for you`);
  }
  if (f.running > 0) {
    parts.push(`${input.agentName} is working on ${plural(f.running, 'thing', 'things')}`);
  }
  if (parts.length === 0 && f.finished > 0) {
    parts.push(`${plural(f.finished, 'session', 'sessions')} finished while you were away`);
  }
  if (parts.length > 0) {
    const line = parts.join('. ');
    return `${line}.`;
  }
  if (f.needYou === 0) return 'Nothing needs you right now.';
  return null;
}

export interface BriefingCopy {
  headline: string;
  /** The daemon's own reason for its top pick, when it made one. */
  detail: string | null;
}

/**
 * What the briefing hero says, or null when there is nothing to brief (the
 * hero then does not render at all).
 */
export function briefingCopy(input: BriefingInput): BriefingCopy | null {
  const f = briefingFacts(input);
  const top = input.insights?.todayFocus.top ?? null;
  let headline: string | null = null;
  if (f.needYou !== null && f.needYou > 0) {
    headline = f.needYou === 1 ? 'One decision needs you' : `${f.needYou} decisions need you`;
  } else if (f.running > 0) {
    headline = `${input.agentName} is working on ${plural(f.running, 'thing', 'things')}`;
  } else if (f.finished > 0) {
    headline = `${plural(f.finished, 'session', 'sessions')} finished while you were away`;
  } else if (f.stalled > 0) {
    headline = `${plural(f.stalled, 'goal has', 'goals have')} stalled`;
  }
  if (!headline) return null;
  // The greeting line already says the counts; when the daemon picked a top
  // item, the hero leads with that instead of repeating them.
  if (top && f.needYou !== null && f.needYou > 0) {
    const reason = top.reason.charAt(0).toUpperCase() + top.reason.slice(1);
    return { headline: `Start with “${top.title}”`, detail: `${reason}.` };
  }
  return { headline, detail: null };
}

/** True when the hero would have anything real to show. */
export function hasBriefing(input: BriefingInput): boolean {
  const f = briefingFacts(input);
  return briefingCopy(input) !== null || f.newMemories > 0 || input.data.in_flight.length > 0;
}

/** Elapsed since an ISO time, short: "just now", "4m", "2h". */
export function elapsedShort(iso: string, now: number = Date.now()): string {
  const min = Math.floor((now - new Date(iso).getTime()) / 60_000);
  if (!Number.isFinite(min) || min < 1) return 'just now';
  if (min < 60) return `${min}m`;
  const hrs = Math.floor(min / 60);
  return hrs < 24 ? `${hrs}h` : `${Math.floor(hrs / 24)}d`;
}

/** The insights payload when it has the shape Home reads, else null (an
 *  older daemon, or a failed read, must never reach the words above). */
export function usableInsights(raw: DashboardInsights | null | undefined): DashboardInsights | null {
  if (!raw || !raw.fleetKpis || !raw.overnightDigest || !raw.todayFocus) return null;
  if (!Array.isArray(raw.overnightDigest.finished) || !Array.isArray(raw.overnightDigest.stalledNew)) return null;
  return raw;
}
