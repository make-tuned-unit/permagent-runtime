import { readFileSync } from 'node:fs';
import { afterEach, describe, expect, it } from 'vitest';
import { Mesh } from 'three';
import { GLTFLoader } from 'three/addons/loaders/GLTFLoader.js';
import { ROSTER } from '../agents/roster';
import { createAgentMotion, createSignals, stepAgentMotion, type MotionSignals } from './agentMotionState';
import { GAIT_DEFAULTS, GAIT_OVERRIDES, LOCOMOTION as K } from './agentMotionTokens';
import { brakeDistance, createGaitSample, filletRoute, liftFade, startStride, createTurnState, gaitFor, measureGaitGeometry, newLoco, planStride, sampleGait, stepSpeed, stepTurn, thetaMax, turnStepCount, type GaitGeometry } from './agentStride';
import { heroProportions } from './heroRobot';
import { heroNode } from './heroRig';

const DT = 1 / 60;
const GEO: GaitGeometry = { reach: 0.68, legLength: 0.68, hipHalf: 0.125, style: GAIT_DEFAULTS };

async function loadKit() {
  const bytes = readFileSync(new URL('../../../../public/world/garden-hero/hero-kit-v3b.glb', import.meta.url));
  const size = bytes.readUInt32LE(12), json = JSON.parse(bytes.subarray(20, 20 + size).toString());
  for (const mesh of json.meshes) for (const primitive of mesh.primitives) delete primitive.material;
  const text = Buffer.from(JSON.stringify(json)), padded = Buffer.alloc(Math.ceil(text.length / 4) * 4, 32); text.copy(padded);
  const bin = bytes.subarray(20 + size), header = Buffer.alloc(20); bytes.copy(header, 0, 0, 12);
  header.writeUInt32LE(20 + padded.length + bin.length, 8); header.writeUInt32LE(padded.length, 12); header.writeUInt32LE(0x4e4f534a, 16);
  const fixture = Buffer.concat([header, padded, bin]);
  return new GLTFLoader().parseAsync(fixture.buffer.slice(fixture.byteOffset, fixture.byteOffset + fixture.byteLength), '');
}

describe('measured leg geometry', () => {
  it('reads the leg pivot height and hip half-width from the real kit (Leg.L / Leg.R), scaled by the agent proportions', async () => {
    const gltf = await loadKit(), robot = heroNode(gltf.scene, 'robot')!;
    const limbs = ['Arm.L', 'Arm.R', 'Leg.L', 'Leg.R'].map(n => heroNode(robot, n));
    const geo = measureGaitGeometry(limbs, [1, 1, 1])!;
    expect(geo.legLength).toBeCloseTo(0.68, 6); expect(geo.hipHalf).toBeCloseTo(0.125, 6); expect(geo.reach).toBeCloseTo(0.68, 6);
    const strix = measureGaitGeometry(limbs, heroProportions('strix'))!;
    expect(strix.reach).toBeCloseTo(0.68 * 1.05, 6); expect(strix.hipHalf).toBeCloseTo(0.125 * 1.1, 6); expect(strix.legLength).toBeCloseTo(0.68, 6);
    // theta max and hip dip follow from the measurement, never from a literal.
    const theta = thetaMax(geo.reach, K.stepM), dip = geo.legLength * (1 - Math.cos(theta));
    expect(theta).toBeCloseTo(0.3128, 3); expect(dip).toBeCloseTo(0.0331, 3);
    expect(measureGaitGeometry([undefined, undefined, undefined, undefined], [1, 1, 1])).toBeNull();
    gltf.scene.traverse(n => { if (n instanceof Mesh) n.geometry.dispose(); });
  });
});

