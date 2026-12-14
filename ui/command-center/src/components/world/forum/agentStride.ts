/**
 * Stride-matched locomotion (design 2.5). Pure: no three.js, no React.
 *
 * Phase is counted in STEPS: u = 0 is feet together, with leg 0 mid-stance (moving back) and leg 1 mid-swing; u = 1
 * is feet together again with the legs exchanged. A leg's forward fraction a (-1..1 of the half stride) is linear in
 * u through its whole stance, so the stance foot's forward position, (stepM / 2) * a, falls by exactly the distance
 * the hip travels: the foot does not slide. The swing is a cubic Hermite that leaves and lands with the stance slope.
 * Stance extends `doubleSupport / 2` of a cycle past the reversal at either end, which is the double-support blend.
 *
 * The simulation (habitatMotion) owns u and the stride length; this file only evaluates them, plus the stride
 * planning, the speed envelope, the brake distance and the stepped turn presentation.
 */
import { GAIT_DEFAULTS, GAIT_OVERRIDES, LOCOMOTION as K, type GaitStyle } from './agentMotionTokens';

export const wrapAngle = (a: number) => Math.atan2(Math.sin(a), Math.cos(a));
const clamp = (v: number, lo: number, hi: number) => Math.max(lo, Math.min(hi, v));

const styleCache = new Map<string, { override: Partial<GaitStyle> | undefined; style: GaitStyle }>();
/** The shared defaults with the agent's ratio overrides merged over them (cached per id: it runs every frame). */
export function gaitFor(id: string): GaitStyle {
  const override = GAIT_OVERRIDES[id], hit = styleCache.get(id);
  if (hit && hit.override === override) return hit.style;
  const style = { ...GAIT_DEFAULTS, ...(override ?? {}) };
  styleCache.set(id, { override, style });
  return style;
}

/** Leg geometry measured from the kit (Leg.L / Leg.R pivots) and the agent's proportions. */
export interface GaitGeometry {
  /** Horizontal reach of the leg per unit sin(theta): leg length x forward (z) proportion. */
  reach: number;
  /** Leg pivot height in kit units (the hip dip stays in kit units: the scaled group applies y proportions). */
  legLength: number;
  /** Half the distance between the hip pivots, in world metres (x proportion applied). */
  hipHalf: number;
  /** Per-agent style ratios. */
  style: GaitStyle;
}
interface Joint { position: { x: number; y: number } }

/** limbs = [Arm.L, Arm.R, Leg.L, Leg.R] as built by buildHeroRobot (heroNode lookups). Null when the legs are missing. */
export function measureGaitGeometry(limbs: ReadonlyArray<Joint | undefined>, proportions: readonly [number, number, number], style: GaitStyle = GAIT_DEFAULTS): GaitGeometry | null {
  const l = limbs[2], r = limbs[3];
  if (!l || !r) return null;
  const legLength = l.position.y, hipHalf = Math.abs(r.position.x - l.position.x) / 2;
  if (!(legLength > 0) || !(hipHalf > 0)) return null;
  return { reach: legLength * proportions[2], legLength, hipHalf: hipHalf * proportions[0], style };
}

/** Step length for this agent. */
export const baseStep = (style: GaitStyle | null) => K.stepM * (style?.strideScale ?? 1);
/** Peak leg angle for a step length: the foot reaches stepM / 2 ahead of the hip. */
export const thetaMax = (reach: number, stepM: number) => Math.asin(Math.min(1, stepM / (2 * reach)));

export interface GaitSample {
  /** Rig rotation.x of each leg (+x swings the foot BACK, so forward angles are negated). */
  legX: [number, number];
  armX: [number, number];
  lift: [number, number];
  /** Foot position ahead of the hip along the heading (m). */
  footFwd: [number, number];
  /** 1 in stance (including double support), falling toward 0 at mid-swing. */
  contact: [number, number];
  /** Metres DOWN from the standing hip height. */
  dip: number;
}
export const createGaitSample = (): GaitSample => ({ legX: [0, 0], armX: [0, 0], lift: [1, 1], footFwd: [0, 0], contact: [1, 1], dip: 0 });

/** Half-width (in steps) of a double-support window: doubleSupport of a two-step cycle, split either side of the reversal. */
const EPS = K.doubleSupport;

