import { HABITAT_DECOR, HABITAT_PLACES, HABITAT_STATIONS, ORCHESTRATOR_TABLE_SEAT, habitatElevation, habitatWalkable, onGardenBridge, stationFor, type Point3 } from './habitatLayout';
import { Frustum, Matrix4, Sphere, Vector3 } from 'three';
import { GARDEN_AGENT_SEATS } from './gardenLayout';
import { getForumMotion } from './ForumInhabitants';
import {
  clearAmbientHabitatTravel,
  commandHabitatAgent,
  findHabitatPath,
  findHabitatPathSteps,
  getHabitatTravel,
  hasHabitatUserHold,
  setHabitatHeadingTarget,
} from './habitatMotion';

export type SocialPhase = 'idle' | 'stroll' | 'dwell' | 'approach' | 'ready' | 'face' | 'gesture' | 'return';

export type SocialInput = {
  dt: number;
  /** When false (hidden World), freeze clock — no backlog catchup. */
  active: boolean;
  /** When true, freeze clock, cancel ambient paths, no heading motion. */
  reducedMotion: boolean;
  conversation: boolean;
  liveWorking: ReadonlySet<string> | readonly string[];
  following: string | null;
  directing: string | null;
  /** The voice engine is recording, processing or playing (not merely connected/'ready'): Henry returns to his station, and it counts as attention. */
  voiceBusy?: boolean;
  /** `lively` (default) runs frequent ambient motion, `calm` keeps the old capped cadence, `off` cancels in-flight events. */
  ambient?: 'lively' | 'calm' | 'off';
  /** The viewing camera, for the view-only rule. Absent (headless, tests) means every point counts as in view. */
  camera?: ViewCamera;
};

/** What the view test needs from a camera (a three Camera satisfies it). */
export type ViewCamera = { projectionMatrix: Matrix4; matrixWorldInverse: Matrix4 };

type AmbientTuning = {
  gapSec: readonly [number, number];
  firstSec: readonly [number, number];
  maxWalkers: number;
  maxMeetWalkers: number;
  agentCooldownSec: number;
  henryCooldownSec: number;
  meetEverySec: number;
  maxLegM: number;
  minLegM: number;
  dwellSec: readonly [number, number];
  viewMarginM: number;
  quietAfterInputSec: number;
  unattendedSec: number;
  staleSec: number;
};

/** Old "calm ambient, capped" profile kept for compatibility/testing. */
export const AMBIENT_CALM: AmbientTuning = {
  /** Gap between event starts (s), jittered with hashUnit. */
  gapSec: [120, 180],
  /** Delay before the first event (s). Not in the design; a calm opening rather than 2+ minutes of nothing. */
  firstSec: [40, 70],
  /** Walkers at once: one stroll, or the two of a meet. */
  maxWalkers: 1,
  maxMeetWalkers: 2,
  /** Per-agent cooldown between strolls (s). */
  agentCooldownSec: 900,
  henryCooldownSec: 1800,
  /** Minimum time between meets (s). */
  meetEverySec: 600,
  /** Longest proven path one way (m). */
  maxLegM: 10,
  /** Shortest stroll (m); an addition to the design: the station itself is a candidate and would burn a slot and a cooldown with no walk. */
  minLegM: 2,
  /** Dwell at the destination (s). Still, so it costs no shadow. */
  dwellSec: [8, 16],
  /** View-only: inflate the frustum test by this radius (m). */
  viewMarginM: 3,
  /** No event starts within this long after user input (s), or while the user is following, directing or talking. */
  quietAfterInputSec: 5,
  /** With no input for this long (s) no new event starts; the running one finishes. */
  unattendedSec: 300,
  /** A planned event this late (s) is dropped, never caught up. */
  staleSec: 10,
} as const;

/** Lively default profile: more concurrent movement, shorter gaps, and longer unattended allowance. */
export const AMBIENT_LIVELY: AmbientTuning = {
  gapSec: [30, 60],
  firstSec: [8, 20],
  maxWalkers: 3,
  maxMeetWalkers: 2,
  agentCooldownSec: 240,
  henryCooldownSec: 420,
  meetEverySec: 180,
  maxLegM: 10,
  minLegM: 2,
  dwellSec: [6, 14],
  viewMarginM: 3,
  quietAfterInputSec: 2,
  unattendedSec: 1800,
  staleSec: 10,
} as const;

/** Default ambient profile for this World pass. */
export const AMBIENT = AMBIENT_LIVELY;

type AgentSocial = {
  id: string;
  phase: SocialPhase;
  phaseUntil: number;
  partnerId: string | null;
  meetingId: string | null;
  target: Point3 | null;
  home: Point3;
  replans: number;
};

type MeetingReservation = {
  id: string;
  slot: Point3;
  standA: Point3;
  standB: Point3;
  agents: [string, string];
  until: number;
};

/** `agent`/`point` is the first choice; `choices` lists every eligible stroller in rotation order, so a slot whose first
 *  choice is in cooldown, busy or out of view can fall to the next one instead of being wasted. */
type PlannedStroll = { kind: 'stroll'; agent: string; at: number; point: Point3; choices?: { agent: string; point: Point3 }[] };
type PlannedMeet = { kind: 'meet'; agents: [string, string]; at: number; slot: Point3; standA: Point3; standB: Point3 };
type Planned = PlannedStroll | PlannedMeet;

const FACE_SEC = 2.2;
const GESTURE_SEC = 3.4;
const MEET_TIMEOUT = 55;
const RETURN_TIMEOUT = 70;
const CYCLE_SEC = 600;
const MAX_CANDIDATES = 10;
const STAND_SEPARATION = 0.84;
const RETURN_LABEL = 'Returning to station';
const STROLL_LABEL = 'Strolling';
const MEET_LABEL = 'Meeting briefly';
/** Every roster agent can stroll (rotation enforces fairness). */
const STROLLERS = HABITAT_STATIONS.map(station => station.id);
const MEET_PAIRS: [string, string][] = [
  ['reader', 'council'],
  ['librarian', 'reader'],
  ['steward', 'polybot'],
  ['forecaster', 'financier'],
  ['strix', 'watcher'],
  ['picker', 'growth_measurement'],
  ['henry', 'reader'],
  ['henry', 'librarian'],
  ['henry', 'steward'],
];
/** Extra proven spots within a short walk of a station, for agents whose station is far from every shared candidate
 *  (picker and polybot are 11+ m from the nearest one). Each is path-proven against the leg limits at plan time. */
