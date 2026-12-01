/**
 * The agent motion state machine and spring bank (design 2.3-2.4, 2.9, 2.10).
 *
 * Pure: no three.js, no React, no stores. A caller (useAgentMotion) turns REAL
 * state into `MotionSignals`; `stepAgentMotion` turns signals into an
 * `AgentPose`. Three layers:
 *
 *   base       exactly one of rest, walk, turn, work, seated, error
 *   attention  head and eyes, highest wins: speak > listen > think > selected > hover > partner > none
 *   beats      finite envelopes added to the spring TARGETS (so they are smoothed and cannot pop)
 *
 * Honesty rules (LIVE_CONTAINERS_SPEC): motion never claims more than the data.
 * Beats fire only on a change seen live. The first frame, a remount, a
 * visibility return, a long frame gap and an auth-error / live flip all RESEED:
 * the state adopts the current signals with no transition. Working -> idle is
 * not success, so it straightens (`release`) and never nods; `doneNod` needs a
 * confirmed terminal event, for which no source exists yet.
 *
 * Reduce Motion (MOTION_RULES): springs are bypassed, so every target lands in
 * one frame, and there are no beats, accents or ambient motion.
 *
 * S2 keeps today's walk (stride sine, bob) and the simulation's heading snaps.
 * The anticipate / plant / settle / turn pieces need simulation changes and
 * arrive with S3; their tokens exist, the machine does not emit them.
 */
import { BEAT_AMPLITUDE, BEAT_MS, ERROR_POSE, S2_BEATS, type BeatKind } from './agentMotionTokens';
import { createSpring, springParams, stepSpring, MAX_DT, type Spring } from './agentSprings';
import { createAgentPose, type AgentPose } from './agentPose';
import type { AgentCue } from './agentCue';
import { ACCENT } from './agentMotionTokens';
import type { AccentSample } from './agentAccents';
import type { AmbientSample } from './agentAmbient';

export type MotionBase = 'rest' | 'walk' | 'turn' | 'work' | 'seated' | 'error';
export type MotionAttention = 'none' | 'hover' | 'selected' | 'partner' | 'think' | 'listen' | 'speak';
export type Gesture = 'explain' | 'read' | 'type' | 'scan' | 'tend';
export type VoiceSignal = 'idle' | 'recording' | 'processing' | 'playing';

export interface MotionSignals {
  /** Clock seconds. */
  t: number;
  reduced: boolean;
  attention: 'none' | 'hover' | 'selected';
  /** Only the orchestrator in conversation ever has a non-idle voice. */
  voice: VoiceSignal;
  /** The daemon says working (live), at the desk and standing: the gesture pose is held. */
  atDeskWorking: boolean;
  /** The daemon says working (live), wherever the agent is. */
  workIntent: boolean;
  hudError: boolean;
  /** A daemon-backed reading (false under auth error and for simulated agents). */
  live: boolean;
  authError: boolean;
  moving: boolean;
  /** Stride phase in radians (distance travelled x 7.5, today's gait). */
  stride: number;
  engagedStanding: boolean;
  seated: boolean;
  gesture: Gesture;
  /** Look at the camera (selected or hovered, not walking) with these clamped angles. */
  looking: boolean;
  lookYaw: number;
  lookPitch: number;
  terminal: { kind: 'done' | 'failed'; revision: number } | null;
  cue: AgentCue;
  accent: AccentSample;
  ambient: AmbientSample;
  mouth: { w: number; h: number };
  /** Calm ambient is on (false under worldAmbient=off): gates every self-driven rhythm, including the standing greeting. */
  ambientOn: boolean;
  /** Simulation root, copied into the presented root. */
  sim: { x: number; y: number; z: number; heading: number };
}