describe('gaitFor', () => {
  afterEach(() => { for (const k of Object.keys(GAIT_OVERRIDES)) delete GAIT_OVERRIDES[k]; });
  it('gives every agent the shared defaults until the redesign supplies overrides', () => {
    expect(Object.keys(GAIT_OVERRIDES)).toEqual([]);
    for (const a of ROSTER) expect(gaitFor(a.id), a.id).toEqual(GAIT_DEFAULTS);
    expect(GAIT_DEFAULTS).toEqual({ strideScale: 1, cadence: 1, turnStepScale: 1, hipDipScale: 0.85, armSwingRatio: K.armRatio, swingLift: K.swingLift });
  });
  it('merges a per-agent partial of ratios over the defaults and leaves everyone else alone', () => {
    GAIT_OVERRIDES.strix = { strideScale: 1.1, hipDipScale: 0.5 };
    expect(gaitFor('strix')).toEqual({ ...GAIT_DEFAULTS, strideScale: 1.1, hipDipScale: 0.5 });
    expect(gaitFor('henry')).toEqual(GAIT_DEFAULTS);
    // The stride length still derives from the measured leg: the override only scales it.
    const geo = { ...GEO, style: gaitFor('strix') }, s = createGaitSample();
    sampleGait(geo, 0.5, K.stepM * 1.1, s);
    expect(s.footFwd[1]).toBeCloseTo(K.stepM * 1.1 / 2, 9);
    expect(s.dip).toBeCloseTo(0.5 * GEO.legLength * (1 - Math.cos(thetaMax(GEO.reach, K.stepM * 1.1))), 9);
  });
});