const LOCAL_SPOTS: Record<string, [number, number][]> = {
  financier: [[-9, -2], [-12, -5]],
  picker: [[-6, 6], [-12, 3]],
  polybot: [[7, 4], [8, 2]],
};

let clock = 0;
let pathCommands = 0;
let candidates: Point3[] = [];
let plan: Planned[] = [];
let planCursor = 0;
let cycleIndex = 0;
let planningMs = 0;
/** True once a zero-candidate (or persistently empty) plan is known — never spin append. */
let planIdle = false;
const agents = new Map<string, AgentSocial>();
let reservation: MeetingReservation | null = null;
let ready = false;
/** Plan-time chain: event times run on across planning cycles. */
let planOrigin = 0;
let slotCursor = 0;
let slotCount = 0;
let rotation = 0;
let lastPlannedMeet = 0;
let meetRotation = 0;
let lastMeetPairIndex = -1;
let lastStartedMeetPair = '';
let ambientLevel: 'lively' | 'calm' = 'lively';
let ambient: AmbientTuning = AMBIENT_LIVELY;
/** Per-mount seed: a rendered World draws one at mount so the schedule differs between loads. Tests pin it. */
let seed = 0;
let seedPinned = false;
/** The World panel is on screen (HeroGardenAgents `socialActive`). False pauses planning like a hidden page. */
let appActive = true;
function resetPlanChain() {
  planOrigin = clock;
  slotCursor = planOrigin; slotCount = 0; rotation = 0; lastPlannedMeet = planOrigin; meetRotation = 0; lastMeetPairIndex = -1;
}
/** Pin the schedule seed (tests, receipts). Without it a rendered World picks a random one per mount. */
export function setHabitatSocialSeed(value: number): void {
  seed = value | 0;
  seedPinned = true;
}
/** Proven one-way path length (m) per `from>to`, or null when unreachable. Cleared with the plan. */
const legCache = new Map<string, number | null>();
/** Run-time state: when each agent last started a stroll, and the last input on the social clock. */
const lastStrollStart = new Map<string, number>();
let lastInputAt = 0;
let inputSeen = false;
let offApplied = false;
let jobPaused = false;
let listening = false;
/** Set once a mounted World asks for background planning: from then on the
 *  route proving runs in bounded slices instead of inside a frame or effect. */
let sliced = false;
/** The one background planning job (initial plan or the next cycle). */
let job: { steps: Generator<void, void, void>; timer: ReturnType<typeof setTimeout> | null; run: () => void } | null = null;
/** Main-thread budget per background slice. Native WebKit ran the whole
 *  initial plan (~0.4-1.6 s) as one task right after World mounted, which is
 *  what blocked the first click out of the World (r34 exit stall). */
export const HABITAT_SOCIAL_SLICE_MS = 6;

type Steps<T> = Generator<void, T, void>;
function drain<T>(steps: Steps<T>): T {
  for (;;) {
    const next = steps.next();
    if (next.done) return next.value;
  }
}
function now(): number {
  return typeof performance !== 'undefined' ? performance.now() : Date.now();
}

function hashUnit(id: string, salt: number): number {
  let h = (salt + seed * 7919) | 0;
  for (let i = 0; i < id.length; i++) h = Math.imul(h ^ id.charCodeAt(i), 16777619);
  return ((h >>> 0) % 10_000) / 10_000;
}

function elevate(x: number, z: number): Point3 {
  return [x, habitatElevation(x, z), z];
}

/** Reject bridge choke points, water court, and the conversation seat. */
export function isAmbientSafePoint(x: number, z: number): boolean {
  if (onGardenBridge(x, z)) return false;
  if (!habitatWalkable(x, z, 0.5)) return false;
  if (Math.abs(x - 4) < 2.35 && z > -9.6 && z < -0.35) return false;
  if (Math.hypot(x - ORCHESTRATOR_TABLE_SEAT[0], z - ORCHESTRATOR_TABLE_SEAT[2]) < 1.15) return false;
  return true;
}

export function proveAmbientRoute(from: Point3, to: Point3, occupied: readonly Point3[] = []): Point3[] | null {
  if (!isAmbientSafePoint(to[0], to[2])) return null;
  return findHabitatPath(from, to, occupied);
}

function* proveAmbientRouteSteps(from: Point3, to: Point3): Steps<Point3[] | null> {
  if (!isAmbientSafePoint(to[0], to[2])) return null;
  return yield* findHabitatPathSteps(from, to);
}

function rawCandidatePool(): Point3[] {
  const points: Point3[] = [];
  const push = (x: number, z: number) => {
    if (!isAmbientSafePoint(x, z)) return;
    points.push(elevate(x, z));
  };
  push(0.5, 4.8);
  for (const place of HABITAT_PLACES) {
    if (place.id === 'commons') continue;
    push(place.position[0], place.position[2] + 1.55);
  }
  for (const decor of HABITAT_DECOR) {
    if (decor.asset !== 'bench') continue;
    const hx = Math.cos(decor.heading), hz = Math.sin(decor.heading);
    push(decor.position[0] + hz * 1.25, decor.position[2] + hx * 1.25);
  }
  // Prefer a few lane seats; skip dense GARDEN_AGENT_SEATS to bound A* cost.
  for (const seat of GARDEN_AGENT_SEATS.slice(0, 4)) push(seat[0], seat[2]);
  for (const [x, z] of [[-7.2, 6.2], [8.2, 5.5], [-2.4, -14.2], [5.5, -14.5]] as [number, number][]) {
    push(x, z);
  }
  return points;
}

