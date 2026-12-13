import { describe, expect, it } from 'vitest';
import {
  SEEN_MAX, initialActivityState, isSeeded, isSourceStale, reduceActivity, resetSource,
  type ActivitySnapshot, type ActivityState, type ActivityTransition,
} from './surfaceActivity';

const snap = (ids: Array<string | [string, string] | [string, string, number]>, over: Partial<ActivitySnapshot> = {}): ActivitySnapshot => ({
  source: 'sessions', ok: true,
  entities: ids.map(i => (typeof i === 'string' ? { id: i, revision: 'r1' } : { id: i[0], revision: i[1], progress: i[2] })),
  ...over,
});
function run(steps: ActivitySnapshot[], from: ActivityState = initialActivityState) {
  let state = from; const all: ActivityTransition[][] = [];
  for (const s of steps) { const r = reduceActivity(state, s); state = r.state; all.push(r.transitions); }
  return { state, all };
}
const types = (t: ActivityTransition[]) => t.map(x => `${x.type}:${x.id}`);

describe('initial load', () => {
  it('the first confirmed snapshot is a silent baseline, however much is running', () => {
    const { all, state } = run([snap(['a', 'b', 'c'])]);
    expect(all[0]).toEqual([]);
    expect(isSeeded(state, 'sessions')).toBe(true);
  });
  it('an empty first list is a baseline too, so the first start afterwards plays', () => {
    const { all } = run([snap([]), snap(['a'])]);
    expect(types(all[1])).toEqual(['start:a']);
  });
});

describe('missing data', () => {
  it('a list that has not loaded is not news and not a baseline', () => {
    const { all, state } = run([snap([], { entities: null }), snap(['a'])]);
    expect(all[0]).toEqual([]);
    expect(all[1]).toEqual([]); // this is the baseline
    expect(isSeeded(state, 'sessions')).toBe(true);
  });
  it('a failure before any baseline claims nothing', () => {
    const { all, state } = run([snap([], { entities: null, ok: false })]);
    expect(all[0]).toEqual([]);
    expect(isSourceStale(state, 'sessions')).toBe(false);
  });
});

describe('replays and duplicates', () => {
  it('an identical poll yields nothing, however many times', () => {
    const { all } = run([snap(['a']), snap(['a']), snap(['a']), snap(['a'])]);
    expect(all.flat()).toEqual([]);
  });
  it('a new session starts once; polling it again does not start it again', () => {
    const { all } = run([snap([]), snap(['x']), snap(['x']), snap(['x'])]);
    expect(types(all[1])).toEqual(['start:x']);
    expect(all[2]).toEqual([]);
    expect(all[3]).toEqual([]);
  });
  it('the same id and revision returning after a gap is a repeat, not a start', () => {
    const { all } = run([snap([]), snap(['x']), snap([]), snap(['x'])]);
    expect(types(all[1])).toEqual(['start:x']);
    expect(types(all[2])).toEqual(['stop:x']);
    expect(all[3]).toEqual([]);
  });
  it('a new revision of a known id is a change, not a start', () => {
    const { all } = run([snap(['x']), snap([['x', 'r2']])]);
    expect(types(all[1])).toEqual(['change:x']);
  });
  it('duplicate ids inside one snapshot count once', () => {
    const { all } = run([snap([]), snap(['x', 'x'])]);
    expect(types(all[1])).toEqual(['start:x']);
  });
  it('a remount reuses the same state, so nothing is announced again', () => {
    const first = run([snap([]), snap(['x'])]);
    const again = run([snap(['x'])], first.state); // a remounted view feeds the same list
    expect(again.all[0]).toEqual([]);
  });
  it('the seen store is bounded', () => {
    const steps = [snap([])];
    for (let i = 0; i < SEEN_MAX + 40; i++) steps.push(snap([`id${i}`]));
    const { state } = run(steps);
    expect(state.seen.length).toBeLessThanOrEqual(SEEN_MAX);
  });
});