export function createSignals(): MotionSignals {
  return {
    t: 0, reduced: false, attention: 'none', voice: 'idle', atDeskWorking: false, workIntent: false, hudError: false, live: false, authError: false,
    moving: false, stride: 0, engagedStanding: false, seated: false, gesture: 'explain', looking: false, lookYaw: 0, lookPitch: 0, terminal: null,
    cue: { yaw: 0, pitch: 0, roll: 0, eyeScaleY: 1, lean: 0 }, accent: { left: 0, right: 0, pitch: 0 },
    ambient: { blink: 1, glanceYaw: 0, glanceEyes: 0, burstGain: 0, breath: 0, active: false }, mouth: { w: 0, h: 0 }, ambientOn: true, sim: { x: 0, y: 0, z: 0, heading: 0 },
  };
}

export function deriveBase(s: MotionSignals): MotionBase {
  if (s.seated) return 'seated';
  if (s.moving) return 'walk';
  if (s.atDeskWorking) return 'work';
  if (s.hudError && s.live) return 'error';
  return 'rest';
}

export function deriveAttention(s: MotionSignals): MotionAttention {
  if (s.voice === 'playing') return 'speak';
  if (s.voice === 'recording') return 'listen';
  if (s.voice === 'processing') return 'think';
  return s.attention;
}

interface Beat { kind: BeatKind; startS: number }
interface Previous { attention: MotionSignals['attention']; atDeskWorking: boolean; workIntent: boolean; seated: boolean }

export interface AgentMotion {
  seeded: boolean;
  reseed: boolean;
  base: MotionBase;
  attention: MotionAttention;
  prev: Previous & { live: boolean; authError: boolean };
  terminalRevision: number;
  beats: Beat[];
  seatedShown: boolean;
  seatPending: boolean | null;
  seatFlipAt: number;
  lastT: number;
  armX: [Spring, Spring]; armZ: [Spring, Spring]; legX: [Spring, Spring];
  headYaw: Spring; headPitch: Spring; headRoll: Spring; lean: Spring; dip: Spring; eyesX: Spring;
  pose: AgentPose;
  /** Beat accumulation of the current frame (scratch). */
  b: { lean: number; dip: number; pitch: number; armX: number; blink: number };
  /** Real-signal goals of the springs an ambient generator also drives (to tell ambient motion from a real change). */
  realGoal: { yaw: number; eyesX: number; armX: [number, number] };
  /** Time (s) a real goal last changed. */
  realAt: number;
  /** Latest beats fired (bounded), for tests and traces. */
  fired: BeatKind[];
}

export function createAgentMotion(): AgentMotion {
  return {
    seeded: false, reseed: false, base: 'rest', attention: 'none',
    prev: { attention: 'none', atDeskWorking: false, workIntent: false, seated: false, live: false, authError: false },
    terminalRevision: 0, beats: [], seatedShown: false, seatPending: null, seatFlipAt: 0, lastT: 0,
    armX: [createSpring(), createSpring()], armZ: [createSpring(), createSpring()], legX: [createSpring(), createSpring()],
    headYaw: createSpring(), headPitch: createSpring(), headRoll: createSpring(), lean: createSpring(), dip: createSpring(), eyesX: createSpring(),
    pose: createAgentPose(), b: { lean: 0, dip: 0, pitch: 0, armX: 0, blink: 0 }, fired: [], realGoal: { yaw: 0, eyesX: 0, armX: [0, 0] }, realAt: -Infinity,
  };
}

/** Ask for a reseed on the next frame (mount, remount, visibility return). */
export function requestReseed(m: AgentMotion): void { m.reseed = true; }

function addBeat(m: AgentMotion, kind: BeatKind, t: number): void {
  if (!S2_BEATS.includes(kind)) return;
  // A beat of this kind still running (four quick selects) is not stacked: it would sum to a visibly larger nod.
  for (const b of m.beats) if (b.kind === kind) return;
  m.beats.push({ kind, startS: t }); m.fired.push(kind); if (m.fired.length > 64) m.fired.shift();
}

function adopt(m: AgentMotion, s: MotionSignals): void {
  const p = m.prev;
  p.attention = s.attention; p.atDeskWorking = s.atDeskWorking; p.workIntent = s.workIntent; p.seated = s.seated; p.live = s.live; p.authError = s.authError;
}