function uniquePoints(points: Point3[]): Point3[] {
  const seen = new Set<string>();
  const out: Point3[] = [];
  for (const p of points) {
    const k = `${p[0].toFixed(2)},${p[2].toFixed(2)}`;
    if (seen.has(k)) continue;
    seen.add(k);
    out.push(p);
  }
  return out;
}

/** Build a bounded set of path-proven ambient destinations. */
export function buildAmbientCandidates(): Point3[] {
  return drain(ambientCandidateSteps());
}

function* ambientCandidateSteps(): Steps<Point3[]> {
  const pool = uniquePoints(rawCandidatePool());
  const proven: Point3[] = [];
  const probes = [stationFor('picker'), stationFor('steward'), stationFor('henry'), stationFor('council')];
  for (const point of pool) {
    if (proven.length >= MAX_CANDIDATES) break;
    let reaches = 0;
    for (const station of probes) {
      if (yield* proveAmbientRouteSteps(station.position, point)) reaches++;
      if (reaches >= 2) break;
    }
    if (reaches >= 2) proven.push(point);
  }
  return proven;
}

/** Distinct meeting stands with >= STAND_SEPARATION; null if impossible. */
export function meetingStands(slot: Point3): [Point3, Point3] | null {
  const offsets: [number, number][] = [
    [-0.7, 0.2], [0.7, -0.2],
    [-0.9, 0], [0.9, 0],
    [0, -0.9], [0, 0.9],
  ];
  for (let i = 0; i < offsets.length; i++) {
    for (let j = i + 1; j < offsets.length; j++) {
      const a = elevate(slot[0] + offsets[i][0], slot[2] + offsets[i][1]);
      const b = elevate(slot[0] + offsets[j][0], slot[2] + offsets[j][1]);
      if (!isAmbientSafePoint(a[0], a[2]) || !isAmbientSafePoint(b[0], b[2])) continue;
      if (Math.hypot(a[0] - b[0], a[2] - b[2]) < STAND_SEPARATION) continue;
      return [a, b];
    }
  }
  return null;
}

function pathLength(from: Point3, route: readonly Point3[]): number {
  let length = 0, prev = from;
  for (const p of route) { length += Math.hypot(p[0] - prev[0], p[2] - prev[2]); prev = p; }
  return length;
}

/** True when the proven one-way path from `from` to `to` is within maxLegM (path length cached per pair). */
function* legWithinLimit(from: Point3, to: Point3, minM = 0): Steps<boolean> {
  const straight = Math.hypot(to[0] - from[0], to[2] - from[2]);
  // A path is never shorter than the straight line, so far points need no search.
  if (straight > ambient.maxLegM || straight < minM) return false;
  const key = `${from[0].toFixed(2)},${from[2].toFixed(2)}>${to[0].toFixed(2)},${to[2].toFixed(2)}`;
  if (!legCache.has(key)) {
    const route = yield* proveAmbientRouteSteps(from, to);
    legCache.set(key, route ? pathLength(from, route) : null);
  }
  const length = legCache.get(key);
  return length != null && length <= ambient.maxLegM && length >= minM;
}

function cooldownSec(id: string): number {
  return id === 'henry' ? ambient.henryCooldownSec : ambient.agentCooldownSec;
}

/** The first rotating meeting pair/slot whose two stands are both within the leg limit of their agents' stations. */
function* findMeetSteps(points: readonly Point3[], at: number): Steps<PlannedMeet | null> {
  for (let offset = 0; offset < MEET_PAIRS.length; offset++) {
    const pairIndex = (meetRotation + offset) % MEET_PAIRS.length;
    if (MEET_PAIRS.length > 1 && pairIndex === lastMeetPairIndex) continue;
    const pair = MEET_PAIRS[pairIndex];
    for (const point of points) {
      const stands = meetingStands(point);
      if (!stands) continue;
      const [sa, sb] = stands;
      const assignments: [[string, string], Point3, Point3][] = [
        [pair, sa, sb],
        [[pair[1], pair[0]], sb, sa],
      ];
      for (const [agentsPair, standA, standB] of assignments) {
        if (!(yield* legWithinLimit(stationFor(agentsPair[0]).position, standA))) continue;
        if (!(yield* legWithinLimit(stationFor(agentsPair[1]).position, standB))) continue;
        meetRotation = (pairIndex + 1) % MEET_PAIRS.length;
        lastMeetPairIndex = pairIndex;
        return { kind: 'meet', agents: agentsPair, at, slot: point, standA, standB };
      }
    }
  }
  return null;
}

function appendCycle(points: Point3[], index: number): Planned[] {
  return drain(appendCycleSteps(points, index));
}

/**
 * Plans the events that start inside planning window `index` (CYCLE_SEC long): one every 120-180 s, a meet at most
 * every 900 s, a stroll otherwise. A stroll slot lists every stroller (rotating first choice) with a destination
 * within 2-10 m of proven path; the run-time gates pick among them.
 */
