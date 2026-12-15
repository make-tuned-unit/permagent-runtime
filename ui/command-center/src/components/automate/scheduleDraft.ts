import { cronToEnglish } from '../../lib/schedule-format';

export interface ScheduleDraft {
  kind: 'cron' | 'once' | 'interval';
  cron: string;
  tz: string;
  atLocal: string;
  intervalValue: string;
  intervalUnit: 'minutes' | 'hours' | 'days';
  maxRetries: string;
}

type Timing = { cron: string; tz?: string } | { at: string } | { every_seconds: number };
type Review = { error: string } | { timing: Timing; retries: number; preview: string };

// The create route restricts IDs to ASCII. Preserve the full title on the job.
export function scheduleId(title: string) {
  const slug = title.normalize('NFD').replace(/\p{M}/gu, '').toLowerCase()
    .replace(/[^a-z0-9_-]+/g, '-').replace(/^-+|-+$/g, '');
  if (slug && slug.length <= 180) return slug;
  // Keep retries idempotent even in a browser without randomUUID. Bound the
  // filename for long titles while keeping the original title in the form.
  let hash = 2166136261;
  for (const byte of new TextEncoder().encode(title.normalize())) hash = Math.imul(hash ^ byte, 16777619);
  return (slug.slice(0, 160) || 'automation') + '-' + (hash >>> 0).toString(16);
}

export function formatInterval(secs: number): string {
  const plural = (n: number, unit: string) => `${n} ${unit}${n === 1 ? '' : 's'}`;
  if (secs % 86400 === 0) return plural(secs / 86400, 'day');
  if (secs % 3600 === 0) return plural(secs / 3600, 'hour');
  if (secs % 60 === 0) return plural(secs / 60, 'minute');
  return plural(secs, 'second');
}

// Review and save share the same conversion. Recheck the clock on submission.
export function reviewSchedule(draft: ScheduleDraft, now = Date.now()): Review {
  const retries = Number(draft.maxRetries);
  if (!draft.maxRetries.trim() || !Number.isInteger(retries) || retries < 0 || retries > 10)
    return { error: 'Enter a whole number of retries from 0 to 10.' };

  if (draft.kind === 'once') {
    const at = new Date(draft.atLocal);
    if (!draft.atLocal) return { error: 'Pick a date and a time.' };
    // Date normalizes missing days and times in the spring daylight-saving gap.
    const parts = draft.atLocal.split(/[-T:]/).map(Number);
    const actual = [at.getFullYear(), at.getMonth() + 1, at.getDate(), at.getHours(), at.getMinutes()];
    if (actual.some((n, i) => n !== parts[i])) return { error: 'Choose a valid local date and time.' };
    if (at.getTime() <= now) return { error: 'Choose a time in the future.' };
    return { timing: { at: at.toISOString() }, retries,
      preview: 'Once on ' + at.toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'long' }) };
  }

  if (draft.kind === 'interval') {
    const amount = Number(draft.intervalValue);
    const seconds = amount * { minutes: 60, hours: 3600, days: 86400 }[draft.intervalUnit];
    if (!Number.isInteger(amount) || seconds < 900 || seconds > 31536000)
      return { error: 'Enter a whole number for an interval between 15 minutes and 365 days.' };
    const rate = 86400 / seconds;
    return { timing: { every_seconds: seconds }, retries,
      preview: 'Every ' + formatInterval(seconds) + (Number.isInteger(rate) && rate > 1 ? ` · ${rate} runs per day` : '') };
  }

  const cron = draft.cron.trim();
  if (!cron) return { error: 'Choose or enter a schedule.' };
  // scheduler.rs falls back to the host clock on unrecognized timezone names.
  const tz = draft.tz.trim().toUpperCase();
  if (tz && !/^(UTC|Z|[+-](?:[01]\d|2[0-3])(?::?[0-5]\d)?)$/.test(tz))
    return { error: 'Use UTC, a fixed offset like +05:30, or leave this blank for the scheduler’s local time.' };
  const zone = !tz ? 'scheduler’s local time' : tz === 'UTC' || tz === 'Z' ? 'UTC' : 'fixed UTC' + tz;
  return { timing: tz ? { cron, tz } : { cron }, retries, preview: cronToEnglish(cron) + ' · ' + zone };
}
