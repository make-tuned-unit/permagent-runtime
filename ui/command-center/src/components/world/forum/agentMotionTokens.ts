/**
 * Motion tokens for the World agents (WORLD_PHASE1_MOTION_DESIGN §2.4, §4.3).
 *
 * No other file in the motion layer may carry a literal duration. Everything
 * reuses the UI's own families (`duration` in styles/tokens.ts: smooth 400,
 * snappy 462, enter 250, press 100, fade 150) except the four values the owner
 * approved on 2026-11-30 as NEW world tokens: turn step 320 ms, accent lead
 * 120 ms, body 600 ms, cloth 1400 ms.
 */
import { duration } from '../../../styles/tokens';

/** NEW world values (owner-approved 2026-11-30). Milliseconds. */
export const WORLD_DURATION = { turnStep: 320, accentLead: 120, body: 600, cloth: 1400 } as const;

export interface SpringToken {
  /** Damping ratio. 1 = critical (no overshoot). */
  zeta: number;
  /** Time (ms) for the decay envelope to fall to 2%. */
  settleMs: number;
}

/** Spring tokens, family mapping per MOTION_RULES:3. */
export const SPRING_TOKENS = {
  /** Head yaw and pitch: the `smooth` family. */
  gaze: { zeta: 1, settleMs: duration.smooth },
  /** Head roll (listening tilt): `smooth`. */
  tilt: { zeta: 1, settleMs: duration.smooth },
  /** Arm poses and gestures: the `snappy` family. */
  limb: { zeta: 0.85, settleMs: duration.snappy },
  /** Root lean and dip: it carries mass, so smooth x1.5. */
  worldBody: { zeta: 1, settleMs: WORLD_DURATION.body },
  /** Legs coming to rest on a stop: the `enter` value. */
  worldPlant: { zeta: 1, settleMs: duration.enter },
  /** Garment offset and Reader optic (S5). */
  worldCloth: { zeta: 0.35, settleMs: WORLD_DURATION.cloth },
} as const satisfies Record<string, SpringToken>;
export type SpringName = keyof typeof SPRING_TOKENS;

/** Reduce Motion fade (MOTION_RULES: <= 150 ms). */
export const REDUCED_FADE_MS = duration.fade;

/** Beat durations (ms), reusing existing values. */
export const BEAT_MS = {
  anticipate: duration.fade,
  plant: duration.enter,
  settle: duration.smooth,
  gather: duration.enter,
  release: duration.enter,
  ack: duration.enter,
  sitDip: duration.enter,
  doneNod: duration.snappy,
} as const;
export type BeatKind = keyof typeof BEAT_MS;

/**
 * What each beat adds to the spring TARGETS at the top of its bump (the
 * envelope is sin(pi * progress), so it can never pop). `dip` is metres down,
 * the rest radians. `blink` closes the eyes once.
 * anticipate, plant and settle belong to S3: the simulation holds speed at 0
 * for the anticipation, and the plant lands on arrival.
 */
export const BEAT_AMPLITUDE: Record<BeatKind, { lean?: number; dip?: number; pitch?: number; armX?: number; blink?: boolean }> = {
  anticipate: { lean: -0.05, armX: -0.12, dip: 0.008 },
  plant: { dip: 0.004 },
  settle: { dip: 0.012, lean: 0.02 },
  gather: { lean: 0.03 },
  release: { lean: -0.02, pitch: -0.03 },
  ack: { pitch: 0.06, blink: true },
  sitDip: { dip: 0.025 },
  doneNod: { pitch: 0.08 },
};
/** Beats the state machine may emit (S3 adds the locomotion trio). */
export const ACTIVE_BEATS: readonly BeatKind[] = ['gather', 'release', 'ack', 'sitDip', 'doneNod', 'anticipate', 'plant', 'settle'];

/**
 * Locomotion (design 2.5). Distances in metres, angles in radians, rates per second.
 * The stride and the speed envelope live here so that no component or simulation file carries a literal.
 */
export const LOCOMOTION = {
  /** One step (feet together to feet together): today's 7.5 rad/m sine gives pi / 7.5 m. */
  stepM: Math.PI / 7.5,
  /** The stride length may be warped by this fraction so the last step lands feet together. */
  planWarp: 0.25,
  /** Fraction of the two-step cycle spent in double support (both feet planted). */
  doubleSupport: 0.05,
  /** Arm counter-swing relative to the same-side leg (today's arm / leg ratio, 0.31 / 0.38). */
  armRatio: 0.82,
  /** y-scale of the swing leg at mid-swing (telescoping clearance). */
  swingLift: 0.96,
  /** The simulation holds speed at 0 for the anticipate beat. */
  anticipateS: BEAT_MS.anticipate / 1000,
  /** Time to reach full pace from rest. */
  rampS: BEAT_MS.plant / 1000,
  /** Deceleration runs over the last stretch of the route. */
  decelM: 0.35,
  /** Never slower than this fraction of pace, so the arrival radius is always reached. */
  speedFloor: 0.12,
  /** Arrival radius of a waypoint (today's .075). */
  arriveM: 0.075,
  /** Beyond this yaw error the agent turns on the spot before translating. */
  turnInPlaceRad: 1.0,
  /** Turn-in-place rate cap. */
  turnRate: 2.4,
  /** Yaw easing while translating (today's rate). */
  walkEaseRate: 9,
  /** Presented turns are made of steps of at most this angle. */
  turnStepMaxRad: 0.6,
  turnStepS: WORLD_DURATION.turnStep / 1000,
  /** Leg x of the stepping foot during a turn step. */
  turnLegX: 0.1,
  /** Below this yaw error a turn is finished (also the seat gate). */
  turnEps: 0.01,
  /** A user Stop completes the stride only if the next feet-together is no further than this many steps. */
  brakeMaxSteps: 1,
  brakeMinM: 0.01,
  /** Remaining-route jump (m) that counts as a replan. */
  replanJumpM: 0.02,
  /** The last step of a route may be this long or short (x the base step); earlier steps stay within planWarp. */
  lastStepMin: 0.2,
  lastStepMax: 1.5,
  /** The swing bump fades in over the first and out over the last this many steps, so the foot is grounded at both ends. */
  liftFadeSteps: 0.5,
  /** A block shorter than this keeps the stride phase (the legs wait mid-stride). */
  blockGraceS: 0.25,
  /** Route corners above this turn are filleted with an arc (smaller ones are walked through). */
  filletMinRad: 0.2,
  /** Preferred and minimum fillet radius (m). The radius shrinks until the arc is walkable. */
  cornerRadiusM: 0.9,
  cornerMinRadiusM: 0.3,
  /** Maximum turn per arc chord (rad). */
  arcChordRad: 0.3,
  /** Lateral acceleration (m/s^2) that caps the speed through an arc: v = sqrt(a r). */
  lateralAccel: 1.5,
  /** Deceleration (m/s^2) used to slow ahead of an arc. */
  curveDecel: 2,
} as const;