function* appendCycleSteps(points: Point3[], index: number): Steps<Planned[]> {
  if (points.length === 0) return [];
  const end = planOrigin + (index + 1) * CYCLE_SEC;
  const events: Planned[] = [];
  for (;;) {
    if (slotCount === 0) slotCursor = planOrigin + ambient.firstSec[0] + hashUnit('first', 3) * (ambient.firstSec[1] - ambient.firstSec[0]);
    if (slotCursor >= end) break;
    const at = slotCursor, n = slotCount++;
    slotCursor += ambient.gapSec[0] + hashUnit('gap', 17 + n) * (ambient.gapSec[1] - ambient.gapSec[0]);
    // The meet pair obey the per-agent cooldown too, so a meet is never closer than max(meetEvery, cooldown).
    if (at - lastPlannedMeet >= Math.max(ambient.meetEverySec, ambient.agentCooldownSec)) {
      const meet = yield* findMeetSteps(points, at);
      if (meet) {
        events.push(meet);
        lastPlannedMeet = at;
        continue;
      }
    }
    // Cooldowns are enforced when the slot runs (and charged only when a stroll really starts), so a slot that is
    // dropped for view, input or a busy agent costs nobody their turn.
    const choices: { agent: string; point: Point3 }[] = [];
    let firstK = -1;
    for (let k = 0; k < STROLLERS.length; k++) {
      const id = STROLLERS[(rotation + k) % STROLLERS.length];
      const home = stationFor(id).position;
      const pool = [...points, ...(LOCAL_SPOTS[id] ?? []).map(([x, z]) => elevate(x, z))];
      const first = Math.floor(hashUnit(id, 29 + n) * pool.length);
      for (let j = 0; j < pool.length; j++) {
        const point = pool[(first + j) % pool.length];
        if (!isAmbientSafePoint(point[0], point[2])) continue;
        if (!(yield* legWithinLimit(home, point, ambient.minLegM))) continue;
        if (firstK < 0) firstK = k;
        choices.push({ agent: id, point });
        break;
      }
    }
    if (choices.length === 0) continue;
    rotation = (rotation + firstK + 1) % STROLLERS.length;
    events.push({ kind: 'stroll', agent: choices[0].agent, at, point: choices[0].point, choices });
  }
  return events.sort((x, y) => x.at - y.at);
}

function ensureAgents() {
  for (const station of HABITAT_STATIONS) {
    if (agents.has(station.id)) continue;
    agents.set(station.id, {
      id: station.id,
      phase: 'idle',
      phaseUntil: 0,
      partnerId: null,
      meetingId: null,
      target: null,
      home: [...station.position] as Point3,
      replans: 0,
    });
  }
}

function* initialPlanSteps(): Steps<void> {
  // A fresh first cycle starts the slot chain over, even if an earlier first cycle was interrupted part way.
  resetPlanChain();
  const nextCandidates = yield* ambientCandidateSteps();
  const nextPlan = yield* appendCycleSteps(nextCandidates, 0);
  candidates = nextCandidates;
  plan = nextPlan;
  planCursor = 0;
  cycleIndex = 1;
  planIdle = candidates.length === 0;
  ready = true;
}

function cancelPlanningJob() {
  if (job?.timer != null) clearTimeout(job.timer);
  job = null;
}

/** Run `steps` in bounded slices on later tasks, so no single task holds the
 *  main thread for more than about one slice plus one A* node expansion. */
function startPlanningJob(steps: Steps<void>, measure: boolean) {
  const current: NonNullable<typeof job> = { steps, timer: null, run: () => undefined };
  const run = () => {
    if (job !== current) return;
    current.timer = null;
    if (jobPaused) return;
    const sliceStart = now();
    for (;;) {
      if (current.steps.next().done) {
        if (measure) planningMs += now() - sliceStart;
        job = null;
        return;
      }
      if (now() - sliceStart >= HABITAT_SOCIAL_SLICE_MS) break;
    }
    if (measure) planningMs += now() - sliceStart;
    current.timer = setTimeout(run, 0);
  };
  current.run = run;
  job = current;
  if (!jobPaused) current.timer = setTimeout(run, 0);
}

/** Hidden World: the planning timers stop (they would otherwise tick on setTimeout regardless) and resume on return. */
function setPlanningPaused(paused: boolean) {
  if (jobPaused === paused) return;
  jobPaused = paused;
  if (!job) return;
  if (paused) {
    if (job.timer != null) clearTimeout(job.timer);
    job.timer = null;
  } else if (job.timer == null) {
    job.timer = setTimeout(job.run, 0);
  }
}

/** Last user input, dated on the social clock at the next tick. Called by the window listeners and by tests. */
export function noteHabitatUserInput(): void {
  inputSeen = true;
}
const onUserInput = () => { inputSeen = true; };
const pageHidden = () => typeof document !== 'undefined' && document.hidden;
/** Planning timers run only while the World panel is on screen AND the page is visible. */
const syncPlanningPause = () => setPlanningPaused(!appActive || pageHidden());
const onVisibility = syncPlanningPause;

/** The World panel went on or off screen. The frame loop stops then, so no frame can say so itself. */
export function setHabitatSocialActive(active: boolean): void {
  appActive = active;
  syncPlanningPause();
}
const INPUT_EVENTS = ['pointerdown', 'pointermove', 'keydown', 'wheel', 'touchstart'] as const;

function installListeners() {
  if (listening || typeof window === 'undefined') return;
  listening = true;
  // Capture: ForumView and HudShell stop propagation on capture, so a bubble listener never sees Escape and friends.
  for (const name of INPUT_EVENTS) window.addEventListener(name, onUserInput, { capture: true, passive: true });
  if (typeof document !== 'undefined') document.addEventListener('visibilitychange', onVisibility);
}
function removeListeners() {
  if (!listening || typeof window === 'undefined') return;
  listening = false;
  for (const name of INPUT_EVENTS) window.removeEventListener(name, onUserInput, { capture: true });
  if (typeof document !== 'undefined') document.removeEventListener('visibilitychange', onVisibility);
}

/**
 * Mount-time entry point for a rendered World. Agents exist immediately (idle
 * at their stations); the route-proven ambient plan is built in the background
 * and ambient life starts once it is ready. Never blocks the calling task.
 */
export function scheduleHabitatSocialPreparation(): void {
  sliced = true;
  installListeners();
  syncPlanningPause();
  ensureAgents();
  if (ready || job) return;
  // One draw per mount, when the plan job starts (not on every frame that finds the plan not ready yet).
  if (!seedPinned) seed = Math.floor(Math.random() * 1_000_000);
  planningMs = 0;
  startPlanningJob(initialPlanSteps(), true);
}

/** True while background planning has work queued (test/diagnostic seam). */
export function isHabitatSocialPlanning(): boolean {
  return job !== null;
}

/** Synchronous candidate/plan prep for getters, tests and headless callers.
 *  A rendered World uses scheduleHabitatSocialPreparation instead. */