describe('stride-matched gait', () => {
  it('lands feet together at every integer step phase, with the legs in opposition and no hip dip', () => {
    const s = createGaitSample();
    for (let n = 0; n < 5; n++) {
      sampleGait(GEO, n, K.stepM, s);
      expect(s.legX[0]).toBeCloseTo(0, 9); expect(s.legX[1]).toBeCloseTo(0, 9); expect(s.dip).toBeCloseTo(0, 9);
    }
    sampleGait(GEO, 0.5, K.stepM, s);
    expect(s.legX[0]).toBeCloseTo(-s.legX[1], 9); expect(Math.abs(s.legX[0])).toBeCloseTo(thetaMax(GEO.reach, K.stepM), 6);
    expect(s.armX[0]).toBeCloseTo(-K.armRatio * s.legX[0], 9);
  });
  it('lifts only the swing leg; the hip dip is the compass-gait dip (down, 0.85 of L(1 - cos theta)) and is continuous', () => {
    const s = createGaitSample(); let minLift = 1, maxDip = 0, prevDip = NaN, maxJump = 0;
    const du = 0.002;
    for (let u = 0; u < 4; u += du) {
      sampleGait(GEO, u, K.stepM, s); minLift = Math.min(minLift, s.lift[0], s.lift[1]); maxDip = Math.max(maxDip, s.dip);
      expect(s.dip).toBeGreaterThanOrEqual(0);
      if (!Number.isNaN(prevDip)) maxJump = Math.max(maxJump, Math.abs(s.dip - prevDip));
      prevDip = s.dip;
    }
    expect(minLift).toBeCloseTo(K.swingLift, 3);
    expect(maxDip).toBeCloseTo(GAIT_DEFAULTS.hipDipScale * GEO.legLength * (1 - Math.cos(thetaMax(GEO.reach, K.stepM))), 4); // ~2.8 cm
    expect(maxDip).toBeLessThan(0.03);
    // No step at strike or lift-off: the old gait jumped 1.4 cm between two samples; the natural slope is ~0.13 m per step.
    expect(maxJump).toBeLessThan(0.13 * du * 1.5);
  });
  it('grounds the swing foot at both ends of a stride (lift fades in over the first half step and out over the last)', () => {
    const s = createGaitSample(); let prev = 1, maxStep = 0;
    for (let u = 0; u <= 6; u += 0.01) {
      sampleGait(GEO, u, K.stepM, s, liftFade(u, 6)); const lift = Math.min(s.lift[0], s.lift[1]);
      maxStep = Math.max(maxStep, Math.abs(lift - prev)); prev = lift;
      if (u === 0 || u > 5.999) expect(lift).toBeCloseTo(1, 9);
    }
    expect(maxStep).toBeLessThan(0.004); // the old gait snapped 0.04 in one frame at the start and at arrival
    expect(liftFade(0, 6)).toBe(0); expect(liftFade(3, 6)).toBe(1); expect(liftFade(6.0001, 6)).toBe(0);
  });
  it('arm counter-swing is direct, symmetric, and opposes the same-side leg', () => {
    const s = createGaitSample();
    for (const u of [0.25, 0.5, 0.75, 1.25, 1.5]) {
      sampleGait(GEO, u, K.stepM, s);
      for (let i = 0; i < 2; i++) expect(Math.sign(s.armX[i]) === -Math.sign(s.legX[i]) || Math.abs(s.legX[i]) < 1e-9).toBe(true);
    }
    sampleGait(GEO, 0.5, K.stepM, s); expect(Math.abs(s.armX[0])).toBeCloseTo(K.armRatio * thetaMax(GEO.reach, K.stepM), 9);
  });
  it('plans the stride so the last step lands feet together, within the warp', () => {
    for (const R of [0.5, 0.9, 1.7, 3.3, 5.31, 12.04]) for (const dt of [1 / 30, 1 / 60, 1 / 144]) {
      const l = newLoco(), base = K.stepM; startStride(l); let left = R;
      for (let i = 0; i < 20000 && left > 1e-9; i++) {
        planStride(l, left, base, false);
        const v = stepSpeed(l, 1, left, dt), d = Math.min(v * dt, left); left -= d; l.u += d / l.stepM;
        expect(l.stepM).toBeLessThanOrEqual(base * (l.nEnd - l.u > 2 ? 1 + K.planWarp : K.lastStepMax) + 1e-9);
      }
      const frac = Math.abs(l.u - Math.round(l.u));
      expect(frac, `R=${R} dt=${dt} u=${l.u}`).toBeLessThan(0.01);
    }
  });
  it('re-solves the stride only at feet-together, so a replan mid-step never moves the stance foot, and still lands on an integer', () => {
    const l = newLoco(), base = K.stepM; startStride(l); let left = 6, bumped = false, changes = 0;
    for (let i = 0; i < 20000 && left > 1e-9; i++) {
      const before = l.stepM, replan = !bumped && l.u > 2.3;
      if (replan) { left += 0.07; bumped = true; }
      planStride(l, left, base, replan);
      if (i > 0 && l.stepM !== before) { changes++; expect(Math.abs(l.u - Math.round(l.u)), `stepM changed at u=${l.u}`).toBeLessThan(0.06); }
      const d = Math.min(stepSpeed(l, 1, left, 1 / 60) / 60, left); left -= d; l.u += d / l.stepM;
    }
    expect(changes).toBeGreaterThan(1); expect(Math.abs(l.u - Math.round(l.u))).toBeLessThan(0.01);
  });
  it('speed ramps from the floor over 0.25 s and decelerates over the last 0.35 m without stalling', () => {
    const l = newLoco(); l.striding = true;
    expect(stepSpeed(l, 1, 10, DT)).toBeLessThan(0.2);
    let v = 0; for (let i = 0; i < 30; i++) v = stepSpeed(l, 1, 10, DT);
    expect(v).toBeCloseTo(1, 6);
    expect(stepSpeed(l, 1, 0.1, DT)).toBeLessThan(0.6); expect(stepSpeed(l, 1, 0, DT)).toBeCloseTo(K.speedFloor, 9);
  });
});