/** Speech accents (design 2.6). */
export const ACCENT = {
  attackMs: duration.press,
  releaseMs: duration.fade,
  leadMs: WORLD_DURATION.accentLead,
  armX: -0.22,
  pitch: 0.04,
  /**
   * Seated speech: the limbs are hidden, so the same accent (alternating sides, same timing) shows as a larger nod
   * and a small tilt toward the accented side. Derived from armX / pitch, about twice the standing nod.
   */
  seatedPitch: 0.08,
  seatedRoll: 0.04,
  minGapMs: 1200,
  /** At most one accent per this much speech. */
  perSpeechMs: 2000,
  minLetters: 5,
  percentile: 0.75,
  minPeak: 0.7,
} as const;

/** Listening lean-in (design 2.3). */
export const LISTEN_LEAN = 0.04;
/** Error pose (spring only, no shake). */
export const ERROR_POSE = { headPitch: 0.12, armX: -0.05 } as const;

/**
 * Gentle idle (design 4.3). Amplitudes are kept under what the shadow
 * governor reacts to: no root bob, blinks and breath move nothing that casts,
 * glances are rare and one at a time, work rhythm comes in short bursts.
 * Seconds unless stated.
 */
export const AMBIENT = {
  blinkEverySec: [3, 7],
  blinkSec: 0.14,
  blinkClosed: 0.12,
  /** Blinks only within this distance (m) of the camera. */
  nearCameraM: 15,
  /**
   * MEASURED, not designed. The design allowed a head glance of 0.10 rad every 6-12 s. In the page a 0.075 rad head
   * glance costs ~14 sun-shadow refreshes and 0.025 rad still ~10 (the governor refreshes for every ~4 mm of drift
   * of the head's far point, a ~0.6 m lever, out and back), so 0.8-1.5 refreshes/s against the 0.5/s budget.
   * So a glance is mostly the EYES (one non-casting mesh, shifted sideways: free) with only a hint of head turn
   * (0.01 rad is ~2 refreshes per move, measured ~3 at 0.0125), every 10-18 s.
   */
  glanceEverySec: [10, 18],
  glanceHoldSec: [1.2, 2],
  glanceYaw: [0.006, 0.01],
  /** Sideways shift of the eyes mesh (m) at the top of a glance. */
  glanceEyesM: [0.008, 0.012],
  /** The head's far point moves yaw x this lever (m) (measured on the hero kit). */
  headLeverM: 0.6,
  burstSec: 1.5,
  burstEverySec: [8, 14],
  burstFirstSec: [1.5, 3.5],
  burstRampSec: 0.2,
  /** Garment breath: hem amplitude (m) and frequency (Hz). Consumed by S5. */
  breathM: 0.01,
  breathHz: 0.25,
} as const;

/**
 * Per-agent gait style. Every field is a RATIO on the shared locomotion tokens, never an absolute length: stride
 * length still derives from the measured leg (design 2.5, 8). `gaitFor(id)` (agentStride.ts) merges an override over
 * GAIT_DEFAULTS. The overrides are empty until the character redesign supplies them.
 */
export interface GaitStyle {
  /** Step length relative to LOCOMOTION.stepM. */
  strideScale: number;
  /** Pace multiplier (steps per second follows from pace / stride). */
  cadence: number;
  /** Largest turn step relative to LOCOMOTION.turnStepMaxRad. */
  turnStepScale: number;
  /** Compass-gait hip dip relative to the physical dip. */
  hipDipScale: number;
  /** Arm counter-swing relative to the same-side leg. */
  armSwingRatio: number;
  /** y-scale of the swing leg at mid-swing. */
  swingLift: number;
}
export const GAIT_DEFAULTS: GaitStyle = {
  strideScale: 1,
  cadence: 1,
  turnStepScale: 1,
  /** 0.85 of the physical compass dip: about 2.8 cm at the measured leg, the design's intent (review 2026-12-01). */
  hipDipScale: 0.85,
  armSwingRatio: LOCOMOTION.armRatio,
  swingLift: LOCOMOTION.swingLift,
};
export const GAIT_OVERRIDES: Record<string, Partial<GaitStyle>> = {};