export function prepareHabitatSocial(): number {
  if (ready) return planningMs;
  cancelPlanningJob();
  const started = now();
  ensureAgents();
  drain(initialPlanSteps());
  planningMs = now() - started;
  return planningMs;
}

function pruneConsumedPlan() {
  if (planCursor <= 0) return;
  plan = plan.slice(planCursor);
  planCursor = 0;
}

/** At most one bounded append per tick. Empty candidates → idle; never while-spin. */
function ensurePlanAhead() {
  if (!ready) prepareHabitatSocial();
  pruneConsumedPlan();
  if (planIdle) return;
  if (candidates.length === 0) {
    planIdle = true;
    return;
  }
  const horizon = clock + CYCLE_SEC * 0.5;
  if (plan.length > 0 && plan[plan.length - 1].at >= horizon) return;
  if (sliced) {
    // A rendered World proves the next cycle's routes in the background too;
    // the horizon leaves half a cycle of already-planned events meanwhile.
    if (job) return;
    const index = cycleIndex++;
    startPlanningJob((function* () {
      const next = yield* appendCycleSteps(candidates, index);
      if (next.length === 0) return;
      plan.push(...next);
      plan.sort((a, b) => a.at - b.at);
    })(), false);
    return;
  }
  const next = appendCycle(candidates, cycleIndex++);
  if (next.length === 0) {
    // No valid events this cycle — idle rather than retrying forever in one frame.
    // Future ticks may still try later cycle indices only via a single append each.
    return;
  }
  plan.push(...next);
  plan.sort((a, b) => a.at - b.at);
}

function workingSet(input: SocialInput): Set<string> {
  return input.liveWorking instanceof Set ? input.liveWorking : new Set(input.liveWorking);
}

function isPreempted(id: string, input: SocialInput, working: Set<string>): boolean {
  if (hasHabitatUserHold(id)) return true;
  if (input.following === id || input.directing === id) return true;
  if (input.conversation && id === 'henry') return true;
  if (working.has(id)) return true;
  const travel = getHabitatTravel(id);
  if (travel && (travel.source === 'user' || travel.source === 'work')) return true;
  return false;
}

function clearAmbientPose(id: string) {
  const motion = getForumMotion(id);
  if (motion) motion.engaged = 'none';
}

function resetAgent(social: AgentSocial) {
  social.phase = 'idle';
  social.phaseUntil = 0;
  social.partnerId = null;
  social.meetingId = null;
  social.target = null;
  social.replans = 0;
  clearAmbientPose(social.id);
}

function stopAmbientTravelOnly(id: string) {
  clearAmbientHabitatTravel(id);
}

/** Atomic meeting teardown: reset both agents and stop only ambient-owned routes. */
function releaseMeeting(meetingId: string | null, stopTravel: boolean) {
  if (!meetingId) return;
  const res = reservation && reservation.id === meetingId ? reservation : null;
  const pair = res?.agents ?? [...agents.values()].filter(a => a.meetingId === meetingId).map(a => a.id);
  if (reservation && reservation.id === meetingId) reservation = null;
  for (const id of pair) {
    const social = agents.get(id);
    if (!social) continue;
    if (stopTravel) stopAmbientTravelOnly(id);
    if (social.meetingId === meetingId || social.phase !== 'idle') resetAgent(social);
  }
}

function cancelAmbient(id: string, stopTravel: boolean) {
  const social = agents.get(id);
  if (!social) {
    if (stopTravel) stopAmbientTravelOnly(id);
    clearAmbientPose(id);
    return;
  }
  if (social.meetingId) {
    releaseMeeting(social.meetingId, stopTravel);
    // Partner teardown handled; ensure this id's ambient travel cleared if still ambient.
    if (stopTravel) stopAmbientTravelOnly(id);
    if (social.phase !== 'idle') resetAgent(social);
    return;
  }
  if (stopTravel) stopAmbientTravelOnly(id);
  if (social.phase !== 'idle') resetAgent(social);
  else clearAmbientPose(id);
}

function issueAmbient(id: string, to: Point3, label: string): boolean {
  if (!isAmbientSafePoint(to[0], to[2])) return false;
  const ok = commandHabitatAgent(id, to, label, false, 'ambient');
  if (ok) pathCommands++;
  return ok;
}

/** Station homes are intentional return endpoints — skip stroll safety filter; mark workArrival for label. */
function issueAmbientReturn(id: string, home: Point3): boolean {
  const ok = commandHabitatAgent(id, home, RETURN_LABEL, true, 'ambient');
  if (ok) pathCommands++;
  return ok;
}

/** True when a station return destination is path-reachable from the agent (not stroll-filtered). */
export function canAmbientReturnHome(id: string): boolean {
  const motion = getForumMotion(id);
  const home = stationFor(id).position;
  if (!motion) return false;
  return !!findHabitatPath([motion.x, motion.y, motion.z], home);
}

function easeFacePartner(id: string, partnerId: string) {
  const motion = getForumMotion(id);
  const partner = getForumMotion(partnerId);
  if (!motion || !partner) return;
  // The heading is never assigned here: the stationary agent turns toward this target in habitatMotion.
  setHabitatHeadingTarget(id, Math.atan2(partner.x - motion.x, partner.z - motion.z));
  motion.engaged = 'standing';
}

function arrivedOrIdle(id: string): boolean {
  return !getHabitatTravel(id)?.moving;
}

function near(id: string, point: Point3, radius = 0.55): boolean {
  const motion = getForumMotion(id);
  if (!motion) return false;
  return Math.hypot(motion.x - point[0], motion.z - point[2]) < radius;
}

function partnerReady(partnerId: string | null): boolean {
  if (!partnerId) return false;
  const partner = agents.get(partnerId);
  return !!partner && (partner.phase === 'ready' || partner.phase === 'face' || partner.phase === 'gesture');
}