/** Detect live changes and fire beats. Never fires on a reseed. */
function transitions(m: AgentMotion, s: MotionSignals): void {
  const p = m.prev;
  if (!m.seeded || m.reseed) {
    adopt(m, s); m.beats.length = 0; m.seatedShown = s.seated; m.seatPending = null; m.terminalRevision = s.terminal?.revision ?? 0;
    m.seeded = true; m.reseed = false; return;
  }
  if (s.live !== p.live || s.authError !== p.authError) {
    // An auth-error or liveness flip changes what we KNOW, not what the agent did: adopt it silently.
    // The seat follows what we know too: a same-frame stand must not leave a stale seat or a pending flip.
    adopt(m, s); m.seatedShown = s.seated; m.seatPending = null;
    if (s.terminal) m.terminalRevision = Math.max(m.terminalRevision, s.terminal.revision); return;
  }
  if (s.seated !== p.seated) {
    // Reduce Motion, or standing up already walking (the chair must not glide away): swap at once.
    if (s.reduced || s.moving) { m.seatedShown = s.seated; m.seatPending = null; }
    else { addBeat(m, 'sitDip', s.t); m.seatPending = s.seated; m.seatFlipAt = s.t + BEAT_MS.sitDip / 2000; }
  }
  if (!s.reduced) {
    if (s.attention === 'selected' && p.attention !== 'selected') addBeat(m, 'ack', s.t);
    if (s.atDeskWorking && !p.atDeskWorking) addBeat(m, 'gather', s.t);
    // Working -> not working is a release, never a celebration.
    if (p.workIntent && !s.workIntent && p.atDeskWorking) addBeat(m, 'release', s.t);
  }
  if (s.terminal && s.terminal.revision > m.terminalRevision) {
    m.terminalRevision = s.terminal.revision;
    if (!s.reduced && s.terminal.kind === 'done') addBeat(m, 'doneNod', s.t);
  }
  adopt(m, s);
}

const clampDt = (dt: number) => Math.min(Math.max(dt, 0), MAX_DT);

/** Evaluate the live beats into m.b, dropping finished ones. */
function evaluateBeats(m: AgentMotion, t: number, reduced: boolean): void {
  const b = m.b; b.lean = 0; b.dip = 0; b.pitch = 0; b.armX = 0; b.blink = 0;
  if (reduced) { m.beats.length = 0; return; }
  for (let i = m.beats.length - 1; i >= 0; i--) {
    const beat = m.beats[i], p = (t - beat.startS) * 1000 / BEAT_MS[beat.kind];
    if (p >= 1 || p < 0) { m.beats.splice(i, 1); continue; }
    const v = Math.sin(Math.PI * p), a = BEAT_AMPLITUDE[beat.kind];
    if (a.lean) b.lean += a.lean * v; if (a.dip) b.dip += a.dip * v; if (a.pitch) b.pitch += a.pitch * v; if (a.armX) b.armX += a.armX * v;
    if (a.blink && p < 0.6) b.blink = Math.max(b.blink, Math.sin(Math.PI * p / 0.6));
  }
}

/** Targets of this frame (scratch, reused). */
const T = { armX: [0, 0], armZ: [0, 0], legX: [0, 0], yaw: 0, pitch: 0, roll: 0, lean: 0, dip: 0, bob: 0, eyes: 1, eyesX: 0, glanceYaw: 0, burst: [0, 0] };