/** Forward fraction of one leg at step phase u. `out.w` is the swing progress (-1 in stance), `out.v` the leg's own phase. */
function legFraction(u: number, leg: number, out: { w: number; v: number }): number {
  const v = ((u - leg + 0.5 + EPS) % 2 + 2) % 2 - (0.5 + EPS); // [-0.5-EPS, 1.5-EPS)
  out.v = v;
  if (v <= 0.5 + EPS) { out.w = -1; return -2 * v; }
  const T = 1 - 2 * EPS, w = (v - (0.5 + EPS)) / T;
  const a0 = -1 - 2 * EPS, a1 = 1 + 2 * EPS, m = -2 * T;
  const w2 = w * w, w3 = w2 * w;
  out.w = w;
  return (2 * w3 - 3 * w2 + 1) * a0 + (w3 - 2 * w2 + w) * m + (-2 * w3 + 3 * w2) * a1 + (w3 - w2) * m;
}
const smoothstep = (x: number) => { const c = clamp(x, 0, 1); return c * c * (3 - 2 * c); };
/** How much of the leg's stance carries the hip: 1 in the middle, crossfading across each double-support window. */
function stanceWeight(v: number): number {
  if (v > 0.5 + EPS) return 0;
  if (v < -0.5 - EPS) return 0;
  if (v < -0.5 + EPS) return smoothstep((v + 0.5 + EPS) / (2 * EPS));
  if (v > 0.5 - EPS) return 1 - smoothstep((v - 0.5 + EPS) / (2 * EPS));
  return 1;
}
/** Swing-lift envelope for a stride: grounded at feet-together at both ends (first / last liftFadeSteps). */
export function liftFade(u: number, nEnd: number): number {
  const fin = smoothstep(u / K.liftFadeSteps);
  return nEnd > 0 ? Math.min(fin, smoothstep((nEnd - u) / K.liftFadeSteps)) : fin;
}

const tmp = { w: -1, v: 0 };
/**
 * Evaluate the gait at step phase u with step length stepM (the simulation's planned stride).
 * `fade` (0..1) scales the swing lift, so the stride starts and ends with both feet grounded.
 * The hip dip crossfades the two stance legs across double support, so it is continuous (no step at strike or lift-off).
 * `armX` is the DIRECT counter-swing (added after the arm spring): symmetric, same phase as the opposite leg.
 */
export function sampleGait(geo: GaitGeometry, u: number, stepM: number, out: GaitSample, fade = 1): GaitSample {
  const A = stepM / (2 * geo.reach), st = geo.style;
  let dip = 0;
  for (let i = 0; i < 2; i++) {
    const a = legFraction(u, i, tmp), sw = tmp.w >= 0;
    const theta = Math.asin(clamp(A * a, -1, 1));
    out.legX[i] = -theta;
    out.footFwd[i] = stepM / 2 * a;
    const bump = sw ? Math.sin(Math.PI * tmp.w) * fade : 0;
    out.lift[i] = 1 - (1 - st.swingLift) * bump;
    out.contact[i] = sw ? 1 - bump : 1;
    dip += stanceWeight(tmp.v) * geo.legLength * (1 - Math.cos(theta));
  }
  const swing = st.armSwingRatio * thetaMax(geo.reach, stepM) * Math.sin(Math.PI * u);
  out.armX[0] = -swing; out.armX[1] = swing;
  out.dip = dip * st.hipDipScale;
  return out;
}

// ---- simulation side: per-travel locomotion state ----