function startStroll(id: string, point: Point3) {
  const social = agents.get(id);
  if (!social || social.phase !== 'idle') return;
  if (!issueAmbient(id, point, STROLL_LABEL)) return;
  social.phase = 'stroll';
  social.target = point;
  social.phaseUntil = clock + 55;
  social.replans = 0;
}

function startMeet(event: PlannedMeet) {
  if (reservation) return false;
  const [a, b] = event.agents;
  const socialA = agents.get(a), socialB = agents.get(b);
  if (!socialA || !socialB || socialA.phase !== 'idle' || socialB.phase !== 'idle') return false;
  if (Math.hypot(event.standA[0] - event.standB[0], event.standA[2] - event.standB[2]) < STAND_SEPARATION) return false;

  const goA = issueAmbient(a, event.standA, MEET_LABEL);
  const goB = issueAmbient(b, event.standB, MEET_LABEL);
  if (!goA || !goB) {
    // Atomic rollback — only ambient-owned routes are cleared.
    if (goA) stopAmbientTravelOnly(a);
    if (goB) stopAmbientTravelOnly(b);
    resetAgent(socialA);
    resetAgent(socialB);
    return false;
  }
  const id = `meet:${a}:${b}:${Math.floor(event.at)}`;
  reservation = { id, slot: event.slot, standA: event.standA, standB: event.standB, agents: [a, b], until: clock + MEET_TIMEOUT };
  for (const [social, stand, partner] of [[socialA, event.standA, b], [socialB, event.standB, a]] as const) {
    social.phase = 'approach';
    social.target = stand;
    social.partnerId = partner;
    social.meetingId = id;
    social.phaseUntil = reservation.until;
    social.replans = 0;
  }
  return true;
}

function beginReturn(social: AgentSocial) {
  const meetingId = social.meetingId;
  clearAmbientPose(social.id);
  social.partnerId = null;
  social.meetingId = null;
  social.target = social.home;
  social.phase = 'return';
  social.phaseUntil = clock + RETURN_TIMEOUT;
  social.replans = 0;
  if (meetingId && reservation?.id === meetingId) {
    // Leaving the meeting releases the reservation; partner continues independently to return.
    reservation = null;
  }
  if (!issueAmbientReturn(social.id, social.home)) {
    // Failed return must stop any stale outbound ambient route before idling.
    stopAmbientTravelOnly(social.id);
    resetAgent(social);
  }
}

function bothReturnFromMeeting(meetingId: string) {
  const pair = reservation?.id === meetingId ? reservation.agents : null;
  if (reservation?.id === meetingId) reservation = null;
  const ids = pair ?? [...agents.values()].filter(a => a.meetingId === meetingId).map(a => a.id);
  for (const id of ids) {
    const social = agents.get(id);
    if (social) beginReturn(social);
  }
}

function advanceAgent(social: AgentSocial, input: SocialInput, working: Set<string>) {
  // The voice engine started listening, thinking or speaking while Henry was out: he walks back to his station
  // rather than freezing mid-garden (a hard cancel would stop him in place with no return).
  if (input.voiceBusy && social.id === 'henry' && social.phase !== 'idle' && social.phase !== 'return') {
    beginReturn(social);
    return;
  }
  if (isPreempted(social.id, input, working)) {
    cancelAmbient(social.id, true);
    return;
  }
  if (social.phase === 'idle') return;

  if (social.phase === 'stroll') {
    if (clock > social.phaseUntil) {
      beginReturn(social);
      return;
    }
    if (arrivedOrIdle(social.id)) {
      if (social.target && near(social.id, social.target, 0.55)) {
        social.phase = 'dwell';
        social.phaseUntil = clock + ambient.dwellSec[0] + hashUnit(social.id, 53 + Math.floor(clock)) * (ambient.dwellSec[1] - ambient.dwellSec[0]);
      } else if (social.replans < 1 && social.target) {
        social.replans++;
        if (!issueAmbient(social.id, social.target, STROLL_LABEL)) beginReturn(social);
      } else {
        beginReturn(social);
      }
    }
    return;
  }

  if (social.phase === 'dwell') {
    if (clock >= social.phaseUntil) beginReturn(social);
    return;
  }

  if (social.phase === 'approach') {
    if (clock > social.phaseUntil) {
      bothReturnFromMeeting(social.meetingId ?? '');
      return;
    }
    if (arrivedOrIdle(social.id) && social.target && near(social.id, social.target, 0.55)) {
      social.phase = 'ready';
      social.phaseUntil = reservation?.until ?? social.phaseUntil;
      return;
    }
    if (arrivedOrIdle(social.id) && social.target) {
      if (social.replans < 1) {
        social.replans++;
        if (!issueAmbient(social.id, social.target, MEET_LABEL)) {
          releaseMeeting(social.meetingId, true);
          beginReturn(social);
        }
      } else {
        releaseMeeting(social.meetingId, true);
        beginReturn(social);
      }
    }
    return;
  }

  if (social.phase === 'ready') {
    if (clock > social.phaseUntil) {
      bothReturnFromMeeting(social.meetingId ?? '');
      return;
    }
    if (partnerReady(social.partnerId)) {
      social.phase = 'face';
      social.phaseUntil = clock + FACE_SEC;
      if (social.partnerId) easeFacePartner(social.id, social.partnerId);
    }
    return;
  }

  if (social.phase === 'face') {
    if (social.partnerId) easeFacePartner(social.id, social.partnerId);
    // Stay in face until both have entered face/gesture (partner may still be ready→face this frame).
    const partner = social.partnerId ? agents.get(social.partnerId) : null;
    if (partner && partner.phase === 'ready') return;
    if (clock >= social.phaseUntil) {
      social.phase = 'gesture';
      social.phaseUntil = clock + GESTURE_SEC;
      const motion = getForumMotion(social.id);
      if (motion) motion.engaged = 'standing';
    }
    return;
  }

  if (social.phase === 'gesture') {
    if (social.partnerId) easeFacePartner(social.id, social.partnerId);
    if (clock >= social.phaseUntil) {
      const meetingId = social.meetingId;
      beginReturn(social);
      if (meetingId) {
        const partner = [...agents.values()].find(a => a.meetingId === meetingId);
        if (partner && (partner.phase === 'gesture' || partner.phase === 'face')) {
          // Partner finishes their own gesture timer; reservation already cleared in beginReturn.
        } else if (reservation?.id === meetingId) {
          reservation = null;
        }
      }
    }
    return;
  }

  if (social.phase === 'return') {
    if (clock > social.phaseUntil) {
      // Timeout: stop ambient travel in place — never teleport.
      stopAmbientTravelOnly(social.id);
      resetAgent(social);
      return;
    }
    if (arrivedOrIdle(social.id) && near(social.id, social.home, 0.55)) {
      // workArrival on the return command restores "At workstation" on path complete.
      resetAgent(social);
      return;
    }
    if (arrivedOrIdle(social.id)) {
      if (social.replans < 1) {
        social.replans++;
        if (!issueAmbientReturn(social.id, social.home)) {
          stopAmbientTravelOnly(social.id);
          resetAgent(social);
        }
      } else {
        stopAmbientTravelOnly(social.id);
        resetAgent(social);
      }
    }
  }
}