/** Work gestures: held arm x (left, right), z magnitude, z sign convention, rhythm rate and amplitude per arm. */
const GESTURES: Record<Gesture, { x: [number, number]; z: [number, number]; zSign: number; rate: number; amp: [number, number] }> = {
  type: { x: [-1.11, -1.11], z: [.10, .10], zSign: -1, rate: 6, amp: [.045, .045] },
  read: { x: [-.93, -.93], z: [.15, .15], zSign: -1, rate: .8, amp: [.025, .025] },
  tend: { x: [-1.04, -1.04], z: [.06, .06], zSign: -1, rate: 1.6, amp: [.10, .10] },
  scan: { x: [-.88, -.30], z: [0, 0], zSign: 1, rate: 1.6, amp: [.07, 0] },
  explain: { x: [-.75, -.75], z: [.15, .15], zSign: 1, rate: 1.6, amp: [.11, .11] },
};
const burstK = [0, 0];
function computeTargets(m: AgentMotion, s: MotionSignals): void {
  const reduced = s.reduced, t = s.t, wave = Math.sin(s.stride), base = m.base, b = m.b;
  for (let i = 0; i < 2; i++) {
    let x = 0, z = 0;
    if (s.moving) x = wave * (i % 2 ? -1 : 1) * .31;
    if (base === 'work') {
      // One table: the held pose and the rhythm amplitude (so the real-change tracking below cannot drift from it).
      const g = GESTURES[s.gesture] ?? GESTURES.explain, amp = g.amp[i];
      const r = reduced ? 0 : s.ambient.burstGain * Math.sin(t * g.rate + i * Math.PI);
      burstK[i] = r * amp;
      x = g.x[i] + r * amp; z = g.z[i] * (i === 0 ? 1 : -1) * g.zSign;
    } else if (s.engagedStanding) {
      // Ambient greeting / inspect pose (visual only, not daemon work).
      const r = reduced || !s.ambientOn ? 0 : Math.sin(t * 2.4 + i * Math.PI);
      x = -.62 + r * .07; z = (i === 0 ? -1 : 1) * .12;
    }
    if (base === 'error') x += ERROR_POSE.armX;
    if (!reduced) x += b.armX + (i === 0 ? s.accent.left : s.accent.right);
    T.armX[i] = x; T.armZ[i] = z; T.burst[i] = base === 'work' ? burstK[i] : 0;
    T.legX[i] = s.moving ? wave * (i % 2 ? -1 : 1) * .38 : 0;
  }
  // Head: look-at beats working-down beats drift; the cue and beats add on top.
  let yaw = 0, pitch = base === 'work' ? .14 : 0;
  if (s.looking && !s.moving) { yaw = s.lookYaw; pitch = s.lookPitch; }
  else if (!reduced && base !== 'work') yaw = s.ambient.glanceYaw;
  if (base === 'error') pitch += ERROR_POSE.headPitch;
  // Ambient glance part of the yaw goal (its own, so a real change can be told from it).
  const glanceY = !s.looking || s.moving ? (!reduced && base !== 'work' ? s.ambient.glanceYaw : 0) : 0;
  let accentPitch = reduced ? 0 : s.accent.pitch, accentRoll = 0;
  if (base === 'seated' && !reduced) {
    // Seated: the arms are hidden, so the accent shows as a nod and a tilt toward the accented side.
    const l = Math.abs(s.accent.left) / -ACCENT.armX, r = Math.abs(s.accent.right) / -ACCENT.armX;
    accentPitch = Math.max(l, r) * ACCENT.seatedPitch; accentRoll = (r - l) * ACCENT.seatedRoll;
  }
  T.yaw = yaw + s.cue.yaw; T.pitch = pitch + s.cue.pitch + (reduced ? 0 : b.pitch) + accentPitch; T.roll = s.cue.roll + accentRoll;
  // The seated body (chair included) is one object: leaning it would tilt the chair and slide the paws over the table.
  T.lean = base === 'seated' ? 0 : s.cue.lean + b.lean; T.dip = b.dip;
  T.glanceYaw = glanceY;
  // Walk bob stays today's behaviour until S3 (compass-gait dip): direct, upward at max swing.
  T.bob = s.moving && !reduced ? Math.abs(wave) * .022 : 0;
  T.eyesX = reduced || base === 'work' ? 0 : s.ambient.glanceEyes;
  T.eyes = reduced ? s.cue.eyeScaleY : s.ambient.blink * (1 - .88 * b.blink) * s.cue.eyeScaleY;
}

const BODY = () => springParams('worldBody');