export interface LocoState {
  /** Translating, with a live phase. False at rest, while turning on the spot and after a block longer than the grace. */
  striding: boolean;
  /** Step phase (0 = feet together at the start of the stride). */
  u: number;
  /** Planned step length (m), warped so the last step lands feet together. Re-solved only at feet-together. */
  stepM: number;
  nEnd: number;
  /** floor(u) at the last solve, and a replan waiting for the next feet-together. */
  planFloor: number;
  pending: boolean;
  /** Expected remaining route after this frame, to spot a replan. */
  lastR: number;
  speed: number;
  /** Curvature speed cap (m/s), slewed. NaN = unset. */
  curveV: number;
  rampT: number;
  hold: number;
  anticipating: boolean;
  anticipated: boolean;
  /** Turning on the spot toward a path heading (from standstill only). */
  turning: boolean;
  turnGoal: number | null;
  turnElapsed: number;
  turnHold: number;
  /** A stationary agent turns toward this; the heading itself is never assigned. */
  headingTarget: number | null;
  dirX: number; dirZ: number;
  brake: { left: number; dirX: number; dirZ: number; v0: number; r0: number } | null;
}
export const newLoco = (): LocoState => ({
  striding: false, u: 0, stepM: K.stepM, nEnd: 0, planFloor: 0, pending: false, lastR: NaN, speed: 0, curveV: NaN, rampT: 0, hold: 0, anticipating: false, anticipated: false,
  turning: false, turnGoal: null, turnElapsed: 0, turnHold: 0, headingTarget: null, dirX: 0, dirZ: 1, brake: null,
});
/** Back to rest (arrival, stop, cancel, long block). */
export function restLoco(l: LocoState): void {
  l.striding = false; l.speed = 0; l.rampT = 0; l.hold = 0; l.anticipating = false; l.anticipated = false; l.turning = false; l.turnGoal = null; l.brake = null; l.lastR = NaN; l.curveV = NaN; l.pending = false;
}

export const turnStepCount = (angle: number, maxStep: number = K.turnStepMaxRad) => Math.max(0, Math.ceil(Math.abs(angle) / maxStep - 1e-9));

/** Start of a stride: feet together. */
export function startStride(l: LocoState): void {
  l.striding = true; l.u = 0; l.rampT = 0; l.speed = 0; l.nEnd = 0; l.planFloor = 0; l.pending = false; l.lastR = NaN; l.curveV = NaN;
}

/**
 * Plan the stride so u reaches an integer exactly when the planned remaining distance R is walked.
 * The solve runs at the stride start and then only at feet-together (both legs at 0, nothing moves), or in the last
 * step, which must land: a replan in between waits (pending) so the stance foot never jumps.
 * Earlier steps stay within +-planWarp of the base; the last one may be anywhere in [lastStepMin, lastStepMax] x base.
 */
export function planStride(l: LocoState, R: number, base: number, replan: boolean): void {
  const fresh = l.nEnd <= 0 && l.u === 0;
  if (replan && !fresh) l.pending = true;
  // `last`: the rest of the route fits in the current step, so no feet-together phase is left to wait for.
  const crossed = Math.floor(l.u + 1e-9) > l.planFloor, last = l.nEnd - l.u <= 1 + 1e-9 || l.u + R / l.stepM <= Math.floor(l.u + 1e-9) + 1 + 1e-6;
  if (!fresh && !crossed && !(l.pending && last)) return;
  l.planFloor = Math.floor(l.u + 1e-9);
  if (fresh || l.pending || l.nEnd <= l.u) l.nEnd = Math.max(l.planFloor + 1, Math.round(l.u + R / l.stepM));
  l.pending = false;
  const toGo = l.nEnd - l.u;
  const lo = toGo > 2 - 1e-9 ? base * (1 - K.planWarp) : base * K.lastStepMin, hi = toGo > 2 - 1e-9 ? base * (1 + K.planWarp) : base * K.lastStepMax;
  l.stepM = toGo > 1e-6 ? clamp(R / toGo, lo, hi) : base;
}

/**
 * Ramp from rest, decelerate over the last decelM, cap by curvature, never below the floor. m/s.
 * `arcR` is the radius (m) of the arc being driven or approached (0 on a straight) and `arcDist` the distance to its first point
 * (0 when on it): the cap is sqrt(a r) on the arc and slopes in ahead of it (v^2 = v_arc^2 + 2 a d), so the lead-in straight
 * is not slowed. Once past, the cap lifts at the ramp rate.
 */
