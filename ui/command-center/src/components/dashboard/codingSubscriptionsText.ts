/**
 * What the Coding subscriptions card says about each tool, as plain sentences.
 *
 * Pure: takes the daemon's quota snapshot plus `now` and a time zone, returns
 * words and numbers. The component only draws them. Everything here is local
 * time (the zone passed in; the app passes the user's own), and nothing says
 * "128h 12m".
 */

export type QuotaStatus = 'ok' | 'near_limit' | 'rate_limited' | 'out_of_usage' | 'unknown';

export interface QuotaWindow {
  label: string;
  window_minutes?: number | null;
  used_percent: number;
  left_percent: number;
  resets_at?: string | null;
}

export interface WorkerQuotaSnapshot {
  worker_key: string;
  windows?: QuotaWindow[];
  resets_at?: string | null;
  observed_at?: string | null;
  tokens_5h?: number | null;
  tokens_5h_at_least?: boolean;
  /** The plan allowance is used up and purchased credits are carrying the work. */
  using_credits?: boolean;
  /** 'checking' until the first reading finishes; 'unreadable' when the logs could not be read. */
  read_state?: 'read' | 'checking' | 'unreadable';
  dispatches_24h: number;
  status: QuotaStatus;
  source: string;
  summary: string;
}

export interface WorkerCapacityEntry {
  key: string;
  display_name: string;
  engine: string;
  cost_tier?: string;
  /** Installed on this machine. */
  available: boolean;
  /** Turned on in Manage. Absent from an older daemon: treated as on. */
  enabled?: boolean;
  /** The turned-off setting could not be read: nothing is known to be on or off, and nothing is started. */
  settings_unreadable?: boolean;
  /** Journaled goal starts only. Oldest rolling hour first. */
  starts_by_hour_24h?: number[] | null;
  quota?: WorkerQuotaSnapshot | null;
}

/** How the card should colour a tool: only these two states carry colour. */
export type ToolTone = 'neutral' | 'low' | 'out';

export interface ToolText {
  /** The one plain status line. */
  line: string;
  /** A quieter second line, or null. */
  detail: string | null;
  tone: ToolTone;
  /** Percent left for the thin meter; null when no real percentage exists. */
  meterLeft: number | null;
  /** Spoken in full for screen readers. */
  spoken: string;
}

/** At or under this much left, a window is "running low". */
export const LOW_LEFT_PERCENT = 20;
/** A reading older than this is dated ("as of 9:44 AM") instead of passed off as live. */
export const STALE_READING_MS = 30 * 60_000;

const DAY_MS = 86_400_000;

function parts(ms: number, timeZone: string | undefined, opts: Intl.DateTimeFormatOptions): Record<string, string> {
  const out: Record<string, string> = {};
  for (const p of new Intl.DateTimeFormat('en-US', { timeZone, ...opts }).formatToParts(ms)) out[p.type] = p.value;
  return out;
}

function dayKey(ms: number, timeZone: string | undefined): string {
  const p = parts(ms, timeZone, { year: 'numeric', month: 'numeric', day: 'numeric' });
  return `${p.year}-${p.month}-${p.day}`;
}

/** The next calendar day's key. Not "now + 24 hours": a day with a clock change is 23 or 25 hours long. */
function nextDayKey(ms: number, timeZone: string | undefined): string {
  const p = parts(ms, timeZone, { year: 'numeric', month: 'numeric', day: 'numeric' });
  const next = new Date(Date.UTC(Number(p.year), Number(p.month) - 1, Number(p.day) + 1));
  return `${next.getUTCFullYear()}-${next.getUTCMonth() + 1}-${next.getUTCDate()}`;
}

/** "7 PM", "9:44 AM": the minutes appear only when there are some. */
export function clockLabel(ms: number, timeZone?: string): string {
  const p = parts(ms, timeZone, { hour: 'numeric', minute: '2-digit', hour12: true });
  const time = p.minute === '00' ? p.hour : `${p.hour}:${p.minute}`;
  return `${time} ${p.dayPeriod}`;
}

/**
 * A moment in the user's words: "today at 7 PM", "tomorrow at 7 PM",
 * "Mon at 7 PM" (within the next week), or "Mon, Dec 21 at 7 PM".
 * `long` skips the short weekday form and always names the date.
 */
export function whenLabel(iso: string, nowMs: number, timeZone?: string, long = false): string | null {
  const ms = Date.parse(iso);
  if (Number.isNaN(ms)) return null;
  const clock = clockLabel(ms, timeZone);
  const today = dayKey(nowMs, timeZone);
  if (dayKey(ms, timeZone) === today) return `today at ${clock}`;
  if (nextDayKey(nowMs, timeZone) === dayKey(ms, timeZone)) return `tomorrow at ${clock}`;
  const d = parts(ms, timeZone, { weekday: 'short', month: 'short', day: 'numeric' });
  if (!long && ms > nowMs && ms - nowMs < 6 * DAY_MS) return `${d.weekday} at ${clock}`;
  return `${d.weekday}, ${d.month} ${d.day} at ${clock}`;
}

/** "9:44 AM" for today, "Dec 15, 9:44 AM" for another day. */
function asOfLabel(iso: string, nowMs: number, timeZone?: string): string | null {
  const ms = Date.parse(iso);
  if (Number.isNaN(ms)) return null;
  const clock = clockLabel(ms, timeZone);
  if (dayKey(ms, timeZone) === dayKey(nowMs, timeZone)) return clock;
  const d = parts(ms, timeZone, { month: 'short', day: 'numeric' });
  return `${d.month} ${d.day}, ${clock}`;
}

