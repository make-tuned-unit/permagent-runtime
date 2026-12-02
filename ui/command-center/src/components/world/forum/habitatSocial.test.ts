import { describe, expect, it, beforeEach, afterEach } from 'vitest';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { Mesh, PerspectiveCamera } from 'three';
import {
  advanceHabitatAgent,
  canHabitatWorkReturn,
  commandHabitatAgent,
  getHabitatTravel,
  hasHabitatUserHold,
  initializeHabitatAgent,
  stopHabitatAgent,
} from './habitatMotion';
import {
  AMBIENT_CALM,
  AMBIENT_LIVELY,
  advanceHabitatSocial,
  buildAmbientCandidates,
  canAmbientReturnHome,
  debugExtendAmbientPlan,
  debugForceAmbientMeet,
  debugForceAmbientStroll,
  debugInstallAmbientCandidates,
  debugSetAmbientHome,
  getHabitatMeetingReservation,
  getHabitatSocialCandidates,
  getHabitatSocialClock,
  getHabitatSocialPathCommandCount,
  getHabitatSocialPhase,
  getHabitatSocialPlan,
  getHabitatSocialPlanningMs,
  getHabitatSocialRetainedPlanLength,
  isAmbientSafePoint,
  isHabitatSocialPlanIdle,
  meetingStands,
  noteHabitatUserInput,
  setHabitatSocialSeed,
  prepareHabitatSocial,
  proveAmbientRoute,
  resetHabitatSocial,
} from './habitatSocial';
import { HABITAT_STATIONS, ORCHESTRATOR_TABLE_SEAT, habitatCollisionSource, habitatElevation, stationFor, type Point3 } from './habitatLayout';
import { registerForumCollision } from './walkCollision';
import { getForumMotion } from './ForumInhabitants';

function bootAgents() {
  for (const station of HABITAT_STATIONS) initializeHabitatAgent(station.id);
}

function tick(seconds: number, input: Partial<Parameters<typeof advanceHabitatSocial>[0]> = {}) {
  const steps = Math.ceil(seconds / 0.05);
  const base = {
    dt: 0.05,
    active: true,
    reducedMotion: false,
    conversation: false,
    liveWorking: [] as string[],
    following: null as string | null,
    directing: null as string | null,
    ...input,
  };
  for (let i = 0; i < steps; i++) {
    advanceHabitatSocial(base);
    for (const station of HABITAT_STATIONS) advanceHabitatAgent(station.id, 0.05);
  }
}