describe('route corners', () => {
  const P = (x: number, z: number): [number, number, number] => [x, 0, z], flat = () => 0;
  it('fillets a corner with a tangent-continuous arc whose points carry the radius (the speed cap)', () => {
    const route = [P(0, 4), P(4, 4)], r = filletRoute(P(0, 0), route, () => true, flat);
    expect(r.fallbacks).toBe(0); expect(r.filleted).toBe(1); expect(r.stops.size).toBe(0);
    expect(r.path.length).toBeGreaterThan(3); expect(r.path[r.path.length - 1]).toBe(route[1]);
    const arc = r.path.slice(0, -1); for (const q of arc) { const rad = r.radius.get(q)!; expect(rad).toBeGreaterThanOrEqual(K.cornerMinRadiusM - 1e-9); expect(rad).toBeLessThanOrEqual(K.cornerRadiusM + 1e-9); }
    // Starts on the incoming leg (x = 0, heading +z) and ends on the outgoing one (z = 4, heading +x).
    expect(arc[0][0]).toBeCloseTo(0, 9); expect(arc[arc.length - 1][2]).toBeCloseTo(4, 9);
    let maxTurn = 0; for (let i = 2; i < r.path.length; i++) { const a = Math.atan2(r.path[i - 1][0] - r.path[i - 2][0], r.path[i - 1][2] - r.path[i - 2][2]), b = Math.atan2(r.path[i][0] - r.path[i - 1][0], r.path[i][2] - r.path[i - 1][2]); maxTurn = Math.max(maxTurn, Math.abs(b - a)); }
    expect(maxTurn).toBeLessThanOrEqual(K.arcChordRad + 1e-6);
  });
  it('shrinks the radius until the arc is clear, then falls back: a planned stop only for a corner sharper than 1.0 rad', () => {
    const route = [P(0, 4), P(4, 4)];
    const tight = filletRoute(P(0, 0), route, (a, b) => Math.hypot((a[0] + b[0]) / 2 - 0.6, (a[2] + b[2]) / 2 - 3.4) > 0.35, flat); // blocks the inside of the corner
    expect(tight.filleted + tight.fallbacks).toBe(1);
    const never = filletRoute(P(0, 0), route, () => false, flat);
    expect(never.fallbacks).toBe(1); expect(never.stops.has(route[0])).toBe(true); expect(never.path).toEqual(route);
    const gentle = [P(0, 4), P(1.4, 8)]; // about 0.34 rad: not above the stop threshold
    const g = filletRoute(P(0, 0), gentle, () => false, flat);
    expect(g.fallbacks).toBe(1); expect(g.stops.size).toBe(0);
    const straight = filletRoute(P(0, 0), [P(0, 3), P(0, 6)], () => false, flat); expect(straight.corners).toBe(0);
  });
  it('slows through an arc by curvature without stopping', () => {
    const l = newLoco(); startStride(l); for (let i = 0; i < 40; i++) stepSpeed(l, 1, 20, DT, 0);
    let v = 1, min = 1; for (let i = 0; i < 120; i++) { v = stepSpeed(l, 1, 20, DT, 0.3); min = Math.min(min, v); }
    expect(v).toBeCloseTo(Math.sqrt(K.lateralAccel * 0.3), 6); expect(min).toBeGreaterThan(0.5);
    for (let i = 0; i < 60; i++) v = stepSpeed(l, 1, 20, DT, 0); expect(v).toBeCloseTo(1, 6);
  });
  it('scales the turn step with the gait style ratio', () => {
    expect(turnStepCount(Math.PI, K.turnStepMaxRad)).toBe(6); expect(turnStepCount(Math.PI, K.turnStepMaxRad * 0.5)).toBe(11);
    const ts = createTurnState(); let max = 0; for (let t = 0; t < 4; t += DT) { stepTurn(ts, 0, 1.2, false, 0.125, DT, K.turnStepMaxRad * 0.5); max = Math.max(max, Math.abs(ts.step)); }
    expect(max).toBeLessThanOrEqual(K.turnStepMaxRad * 0.5 + 1e-9);
  });
});