/** Advance one agent one frame (allocates only a closure, and an object when a beat fires). */
export function stepAgentMotion(m: AgentMotion, s: MotionSignals, rawDt: number): AgentPose {
  const gap = rawDt > 0.5 || (m.seeded && s.t < m.lastT);
  if (gap) m.reseed = true;
  const wasSeeded = m.seeded && !m.reseed;
  transitions(m, s);
  m.lastT = s.t;
  if (m.seatPending !== null && (s.t >= m.seatFlipAt || s.moving)) { m.seatedShown = m.seatPending; m.seatPending = null; }
  m.base = deriveBase(s); m.attention = deriveAttention(s);
  evaluateBeats(m, s.t, s.reduced);
  computeTargets(m, s);
  const snap = s.reduced || !wasSeeded, dt = clampDt(rawDt);
  const limb = springParams('limb'), gaze = springParams('gaze'), tilt = springParams('tilt'), legP = springParams(s.moving ? 'limb' : 'worldPlant'), body = BODY();
  // Springs an ambient generator also drives (head yaw, eye shift, work-arm swing) report separately from the rest, so a
  // spring chasing a REAL change (selection, look-at, a beat) is told apart from one chasing a glance or a burst.
  let restHard = true, restAmb = true;
  const go = (sp: Spring, goal: number, p: typeof limb, amb = false) => {
    if (snap) { sp.x = goal; sp.v = 0; } else if (!stepSpring(sp, goal, p, dt)) { if (amb) restAmb = false; else restHard = false; }
  };
  for (let i = 0; i < 2; i++) { go(m.armX[i], T.armX[i], limb, true); go(m.armZ[i], T.armZ[i], limb); go(m.legX[i], T.legX[i], legP); }
  go(m.headYaw, T.yaw, gaze, true); go(m.headPitch, T.pitch, gaze); go(m.headRoll, T.roll, tilt); go(m.lean, T.lean, body); go(m.dip, T.dip, body); go(m.eyesX, T.eyesX, gaze, true);
  const rg = m.realGoal, yawReal = T.yaw - T.glanceYaw, a0 = T.armX[0] - T.burst[0], a1 = T.armX[1] - T.burst[1];
  if (snap) m.realAt = -Infinity;
  else if (Math.abs(yawReal - rg.yaw) > 1e-4 || Math.abs(a0 - rg.armX[0]) > 1e-4 || Math.abs(a1 - rg.armX[1]) > 1e-4) m.realAt = s.t;
  rg.yaw = yawReal; rg.armX[0] = a0; rg.armX[1] = a1;

  const pose = m.pose, ambientNow = s.ambient.active && !s.reduced;
  pose.root.x = s.sim.x; pose.root.z = s.sim.z; pose.root.yaw = s.sim.heading;
  pose.root.dip = m.dip.x + -T.bob; pose.root.y = s.sim.y - pose.root.dip; pose.root.lean = m.lean.x; pose.root.roll = 0;
  pose.head.yaw = m.headYaw.x; pose.head.pitch = m.headPitch.x; pose.head.roll = m.headRoll.x;
  for (let i = 0; i < 2; i++) { pose.arms[i].x = m.armX[i].x; pose.arms[i].z = m.armZ[i].x; pose.legs[i].x = m.legX[i].x; pose.legs[i].lift = 1; }
  pose.eyesY = T.eyes; pose.eyesX = m.eyesX.x; pose.mouth.w = s.mouth.w; pose.mouth.h = s.mouth.h; pose.seated = m.seatedShown; pose.fade = 1;
  pose.garment.x = 0; pose.garment.y = s.reduced ? 0 : s.ambient.breath; pose.garment.z = 0;
  for (let i = 0; i < 2; i++) { const f = pose.feet[i]; f.x = s.sim.x; f.z = s.sim.z; f.y = s.sim.y; f.contact = 1; }
  // A walking agent's legs follow a moving target (even with springs bypassed), so it is never settled.
  const hardBusy = !restHard || m.beats.length > 0 || m.seatPending !== null || s.moving;
  pose.settled = restHard && restAmb && !hardBusy;
  // Responsive: something real is moving (including an ambient-capable spring still chasing a real change).
  const responsive = hardBusy || (!restAmb && s.t - m.realAt < 1.5);
  pose.ambient = !responsive && (ambientNow || !restAmb);
  return pose;
}