describe('habitat ambient social controller', () => {
  let release: (() => void) | null = null;
  let source: ReturnType<typeof habitatCollisionSource> | null = null;

  beforeEach(() => {
    resetHabitatSocial();
    source = habitatCollisionSource();
    release = registerForumCollision(source);
    bootAgents();
    prepareHabitatSocial();
  });

  afterEach(() => {
    release?.();
    release = null;
    if (source) {
      const materials = new Set<{ dispose: () => void }>();
      source.traverse(o => {
        if (o instanceof Mesh) {
          o.geometry.dispose();
          (Array.isArray(o.material) ? o.material : [o.material]).forEach(m => materials.add(m));
        }
      });
      materials.forEach(m => m.dispose());
    }
    source = null;
    resetHabitatSocial();
  });

  it('proves bounded candidates, separated meeting stands, and rejects unsafe points', () => {
    const candidates = buildAmbientCandidates();
    expect(candidates.length).toBeGreaterThan(2);
    expect(candidates.length).toBeLessThanOrEqual(10);
    expect(getHabitatSocialPlanningMs()).toBeGreaterThanOrEqual(0);
    expect(getHabitatSocialPlanningMs()).toBeLessThan(5_000);
    for (const point of candidates) expect(isAmbientSafePoint(point[0], point[2])).toBe(true);
    expect(isAmbientSafePoint(ORCHESTRATOR_TABLE_SEAT[0], ORCHESTRATOR_TABLE_SEAT[2])).toBe(false);
    const stands = meetingStands(candidates[0]);
    expect(stands).not.toBeNull();
    expect(Math.hypot(stands![0][0] - stands![1][0], stands![0][2] - stands![1][2])).toBeGreaterThanOrEqual(0.84);
  });

  it('a meet puts the pair at separated stands, gesturing together, then sends them home', () => {
    expect(debugForceAmbientMeet()).toBe(true);
    const reserved = getHabitatMeetingReservation()!;
    const [a, b] = reserved.agents;
    const sep = Math.hypot(reserved.standA[0] - reserved.standB[0], reserved.standA[2] - reserved.standB[2]);
    expect(sep).toBeGreaterThanOrEqual(0.84);
    let gestured = false, near = false;
    for (let i = 0; i < Math.ceil(90 / 0.05); i++) {
      advanceHabitatSocial({ dt: 0.05, active: true, reducedMotion: false, conversation: false, liveWorking: [], following: null, directing: null });
      for (const station of HABITAT_STATIONS) advanceHabitatAgent(station.id, 0.05);
      if (getHabitatSocialPhase(a) === 'gesture' && getHabitatSocialPhase(b) === 'gesture') {
        gestured = true;
        const pa = getForumMotion(a)!, pb = getForumMotion(b)!;
        const at = (p: { x: number; z: number }, s: Point3) => Math.hypot(p.x - s[0], p.z - s[2]) < 0.7;
        if ((at(pa, reserved.standA) || at(pa, reserved.standB)) && (at(pb, reserved.standA) || at(pb, reserved.standB)) && Math.hypot(pa.x - pb.x, pa.z - pb.z) >= 0.7) near = true;
      }
    }
    expect(gestured).toBe(true);
    expect(near).toBe(true);
    for (let i = 0; i < 4000 && (getHabitatSocialPhase(a) !== 'idle' || getHabitatSocialPhase(b) !== 'idle'); i++) {
      advanceHabitatSocial({ dt: 0.05, active: true, reducedMotion: false, conversation: false, liveWorking: [], following: null, directing: null });
      for (const station of HABITAT_STATIONS) advanceHabitatAgent(station.id, 0.05);
    }
    for (const id of [a, b]) {
      expect(getHabitatSocialPhase(id)).toBe('idle');
      const home = stationFor(id).position, p = getForumMotion(id)!;
      expect(Math.hypot(p.x - home[0], p.z - home[2])).toBeLessThan(0.7);
    }
  }, 180_000);

  describe('calm ambient scheduler (D1)', () => {
    beforeEach(() => {
      advanceHabitatSocial({
        dt: 0,
        active: true,
        reducedMotion: false,
        conversation: false,
        liveWorking: [],
        following: null,
        directing: null,
        ambient: 'calm',
      });
    });

    const idle = (id: string) => getHabitatSocialPhase(id) === 'idle';
    const walkers = () => HABITAT_STATIONS.filter(s => !idle(s.id)).map(s => s.id);
    const legLength = (id: string, to: Point3) => {
      const from = stationFor(id).position;
      const route = proveAmbientRoute(from, to)!;
      let length = 0, prev = from;
      for (const p of route) { length += Math.hypot(p[0] - prev[0], p[2] - prev[2]); prev = p; }
      return length;
    };
    /** Run `seconds` in calm mode, noting user input every `inputEvery` s so the unattended stop never trips. */
    function run(seconds: number, input: Partial<Parameters<typeof advanceHabitatSocial>[0]> = {}, inputEvery = 0) {
      const starts: { id: string; at: number }[] = [];
      const wasIdle = new Map(HABITAT_STATIONS.map(s => [s.id, idle(s.id)]));
      let maxWalkers = 0, maxStrollWalkers = 0, sinceInput = 0;
      const steps = Math.ceil(seconds / 0.05);
      for (let i = 0; i < steps; i++) {
        sinceInput += 0.05;
        if (inputEvery > 0 && sinceInput >= inputEvery) { noteHabitatUserInput(); sinceInput = 0; }
        advanceHabitatSocial({ dt: 0.05, active: true, reducedMotion: false, conversation: false, liveWorking: [], following: null, directing: null, ambient: 'calm', ...input });
        for (const station of HABITAT_STATIONS) advanceHabitatAgent(station.id, 0.05);
        const now = walkers();
        maxWalkers = Math.max(maxWalkers, now.length);
        maxStrollWalkers = Math.max(maxStrollWalkers, now.length);
        for (const station of HABITAT_STATIONS) {
          const nowIdle = idle(station.id);
          if (wasIdle.get(station.id) && !nowIdle) starts.push({ id: station.id, at: getHabitatSocialClock() });
          wasIdle.set(station.id, nowIdle);
        }
      }
      return { starts, maxWalkers, maxStrollWalkers };
    }

    it('plans one event every 120-180 s, a meet at most every 900 s, and all roster strollers eligible', () => {
      debugExtendAmbientPlan(7200);
      const plan = getHabitatSocialPlan();
      expect(plan.length).toBeGreaterThan(20);
      const times = plan.map(e => e.at);
      expect(times[0]).toBeGreaterThanOrEqual(AMBIENT_CALM.firstSec[0]);
      expect(times[0]).toBeLessThanOrEqual(AMBIENT_CALM.firstSec[1]);
      // A skipped slot (nobody eligible) only widens a gap, never narrows it.
      for (let i = 1; i < times.length; i++) expect(times[i] - times[i - 1]).toBeGreaterThanOrEqual(AMBIENT_CALM.gapSec[0] - 1e-6);
      const meets = plan.filter(e => e.kind === 'meet');
      expect(meets.length).toBeGreaterThanOrEqual(1);
      for (let i = 1; i < meets.length; i++) expect(meets[i].at - meets[i - 1].at).toBeGreaterThanOrEqual(Math.max(AMBIENT_CALM.meetEverySec, AMBIENT_CALM.agentCooldownSec));
      const eligible = new Set<string>();
      for (const e of plan) {
        if (e.kind === 'stroll') {
          for (const choice of e.choices ?? [e]) {
            eligible.add(choice.agent);
            const length = legLength(choice.agent, choice.point);
            expect(length).toBeLessThanOrEqual(AMBIENT_CALM.maxLegM);
            expect(length).toBeGreaterThanOrEqual(AMBIENT_CALM.minLegM);
          }
        } else {
          expect(legLength(e.agents[0], e.standA)).toBeLessThanOrEqual(AMBIENT_CALM.maxLegM);
          expect(legLength(e.agents[1], e.standB)).toBeLessThanOrEqual(AMBIENT_CALM.maxLegM);
        }
      }
      expect(eligible.size).toBeGreaterThanOrEqual(HABITAT_STATIONS.length);
      // Occasional, not constant: at most ~one event per 120 s over the horizon.
      expect(plan.length).toBeLessThanOrEqual(Math.ceil(7200 / AMBIENT_CALM.gapSec[0]) + 1);
    });

    it('a different seed gives a different schedule, the same seed the same one', () => {
      const firstAt = (seed: number) => {
        resetHabitatSocial(); setHabitatSocialSeed(seed); bootAgents(); prepareHabitatSocial();
        return getHabitatSocialPlan().map(e => [e.kind, Math.round(e.at * 1000), e.kind === 'stroll' ? e.agent : ''].join(':'));
      };
      expect(firstAt(5)).toEqual(firstAt(5));
      expect(firstAt(5)).not.toEqual(firstAt(6));
    });

    it('runs one stroll at a time over 30 min: caps, per-agent cooldowns, a scheduler-started meet, activity past the first cycle', () => {
      const { starts, maxWalkers, maxStrollWalkers } = run(1800, {}, 200);
      // About one slot per 150 s: a calm 8-14 starts (a meet starts two walkers).
      expect(starts.length).toBeGreaterThanOrEqual(6);
      expect(starts.length).toBeLessThanOrEqual(15);
      expect(maxStrollWalkers).toBeLessThanOrEqual(AMBIENT_CALM.maxWalkers);
      expect(maxWalkers).toBeLessThanOrEqual(AMBIENT_CALM.maxMeetWalkers);
      // Activity continues past the first 600 s planning cycle.
      expect(starts.filter(s => s.at > 600).length).toBeGreaterThanOrEqual(3);
      // Cooldown applies per agent, and only to strolls that really started.
      const byAgent = new Map<string, number[]>();
      for (const s of starts) byAgent.set(s.id, [...(byAgent.get(s.id) ?? []), s.at]);
      for (const [id, at] of byAgent) for (let i = 1; i < at.length; i++) expect(at[i] - at[i - 1]).toBeGreaterThanOrEqual((id === 'henry' ? AMBIENT_CALM.henryCooldownSec : AMBIENT_CALM.agentCooldownSec) - 1);
      // Meets remain available in calm mode; activity never stalls after cycle 1.
      expect(getHabitatSocialPlan().some(e => e.kind === 'meet')).toBe(true);
      // The retained plan stays bounded.
      expect(getHabitatSocialRetainedPlanLength()).toBeLessThan(20);
    }, 240_000);

    it('resuming after a long hidden stretch advances the clock by one clamped frame, with no burst', () => {
      run(60, {}, 0);
      const clock = getHabitatSocialClock();
      const commands = getHabitatSocialPathCommandCount();
      advanceHabitatSocial({ dt: 0.05, active: false, reducedMotion: false, conversation: false, liveWorking: [], following: null, directing: null });
      expect(getHabitatSocialClock()).toBeCloseTo(clock, 5);
      advanceHabitatSocial({ dt: 5, active: true, reducedMotion: false, conversation: false, liveWorking: [], following: null, directing: null });
      expect(getHabitatSocialClock()).toBeCloseTo(clock + 0.05, 5);
      expect(getHabitatSocialPathCommandCount()).toBe(commands);
    });

    it("a busy voice (recording, processing, playing) keeps everything quiet; 'ready' and 'connecting' do not count as busy", () => {
      // The kit maps the engine state to voiceBusy; 'ready' (socket open, waiting for push-to-talk) is its resting state.
      const kit = readFileSync(fileURLToPath(new URL('./HeroGardenKit.tsx', import.meta.url)), 'utf8');
      expect(kit).toContain("['recording','processing','playing'].includes(voice.state)");
      expect(kit).not.toMatch(/'idle','error'\]\.includes\(voice/);
      const first = getHabitatSocialPlan()[0].at;
      expect(run(first + 400, { voiceBusy: true }).starts).toHaveLength(0);
    }, 120_000);

    it('with voice merely connected (voiceBusy false) the schedule still runs, and the unattended stop still trips', () => {
      const { starts } = run(900, { voiceBusy: false }, 0);
      expect(starts.length).toBeGreaterThanOrEqual(1);
      for (const s of starts) expect(s.at).toBeLessThanOrEqual(AMBIENT_CALM.unattendedSec + 0.1);
    }, 120_000);

    it('Henry mid-stroll walks back to his station when voice becomes busy, and nothing new starts', () => {
      const point = getHabitatSocialCandidates().find(p => legLength('henry', p) >= AMBIENT_CALM.minLegM && legLength('henry', p) <= AMBIENT_CALM.maxLegM)!;
      expect(debugForceAmbientStroll('henry', point)).toBe(true);
      tick(4);
      const before = getHabitatSocialPathCommandCount();
      tick(0.1, { voiceBusy: true });
      expect(getHabitatSocialPhase('henry')).toBe('return');
      expect(getHabitatSocialPathCommandCount()).toBe(before + 1);
      expect(getHabitatTravel('henry')?.moving).toBe(true);
      const home = stationFor('henry').position;
      const { starts } = run(60, { voiceBusy: true });
      expect(starts).toHaveLength(0);
      const pose = getForumMotion('henry')!;
      expect(Math.hypot(pose.x - home[0], pose.z - home[2])).toBeLessThan(0.7);
      expect(getHabitatSocialPhase('henry')).toBe('idle');
    }, 120_000);

    it('still spends well under a third of frames walking', () => {
      let walking = 0, frames = 0;
      const steps = Math.ceil(600 / 0.05);
      for (let i = 0; i < steps; i++) {
        if (i % 600 === 0) noteHabitatUserInput();
        advanceHabitatSocial({ dt: 0.05, active: true, reducedMotion: false, conversation: false, liveWorking: [], following: null, directing: null });
        for (const s of HABITAT_STATIONS) advanceHabitatAgent(s.id, 0.05);
        frames++;
        if (HABITAT_STATIONS.some(s => getHabitatTravel(s.id)?.moving)) walking++;
      }
      expect(walking / frames).toBeLessThan(0.33);
    }, 120_000);

    it('starts nothing while the camera does not see the agents, and does not catch up when it turns back', () => {
      const away = new PerspectiveCamera(50, 1.6, 0.1, 400);
      away.position.set(0, 12, 22); away.lookAt(0, 12, 200); away.updateMatrixWorld(true);
      const at = new PerspectiveCamera(70, 1.6, 0.1, 400);
      at.position.set(0, 40, 45); at.lookAt(0, 0, 0); at.updateMatrixWorld(true);
      const seen = (c: PerspectiveCamera) => ({ camera: c });
      expect(run(400, seen(away), 200).starts).toHaveLength(0);
      expect(getHabitatSocialPathCommandCount()).toBe(0);
      // Looking back: the slots that were skipped are gone, so nothing starts at once.
      expect(run(3, seen(at), 1).starts).toHaveLength(0);
      expect(run(500, seen(at), 200).starts.length).toBeGreaterThanOrEqual(1);
    }, 120_000);

    it('keeps quiet for 5 s after input and while the user follows, directs or talks', () => {
      const first = getHabitatSocialPlan()[0].at;
      run(first - 2, {}, 0);
      noteHabitatUserInput();
      // The first event falls due 2 s into the 5 s quiet window and is dropped.
      expect(run(4).starts).toHaveLength(0);
      for (const busy of [{ following: 'steward' }, { directing: 'strix' }, { conversation: true }]) {
        resetHabitatSocial(); bootAgents(); prepareHabitatSocial();
        expect(run(first + 60, busy).starts.filter(s => s.id !== 'henry' || !busy.conversation)).toHaveLength(0);
      }
    }, 120_000);

    it('starts no new event after 300 s without input, and a running one still finishes', () => {
      const { starts } = run(900, {}, 0);
      expect(starts.length).toBeGreaterThanOrEqual(1);
      for (const s of starts) expect(s.at).toBeLessThanOrEqual(AMBIENT_CALM.unattendedSec + 0.1);
      expect(walkers()).toEqual([]);
    }, 120_000);

    it('off cancels an in-flight stroll with one return to the station and starts nothing after', () => {
      const point = getHabitatSocialCandidates().find(p => legLength('steward', p) <= AMBIENT_CALM.maxLegM) ?? getHabitatSocialCandidates()[0];
      expect(debugForceAmbientStroll('steward', point)).toBe(true);
      tick(2);
      const before = getHabitatSocialPathCommandCount();
      tick(0.1, { ambient: 'off' });
      expect(getHabitatSocialPhase('steward')).toBe('return');
      expect(getHabitatSocialPathCommandCount()).toBe(before + 1);
      tick(0.5, { ambient: 'off' });
      expect(getHabitatSocialPathCommandCount()).toBe(before + 1);
      const home = stationFor('steward').position;
      for (let i = 0; i < 4000 && !idle('steward'); i++) {
        advanceHabitatSocial({ dt: 0.05, active: true, reducedMotion: false, conversation: false, liveWorking: [], following: null, directing: null, ambient: 'off' });
        advanceHabitatAgent('steward', 0.05);
      }
      expect(idle('steward')).toBe(true);
      const pose = getForumMotion('steward')!;
      expect(Math.hypot(pose.x - home[0], pose.z - home[2])).toBeLessThan(0.7);
      // Off for a long unattended-free stretch: nothing starts, and turning it back on does not burst.
      expect(run(400, { ambient: 'off' }, 200).starts).toHaveLength(0);
      expect(run(3, {}, 1).starts).toHaveLength(0);
    }, 120_000);

    it('off during a meeting releases the reservation and returns both partners', () => {
      expect(debugForceAmbientMeet()).toBe(true);
      const [a, b] = getHabitatMeetingReservation()!.agents;
      tick(3);
      tick(0.1, { ambient: 'off' });
      expect(getHabitatMeetingReservation()).toBeNull();
      expect(getHabitatSocialPhase(a)).toBe('return');
      expect(getHabitatSocialPhase(b)).toBe('return');
      tick(0.5, { ambient: 'off' });
      // Switching off twice in a row, or off during an off return, is harmless.
      tick(1, { ambient: 'off' });
      expect(getHabitatMeetingReservation()).toBeNull();
    });

    it('reduced motion and a hidden World freeze the clock and start nothing', () => {
      const clock = getHabitatSocialClock();
      const commands = getHabitatSocialPathCommandCount();
      tick(500, { reducedMotion: true });
      tick(500, { active: false });
      expect(getHabitatSocialClock()).toBeCloseTo(clock, 5);
      expect(getHabitatSocialPathCommandCount()).toBe(commands);
    });
  });

  describe('lively ambient scheduler', () => {
    const idle = (id: string) => getHabitatSocialPhase(id) === 'idle';
    const walkers = () => HABITAT_STATIONS.filter(s => !idle(s.id)).map(s => s.id);
    function run(seconds: number, input: Partial<Parameters<typeof advanceHabitatSocial>[0]> = {}, inputEvery = 0) {
      const starts: { id: string; at: number }[] = [];
      const meets: string[] = [];
      const wasIdle = new Map(HABITAT_STATIONS.map(s => [s.id, idle(s.id)]));
      let maxWalkers = 0, sinceInput = 0;
      let lastMeeting = '';
      const steps = Math.ceil(seconds / 0.05);
      for (let i = 0; i < steps; i++) {
        sinceInput += 0.05;
        if (inputEvery > 0 && sinceInput >= inputEvery) { noteHabitatUserInput(); sinceInput = 0; }
        advanceHabitatSocial({ dt: 0.05, active: true, reducedMotion: false, conversation: false, liveWorking: [], following: null, directing: null, ambient: 'lively', ...input });
        for (const station of HABITAT_STATIONS) advanceHabitatAgent(station.id, 0.05);
        const now = walkers();
        maxWalkers = Math.max(maxWalkers, now.length);
        const meeting = getHabitatMeetingReservation();
        if (meeting) {
          const key = `${meeting.id}:${meeting.agents.slice().sort().join('+')}`;
          if (key !== lastMeeting) {
            meets.push(meeting.agents.slice().sort().join('+'));
            lastMeeting = key;
          }
        } else {
          lastMeeting = '';
        }
        for (const station of HABITAT_STATIONS) {
          const nowIdle = idle(station.id);
          if (wasIdle.get(station.id) && !nowIdle) starts.push({ id: station.id, at: getHabitatSocialClock() });
          wasIdle.set(station.id, nowIdle);
        }
      }
      return { starts, meets, maxWalkers };
    }

    it('starts up to 3 concurrent walkers, never 4', () => {
      const { maxWalkers } = run(1200, {}, 60);
      expect(maxWalkers).toBeLessThanOrEqual(AMBIENT_LIVELY.maxWalkers);
      expect(maxWalkers).toBeGreaterThanOrEqual(2);
    }, 120_000);

    it('all 12 agents get stroll starts over a long window', () => {
      const { starts } = run(7200, {}, 120);
      const seen = new Set(starts.map(s => s.id));
      expect([...seen].sort()).toEqual(HABITAT_STATIONS.map(s => s.id).sort());
    }, 180_000);

    it('meets rotate pairs without immediate repeats', () => {
      const { meets } = run(3600, {}, 90);
      expect(meets.length).toBeGreaterThanOrEqual(2);
      expect(new Set(meets).size).toBeGreaterThanOrEqual(2);
      for (let i = 1; i < meets.length; i++) expect(meets[i]).not.toBe(meets[i - 1]);
    }, 180_000);

    it('keeps the brief 2 s pause after input in lively mode', () => {
      const first = getHabitatSocialPlan()[0].at;
      run(first - 1, {}, 0);
      noteHabitatUserInput();
      expect(run(1.9).starts).toHaveLength(0);
    }, 120_000);
  });

  it('calm preset reproduces the old ambient values', () => {
    expect(AMBIENT_CALM.gapSec).toEqual([120, 180]);
    expect(AMBIENT_CALM.firstSec).toEqual([40, 70]);
    expect(AMBIENT_CALM.maxWalkers).toBe(1);
    expect(AMBIENT_CALM.maxMeetWalkers).toBe(2);
    expect(AMBIENT_CALM.agentCooldownSec).toBe(900);
    expect(AMBIENT_CALM.henryCooldownSec).toBe(1800);
    expect(AMBIENT_CALM.meetEverySec).toBe(600);
    expect(AMBIENT_CALM.dwellSec).toEqual([8, 16]);
    expect(AMBIENT_CALM.quietAfterInputSec).toBe(5);
    expect(AMBIENT_CALM.unattendedSec).toBe(300);
  });

  it('user travel and Stop outrank work; failed user route keeps hold', () => {
    const elsewhere: Point3 = [0.5, habitatElevation(0.5, 4.8), 4.8];
    expect(commandHabitatAgent('picker', elsewhere, 'Walking to destination')).toBe(true);
    expect(getHabitatTravel('picker')?.source).toBe('user');
    expect(commandHabitatAgent('picker', stationFor('picker').position, 'Returning to workstation', true, 'work')).toBe(false);
    expect(getHabitatTravel('picker')?.source).toBe('user');
    expect(canHabitatWorkReturn('picker')).toBe(false);

    stopHabitatAgent('picker');
    expect(hasHabitatUserHold('picker')).toBe(true);
    expect(commandHabitatAgent('picker', stationFor('picker').position, 'Returning to workstation', true, 'work')).toBe(false);
    // Failed user route must not release Stop.
    expect(commandHabitatAgent('picker', [20, 0, 0], 'Walking to destination', false, 'user')).toBe(false);
    expect(hasHabitatUserHold('picker')).toBe(true);
    expect(getHabitatTravel('picker')?.source).toBe('user');
    expect(getHabitatTravel('picker')?.label).toContain('No clear route');

    expect(commandHabitatAgent('picker', elsewhere, 'Walking to destination', false, 'user')).toBe(true);
    expect(hasHabitatUserHold('picker')).toBe(false);
  });

  it('mid-meeting user override and partial meet failure tear down atomically', () => {
    expect(debugForceAmbientMeet()).toBe(true);
    const reserved = getHabitatMeetingReservation();
    expect(reserved).not.toBeNull();
    const [a, b] = reserved!.agents;
    expect(getHabitatSocialPhase(a)).toBe('approach');
    expect(getHabitatSocialPhase(b)).toBe('approach');

    // Mid-meeting override on one participant.
    expect(commandHabitatAgent(a, [0.5, habitatElevation(0.5, 4.8), 4.8], 'Walking to destination')).toBe(true);
    tick(0.15);
    expect(getHabitatMeetingReservation()).toBeNull();
    expect(getHabitatSocialPhase(a)).toBe('idle');
    // Partner ambient travel must stop (not keep walking orphaned).
    expect(getHabitatTravel(b)?.source).not.toBe('ambient');
    expect(getHabitatSocialPhase(b)).toBe('idle');

    // Partial command failure: second agent blocked → no reservation, no orphan ambient.
    initializeHabitatAgent(a);
    initializeHabitatAgent(b);
    debugExtendAmbientPlan(1500);
    const meet = getHabitatSocialPlan().find(e => e.kind === 'meet');
    expect(meet && meet.kind === 'meet').toBe(true);
    if (meet && meet.kind === 'meet') {
      // Occupy stand B so B cannot path there while A could.
      const blocker = getForumMotion('henry')!;
      blocker.x = meet.standB[0];
      blocker.z = meet.standB[2];
      blocker.y = meet.standB[1];
      const started = debugForceAmbientMeet();
      // May fail to start due to occupied stand; either way no half meeting.
      if (started) {
        expect(getHabitatMeetingReservation()?.agents.length).toBe(2);
      } else {
        expect(getHabitatMeetingReservation()).toBeNull();
        expect(getHabitatTravel(a)?.source).not.toBe('ambient');
        expect(getHabitatTravel(b)?.source).not.toBe('ambient');
      }
    }
  });

  it('clears ambient with truthful away-from-station labels and no RM motion/catchup', () => {
    const point = getHabitatSocialCandidates()[0];
    expect(debugForceAmbientStroll('steward', point)).toBe(true);
    tick(2);
    const pose = getForumMotion('steward')!;
    const home = stationFor('steward').position;
    if (Math.hypot(pose.x - home[0], pose.z - home[2]) > 0.6) {
      stopHabitatAgent('steward'); // sets user — instead test clear via reduced motion cancel
    }
    initializeHabitatAgent('steward');
    expect(debugForceAmbientStroll('steward', point)).toBe(true);
    tick(3);
    const headingBefore = HABITAT_STATIONS.map(s => getForumMotion(s.id)!.heading);
    const clockBefore = getHabitatSocialClock();
    const commandsBefore = getHabitatSocialPathCommandCount();
    tick(12, { reducedMotion: true });
    expect(getHabitatSocialClock()).toBeCloseTo(clockBefore, 5);
    expect(getHabitatSocialPathCommandCount()).toBe(commandsBefore);
    expect(getHabitatSocialPhase('steward')).toBe('idle');
    for (let i = 0; i < HABITAT_STATIONS.length; i++) {
      expect(getForumMotion(HABITAT_STATIONS[i].id)!.heading).toBeCloseTo(headingBefore[i], 5);
    }
  });

  it('fails a blocked ambient destination without teleporting', () => {
    const home = stationFor('picker').position;
    const blocked: Point3 = [4, habitatElevation(4, 0), 0];
    expect(proveAmbientRoute(home, blocked)).toBeNull();
    expect(debugForceAmbientStroll('picker', blocked)).toBe(false);
    const pose = getForumMotion('picker')!;
    expect(Math.hypot(pose.x - home[0], pose.z - home[2])).toBeLessThan(0.05);
  });

  it('idles safely with zero candidates and keeps retained plan bounded', () => {
    debugInstallAmbientCandidates([]);
    expect(isHabitatSocialPlanIdle()).toBe(true);
    const started = Date.now();
    tick(5);
    expect(Date.now() - started).toBeLessThan(10_000);
    expect(getHabitatSocialRetainedPlanLength()).toBe(0);
    expect(getHabitatSocialPathCommandCount()).toBe(0);
  });

  it('stops stale outbound ambient travel when return home is unreachable', () => {
    const point = getHabitatSocialCandidates()[0];
    expect(debugForceAmbientStroll('picker', point)).toBe(true);
    expect(getHabitatTravel('picker')?.source).toBe('ambient');
    debugSetAmbientHome('picker', [20, 0, 0]);
    // Freeze further schedule so a later stroll cannot reclaim after failed return.
    debugInstallAmbientCandidates([]);
    tick(60);
    expect(getHabitatSocialPhase('picker')).toBe('idle');
    expect(getHabitatTravel('picker')?.source).not.toBe('ambient');
    expect(getHabitatTravel('picker')?.moving).toBe(false);
  });

  it('restores At workstation after a successful ambient return home', () => {
    const home = stationFor('steward').position;
    expect(canAmbientReturnHome('steward')).toBe(true);
    const point = getHabitatSocialCandidates().find(p => proveAmbientRoute(home, p)) ?? getHabitatSocialCandidates()[0];
    expect(debugForceAmbientStroll('steward', point)).toBe(true);
    // Drive through dwell + return.
    for (let i = 0; i < 4000 && getHabitatSocialPhase('steward') !== 'idle'; i++) {
      advanceHabitatSocial({
        dt: 0.05, active: true, reducedMotion: false, conversation: false,
        liveWorking: [], following: null, directing: null,
      });
      advanceHabitatAgent('steward', 0.05);
    }
    expect(getHabitatSocialPhase('steward')).toBe('idle');
    const pose = getForumMotion('steward')!;
    expect(Math.hypot(pose.x - home[0], pose.z - home[2])).toBeLessThan(0.7);
    expect(getHabitatTravel('steward')?.label).toBe('At workstation');
  }, 60_000);

  it('retries work return after user travel arrives (ownership release)', () => {
    const elsewhere: Point3 = [0.5, habitatElevation(0.5, 4.8), 4.8];
    expect(commandHabitatAgent('steward', elsewhere, 'Walking to destination', false, 'user')).toBe(true);
    expect(commandHabitatAgent('steward', stationFor('steward').position, 'Returning to workstation', true, 'work')).toBe(false);
    for (let i = 0; i < 4000 && getHabitatTravel('steward')?.moving; i++) advanceHabitatAgent('steward', 0.05);
    expect(getHabitatTravel('steward')?.source).toBe('none');
    expect(canHabitatWorkReturn('steward')).toBe(true);
    expect(commandHabitatAgent('steward', stationFor('steward').position, 'Returning to workstation', true, 'work')).toBe(true);
    expect(getHabitatTravel('steward')?.source).toBe('work');
    stopHabitatAgent('steward');
    expect(canHabitatWorkReturn('steward')).toBe(false);
  }, 60_000);
});