describe('brake half-step', () => {
  it('completes the stride to the next feet-together pose, never more than a step, and nothing when there is nothing to complete', () => {
    const l = newLoco(); l.striding = true; l.stepM = K.stepM;
    l.u = 3.7; expect(brakeDistance(l)).toBeCloseTo(0.3 * K.stepM, 9);
    l.u = 3.1; expect(brakeDistance(l)).toBeCloseTo(0.9 * K.stepM, 9); expect(brakeDistance(l)).toBeLessThanOrEqual(K.stepM);
    l.u = 3.999; expect(brakeDistance(l)).toBe(0); l.u = 4; expect(brakeDistance(l)).toBe(0);
    l.striding = false; l.u = 3.5; expect(brakeDistance(l)).toBe(0);
  });
});

describe('turns', () => {
  it('splits a turn into ceil(angle / 0.6) equal steps, each eased over the turn-step token, ending exactly on the goal', () => {
    expect(turnStepCount(0.6)).toBe(1); expect(turnStepCount(0.61)).toBe(2); expect(turnStepCount(Math.PI)).toBe(6);
    const ts = createTurnState(); let starts = 0, lastFrom = NaN, maxStep = 0, t = 0, lastYaw = 0;
    for (; t < 5; t += DT) {
      stepTurn(ts, 0, Math.PI - 0.0001, false, 0.125, DT);
      if (ts.active && ts.from !== lastFrom) { starts++; lastFrom = ts.from; }
      maxStep = Math.max(maxStep, Math.abs(ts.step));
      expect(Math.abs(ts.offX) + Math.abs(ts.offZ)).toBeLessThanOrEqual(0.125 * K.turnStepMaxRad + 1e-9);
      lastYaw = ts.yaw;
      if (!ts.active && Math.abs(Math.PI - 0.0001 - ts.yaw) < 1e-6) break;
    }
    expect(starts).toBe(6); expect(maxStep).toBeLessThanOrEqual(K.turnStepMaxRad + 1e-9);
    expect(t).toBeCloseTo(6 * K.turnStepS, 1); expect(lastYaw).toBeCloseTo(Math.PI - 0.0001, 6);
  });
  it('presents the simulation heading as is while walking', () => {
    const ts = createTurnState(); stepTurn(ts, 1, null, true, 0.125, DT);
    expect(ts.yaw).toBe(1); expect(ts.active).toBe(false); // no second lag on top of the simulation's own easing
  });
});

describe('Reduce Motion', () => {
  it('has no gait, no beats and the simulation yaw at once', () => {
    const m = createAgentMotion(), s = createSignals();
    Object.assign(s, { reduced: true, t: DT });
    stepAgentMotion(m, s, DT);
    Object.assign(s, { t: 2 * DT, moving: true, anticipating: true, gait: { geo: GEO, u: 0.5, stepM: K.stepM }, sim: { x: 0, y: 0, z: 1, heading: 2.5 } } as Partial<MotionSignals>);
    const p = stepAgentMotion(m, s, DT);
    expect(p.legs[0].x).toBe(0); expect(p.legs[1].x).toBe(0); expect(p.root.dip).toBe(0); expect(p.root.yaw).toBe(2.5); expect(m.fired).toEqual([]);
    Object.assign(s, { t: 3 * DT, moving: false, anticipating: false });
    stepAgentMotion(m, s, DT); expect(m.fired).toEqual([]); // no plant or settle either
  });
  it('walking agents fire anticipate, plant and settle (once) when motion is allowed, and never on a reseed', () => {
    const m = createAgentMotion(), s = createSignals(); let t = 0;
    const run = (n: number, patch: Partial<MotionSignals>) => { Object.assign(s, patch); for (let i = 0; i < n; i++) { s.t = (t += DT); stepAgentMotion(m, s, DT); } };
    run(10, {});
    run(3, { anticipating: true }); run(1, { anticipating: false, moving: true, gait: { geo: GEO, u: 0.1, stepM: K.stepM } });
    run(30, {}); run(1, { moving: false }); run(60, {});
    expect(m.fired).toEqual(['anticipate', 'plant', 'settle']);
  });
});