export function stepSpeed(l: LocoState, pace: number, R: number, dt: number, arcR = 0, arcDist = 0): number {
  l.rampT = Math.min(K.rampS, l.rampT + dt);
  const slew = pace / K.rampS * dt, cur = Number.isNaN(l.curveV) ? pace : l.curveV;
  let cap = pace;
  if (arcR > 0) { const va = Math.sqrt(K.lateralAccel * arcR); cap = Math.min(pace, Math.sqrt(va * va + 2 * K.curveDecel * arcDist)); }
  l.curveV = cap < cur ? cap : Math.min(cap, cur + slew);
  let f = Math.min(l.rampT / K.rampS, Math.sqrt(clamp(R / K.decelM, 0, 1)), l.curveV / pace);
  if (l.brake) f = Math.min(f, l.brake.v0 / pace * Math.sqrt(clamp(l.brake.left / l.brake.r0, 0, 1)));
  l.speed = pace * Math.max(K.speedFloor, f);
  return l.speed;
}

/** Distance to the next feet-together pose, or 0 when there is nothing worth completing. */
export function brakeDistance(l: LocoState): number {
  if (!l.striding) return 0;
  const r = (Math.ceil(l.u - 1e-6) - l.u) * l.stepM;
  return r < K.brakeMinM || r > K.brakeMaxSteps * l.stepM + 1e-9 ? 0 : r;
}

// ---- route corners ----

type P3 = [number, number, number];
export interface FilletResult {
  path: P3[];
  /** Corners that could not be filleted and are sharper than turnInPlaceRad: a planned stop (decelerate, plant, turn, go). */
  stops: Set<P3>;
  /** Arc points and their radius (m): the speed cap, applied only while the agent is ON the arc. */
  radius: Map<P3, number>;
  /** The first point of each arc: the straight leading to it is not capped, but the agent decelerates ahead of it. */
  arcStarts: Set<P3>;
  /** Corners above filletMinRad seen / filleted (symmetric or one-sided) / left as a planned stop. */
  corners: number; filleted: number; fallbacks: number;
}
const near = (a: P3, b: P3, eps = 1e-3) => Math.abs(a[0] - b[0]) < eps && Math.abs(a[2] - b[2]) < eps;

/**
 * An arc that starts AT corner `c` heading (ux, uz), bends toward the inside normal (nx, nz) with radius r, and ends tangent to
 * a straight line to `b`. Used when the inside of the turn is blocked (the route wraps an obstacle): the agent swings wide on the
 * open outside instead of cutting the corner. Returns the points c ... E, or null when `b` is inside the circle or the sweep passes pi.
 */
function oneSidedArc(c: P3, ux: number, uz: number, nx: number, nz: number, b: P3, r: number, elevation: (x: number, z: number) => number): P3[] | null {
  const ox = c[0] + nx * r, oz = c[2] + nz * r, wx = b[0] - ox, wz = b[2] - oz, d = Math.hypot(wx, wz);
  if (d <= r * 1.0001) return null;
  const alpha = Math.acos(r / d), base = Math.atan2(wz, wx);
  let best: { th: number } | null = null;
  for (const sgn of [-1, 1]) {
    const ang = base + sgn * alpha, ex = ox + r * Math.cos(ang), ez = oz + r * Math.sin(ang);
    const cs = ((ex - ox) * -nx + (ez - oz) * -nz) / r, sn = ((ex - ox) * ux + (ez - oz) * uz) / r;
    let th = Math.atan2(sn, cs); if (th < 0) th += 2 * Math.PI;
    if ((b[0] - ex) * (nx * sn + ux * cs) + (b[2] - ez) * (nz * sn + uz * cs) <= 0) continue; // must leave the arc toward b
    if (th < 1e-3 || th > Math.PI) continue;
    if (!best || th < best.th) best = { th };
  }
  if (!best) return null;
  const n = Math.max(1, Math.ceil(best.th / K.arcChordRad)), pts: P3[] = [];
  for (let k = 0; k <= n; k++) {
    const th = best.th * k / n, cs = Math.cos(th), sn = Math.sin(th), x = ox + r * (-nx * cs + ux * sn), z = oz + r * (-nz * cs + uz * sn);
    pts.push(k === 0 ? c : [x, elevation(x, z), z]);
  }
  return pts;
}

