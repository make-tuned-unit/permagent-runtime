/**
 * L2 exit stall (native r34, Web Inspector timeline): the first click out of a
 * freshly entered World waited 0.6-1.6 s behind one React task. 77% of that
 * task's JS samples were HeroGardenAgents' mount effect proving ambient stroll
 * routes (prepareHabitatSocial -> buildAmbientCandidates/appendCycle -> A*).
 * These tests pin the invariant that is checkable here: a rendered World never
 * proves routes inside the mounting task or a frame; the work is split into
 * bounded background slices and still produces the same plan.
 */
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { findHabitatPath, findHabitatPathSteps } from './habitatMotion';
import {
  advanceHabitatSocial,
  debugInstallAmbientCandidates,
  AMBIENT_CALM,
  getHabitatSocialCandidates,
  getHabitatSocialClock,
  getHabitatSocialPlan,
  isHabitatSocialPlanning,
  prepareHabitatSocial,
  resetHabitatSocial,
  scheduleHabitatSocialPreparation,
  setHabitatSocialActive,
  setHabitatSocialSeed,
} from './habitatSocial';
import { stationFor, type Point3 } from './habitatLayout';

const frame = { dt: 0.05, active: true, reducedMotion: false, conversation: false, liveWorking: [] as string[], following: null, directing: null };

function finishBackgroundPlanning(): number {
  let tasks = 0;
  while (isHabitatSocialPlanning()) {
    vi.advanceTimersToNextTimer();
    tasks++;
    if (tasks > 100_000) throw new Error('background planning never finished');
  }
  return tasks;
}

