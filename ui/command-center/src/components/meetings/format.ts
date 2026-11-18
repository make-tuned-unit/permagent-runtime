/**
 * Words and dates for the meetings surfaces. Pure functions, no React, so the
 * wording is testable and the same everywhere (library rows, the page, the
 * person page). The wording is the design spec's (§4d, §4e, §4f).
 */

const DAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
const MONTH_NAMES = ['January', 'February', 'March', 'April', 'May', 'June', 'July', 'August', 'September', 'October', 'November', 'December'];

/** The service stores ISO-8601 UTC, sometimes without the zone suffix. */
export function parseTime(iso: string | null | undefined): Date | null {
  if (!iso) return null;
  // A date with no time ("2026-11-20") is a calendar day, not a UTC instant: keep it on that day locally.
  const day = /^(\d{4})-(\d{2})-(\d{2})$/.exec(iso);
  if (day) return new Date(Number(day[1]), Number(day[2]) - 1, Number(day[3]));
  const hasZone = /(Z|[+-]\d\d:?\d\d)$/.test(iso);
  const d = new Date(hasZone || !/T/.test(iso) ? iso : `${iso}Z`);
  return Number.isNaN(d.getTime()) ? null : d;
}

const DAY_MS = 86_400_000;
function startOfDay(d: Date): number {
  return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
}
/** Whole calendar days from `a` to `b` (b later = positive). */
function dayDiff(a: Date, b: Date): number {
  return Math.round((startOfDay(b) - startOfDay(a)) / DAY_MS);
}
/** Monday-based week start. */
function weekStart(d: Date): number {
  const dow = (d.getDay() + 6) % 7;
  return startOfDay(d) - dow * DAY_MS;
}

export function clockTime(d: Date): string {
  const h = d.getHours();
  const m = String(d.getMinutes()).padStart(2, '0');
  return `${h % 12 === 0 ? 12 : h % 12}:${m} ${h < 12 ? 'AM' : 'PM'}`;
}

/** "Thu 12 Nov", with the year when it is not this year. */
export function shortDate(d: Date, now: Date = new Date(), withWeekday = true): string {
  const base = `${withWeekday ? `${DAYS[d.getDay()]} ` : ''}${d.getDate()} ${MONTHS[d.getMonth()]}`;
  return d.getFullYear() === now.getFullYear() ? base : `${base} ${d.getFullYear()}`;
}

/** Library group label: Today, Yesterday, This week, Last week, a month name, a year. */
export function dayGroup(iso: string | null | undefined, now: Date = new Date()): string {
  const d = parseTime(iso);
  if (!d) return 'Earlier';
  const diff = dayDiff(d, now);
  if (diff <= 0) return 'Today';
  if (diff === 1) return 'Yesterday';
  const ws = weekStart(now);
  if (d.getTime() >= ws) return 'This week';
  if (d.getTime() >= ws - 7 * DAY_MS) return 'Last week';
  if (d.getFullYear() === now.getFullYear()) return MONTH_NAMES[d.getMonth()]!;
  return String(d.getFullYear());
}

/** The right-hand date of a library row, by its group. */
export function rowWhen(iso: string | null | undefined, now: Date = new Date()): string {
  const d = parseTime(iso);
  if (!d) return '';
  const g = dayGroup(iso, now);
  if (g === 'Today' || g === 'Yesterday') return clockTime(d);
  if (g === 'This week' || g === 'Last week') return shortDate(d, now);
  return shortDate(d, now, false);
}

/** "Today, 2:04 PM", "Yesterday, 4:15 PM", "Thu 12 Nov, 2:04 PM". */
export function pageWhen(iso: string | null | undefined, now: Date = new Date()): string {
  const d = parseTime(iso);
  if (!d) return '';
  const diff = dayDiff(d, now);
  const day = diff <= 0 ? 'Today' : diff === 1 ? 'Yesterday' : shortDate(d, now);
  return `${day}, ${clockTime(d)}`;
}

/** "Today", "Yesterday", "Thu 12 Nov". */
export function dayWord(iso: string | null | undefined, now: Date = new Date()): string {
  const d = parseTime(iso);
  if (!d) return '';
  const diff = dayDiff(d, now);
  return diff <= 0 ? 'Today' : diff === 1 ? 'Yesterday' : shortDate(d, now);
}

/** "32 min", "1 hr 8 min", "1 hr". Null when the length is unknown or not sensible. */
export function durationLabel(start: string | null | undefined, end: string | null | undefined): string | null {
  const a = parseTime(start);
  const b = parseTime(end);
  if (!a || !b) return null;
  const mins = Math.round((b.getTime() - a.getTime()) / 60_000);
  if (mins < 0) return null;
  if (mins < 1) return 'Under a minute';
  if (mins < 60) return `${mins} min`;
  const h = Math.floor(mins / 60);
  const m = mins % 60;
  return m ? `${h} hr ${m} min` : `${h} hr`;
}