describe('stale and recovered', () => {
  it('a failed refresh makes what was confirmed stale, once', () => {
    const { all, state } = run([snap(['a', 'b']), snap(['a', 'b'], { ok: false }), snap(['a', 'b'], { ok: false })]);
    expect(types(all[1]).sort()).toEqual(['stale:a', 'stale:b']);
    expect(all[2]).toEqual([]);
    expect(isSourceStale(state, 'sessions')).toBe(true);
  });
  it('recovery reconciles quietly: kept ones recover, gone ones stop unconfirmed, new ones are adopted without a start', () => {
    const { all } = run([snap(['a', 'b']), snap(['a', 'b'], { ok: false }), snap(['a', 'n'])]);
    expect(types(all[2]).sort()).toEqual(['recovered:a', 'stop:b']);
    const stop = all[2].find(t => t.type === 'stop');
    expect(stop && 'confirmed' in stop && stop.confirmed).toBe(false);
  });
  it('after recovery the adopted session does not start later either', () => {
    const { all } = run([snap(['a']), snap(['a'], { ok: false }), snap(['a', 'n']), snap(['a', 'n'])]);
    expect(all[3]).toEqual([]);
  });
});

describe('stop: absent is not done', () => {
  it('a session that leaves the list stops unconfirmed', () => {
    const { all } = run([snap(['a']), snap([])]);
    const t = all[1][0];
    expect(t).toMatchObject({ type: 'stop', id: 'a', confirmed: false });
  });
  it('only a confirmed terminal id is marked confirmed', () => {
    const { all } = run([snap(['a', 'b']), snap([], { terminalIds: ['a'] })]);
    const byId = Object.fromEntries(all[1].map(t => [t.id, t.type === 'stop' ? t.confirmed : null]));
    expect(byId).toEqual({ a: true, b: false });
  });
});

describe('progress advances only on real values', () => {
  it('no progress given, no advance', () => {
    const { all } = run([snap(['a']), snap([['a', 'r2']]), snap([['a', 'r3']])]);
    expect(all.flat().some(t => t.type === 'advance')).toBe(false);
  });
  it('a real increase advances; equal, lower and NaN do not', () => {
    const { all } = run([snap([['a', 'r1', 0.2]]), snap([['a', 'r1', 0.5]]), snap([['a', 'r1', 0.5]]), snap([['a', 'r1', 0.4]]), snap([['a', 'r1', NaN]])]);
    expect(all[1]).toEqual([{ type: 'advance', source: 'sessions', id: 'a', from: 0.2, to: 0.5 }]);
    expect(all[2]).toEqual([]);
    expect(all[3]).toEqual([]);
    expect(all[4]).toEqual([]);
  });
});

describe('sources are independent', () => {
  it('decisions and sessions keep separate baselines', () => {
    let state = initialActivityState;
    state = reduceActivity(state, snap(['s1'])).state;
    const d1 = reduceActivity(state, snap([], { source: 'decisions' }));
    expect(d1.transitions).toEqual([]); // decisions baseline, silent
    const d2 = reduceActivity(d1.state, snap(['d9'], { source: 'decisions' }));
    expect(d2.transitions).toEqual([{ type: 'start', source: 'decisions', id: 'd9', revision: 'r1' }]);
    expect(isSourceStale(d2.state, 'sessions')).toBe(false);
  });
});

describe('resetSource', () => {
  it('a reset source takes its next snapshot as a silent baseline again (a different chat opened)', () => {
    const first = run([snap(['a'], { source: 'tools' })]);
    const cleared = resetSource(first.state, 'tools');
    expect(isSeeded(cleared, 'tools')).toBe(false);
    const next = run([snap(['b'], { source: 'tools' })], cleared);
    expect(next.all[0]).toEqual([]);
  });
  it('tool calls start once and stop only when a terminal id confirms it', () => {
    const { all } = run([
      snap([], { source: 'tools' }),
      snap(['t1'], { source: 'tools' }),
      snap([], { source: 'tools', terminalIds: ['t1'] }),
    ]);
    expect(types(all[1])).toEqual(['start:t1']);
    expect(all[2]).toEqual([{ type: 'stop', source: 'tools', id: 't1', confirmed: true }]);
  });
});