export function formatTokens(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`;
  if (n >= 1_000) return `${Math.round(n / 1_000)}k`;
  return String(n);
}

function periodPhrase(w: QuotaWindow): string {
  if (w.window_minutes === 10080) return 'this week';
  if (w.window_minutes === 300) return 'in this 5-hour window';
  return `in this ${w.label} window`;
}

/** `dispatches_24h` counts a rolling 24 hours, so that is what the line says. */
function tasksLine(n: number): string {
  if (n === 0) return 'No tasks from Permagent in the last 24 hours';
  return n === 1
    ? '1 task from Permagent in the last 24 hours'
    : `${n} tasks from Permagent in the last 24 hours`;
}

/** The binding window: the one with the least left. */
function bindingWindow(windows: QuotaWindow[]): QuotaWindow | null {
  let best: QuotaWindow | null = null;
  for (const w of windows) {
    if (typeof w.left_percent !== 'number') continue;
    if (!best || w.left_percent < best.left_percent) best = w;
  }
  return best;
}

export function describeTool(
  entry: WorkerCapacityEntry,
  nowMs: number,
  timeZone?: string,
): ToolText {
  const name = entry.display_name;
  const q = entry.quota;
  const dispatches = q?.dispatches_24h ?? 0;
  const done = (line: string, detail: string | null, tone: ToolTone, meterLeft: number | null): ToolText => ({
    line,
    detail,
    tone,
    meterLeft,
    spoken: [name, line, detail].filter(Boolean).join('. '),
  });

  // No snapshot at all for a tool that is on: it was just turned back on (or the
  // first poll has not answered), so the honest word is "checking", never "idle".
  if (!q) return done('Checking usage…', null, 'neutral', null);
  if (q.read_state === 'checking') return done('Checking usage…', null, 'neutral', null);
  if (q.read_state === 'unreadable') {
    return done("Couldn't read usage", `Permagent couldn't read ${name}'s usage logs`, 'neutral', null);
  }

  if (q.status === 'out_of_usage') {
    const back = q.resets_at ? whenLabel(q.resets_at, nowMs, timeZone, true) : null;
    return done('Out of usage', back ? `Back ${back}` : 'Back when its limit resets', 'out', null);
  }

  const windows = q.windows ?? [];
  const w = bindingWindow(windows);
  if (q.using_credits) {
    const plan = w?.resets_at ? whenLabel(w.resets_at, nowMs, timeZone) : null;
    return done('Using credits', plan ? `Plan allowance resets ${plan}` : 'Plan allowance is used up', 'neutral', null);
  }
  if (w) {
    const left = Math.max(0, Math.min(100, Math.round(w.left_percent)));
    const low = left <= LOW_LEFT_PERCENT;
    const bits: string[] = [];
    if (low) bits.push('Running low');
    const resets = w.resets_at ? whenLabel(w.resets_at, nowMs, timeZone) : null;
    if (resets) bits.push(`Resets ${resets}`);
    const observed = q.observed_at ? Date.parse(q.observed_at) : NaN;
    if (!Number.isNaN(observed) && nowMs - observed > STALE_READING_MS && q.observed_at) {
      const asOf = asOfLabel(q.observed_at, nowMs, timeZone);
      if (asOf) bits.push(`as of ${asOf}`);
    }
    return done(`${left}% left ${periodPhrase(w)}`, bits.length ? bits.join(' · ') : null, low ? 'low' : 'neutral', left);
  }

  if (typeof q.tokens_5h === 'number') {
    const tokens = `${q.tokens_5h_at_least ? 'At least ' : ''}${formatTokens(q.tokens_5h)} tokens in the last 5 hours`;
    // A brief rate limit is a pause, not the plan running out.
    if (q.status === 'rate_limited') return done('Briefly rate limited', tokens, 'low', null);
    if (q.tokens_5h === 0) return done('No use in the last 5 hours', `${name} doesn't report its limit`, 'neutral', null);
    return done(tokens, `${name} doesn't report its limit`, 'neutral', null);
  }

  if (q.status === 'rate_limited') return done('Briefly rate limited', null, 'low', null);

  // A log-backed tool with nothing current to show (the last reading has reset).
  if (q.source !== 'permagent_dispatches') {
    const since = q.observed_at ? asOfLabel(q.observed_at, nowMs, timeZone) : null;
    return done('Usage unknown', since ? `No newer reading since ${since}` : `No reading from ${name} yet`, 'neutral', null);
  }

  return done(tasksLine(dispatches), `${name} doesn't report its usage`, 'neutral', null);
}

/** Tools shown on the card: installed external CLIs that are turned on. */
export function shownTools(workers: WorkerCapacityEntry[]): WorkerCapacityEntry[] {
  return workers.filter(w => w.enabled !== false);
}

export function selectExternalCliWorkers(
  workers: Record<string, WorkerCapacityEntry> | null | undefined,
): WorkerCapacityEntry[] {
  if (!workers) return [];
  return Object.values(workers)
    .filter(w => w.engine === 'external_cli' && w.available)
    .sort((a, b) => a.display_name.localeCompare(b.display_name));
}
