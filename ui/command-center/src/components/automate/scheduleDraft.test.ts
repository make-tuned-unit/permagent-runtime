import { expect, it } from 'vitest';
import { reviewSchedule, scheduleId, type ScheduleDraft } from './scheduleDraft';

const draft: ScheduleDraft = { kind: 'cron', cron: '0 8 * * 1-5', tz: '', atLocal: '', intervalUnit: 'minutes', intervalValue: '60', maxRetries: '2' };
it('uses the same schedule for preview and submission without mixing kinds', () => {
  expect(reviewSchedule(draft)).toEqual({ timing: { cron: draft.cron }, retries: 2, preview: 'Weekdays at 8:00 AM · scheduler’s local time' });
  expect(reviewSchedule({ ...draft, kind: 'interval', tz: 'UTC', intervalValue: '15' })).toEqual({
    timing: { every_seconds: 900 }, retries: 2, preview: 'Every 15 minutes · 96 runs per day',
  });
  expect(reviewSchedule({ ...draft, kind: 'interval', intervalValue: '365', intervalUnit: 'days' })).toMatchObject({ timing: { every_seconds: 31536000 } });
});
it('rejects invalid local dates, past times, unsupported zones and implicit rounding', () => {
  for (const atLocal of ['', '2028-02-30T08:00', '2001-03-01T08:00'])
    expect(reviewSchedule({ ...draft, kind: 'once', atLocal }, Date.UTC(2020, 0))).toHaveProperty('error');
  for (const intervalValue of ['0', '14', '16.5', '525601', ''])
    expect(reviewSchedule({ ...draft, kind: 'interval', intervalValue })).toHaveProperty('error');
  for (const tz of ['Europe/Paris', '+24:00', '+12:80', '-01x30'])
    expect(reviewSchedule({ ...draft, tz })).toHaveProperty('error');
  for (const tz of ['UTC', 'z', '+05:30', '-08', '-0230'])
    expect(reviewSchedule({ ...draft, tz })).toMatchObject({ timing: { tz: tz.toUpperCase() } });
  for (const maxRetries of ['1.1', '-1', '11', '']) expect(reviewSchedule({ ...draft, maxRetries })).toHaveProperty('error');
});
it('allows readable titles with punctuation and non-Latin characters', () => {
  expect(scheduleId('Café · Friday!')).toBe('cafe-friday');
  expect(scheduleId('会議')).toMatch(/^automation-[0-9a-f-]+$/);
  expect(scheduleId('会議')).toEqual(scheduleId('会議'));
  expect(scheduleId('会議')).not.toEqual(scheduleId('明日'));
  expect(scheduleId('very long title '.repeat(80)).length).toBeLessThan(200);
});