/** A due date: "Fri 20 Nov", or "No date". With `overdueWording` a past one reads "Was due Fri 13 Nov". */
export function dueLabel(iso: string | null | undefined, now: Date = new Date(), overdueWording = false): string {
  const d = parseTime(iso);
  if (!d) return 'No date';
  const text = shortDate(d, now);
  return overdueWording && startOfDay(d) < startOfDay(now) ? `Was due ${text}` : text;
}

/** Up to two names, then "and N others". `total` is the real head count when the list holds only
 *  the first few (the library sends up to four confirmed names and the full count). */
export function peopleLine(names: string[], total?: number): string {
  const shown = names.filter(Boolean).slice(0, 2);
  const count = Math.max(total ?? 0, names.filter(Boolean).length);
  const rest = count - shown.length;
  if (shown.length === 0) return count > 0 ? `${count} ${count === 1 ? 'person' : 'people'}` : '';
  if (rest <= 0) return shown.join(', ');
  return `${shown.join(', ')} and ${rest} ${rest === 1 ? 'other' : 'others'}`;
}

/** "32 min" from a length in milliseconds (the service's `durationMs`). */
export function durationFromMs(ms: number | null | undefined): string | null {
  if (ms == null || !Number.isFinite(ms) || ms < 0) return null;
  const start = new Date(0);
  return durationLabel(start.toISOString(), new Date(ms).toISOString());
}

/** "3 to do" for the library row's open count. */
export function openLabel(n: number | undefined): string | null {
  return n && n > 0 ? `${n} to do` : null;
}

/** First name for "{Name} owes". */
export function firstName(name: string): string {
  return name.trim().split(/\s+/)[0] ?? name;
}

/** The one-sentence caption under a summary, from structured route fields only (never from note text). */
export function writtenCaption(route: string | null | undefined, edited: boolean): string {
  let base: string;
  switch (route) {
    case 'local_only': base = 'Written on this Mac from the transcript and your notes. Nothing left this device.'; break;
    case 'trusted_pool': base = 'Written on your Mac mini from the transcript and your notes.'; break;
    case 'cloud_session': base = 'Written by your cloud model from the transcript and your notes.'; break;
    default: base = 'Written from the transcript and your notes.';
  }
  return edited ? `${base} You have edited it since.` : base;
}

export function initials(name: string): string {
  return name.split(/\s+/).filter(Boolean).map(p => p[0]).slice(0, 2).join('').toUpperCase();
}

/** "3 lines" for the Your notes disclosure. */
export function linesLabel(text: string | null | undefined): string {
  const n = (text ?? '').split('\n').filter(l => l.trim()).length;
  return `${n} ${n === 1 ? 'line' : 'lines'}`;
}

/** "32 min, both sides" for the Transcript disclosure. */
export function transcriptMeta(duration: string | null, sides: string | null | undefined): string {
  const side = sides === 'both' ? 'both sides' : sides === 'mic' ? 'your side' : sides === 'system' ? 'the other side' : '';
  return [duration, side].filter(Boolean).join(', ');
}

/** HTTP status off a thrown API error, when it has one. */
export function statusOf(e: unknown): number | undefined {
  return (e as { status?: number } | null)?.status;
}

/** "Last met today." / "Last met Thu 12 Nov." / "Last met 3 months ago." + "6 meetings since March." */
export function lastMetLine(startsAt: string[], now: Date = new Date()): string {
  const dates = startsAt.map(parseTime).filter((d): d is Date => d !== null).sort((a, b) => b.getTime() - a.getTime());
  if (dates.length === 0) return '';
  const newest = dates[0]!;
  const diff = dayDiff(newest, now);
  let last: string;
  if (diff <= 0) last = 'today';
  else if (diff === 1) last = 'yesterday';
  else if (diff < 30) last = shortDate(newest, now);
  else if (diff < 365) { const mo = Math.floor(diff / 30); last = `${mo} ${mo === 1 ? 'month' : 'months'} ago`; }
  else last = `${Math.floor(diff / 365)} ${Math.floor(diff / 365) === 1 ? 'year' : 'years'} ago`;
  const oldest = dates[dates.length - 1]!;
  const since = dates.length > 1 ? ` ${dates.length} meetings since ${MONTH_NAMES[oldest.getMonth()]}.` : '';
  return `Last met ${last}.${since}`;
}
