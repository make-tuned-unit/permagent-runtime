import { describe, expect, it } from 'vitest';
import { dayGroup, dueLabel, durationLabel, lastMetLine, pageWhen, peopleLine, rowWhen, writtenCaption } from './format';

// Wednesday 18 Nov 2026, 15:00 local.
const now = new Date(2026, 10, 18, 15, 0);
const at = (y: number, mo: number, d: number, h = 10, mi = 0) => new Date(y, mo - 1, d, h, mi).toISOString();

describe('meetings wording', () => {
  it('groups by day and week', () => {
    expect(dayGroup(at(2026, 11, 18, 9), now)).toBe('Today');
    expect(dayGroup(at(2026, 11, 17), now)).toBe('Yesterday');
    expect(dayGroup(at(2026, 11, 16), now)).toBe('This week');
    expect(dayGroup(at(2026, 11, 12), now)).toBe('Last week');
    expect(dayGroup(at(2026, 10, 20), now)).toBe('October');
    expect(dayGroup(at(2025, 3, 1), now)).toBe('2025');
  });
  it('row dates follow the group', () => {
    expect(rowWhen(at(2026, 11, 18, 14, 4), now)).toBe('2:04 PM');
    expect(rowWhen(at(2026, 11, 12), now)).toBe('Thu 12 Nov');
    expect(rowWhen(at(2026, 10, 20), now)).toBe('20 Oct');
    expect(rowWhen(at(2025, 3, 1), now)).toBe('1 Mar 2025');
  });
  it('page date and lengths', () => {
    expect(pageWhen(at(2026, 11, 18, 14, 4), now)).toBe('Today, 2:04 PM');
    expect(durationLabel(at(2026, 11, 18, 14, 0), at(2026, 11, 18, 14, 32))).toBe('32 min');
    expect(durationLabel(at(2026, 11, 18, 14, 0), at(2026, 11, 18, 15, 8))).toBe('1 hr 8 min');
    expect(durationLabel(at(2026, 11, 18, 14, 0), at(2026, 11, 18, 13, 0))).toBeNull();
    expect(durationLabel(null, null)).toBeNull();
  });
  it('people, due dates and last met', () => {
    expect(peopleLine(['A', 'B', 'C', 'D'])).toBe('A, B and 2 others');
    expect(peopleLine(['A', 'B', 'C'])).toBe('A, B and 1 other');
    expect(dueLabel(null)).toBe('No date');
    expect(dueLabel(at(2026, 11, 20), now)).toBe('Fri 20 Nov');
    expect(dueLabel(at(2026, 11, 13), now, true)).toBe('Was due Fri 13 Nov');
    expect(lastMetLine([at(2026, 11, 18, 9), at(2026, 3, 2)], now)).toBe('Last met today. 2 meetings since March.');
    expect(lastMetLine([at(2026, 8, 18)], now)).toBe('Last met 3 months ago.');
    expect(lastMetLine([at(2026, 11, 1)], now)).toBe('Last met Sun 1 Nov.');
    expect(lastMetLine([at(2026, 9, 25)], now)).toBe('Last met 1 month ago.');
  });
  it('people line is honest about who is not named', () => {
    expect(peopleLine(['A'], 2)).toBe('A and 1 other');
    expect(peopleLine([], 2)).toBe('2 people');
    expect(peopleLine(['A', 'B'], 2)).toBe('A, B');
    expect(peopleLine(['A', 'B', 'C', 'D'], 6)).toBe('A, B and 4 others');
    expect(peopleLine([], 1)).toBe('1 person');
    expect(peopleLine([])).toBe('');
  });
  it('captions name where it was written, without a model name', () => {
    expect(writtenCaption('local_only', false)).toContain('Nothing left this device');
    expect(writtenCaption('cloud_session', true)).toBe('Written by your cloud model from the transcript and your notes. You have edited it since.');
    expect(writtenCaption('weird', false)).toBe('Written from the transcript and your notes.');
  });
});