describe('habitat social planning stays off the input path', () => {
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    resetHabitatSocial();
  });
  afterEach(() => {
    resetHabitatSocial();
    vi.useRealTimers();
  });

  it('switching calm to off does not defer cancellation behind a new planning job', () => {
    scheduleHabitatSocialPreparation();
    advanceHabitatSocial({ ...frame, ambient: 'calm' });
    finishBackgroundPlanning();
    advanceHabitatSocial({ ...frame, ambient: 'calm' });
    const before = getHabitatSocialClock();
    advanceHabitatSocial({ ...frame, ambient: 'off' });
    expect(isHabitatSocialPlanning()).toBe(false);
    expect(getHabitatSocialClock()).toBeGreaterThan(before);
  });

  it('a profile change schedules from the current clock, not the original mount', () => {
    // Advance without route work or agent activity, past the first planning window.
    debugInstallAmbientCandidates([]);
    for (let i = 0; i < 14_000; i++) advanceHabitatSocial({ ...frame, ambient: 'off' });
    const changedAt = getHabitatSocialClock();
    scheduleHabitatSocialPreparation();
    advanceHabitatSocial({ ...frame, ambient: 'calm' });
    finishBackgroundPlanning();
    const plan = getHabitatSocialPlan();
    expect(plan.length).toBeGreaterThan(0);
    expect(plan[0].at).toBeGreaterThanOrEqual(changedAt + AMBIENT_CALM.firstSec[0]);
    expect(plan[0].at).toBeLessThanOrEqual(changedAt + AMBIENT_CALM.firstSec[1]);
  });

  it('scheduling returns before any route is proven, and frames do not prove routes while it runs', () => {
    scheduleHabitatSocialPreparation();
    expect(isHabitatSocialPlanning()).toBe(true);
    // A frame during planning must not fall back to the synchronous planner.
    advanceHabitatSocial(frame);
    expect(isHabitatSocialPlanning()).toBe(true);
    expect(getHabitatSocialClock()).toBe(0);
    const tasks = finishBackgroundPlanning();
    // Split across several tasks rather than one monolithic block.
    expect(tasks).toBeGreaterThanOrEqual(3);
    advanceHabitatSocial(frame);
    expect(getHabitatSocialClock()).toBeGreaterThan(0);
  });

  it('background slices produce exactly the plan the synchronous planner proves', () => {
    setHabitatSocialSeed(7);
    prepareHabitatSocial();
    const syncCandidates = getHabitatSocialCandidates().map(p => [...p]);
    const syncPlan = JSON.parse(JSON.stringify(getHabitatSocialPlan()));
    resetHabitatSocial();
    setHabitatSocialSeed(7);
    scheduleHabitatSocialPreparation();
    finishBackgroundPlanning();
    expect(getHabitatSocialCandidates().map(p => [...p])).toEqual(syncCandidates);
    expect(JSON.parse(JSON.stringify(getHabitatSocialPlan()))).toEqual(syncPlan);
  });

  it('an off-screen World (socialActive false) pauses the planning timers and an on-screen one resumes them', () => {
    scheduleHabitatSocialPreparation();
    vi.advanceTimersToNextTimer();
    expect(vi.getTimerCount()).toBe(1);
    setHabitatSocialActive(false);
    expect(vi.getTimerCount()).toBe(0);
    expect(isHabitatSocialPlanning()).toBe(true);
    setHabitatSocialActive(true);
    expect(vi.getTimerCount()).toBe(1);
    finishBackgroundPlanning();
    expect(isHabitatSocialPlanning()).toBe(false);
  });

  describe('an interrupted first plan leaves the same plan as a clean one', () => {
    let clean: ReturnType<typeof getHabitatSocialPlan>;
    let total: number;

    function useSliceClock() {
      // Fixed 1 ms per read. Keep every 6 ms slice on the same nodes without
      // recording a Vitest mock call for each node across all twelve replays.
      let time = 0;
      vi.stubGlobal('performance', { now: () => ++time });
    }
    beforeAll(() => {
      vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
      useSliceClock();
      try {
        resetHabitatSocial();
        setHabitatSocialSeed(3);
        prepareHabitatSocial();
        clean = structuredClone(getHabitatSocialPlan());
        resetHabitatSocial();
        setHabitatSocialSeed(3);
        scheduleHabitatSocialPreparation();
        total = finishBackgroundPlanning();
        expect(total).toBeGreaterThan(12);
      } finally {
        resetHabitatSocial();
        vi.unstubAllGlobals();
        vi.useRealTimers();
      }
    });
    beforeEach(useSliceClock);
    afterEach(() => vi.unstubAllGlobals());

    it.each(Array.from({ length: 12 }, (_, i) => i + 1))('cancels and completes synchronously with %i tasks left', remaining => {
      setHabitatSocialSeed(3);
      scheduleHabitatSocialPreparation();
      for (let i = 0; i < total - remaining; i++) vi.advanceTimersToNextTimer();
      expect(isHabitatSocialPlanning()).toBe(true);
      // Asking early runs the synchronous fallback over the part-built slot chain.
      expect(getHabitatSocialPlan()).toEqual(clean);
    });
  });

  it('leaving the World cancels queued planning', () => {
    scheduleHabitatSocialPreparation();
    resetHabitatSocial();
    expect(isHabitatSocialPlanning()).toBe(false);
    expect(vi.getTimerCount()).toBe(0);
  });

  it('the stepped A* returns the synchronous route and yields between node expansions', () => {
    const from = stationFor('picker').position;
    const to: Point3 = stationFor('council').position;
    const steps = findHabitatPathSteps(from, to);
    let yields = 0;
    let result: Point3[] | null = null;
    for (;;) {
      const next = steps.next();
      if (next.done) { result = next.value; break; }
      yields++;
    }
    expect(result).toEqual(findHabitatPath(from, to));
    expect(yields).toBeGreaterThan(0);
  });

  it('the World tells the planner when its panel goes on or off screen', () => {
    const source = readFileSync(fileURLToPath(new URL('./HeroGardenKit.tsx', import.meta.url)), 'utf8');
    expect(source).toContain('setHabitatSocialActive(socialActive)');
  });

  it('the World mount schedules planning instead of running it synchronously', () => {
    const source = readFileSync(fileURLToPath(new URL('./HeroGardenKit.tsx', import.meta.url)), 'utf8');
    expect(source).toContain('scheduleHabitatSocialPreparation()');
    expect(source).not.toMatch(/\bprepareHabitatSocial\s*\(/);
  });
});