function cancelAllAmbientForReducedMotion(input: SocialInput, working: Set<string>) {
  for (const social of agents.values()) {
    if (social.phase !== 'idle' || social.meetingId) cancelAmbient(social.id, true);
    else clearAmbientPose(social.id);
    // Preempt flags still cancel ambient travel if somehow active.
    if (isPreempted(social.id, input, working)) stopAmbientTravelOnly(social.id);
  }
  reservation = null;
}

/** `off`: no new events, and every in-flight one ends with one return to the station (a response to the change). */
function applyAmbientOff() {
  for (const social of [...agents.values()]) {
    if (social.phase === 'idle' || social.phase === 'return') continue;
    // beginReturn releases a meeting reservation and clears the pose; the partner gets the same return.
    beginReturn(social);
  }
}

let viewFrustum: Frustum | null = null;
const viewMatrix = new Matrix4();
const viewSphere = new Sphere();
const viewCentre = new Vector3();
function inView(camera: ViewCamera | undefined, points: readonly Point3[]): boolean {
  if (!camera) return true;
  viewFrustum ??= new Frustum();
  viewFrustum.setFromProjectionMatrix(viewMatrix.multiplyMatrices(camera.projectionMatrix, camera.matrixWorldInverse));
  for (const p of points) {
    viewSphere.set(viewCentre.set(p[0], p[1] + 1, p[2]), ambient.viewMarginM);
    if (!viewFrustum.intersectsSphere(viewSphere)) return false;
  }
  return true;
}

function agentPoint(id: string): Point3 {
  const motion = getForumMotion(id);
  return motion ? [motion.x, motion.y, motion.z] : stationFor(id).position;
}

function walkerCount(): number {
  let n = 0;
  for (const social of agents.values()) if (social.phase !== 'idle') n++;
  return n;
}

function pointsNear(a: Point3, b: Point3, eps = 0.5): boolean {
  return Math.hypot(a[0] - b[0], a[2] - b[2]) < eps;
}

/** Prevent two concurrent walkers from targeting the same destination. */
function targetOccupied(point: Point3, ignore: readonly string[] = []): boolean {
  const ignored = new Set(ignore);
  for (const social of agents.values()) {
    if (ignored.has(social.id)) continue;
    if (social.phase === 'idle' || !social.target) continue;
    if (pointsNear(social.target, point)) return true;
  }
  if (reservation) {
    if (!ignored.has(reservation.agents[0]) && pointsNear(reservation.standA, point)) return true;
    if (!ignored.has(reservation.agents[1]) && pointsNear(reservation.standB, point)) return true;
    if (pointsNear(reservation.slot, point)) return true;
  }
  return false;
}

/** Skip means skip: a slot that fails any gate is dropped, never caught up. */
function tryStartEvent(event: Planned, input: SocialInput, working: Set<string>) {
  if (clock - event.at > ambient.staleSec) return;
  if (event.kind === 'stroll') {
    if (walkerCount() + 1 > ambient.maxWalkers) return;
    for (const choice of event.choices ?? [{ agent: event.agent, point: event.point }]) {
      if (isPreempted(choice.agent, input, working)) continue;
      const last = lastStrollStart.get(choice.agent);
      if (last != null && clock - last < cooldownSec(choice.agent)) continue;
      if (targetOccupied(choice.point, [choice.agent])) continue;
      if (!inView(input.camera, [agentPoint(choice.agent), choice.point])) continue;
      startStroll(choice.agent, choice.point);
      if (agents.get(choice.agent)?.phase === 'stroll') {
        lastStrollStart.set(choice.agent, clock);
        return;
      }
    }
    return;
  }
  const [a, b] = event.agents;
  const meetPairKey = [...event.agents].sort().join('+');
  if (meetPairKey === lastStartedMeetPair) return;
  if (2 > ambient.maxMeetWalkers) return;
  if (walkerCount() + 2 > Math.max(ambient.maxWalkers, ambient.maxMeetWalkers)) return;
  if (isPreempted(a, input, working) || isPreempted(b, input, working)) return;
  if (targetOccupied(event.standA, event.agents) || targetOccupied(event.standB, event.agents) || targetOccupied(event.slot, event.agents)) return;
  for (const id of event.agents) {
    const last = lastStrollStart.get(id);
    if (last != null && clock - last < cooldownSec(id)) return;
  }
  if (!inView(input.camera, [agentPoint(a), agentPoint(b), event.slot])) return;
  if (startMeet(event)) {
    lastStartedMeetPair = meetPairKey;
    for (const id of event.agents) lastStrollStart.set(id, clock);
  }
}

