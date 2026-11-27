// @vitest-environment jsdom
/**
 * The Automate health strip's rollup — see jobHealthModel.ts. Covers R2's
 * "unknown, not green" rule (a failed /api/job-health fetch must never read
 * as "everything is running") and that a resumed-past failure drops out of
 * the strip the same way it drops out of the card (both read `lastFailure`).
 */
import { describe, expect, it } from 'vitest';
import { summarizeHealth, WEDGED_AFTER_MS, type HealthScheduleFacts, type JobHealthDigest } from './jobHealthModel';

const now = new Date('2026-09-25T12:00:00Z').getTime();

describe('summarizeHealth', () => {
  it('is "unknown" — not "ok" — when the digest fetch failed', () => {
    const digest: JobHealthDigest = { error: 'the daemon did not answer' };
    expect(summarizeHealth(digest, [], now)).toMatchObject({ state: 'unknown' });
  });

  it('is "unknown" before the first fetch resolves (null digest)', () => {
    expect(summarizeHealth(null, [], now)).toMatchObject({ state: 'unknown' });
  });

  it('is "ok" with a count when every job is healthy', () => {
    const digest: JobHealthDigest = { jobs: [{ id: 'a', label: 'A', cadence: 'daily', outcome: 'ok' }] };
    expect(summarizeHealth(digest, [], now)).toMatchObject({ state: 'ok', total: 1 });
  });

  it('excludes disabled (off) jobs from the healthy count', () => {
    const digest: JobHealthDigest = {
      jobs: [
        { id: 'a', label: 'A', cadence: 'daily', outcome: 'ok' },
        { id: 'b', label: 'B', cadence: 'daily', outcome: 'off' },
      ],
    };
    expect(summarizeHealth(digest, [], now)).toMatchObject({ state: 'ok', total: 1 });
  });

  it('reports all paused starter schedules as paused despite an OK audit check', () => {
    const schedules: HealthScheduleFacts[] = Array.from({ length: 5 }, (_, index) => ({
      id: `starter-${index}`, paused: true, currently_running: false, requires_approval: true,
    }));
    const digest: JobHealthDigest = {
      all_green: true,
      jobs: [
        ...schedules.map(schedule => ({ id: schedule.id, label: schedule.id, cadence: 'daily', outcome: 'off' as const })),
        { id: 'decision_audit_chain', label: 'Decision audit chain', cadence: 'built-in', outcome: 'ok' },
      ],
    };
    const summary = summarizeHealth(digest, schedules, now);
    expect(summary).toMatchObject({ state: 'paused' });
    expect(summary.message).toContain('5 schedules paused');
    expect(summary.message).toContain('5 need review before enabling');
    expect(summary.message).not.toMatch(/everything is running|jobs healthy/i);
  });

  it('does not infer a run from a healthy digest when no schedules exist', () => {
    const summary = summarizeHealth({ jobs: [{ id: 'audit', label: 'Audit', cadence: 'built-in', outcome: 'ok' }] }, [], now);
    expect(summary).toMatchObject({ state: 'ok', total: 1 });
    expect(summary.message).toBe('No current job-health problems reported.');
  });

  it('flags a failing job with its streak', () => {
    const digest: JobHealthDigest = {
      jobs: [{ id: 'a', label: 'Flight monitor', cadence: 'hourly', outcome: 'failed', failure_streak: 3 }],
    };
    const summary = summarizeHealth(digest, [], now);
    expect(summary.state).toBe('problems');
    if (summary.state === 'problems') {
      expect(summary.problems).toMatchObject([{ kind: 'failing', label: 'Flight monitor', reason: 'failed 3 times in a row' }]);
    }
  });

  it('hides only the acknowledged failing run and shows a later run for the same job', () => {
    const first = '753ac9810f7ef01278eb56dd0824f43e7bfe0dc2f930a459466ad7932ced9081';
    const acknowledged = [{ id: 'a', failure_id: first }];
    const old = summarizeHealth({ jobs: [{ id: 'a', label: 'A', cadence: 'hourly', outcome: 'failed', last_run: '2026-09-25T10:00:00Z', failure_id: first }], acknowledged_failures: acknowledged }, [], now);
    expect(old).toMatchObject({ state: 'ok' });
    // Same coarse last_run can still distinguish occurrences by the persisted run number/session.
    const next = '9e4ac9810f7ef01278eb56dd0824f43e7bfe0dc2f930a459466ad7932ced90ff';
    const fresh = summarizeHealth({ jobs: [{ id: 'a', label: 'A', cadence: 'hourly', outcome: 'failed', last_run: '2026-09-25T10:00:00Z', failure_id: next }], acknowledged_failures: acknowledged }, [], now);
    expect(fresh).toMatchObject({ state: 'problems', problems: [{ id: 'a', failureId: next }] });
  });

  it('does not claim green when every historical failure was acknowledged but the digest remains unhealthy', () => {
    const failureId = '753ac9810f7ef01278eb56dd0824f43e7bfe0dc2f930a459466ad7932ced9081';
    const summary = summarizeHealth({
      all_green: false,
      jobs: [{ id: 'a', label: 'A', cadence: 'hourly', outcome: 'failed', failure_id: failureId }],
      acknowledged_failures: [{ id: 'a', failure_id: failureId }],
    }, [], now);
    expect(summary).toMatchObject({ state: 'acknowledged' });
    expect(summary.message).toMatch(/^1 completed failure acknowledged; the digest still reports unhealthy/i);
  });

  it('does not count stale ledger rows as acknowledged current failures', () => {
    const summary = summarizeHealth({
      all_green: false,
      jobs: [{ id: 'a', label: 'A', cadence: 'hourly', outcome: 'ok' }],
      acknowledged_failures: [{ id: 'a', failure_id: 'old-occurrence' }],
    }, [], now);
    expect(summary).toMatchObject({ state: 'unresolved' });
    expect(summary.message).not.toMatch(/acknowledged/);
  });

  it('keeps legacy, in-flight, and synthetic failures visible without making them clearable', () => {
    const digest: JobHealthDigest = { jobs: [
      { id: 'legacy', label: 'Legacy', cadence: 'hourly', outcome: 'failed', last_run: '2026-09-25T10:00:00Z' },
      { id: 'audit', label: 'Audit', cadence: 'live', outcome: 'failed', last_run: '2026-09-25T10:00:00Z' },
      { id: 'live', label: 'Live run', cadence: 'hourly', outcome: 'failed', last_run: '2026-09-25T10:00:00Z' },
    ], dead_letters: { dead: 2, pending: 0 }, acknowledged_failures: [{ id: 'dead-letters', failure_id: '0'.repeat(64) }] };
    const summary = summarizeHealth(digest, [{ id: 'live', currently_running: true }], now);
    expect(summary.state).toBe('problems');
    if (summary.state === 'problems') {
      expect(summary.problems.map(p => p.id)).toEqual(expect.arrayContaining(['legacy', 'audit', 'dead-letters', 'live']));
      expect(summary.problems.every(p => p.failureId === undefined)).toBe(true);
    }
  });

  it('does not flag a failure the schedule has already resumed past', () => {
    // QA 2026-09-24: fixed + resumed, still said "1 needs attention" until
    // this cross-check landed.
    const digest: JobHealthDigest = { jobs: [{ id: 'a', label: 'Flight monitor', cadence: 'hourly', outcome: 'failed', failure_streak: 3 }] };
    const schedules: HealthScheduleFacts[] = [{
      id: 'a', last_status: 'error', last_error: 'boom', last_run: '2026-09-20T00:00:00Z',
      resumed_at: '2026-09-24T00:00:00Z',
    }];
    expect(summarizeHealth(digest, schedules, now)).toMatchObject({ state: 'ok', total: 1 });
  });

  it('flags a missed and a never-run job by their own words', () => {
    const digest: JobHealthDigest = {
      jobs: [
        { id: 'a', label: 'A', cadence: 'daily', outcome: 'missed' },
        { id: 'b', label: 'B', cadence: 'daily', outcome: 'never' },
      ],
    };
    const summary = summarizeHealth(digest, [], now);
    expect(summary.state).toBe('problems');
    if (summary.state === 'problems') {
      expect(summary.problems.map(p => p.kind).sort()).toEqual(['missed', 'never']);
    }
  });

  it('flags a run stuck past WEDGED_AFTER_MS from the live schedule list, not the digest', () => {
    const schedules: HealthScheduleFacts[] = [{
      id: 'a', currently_running: true,
      process_start_time: new Date(now - WEDGED_AFTER_MS - 60_000).toISOString(),
      display_name: 'Nightly sweep',
    }];
    const summary = summarizeHealth({ jobs: [] }, schedules, now);
    expect(summary.state).toBe('problems');
    if (summary.state === 'problems') expect(summary.problems[0]).toMatchObject({ kind: 'wedged', label: 'Nightly sweep' });
  });

  it('does not call a normal-length run wedged', () => {
    const schedules: HealthScheduleFacts[] = [{
      id: 'a', currently_running: true, process_start_time: new Date(now - 5 * 60_000).toISOString(),
    }];
    expect(summarizeHealth({ jobs: [] }, schedules, now)).toMatchObject({ state: 'ok' });
  });

  it('surfaces undelivered dead letters as their own problem', () => {
    const digest: JobHealthDigest = { jobs: [], dead_letters: { dead: 2, pending: 1 } };
    const summary = summarizeHealth(digest, [], now);
    expect(summary.state).toBe('problems');
    if (summary.state === 'problems') expect(summary.problems[0]).toMatchObject({ kind: 'dead_letters', label: '2 undelivered effects' });
  });

  it('keeps dead-letter aggregates visible because they lack completed schedule occurrences', () => {
    const acknowledged = [{ id: 'dead-letters', failure_id: '0'.repeat(64) }];
    const digest: JobHealthDigest = {
      jobs: [], dead_letters: { dead: 2, pending: 0 },
      acknowledged_failures: acknowledged,
    };
    expect(summarizeHealth(digest, [], now)).toMatchObject({ state: 'problems', problems: [{ kind: 'dead_letters' }] });
  });

  it('sorts wedged before failing before missed/never/dead-letters', () => {
    const digest: JobHealthDigest = {
      jobs: [
        { id: 'never', label: 'N', cadence: 'x', outcome: 'never' },
        { id: 'missed', label: 'M', cadence: 'x', outcome: 'missed' },
        { id: 'failed', label: 'F', cadence: 'x', outcome: 'failed' },
      ],
    };
    const schedules: HealthScheduleFacts[] = [{
      id: 'wedged', currently_running: true, process_start_time: new Date(now - WEDGED_AFTER_MS - 1000).toISOString(), display_name: 'W',
    }];
    const summary = summarizeHealth(digest, schedules, now);
    expect(summary.state).toBe('problems');
    if (summary.state === 'problems') expect(summary.problems.map(p => p.kind)).toEqual(['wedged', 'failing', 'missed', 'never']);
  });

  it('prefers the live schedule\'s display_name over the digest\'s label', () => {
    const digest: JobHealthDigest = { jobs: [{ id: 'a', label: 'raw-id', cadence: 'x', outcome: 'failed' }] };
    const schedules: HealthScheduleFacts[] = [{ id: 'a', display_name: 'Flight monitor' }];
    const summary = summarizeHealth(digest, schedules, now);
    if (summary.state === 'problems') expect(summary.problems[0].label).toBe('Flight monitor');
  });
});