/**
 * Fillet every corner of a route (start excluded) with an arc: the agent keeps walking, slower through the arc, and the stride
 * phase never breaks. Order of attempts per corner: a symmetric fillet (radius shrinking to cornerMinRadiusM), then a one-sided
 * arc that swings wide on the open outside of the turn (late: starts at the corner, early: ends at it), and only if none is
 * clear, a corner sharper than turnInPlaceRad becomes a planned stop. `clear(a, b)` is the walkability / occupancy test,
 * `elevation(x, z)` the terrain. No two emitted points are within 1 mm of each other.
 */
export function filletRoute(start: P3, route: readonly P3[], clear: (a: P3, b: P3) => boolean, elevation: (x: number, z: number) => number): FilletResult {
  const out: P3[] = [], stops = new Set<P3>(), radius = new Map<P3, number>(), arcStarts = new Set<P3>();
  let corners = 0, filleted = 0, fallbacks = 0, segStart: P3 = start;
  const push = (q: P3) => { if (out.length && near(out[out.length - 1], q)) return false; out.push(q); return true; };
  const pushArc = (pts: P3[], r: number) => {
    let first = true;
    for (const q of pts) { const added = push(q); if (added || first) { radius.set(q, r); } if (first && added) arcStarts.add(q); first = false; }
    if (pts.length && !out.includes(pts[0])) { /* a duplicate of the previous point: the previous point leads the arc */ const lead = out[out.length - 1]; arcStarts.add(lead); radius.set(lead, r); }
  };
  const chordsClear = (pts: P3[]) => { for (let k = 1; k < pts.length; k++) if (!clear(pts[k - 1], pts[k])) return false; return true; };
  for (let i = 0; i < route.length; i++) {
    const c = route[i], next = route[i + 1];
    if (!next) { push(c); break; }
    const ax = c[0] - segStart[0], az = c[2] - segStart[2], bx = next[0] - c[0], bz = next[2] - c[2];
    const la = Math.hypot(ax, az), lb = Math.hypot(bx, bz);
    if (la < 1e-6 || lb < 1e-6) { push(c); segStart = c; continue; }
    const ux = ax / la, uz = az / la, vx = bx / lb, vz = bz / lb;
    const phi = Math.acos(clamp(ux * vx + uz * vz, -1, 1));
    if (phi < K.filletMinRad) { push(c); segStart = c; continue; }
    corners++;
    const lastLeg = !route[i + 2];
    // Keep the last leg longer than the arrival radius, or the agent would arrive on an arc point instead of the destination.
    const tMax = Math.max(0, Math.min(la, lastLeg ? lb - 2 * K.arriveM : lb / 2)), tanHalf = Math.tan(phi / 2);
    // Inward normal: the part of the outgoing direction perpendicular to the incoming one.
    let nx = vx - (vx * ux + vz * uz) * ux, nz = vz - (vx * ux + vz * uz) * uz; const nl = Math.hypot(nx, nz) || 1; nx /= nl; nz /= nl;
    let done = false;
    for (let r = Math.min(K.cornerRadiusM, tMax / tanHalf); r >= K.cornerMinRadiusM - 1e-9 && !done; r *= 0.85) {
      const t = r * tanHalf, ox = c[0] - ux * t + nx * r, oz = c[2] - uz * t + nz * r;
      const n = Math.max(1, Math.ceil(phi / K.arcChordRad)), pts: P3[] = [];
      for (let k = 0; k <= n; k++) {
        const th = phi * k / n, cs = Math.cos(th), sn = Math.sin(th);
        const x = ox + r * (-nx * cs + ux * sn), z = oz + r * (-nz * cs + uz * sn);
        pts.push([x, elevation(x, z), z]);
      }
      // The straight lead-in belongs to the route that was already proven; only the arc chords need a fresh check.
      if (!chordsClear(pts)) continue;
      pushArc(pts, r);
      segStart = pts[pts.length - 1]; filleted++; done = true;
    }
    // One-sided arcs: the symmetric fillet cut the inside of the turn, which is the obstacle. Swing wide on the open outside.
    for (let r = K.cornerRadiusM; r >= K.cornerMinRadiusM - 1e-9 && !done; r *= 0.85) {
      const late = oneSidedArc(c, ux, uz, nx, nz, next, r, elevation);
      if (late) {
        const e = late[late.length - 1];
        if (chordsClear(late) && clear(e, next) && !(lastLeg && Math.hypot(next[0] - e[0], next[2] - e[2]) < 2 * K.arriveM)) {
          pushArc(late, r); segStart = e; filleted++; done = true; break;
        }
      }
      // Early: the same construction travelled backwards, from the previous point through the corner.
      let rx = segStart[0] - c[0], rz = segStart[2] - c[2]; const rl = Math.hypot(rx, rz) || 1; rx /= rl; rz /= rl;
      // reversed travel arrives at c heading -v ... the arc starts at c with direction (-vx, -vz) and bends toward the previous point.
      let mx = rx - (rx * -vx + rz * -vz) * -vx, mz = rz - (rx * -vx + rz * -vz) * -vz; const ml = Math.hypot(mx, mz) || 1; mx /= ml; mz /= ml;
      const early = oneSidedArc(c, -vx, -vz, mx, mz, segStart, r, elevation);
      if (early) {
        const e = early[early.length - 1], fwd = early.slice().reverse();
        if (chordsClear(early) && clear(segStart, e)) {
          pushArc(fwd, r); segStart = c; filleted++; done = true; break;
        }
      }
    }
    if (!done) {
      fallbacks++; push(c); segStart = c;
      if (phi > K.turnInPlaceRad) stops.add(c);
    }
  }
  return { path: out, stops, radius, arcStarts, corners, filleted, fallbacks };
}