export function advanceHabitatSocial(input: SocialInput): void {
  // Off suppresses motion without selecting a different cadence.
  const nextLevel = input.ambient === 'off' ? ambientLevel : input.ambient === 'calm' ? 'calm' : 'lively';
  if (nextLevel !== ambientLevel) {
    ambientLevel = nextLevel;
    ambient = ambientLevel === 'calm' ? AMBIENT_CALM : AMBIENT_LIVELY;
    ready = false;
    plan = [];
    planCursor = 0;
    candidates = [];
    cycleIndex = 0;
    planIdle = false;
    resetPlanChain();
    cancelPlanningJob();
  }
  if (!ready) {
    // A rendered World never proves routes inside a frame: agents stay idle at
    // their stations until the background plan lands.
    if (sliced) {
      scheduleHabitatSocialPreparation();
      return;
    }
    prepareHabitatSocial();
  }
  // Hidden or reduced-motion: freeze schedule clock (no burst catchup on resume).
  if (!input.active || input.reducedMotion) {
    const working = workingSet(input);
    if (input.reducedMotion && input.active) cancelAllAmbientForReducedMotion(input, working);
    return;
  }
  const dt = Math.min(Math.max(input.dt, 0), 0.05);
  if (!(dt > 0)) return;
  clock += dt;
  const working = workingSet(input);
  const off = input.ambient === 'off';
  if (off !== offApplied) {
    offApplied = off;
    if (off) applyAmbientOff();
  }
  ensurePlanAhead();

  // Input is dated on this clock. Following, directing or talking is attention too.
  if (inputSeen || input.following || input.directing || input.conversation || input.voiceBusy) {
    lastInputAt = clock;
    inputSeen = false;
  }
  const mayStart = !off && clock - lastInputAt >= ambient.quietAfterInputSec && clock - lastInputAt < ambient.unattendedSec;

  while (planCursor < plan.length && plan[planCursor].at <= clock) {
    const event = plan[planCursor++];
    if (mayStart) tryStartEvent(event, input, working);
  }

  for (const social of agents.values()) advanceAgent(social, input, working);
}

export function resetHabitatSocial(): void {
  cancelPlanningJob();
  removeListeners();
  jobPaused = false;
  sliced = false;
  resetPlanChain();
  ambientLevel = 'lively';
  ambient = AMBIENT_LIVELY;
  lastStartedMeetPair = '';
  legCache.clear(); lastStrollStart.clear();
  seed = 0; seedPinned = false; appActive = true;
  lastInputAt = 0; inputSeen = false; offApplied = false;
  for (const social of agents.values()) {
    stopAmbientTravelOnly(social.id);
    resetAgent(social);
  }
  clock = 0;
  pathCommands = 0;
  candidates = [];
  plan = [];
  planCursor = 0;
  cycleIndex = 0;
  planningMs = 0;
  planIdle = false;
  reservation = null;
  agents.clear();
  ready = false;
}

export function getHabitatSocialClock(): number {
  return clock;
}

export function getHabitatSocialPhase(id: string): SocialPhase {
  if (!ready) return 'idle';
  return agents.get(id)?.phase ?? 'idle';
}

export function getHabitatSocialPathCommandCount(): number {
  return pathCommands;
}

export function getHabitatSocialCandidates(): readonly Point3[] {
  if (!ready) prepareHabitatSocial();
  return candidates;
}

export function getHabitatSocialPlan(): readonly Planned[] {
  if (!ready) prepareHabitatSocial();
  return plan;
}

export function getHabitatMeetingReservation(): MeetingReservation | null {
  return reservation;
}

export function getHabitatSocialPlanningMs(): number {
  return planningMs;
}

export function getHabitatSocialCycleSeconds(): number {
  return CYCLE_SEC;
}

export function getHabitatSocialRetainedPlanLength(): number {
  return Math.max(0, plan.length - planCursor);
}

export function isHabitatSocialPlanIdle(): boolean {
  return planIdle || (ready && candidates.length === 0);
}

/** Test seam: the social-clock time of the last dated user input. */
export function getHabitatSocialLastInputAt(): number {
  return lastInputAt;
}

/** Test helper: install candidates/plan without rebuild (zero-candidate / blocked plan). */
export function debugInstallAmbientCandidates(points: Point3[]): void {
  cancelPlanningJob();
  resetPlanChain();
  legCache.clear();
  ensureAgents();
  candidates = points;
  plan = points.length ? appendCycle(points, 0) : [];
  planCursor = 0;
  cycleIndex = 1;
  planIdle = points.length === 0;
  ready = true;
}

/** Test helper: plan whole cycles ahead until events cover `untilSec` (synchronous, uses the installed candidates). */
export function debugExtendAmbientPlan(untilSec: number): void {
  if (!ready) prepareHabitatSocial();
  while (planOrigin + cycleIndex * CYCLE_SEC < untilSec) {
    plan.push(...appendCycle(candidates, cycleIndex++));
  }
  plan.sort((x, y) => x.at - y.at);
}

/** Test helper: override return home (unreachable return / stale-route clear). */
export function debugSetAmbientHome(id: string, home: Point3): void {
  ensureAgents();
  const social = agents.get(id);
  if (social) social.home = home;
}

/** Test helper for targeted ownership/teardown cases — not used by the 120s acceptance. */
export function debugForceAmbientStroll(id: string, point: Point3): boolean {
  if (!ready) prepareHabitatSocial();
  const social = agents.get(id);
  if (!social) return false;
  if (social.meetingId) releaseMeeting(social.meetingId, true);
  resetAgent(social);
  startStroll(id, point);
  return social.phase === 'stroll';
}

/** Test helper for reservation/partial-failure cases — not used by the 120s acceptance. */
export function debugForceAmbientMeet(): boolean {
  if (!ready) prepareHabitatSocial();
  if (reservation) return false;
  const meet = plan.find((e): e is PlannedMeet => e.kind === 'meet') ?? drain(findMeetSteps(candidates, clock));
  if (!meet) return false;
  for (const id of meet.agents) {
    const social = agents.get(id);
    if (social) resetAgent(social);
  }
  return startMeet(meet);
}
