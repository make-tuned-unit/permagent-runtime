/**
 * surfaceActivity: a PURE reducer from confirmed app data to the moments that
 * deserve a signal (live containers, 2026-11-24).
 *
 * It decides WHAT HAPPENED, never how it looks. The rules, all pinned in
 * `surfaceActivity.test.ts`:
 *
 *  - The first confirmed snapshot of a source is a silent BASELINE. Opening
 *    the app, remounting a view, or reconnecting never plays a "new" effect.
 *  - An entity is new only if its `source:id@revision` key has not been seen;
 *    an identical poll yields nothing. The seen-set is bounded (FIFO).
 *  - Missing data is not news: a `null` list that has not failed changes
 *    nothing; a failed refresh makes what we last confirmed STALE, once, and
 *    claims nothing more.
 *  - Recovery reconciles quietly: what is still there is `recovered`, what is
 *    gone is `stop`, and what is new is adopted WITHOUT a start (we were not
 *    watching, so we cannot say when it began).
 *  - Absent is not done: an entity that leaves a list yields `stop` with
 *    `confirmed: false`. Only a caller that has seen a terminal STATE may
 *    pass `confirmed` ids (see `terminalIds`).
 *  - `advance` only fires for a finite progress value that really increased.
 *    Callers must pass `progress` only when the source's number is real.
 */

export type ActivitySource = 'sessions' | 'decisions' | 'goals' | 'meetings' | 'tools';

export interface ActivityEntity {
  id: string;
  /**
   * Anything that changes when the entity genuinely changes (a state, an
   * updated_at). The same id with a new revision is a CHANGE, not a start.
   */
  revision: string;
  /** A REAL progress value 0..1, or absent. Never a time-derived estimate. */
  progress?: number | null;
}

export interface ActivitySnapshot {
  source: ActivitySource;
  /** The confirmed list, or null when nothing has loaded (or the read failed cold). */
  entities: readonly ActivityEntity[] | null;
  /** False when the latest refresh FAILED: `entities` is then only the last known list. */
  ok: boolean;
  /** Ids this snapshot has seen reach a confirmed terminal state (success may play for these). */
  terminalIds?: readonly string[];
}

export type ActivityTransition =
  | { type: 'start'; source: ActivitySource; id: string; revision: string }
  | { type: 'change'; source: ActivitySource; id: string; revision: string }
  | { type: 'advance'; source: ActivitySource; id: string; from: number; to: number }
  | { type: 'stale'; source: ActivitySource; id: string }
  | { type: 'recovered'; source: ActivitySource; id: string }
  | { type: 'stop'; source: ActivitySource; id: string; confirmed: boolean };

interface KnownEntity { revision: string; progress: number | null }
interface SourceState { seeded: boolean; stale: boolean; entities: Readonly<Record<string, KnownEntity>> }

export interface ActivityState {
  readonly sources: Readonly<Partial<Record<ActivitySource, SourceState>>>;
  /** `source:id@revision` keys already celebrated, oldest first. */
  readonly seen: readonly string[];
}

/** How many `id@revision` keys the dedupe store keeps. */
export const SEEN_MAX = 256;

export const initialActivityState: ActivityState = { sources: {}, seen: [] };

const keyOf = (source: ActivitySource, e: { id: string; revision: string }) => `${source}:${e.id}@${e.revision}`;

function remember(seen: readonly string[], keys: readonly string[]): readonly string[] {
  const fresh = keys.filter(k => !seen.includes(k));
  if (fresh.length === 0) return seen;
  const next = [...seen, ...fresh];
  return next.length > SEEN_MAX ? next.slice(next.length - SEEN_MAX) : next;
}

function toKnown(list: readonly ActivityEntity[]): Record<string, KnownEntity> {
  const out: Record<string, KnownEntity> = {};
  for (const e of list) {
    out[e.id] = { revision: e.revision, progress: typeof e.progress === 'number' && Number.isFinite(e.progress) ? e.progress : null };
  }
  return out;
}

export interface ReduceResult { state: ActivityState; transitions: ActivityTransition[] }

export function reduceActivity(state: ActivityState, snap: ActivitySnapshot): ReduceResult {
  const prev: SourceState = state.sources[snap.source] ?? { seeded: false, stale: false, entities: {} };
  const withSource = (s: SourceState, seen: readonly string[] = state.seen): ActivityState =>
    ({ sources: { ...state.sources, [snap.source]: s }, seen });
  const transitions: ActivityTransition[] = [];

  // A failed refresh: claim nothing newer than what we confirmed, say so once.
  if (!snap.ok) {
    if (!prev.seeded || prev.stale) return { state, transitions };
    for (const id of Object.keys(prev.entities)) transitions.push({ type: 'stale', source: snap.source, id });
    return { state: withSource({ ...prev, stale: true }), transitions };
  }

  // Nothing has loaded yet: not news, not a baseline.
  if (snap.entities === null) return { state, transitions };

  const list = dedupeById(snap.entities);
  const next = toKnown(list);
  const keys = list.map(e => keyOf(snap.source, e));

  // The first confirmed snapshot is the baseline.
  if (!prev.seeded) {
    return { state: withSource({ seeded: true, stale: false, entities: next }, remember(state.seen, keys)), transitions };
  }

  // Recovery after a stale spell: reconcile once, quietly.
  if (prev.stale) {
    for (const id of Object.keys(prev.entities)) {
      if (id in next) transitions.push({ type: 'recovered', source: snap.source, id });
      else transitions.push({ type: 'stop', source: snap.source, id, confirmed: false });
    }
    return { state: withSource({ seeded: true, stale: false, entities: next }, remember(state.seen, keys)), transitions };
  }

  const terminal = new Set(snap.terminalIds ?? []);
  for (const e of list) {
    const was = prev.entities[e.id];
    const key = keyOf(snap.source, e);
    if (!was) {
      if (!state.seen.includes(key)) transitions.push({ type: 'start', source: snap.source, id: e.id, revision: e.revision });
      continue;
    }
    if (was.revision !== e.revision) {
      if (!state.seen.includes(key)) transitions.push({ type: 'change', source: snap.source, id: e.id, revision: e.revision });
    }
    const to = next[e.id].progress;
    if (to !== null && was.progress !== null && to > was.progress) {
      transitions.push({ type: 'advance', source: snap.source, id: e.id, from: was.progress, to });
    }
  }
  for (const id of Object.keys(prev.entities)) {
    if (!(id in next)) transitions.push({ type: 'stop', source: snap.source, id, confirmed: terminal.has(id) });
  }
  return { state: withSource({ seeded: true, stale: false, entities: next }, remember(state.seen, keys)), transitions };
}

function dedupeById(list: readonly ActivityEntity[]): ActivityEntity[] {
  const byId = new Map<string, ActivityEntity>();
  for (const e of list) byId.set(e.id, e);
  return [...byId.values()];
}

/** Forget a source's baseline: the next confirmed snapshot is silent again (a different chat session opened). */
export function resetSource(state: ActivityState, source: ActivitySource): ActivityState {
  if (!(source in state.sources)) return state;
  const { [source]: _gone, ...rest } = state.sources;
  return { ...state, sources: rest };
}

/** Whether the last confirmation for a source is in doubt (a refresh failed after it). */
export function isSourceStale(state: ActivityState, source: ActivitySource): boolean {
  return state.sources[source]?.stale === true;
}

/** Whether a source has had its silent baseline. */
export function isSeeded(state: ActivityState, source: ActivitySource): boolean {
  return state.sources[source]?.seeded === true;
}