// ---- presentation side: stepped turns ----

export interface TurnState {
  yaw: number; active: boolean; from: number; step: number; elapsed: number;
  /** Planted foot (0 = Leg.L side). The other leg steps. */
  foot: 0 | 1;
  /** sin(pi p) of the current step, 0 when idle. */
  swing: number;
  /** World offset of the root pivoting about the planted foot. */
  offX: number; offZ: number;
}
export const createTurnState = (): TurnState => ({ yaw: 0, active: false, from: 0, step: 0, elapsed: 0, foot: 1, swing: 0, offX: 0, offZ: 0 });
const smooth = (p: number) => p * p * (3 - 2 * p);

/**
 * Presented yaw. Stationary: discrete steps of at most turnStepMaxRad, each eased over turnStepS, toward `goal`
 * (the simulation's final heading) or the simulation heading. Translating: the simulation heading as is.
 */
export function stepTurn(ts: TurnState, simYaw: number, goal: number | null, moving: boolean, hipHalf: number, dt: number, maxStep: number = K.turnStepMaxRad): void {
  ts.offX = 0; ts.offZ = 0; ts.swing = 0;
  if (moving) {
    // The simulation already eases its heading: presenting it as is avoids a second lag (which skates the stance feet).
    ts.active = false; ts.yaw = simYaw;
    return;
  }
  let left = dt;
  for (let guard = 0; guard < 6; guard++) {
    if (!ts.active) {
      const e = wrapAngle((goal ?? simYaw) - ts.yaw);
      if (Math.abs(e) < K.turnEps) { if (goal === null) ts.yaw = simYaw; return; }
      const n = turnStepCount(e, maxStep);
      ts.from = ts.yaw; ts.step = e / n; ts.elapsed = 0; ts.active = true; ts.foot = ts.foot ? 0 : 1;
    }
    const need = K.turnStepS - ts.elapsed;
    if (left < need) ts.elapsed += left; else { ts.elapsed = K.turnStepS; }
    left = Math.max(0, left - need);
    const p = ts.elapsed / K.turnStepS, w = smooth(p), delta = ts.step * w;
    ts.yaw = ts.from + delta; ts.swing = Math.sin(Math.PI * p);
    // Root pivots about the planted foot: (I - R(delta)) F, faded back to 0 by the end of the step.
    const sgn = ts.foot === 0 ? -1 : 1, fx = sgn * hipHalf * Math.cos(ts.from), fz = -sgn * hipHalf * Math.sin(ts.from);
    const c = Math.cos(delta), s = Math.sin(delta), bump = 1 - w;
    ts.offX = (fx - (fx * c + fz * s)) * bump; ts.offZ = (fz - (-fx * s + fz * c)) * bump;
    if (p < 1) return;
    ts.active = false; ts.swing = 0; ts.offX = 0; ts.offZ = 0;
    if (left <= 1e-9) return;
  }
}
