/**
 * How fresh a Grow recommendation is, in words.
 *
 * The owner's complaint was that the actions "seem stale": August advice sat on
 * the board in November looking exactly as current as the newest card, because
 * the only date on screen was the last review's — and that moved to "today"
 * even when the review added nothing. Every card now names the data it came
 * from, and the header names the data the last review read.
 *
 * Pure, so the copy is tested without rendering. Dates are shown as UTC days:
 * the review windows and the measurement windows are whole UTC days on the
 * backend, and a local-time rendering would put the same window on different
 * days for different readers.
 */

import type { ActionIdentity, ReviewSummary } from './growTypes';

/** `Nov 9`, from an RFC-3339 instant. `null` for anything that does not parse,
 *  rather than "Invalid Date" on a card. */
export function formatDay(iso: string | null | undefined): string | null {
  if (!iso) return null;
  const at = new Date(iso);
  if (Number.isNaN(at.getTime())) return null;
  return at.toLocaleDateString('en-US', { month: 'short', day: 'numeric', timeZone: 'UTC' });
}

/** "From data Oct 12 – Nov 9" — the window the action was drawn from, ending
 *  at the newest event the review could actually see. An action from before
 *  reviews were recorded says when it was suggested instead, and that its
 *  window was never recorded, rather than inventing one. */
export function dataWindowLabel(identity: ActionIdentity | null | undefined): string | null {
  if (!identity) return null;
  const window = identity.dataWindow ?? null;
  if (window) {
    const start = formatDay(window.start);
    const end = formatDay(window.dataThrough ?? window.end);
    if (start && end) return `From data ${start} – ${end}`;
  }
  const suggested = formatDay(identity.createdAt);
  return suggested ? `Suggested ${suggested} · data window not recorded` : null;
}

/** "Started Nov 10" for an action the owner started, whatever its status now. */
export function startedLabel(identity: ActionIdentity | null | undefined): string | null {
  const day = formatDay(identity?.startedAt);
  return day ? `Started ${day}` : null;
}

/** The header's "Data through Nov 9". */
export function dataThroughLabel(review: ReviewSummary | null | undefined): string | null {
  const day = formatDay(review?.dataThrough);
  return day ? `Data through ${day}` : null;
}

/** What the last review did, in one sentence. A review that failed, found too
 *  little data or produced nothing usable replaced NOTHING — the sentence says
 *  so, because a board that did not change after a press reads as a review
 *  that did not run. */
export function reviewOutcomeLine(review: ReviewSummary | null | undefined): string | null {
  if (!review) return null;
  const day = formatDay(review.finishedAt ?? review.startedAt) ?? 'last time';
  const why = review.reason?.trim();
  switch (review.outcome) {
    case 'ok': {
      const parts = [`${review.mintedCount} new`];
      if (review.supersededCount > 0) parts.push(`${review.supersededCount} replaced`);
      return `Reassessed ${day}: ${parts.join(', ')}.`;
    }
    case 'failed':
      return `The reassessment on ${day} failed${why ? ` — ${why}` : ''}. Your board was kept as it was.`;
    case 'empty':
      return `The reassessment on ${day} found nothing to replace your board with${why ? ` — ${why}` : ''}`;
    case 'not_ready':
      return `The reassessment on ${day} did not run${why ? ` — ${why}` : ''}`;
    case 'cap':
      return `The reassessment on ${day} stopped at its spending cap${why ? ` — ${why}` : ''}`;
    default:
      return null;
  }
}

/** Why the last review's data might be older than it looks. `null` when the
 *  pull worked or there was nothing to pull. */
export function drainNote(review: ReviewSummary | null | undefined): string | null {
  if (!review) return null;
  const through = formatDay(review.dataThrough);
  const asOf = through ? `used data through ${through}` : 'used the data already stored';
  switch (review.drainStatus) {
    case 'failed':
      return `Couldn’t pull fresh analytics${review.drainDetail ? ` (${review.drainDetail})` : ''} — ${asOf}.`;
    case 'timed_out':
      return `The analytics relay didn’t answer in time — ${asOf}.`;
    default:
      return null;
  }
}

/** The Review button's confirmation. Said before the press because a
 *  reassessment REPLACES suggestions — they are kept, but they leave the board. */
export function reassessConfirmCopy(untouched: number): string {
  const n = `${untouched} untouched suggestion${untouched === 1 ? '' : 's'}`;
  return `Pulls fresh analytics and replaces ${n} with a new assessment. `
    + 'The replaced ones stay listed under Previous reviews. Work you started and anything '
    + 'being measured is kept.';
}
