import { describe, expect, it } from 'vitest';
import {
  dataThroughLabel, dataWindowLabel, drainNote, formatDay, reassessConfirmCopy,
  reviewOutcomeLine, startedLabel,
} from './reviewFreshness';
import type { ReviewSummary } from './growTypes';

const review = (over: Partial<ReviewSummary> = {}): ReviewSummary => ({
  id: 'rev-1',
  startedAt: '2026-11-09T14:00:00Z',
  finishedAt: '2026-11-09T14:01:00Z',
  windowStart: '2026-10-10T14:00:00Z',
  windowEnd: '2026-11-09T14:00:00Z',
  dataThrough: '2026-11-08T23:59:00Z',
  drainStatus: 'drained',
  drainDetail: null,
  outcome: 'ok',
  reason: null,
  supersededCount: 0,
  mintedCount: 0,
  ...over,
});

describe('reviewFreshness', () => {
  it('formats UTC days and refuses to print an invalid date', () => {
    // 23:30 UTC is already the next day east of UTC; the window is UTC days.
    expect(formatDay('2026-11-09T23:30:00Z')).toBe('Nov 9');
    expect(formatDay('2026-11-09T14:00:00+00:00')).toBe('Nov 9');
    expect(formatDay('not a date')).toBeNull();
    expect(formatDay(null)).toBeNull();
  });

  it('dates a card by the data it came from, ending at the newest event seen', () => {
    expect(dataWindowLabel({
      id: 'a', status: 'suggested', targetMetric: null, targetDir: null, verifiedBy: null,
      verifiedAt: null, outcomes: [], createdAt: '2026-11-09T14:01:00Z',
      dataWindow: {
        start: '2026-10-10T14:00:00Z', end: '2026-11-09T14:00:00Z',
        dataThrough: '2026-11-08T23:59:00Z',
      },
    })).toBe('From data Oct 10 – Nov 8');
  });

  it('says a legacy card has no recorded window instead of inventing one', () => {
    expect(dataWindowLabel({
      id: 'a', status: 'suggested', targetMetric: null, targetDir: null, verifiedBy: null,
      verifiedAt: null, outcomes: [], createdAt: '2026-08-21T11:13:00Z',
    })).toBe('Suggested Aug 21 · data window not recorded');
    expect(dataWindowLabel(null)).toBeNull();
  });

  it('names when an action was started', () => {
    expect(startedLabel({
      id: 'a', status: 'in_progress', targetMetric: null, targetDir: null, verifiedBy: null,
      verifiedAt: null, outcomes: [], startedAt: '2026-11-10T09:00:00Z',
    })).toBe('Started Nov 10');
    expect(startedLabel(null)).toBeNull();
  });

  it('describes each outcome, and says a non-ok review replaced nothing', () => {
    expect(dataThroughLabel(review())).toBe('Data through Nov 8');
    expect(reviewOutcomeLine(review({ mintedCount: 2, supersededCount: 5 })))
      .toBe('Reassessed Nov 9: 2 new, 5 replaced.');
    expect(reviewOutcomeLine(review({ mintedCount: 1 }))).toBe('Reassessed Nov 9: 1 new.');
    expect(reviewOutcomeLine(review({ outcome: 'failed', reason: 'The model call failed: boom' })))
      .toBe('The reassessment on Nov 9 failed — The model call failed: boom. Your board was kept as it was.');
    expect(reviewOutcomeLine(review({ outcome: 'not_ready', reason: 'Only 4 pageviews so far.' })))
      .toBe('The reassessment on Nov 9 did not run — Only 4 pageviews so far.');
    expect(reviewOutcomeLine(review({ outcome: 'empty', reason: 'Nothing was replaced.' })))
      .toContain('found nothing to replace your board with');
    expect(reviewOutcomeLine(null)).toBeNull();
  });

  it('flags data that could not be refreshed, and stays quiet otherwise', () => {
    expect(drainNote(review({ drainStatus: 'failed', drainDetail: 'network error' })))
      .toBe('Couldn’t pull fresh analytics (network error) — used data through Nov 8.');
    expect(drainNote(review({ drainStatus: 'timed_out' })))
      .toBe('The analytics relay didn’t answer in time — used data through Nov 8.');
    expect(drainNote(review({ drainStatus: 'drained' }))).toBeNull();
    expect(drainNote(review({ drainStatus: 'not_configured' }))).toBeNull();
  });

  it('confirms with the count, and promises the replaced ones are kept', () => {
    expect(reassessConfirmCopy(1)).toContain('replaces 1 untouched suggestion with');
    const many = reassessConfirmCopy(8);
    expect(many).toContain('replaces 8 untouched suggestions');
    expect(many).toContain('Previous reviews');
    expect(many).toContain('Work you started and anything being measured is kept.');
  });
});
