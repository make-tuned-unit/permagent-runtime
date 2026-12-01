import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { Mesh, Vector3 } from 'three';
import { advanceHabitatAgent, clearAmbientHabitatTravel, commandHabitatAgent, findHabitatPath, getHabitatTravel, getLastHabitatFillet, initializeHabitatAgent, setHabitatHeadingTarget, setRoute, stopHabitatAgent } from './habitatMotion';
import { getForumMotion } from './ForumInhabitants';
import { HABITAT_START, HABITAT_STATIONS, ORCHESTRATOR_TABLE_SEAT, habitatCollisionSource, habitatElevation, habitatWalkable, stationFor, type Point3 } from './habitatLayout';
import { attemptWalk, registerForumCollision } from './walkCollision';
import { LOCOMOTION as K } from './agentMotionTokens';
import { measureGaitGeometry, newLoco, startStride, stepSpeed, wrapAngle } from './agentStride';
import { createAgentMotion, createSignals, stepAgentMotion } from './agentMotionState';
import { heroProportions } from './heroRobot';

const reduce = vi.hoisted(() => ({ on: false }));
vi.mock('../../../styles/tokens', async importOriginal => ({ ...(await importOriginal<typeof import('../../../styles/tokens')>()), getReduceMotion: () => reduce.on }));

let release = () => {}, source: ReturnType<typeof habitatCollisionSource>;
beforeEach(() => { reduce.on = false; source = habitatCollisionSource(); release = registerForumCollision(source); HABITAT_STATIONS.forEach(s => initializeHabitatAgent(s.id)); });
afterEach(() => {
  release(); const materials = new Set<{ dispose: () => void }>();
  source.traverse(o => { if (o instanceof Mesh) { o.geometry.dispose(); (Array.isArray(o.material) ? o.material : [o.material]).forEach(m => materials.add(m)); } });
  materials.forEach(m => m.dispose());
});
const pos = () => { const m = getForumMotion('henry')!; return [m.x, m.z] as const; };
const dest: Point3 = [0.5, habitatElevation(0.5, 8.5), 8.5];
/** Run until travel ends (or the cap). Returns the frames used. */
function walk(dt: number, cap = 4000, on?: (frame: number) => void) {
  let n = 0; for (; n < cap && getHabitatTravel('henry')?.moving; n++) { advanceHabitatAgent('henry', dt); on?.(n); } return n;
}

describe('locomotion in the simulation', () => {
  it.each([1 / 30, 1 / 60, 1 / 144])('arrives with the stride phase on an integer step (feet together) at dt=%f', dt => {
    expect(commandHabitatAgent('henry', dest)).toBe(true);
    walk(dt);
    const t = getHabitatTravel('henry')!, l = t.loco;
    expect(t.label).toBe('Arrived');
    expect(Math.hypot(pos()[0] - dest[0], pos()[1] - dest[2])).toBeLessThan(K.arriveM);
    expect(Math.abs(l.u - Math.round(l.u))).toBeLessThan(0.03); // 0.03 step is 1.2 cm of foot
    expect(l.u).toBeGreaterThan(5);
    expect(l.striding).toBe(false); expect(getForumMotion('henry')!.walking).toBe(false);
  });
  it('holds speed at 0 for the anticipate beat, ramps over 0.25 s, then walks; no anticipation under Reduce Motion paths', () => {
    const m = getForumMotion('henry')!;
    expect(commandHabitatAgent('henry', dest)).toBe(true);
    const aimAt = getHabitatTravel('henry')!.path[0]; m.heading = Math.atan2(aimAt[0] - m.x, aimAt[2] - m.z); // facing the route: no turn first
    const start = pos(); let held = 0, first = -1;
    for (let i = 0; i < 90; i++) {
      advanceHabitatAgent('henry', 1 / 60);
      if (Math.hypot(pos()[0] - start[0], pos()[1] - start[1]) < 1e-9) { held++; expect(getHabitatTravel('henry')!.loco.anticipating).toBe(true); } else if (first < 0) first = i;
    }
    expect(held / 60).toBeGreaterThanOrEqual(K.anticipateS - 1 / 60); expect(held / 60).toBeLessThanOrEqual(K.anticipateS + 2 / 60);
    // 0.25 s after the first step the pace is still under full speed.
    const p = stationFor('henry').pace, l = getHabitatTravel('henry')!.loco;
    expect(l.speed).toBeLessThanOrEqual(p + 1e-9); expect(l.striding).toBe(true);
  });
  it('turns on the spot above 1.0 rad without translating, then walks only after the stepped turn has had time', () => {
    const m = getForumMotion('henry')!, aim = Math.atan2(dest[0] - m.x, dest[2] - m.z);
    m.heading = aim + 2.5;
    expect(commandHabitatAgent('henry', dest)).toBe(true);
    const start = pos(); let frames = 0, turnedFor = 0;
    for (; frames < 400; frames++) {
      advanceHabitatAgent('henry', 1 / 60);
      const l = getHabitatTravel('henry')!.loco;
      if (l.turning) { turnedFor++; expect(Math.hypot(pos()[0] - start[0], pos()[1] - start[1])).toBeLessThan(1e-9); expect(m.walking).toBe(false); expect(l.turnGoal).toBeCloseTo(aim, 6); }
      else if (m.walking) break;
    }
    const steps = Math.ceil(2.5 / K.turnStepMaxRad);
    expect(turnedFor / 60).toBeGreaterThanOrEqual(steps * K.turnStepS - 2 / 60);
    // Rate cap: 2.4 rad/s, so 2.5 rad takes about a second; the presenter's 4 steps hold it for 1.28 s.
    expect(Math.abs(wrapAngle(m.heading - aim))).toBeLessThan(0.1);
  });
  it('does not turn on the spot at or below 1.0 rad of error', () => {
    const m = getForumMotion('henry')!, aim = Math.atan2(dest[0] - m.x, dest[2] - m.z);
    m.heading = aim + 0.9; expect(commandHabitatAgent('henry', dest)).toBe(true);
    for (let i = 0; i < 60; i++) { advanceHabitatAgent('henry', 1 / 60); expect(getHabitatTravel('henry')!.loco.turning).toBe(false); }
  });
  it('turns a stationary agent toward its heading target and never assigns the heading', () => {
    const m = getForumMotion('henry')!, start = m.heading, target = wrapAngle(start + 2);
    setHabitatHeadingTarget('henry', target);
    let maxJump = 0, prev = m.heading;
    for (let i = 0; i < 240; i++) { advanceHabitatAgent('henry', 1 / 60); maxJump = Math.max(maxJump, Math.abs(wrapAngle(m.heading - prev))); prev = m.heading; }
    expect(maxJump).toBeLessThanOrEqual(K.turnRate / 60 + 1e-9);
    expect(Math.abs(wrapAngle(m.heading - target))).toBeLessThan(K.turnEps + 1e-6);
    expect(getHabitatTravel('henry')!.loco.headingTarget).toBeNull();
  });
  it('a work arrival turns to the station heading instead of snapping to it', () => {
    const station = stationFor('henry'); const m = getForumMotion('henry')!;
    expect(commandHabitatAgent('henry', dest)).toBe(true); walk(1 / 30);
    expect(commandHabitatAgent('henry', [...station.position], 'Returning to workstation', true, 'work')).toBe(true);
    walk(1 / 30);
    expect(getHabitatTravel('henry')!.label).toBe('At workstation');
    const atArrival = Math.abs(wrapAngle(m.heading - station.heading)); // not snapped on arrival
    expect(getHabitatTravel('henry')!.loco.headingTarget).toBeCloseTo(station.heading, 9);
    let maxJump = 0, prev = m.heading;
    for (let i = 0; i < 400; i++) { advanceHabitatAgent('henry', 1 / 60); maxJump = Math.max(maxJump, Math.abs(wrapAngle(m.heading - prev))); prev = m.heading; }
    expect(atArrival).toBeGreaterThan(0.05); expect(maxJump).toBeLessThanOrEqual(K.turnRate / 60 + 1e-9);
    expect(Math.abs(wrapAngle(m.heading - station.heading))).toBeLessThan(K.turnEps + 1e-6);
  });
  it('user Stop flips ownership at once, then brakes into the next feet-together pose within a step', () => {
    expect(commandHabitatAgent('henry', [0.5, habitatElevation(0.5, 12), 12])).toBe(true);
    const m = getForumMotion('henry')!, l = getHabitatTravel('henry')!.loco;
    for (let i = 0; i < 400 && !(l.striding && l.u > 3.15 && l.u % 1 > 0.25 && l.u % 1 < 0.6); i++) advanceHabitatAgent('henry', 1 / 60);
    expect(l.striding).toBe(true);
    const before = pos(), u0 = l.u;
    stopHabitatAgent('henry');
    const t = getHabitatTravel('henry')!;
    expect(t.moving).toBe(false); expect(t.label).toBe('Movement paused'); expect(t.source).toBe('user'); expect(t.path).toEqual([]);
    expect(l.brake).not.toBeNull();
    for (let i = 0; i < 200 && l.brake; i++) advanceHabitatAgent('henry', 1 / 60);
    expect(l.brake).toBeNull(); advanceHabitatAgent('henry', 1 / 60); expect(m.walking).toBe(false); expect(t.label).toBe('Movement paused');
    const extra = Math.hypot(pos()[0] - before[0], pos()[1] - before[1]);
    expect(extra).toBeLessThanOrEqual(K.stepM * K.brakeMaxSteps + 1e-6); expect(extra).toBeGreaterThan(K.brakeMinM);
    expect(Math.abs(l.u - Math.round(l.u))).toBeLessThan(0.02); expect(Math.round(l.u)).toBe(Math.ceil(u0));
  });
  it('the brake is dropped when another agent blocks it (attemptWalk plus the occupied check)', () => {
    expect(commandHabitatAgent('henry', [0.5, habitatElevation(0.5, 12), 12])).toBe(true);
    const m = getForumMotion('henry')!, l = getHabitatTravel('henry')!.loco;
    for (let i = 0; i < 400 && !(l.striding && l.u > 3.15 && l.u % 1 > 0.25 && l.u % 1 < 0.6); i++) advanceHabitatAgent('henry', 1 / 60);
    const o = getForumMotion('council')!; o.x = m.x + l.dirX * 0.9; o.z = m.z + l.dirZ * 0.9; o.y = m.y;
    stopHabitatAgent('henry');
    expect(l.brake).toBeNull(); expect(l.striding).toBe(false);
  });
  it('under Reduce Motion the agent relocates: path proven, ownership and labels as on arrival, heading applied at once', () => {
    reduce.on = true;
    const m = getForumMotion('henry')!;
    expect(commandHabitatAgent('henry', dest)).toBe(true);
    const t = getHabitatTravel('henry')!;
    expect([m.x, m.z]).toEqual([dest[0], dest[2]]); expect(t.moving).toBe(false); expect(t.label).toBe('Arrived'); expect(t.source).toBe('none'); expect(t.path).toEqual([]); expect(m.walking).toBe(false);
    const station = stationFor('henry');
    expect(commandHabitatAgent('henry', [...station.position], 'Returning to workstation', true, 'work')).toBe(true);
    expect(getHabitatTravel('henry')!.label).toBe('At workstation'); expect(m.heading).toBeCloseTo(station.heading, 9); expect(getHabitatTravel('henry')!.source).toBe('none');
    // An unreachable destination is still refused (the path is proven first), and nothing moves.
    const at = pos(); expect(commandHabitatAgent('henry', [20, 0, 0])).toBe(false); expect(pos()).toEqual(at);
  });
});

// ---- real routes through the real simulation and the real presenter ----

const DT = 1 / 60;
const station = (id: string) => stationFor(id).position;
interface Drive {
  frames: number; len: number; fired: string[]; stops: number; maxStraightMm: number; maxCurvedMm: number; straightChecked: number;
  maxDipStep: number; maxLiftStep: number; dropouts: number; stoppedMidRoute: number; uBackwards: number; stepMChangesOffFeetTogether: number; arrived: boolean;
  plantFrames: number[];
  /** Phase (steps) at each plant: a whole step means the feet landed together. */
  plantU: number[];
  /** Peak heading rate (rad/s) while striding. */
  maxYawRate: number;
}
/** Walk henry from `from` to `to` (optionally re-commanding mid-walk) and measure the presented pose by forward kinematics. */
function drive(from: Point3, to: Point3, opts: { id?: string; recommand?: { frame: number; to: Point3 | ((m: { x: number; y: number; z: number }, dirX: number, dirZ: number) => Point3) }; cap?: number } = {}): Drive {
  const id = opts.id ?? 'henry';
  HABITAT_STATIONS.forEach((s, i) => { if (s.id !== id) { const o = getForumMotion(s.id)!; o.x = 300 + i * 3; o.z = 300; } });
  const m = getForumMotion(id)!; m.x = from[0]; m.y = from[1]; m.z = from[2];
  expect(commandHabitatAgent(id, to)).toBe(true);
  const t = getHabitatTravel(id)!, l = () => getHabitatTravel(id)!.loco;
  m.heading = Math.atan2(t.path[0][0] - m.x, t.path[0][2] - m.z);
  const len = (() => { let r = 0, x = m.x, z = m.z; for (const p of t.path) { r += Math.hypot(p[0] - x, p[2] - z); x = p[0]; z = p[2]; } return r; })();
  const stops = t.stops.size;
  const props = heroProportions(id), geo = measureGaitGeometry([undefined, undefined, { position: { x: -0.125, y: 0.68 } }, { position: { x: 0.125, y: 0.68 } }], props)!;
  const mo = createAgentMotion(), s = createSignals(); s.ambientOn = false;
  const out: Drive = { frames: 0, len, fired: [], stops, maxStraightMm: 0, maxCurvedMm: 0, straightChecked: 0, maxDipStep: 0, maxLiftStep: 0, dropouts: 0, stoppedMidRoute: 0, uBackwards: 0, stepMChangesOffFeetTogether: 0, arrived: false, plantFrames: [], plantU: [], maxYawRate: 0 };
  let prevFeet: { x: number; z: number; ok: boolean }[] | null = null, prevYaw = 0, prevDip = NaN, prevLift = [1, 1], prevU = NaN, prevStep = NaN, started = false, prevFired = 0, lastStrideU = 0, prevHeading = m.heading;
  for (let f = 0; f < (opts.cap ?? 6000); f++) {
    if (opts.recommand && f === opts.recommand.frame) { const to2 = typeof opts.recommand.to === 'function' ? opts.recommand.to(m, l().dirX, l().dirZ) : opts.recommand.to; expect(commandHabitatAgent(id, to2)).toBe(true); }
    const tt = getHabitatTravel(id)!;
    if (f > 0 && !tt.moving && !m.walking && !l().striding && !l().brake) { out.arrived = true; break; }
    advanceHabitatAgent(id, DT);
    const lo = l();
    if (m.walking) started = true;
    if (lo.striding && m.walking) out.maxYawRate = Math.max(out.maxYawRate, Math.abs(wrapAngle(m.heading - prevHeading)) / DT);
    prevHeading = m.heading;
    if (started && tt.moving && lo.striding && !m.walking) out.dropouts++;
    if (started && tt.moving && !lo.striding && !lo.turning && !lo.anticipating) out.stoppedMidRoute++;
    if (lo.striding && prevU === prevU && lo.u < prevU - 1e-9) out.uBackwards++;
    if (lo.striding && prevStep === prevStep && Math.abs(lo.stepM - prevStep) > 1e-9 && Math.abs(lo.u - Math.round(lo.u)) > 0.06 && prevU !== 0) out.stepMChangesOffFeetTogether++;
    if (lo.striding) lastStrideU = lo.u;
    prevU = lo.striding ? lo.u : NaN; prevStep = lo.striding ? lo.stepM : NaN;
    Object.assign(s, { t: (f + 1) * DT, reduced: false, moving: lo.striding, anticipating: lo.anticipating, turnGoal: lo.turnGoal ?? lo.headingTarget ?? null });
    s.gait.geo = geo; s.gait.u = lo.u; s.gait.stepM = lo.stepM; s.gait.nEnd = lo.nEnd; s.sim.x = m.x; s.sim.y = m.y; s.sim.z = m.z; s.sim.heading = m.heading;
    const p = stepAgentMotion(mo, s, DT);
    if (mo.fired.length > prevFired) { for (let k = prevFired; k < mo.fired.length; k++) if (mo.fired[k] === 'plant') { out.plantFrames.push(f); out.plantU.push(lastStrideU); } prevFired = mo.fired.length; }
    if (started) {
      if (!Number.isNaN(prevDip)) out.maxDipStep = Math.max(out.maxDipStep, Math.abs(p.root.dip - prevDip));
      for (let i = 0; i < 2; i++) out.maxLiftStep = Math.max(out.maxLiftStep, Math.abs(p.legs[i].lift - prevLift[i]));
    }
    prevDip = p.root.dip; prevLift = [p.legs[0].lift, p.legs[1].lift];
    // Feet from the presented leg ANGLES, hip half-width and root (not pose.feet): forward reach = reach x sin(-legX) x lift.
    const cy = Math.cos(p.root.yaw), sy = Math.sin(p.root.yaw);
    const feet = [0, 1].map(i => { const lat = (i ? 1 : -1) * geo.hipHalf, fw = geo.reach * Math.sin(-p.legs[i].x) * p.legs[i].lift; return { x: p.root.x + lat * cy + fw * sy, z: p.root.z - lat * sy + fw * cy, ok: p.legs[i].lift === 1 && lo.striding }; });
    if (prevFeet) for (let i = 0; i < 2; i++) if (feet[i].ok && prevFeet[i].ok) {
      const d = Math.hypot(feet[i].x - prevFeet[i].x, feet[i].z - prevFeet[i].z) * 1000;
      if (Math.abs(p.root.yaw - prevYaw) < 2e-4) { out.straightChecked++; out.maxStraightMm = Math.max(out.maxStraightMm, d); } else out.maxCurvedMm = Math.max(out.maxCurvedMm, d);
    }
    prevFeet = feet; prevYaw = p.root.yaw; out.frames = f + 1;
  }
  out.fired = [...mo.fired];
  return out;
}

describe('real routes: no stop at corners, continuous gait, exact stance foot', () => {
  it('walks START to the watcher (many corners, no planned stop) with one plant, no dropouts, a continuous hip and a stationary stance foot', () => {
    const r = drive(HABITAT_START, station('watcher'));
    expect(r.arrived).toBe(true);
    expect(r.stops).toBe(0);
    expect(r.fired.filter(k => k === 'plant')).toHaveLength(1); expect(r.fired.filter(k => k === 'settle')).toHaveLength(1);
    expect(r.dropouts).toBe(0); expect(r.stoppedMidRoute).toBe(0); expect(r.uBackwards).toBe(0); expect(r.stepMChangesOffFeetTogether).toBe(0);
    expect(r.straightChecked).toBeGreaterThan(1000); expect(r.maxStraightMm).toBeLessThan(0.2);
    expect(r.maxCurvedMm).toBeLessThan(15); // arcs: the rigid root sweeps the hips (was 19 mm per frame on the same route)
    expect(r.maxDipStep).toBeLessThan(0.0065); expect(r.maxLiftStep).toBeLessThan(0.01); // was 1.8 cm and 4 cm per frame
  });
  it('walks START to the reader with no stop anywhere: every corner (including the bridge foot) is an arc, one plant at the arrival', () => {
    const r = drive(HABITAT_START, station('reader'));
    expect(r.arrived).toBe(true); expect(r.stops).toBe(0);
    expect(r.fired.filter(k => k === 'plant')).toHaveLength(1);
    expect(r.dropouts).toBe(0); expect(r.stoppedMidRoute).toBe(0); expect(r.uBackwards).toBe(0); expect(r.stepMChangesOffFeetTogether).toBe(0);
    expect(r.maxStraightMm).toBeLessThan(0.2); expect(r.maxCurvedMm).toBeLessThan(15);
    expect(r.maxYawRate).toBeLessThan(4);
    expect(r.maxDipStep).toBeLessThan(0.0065); expect(r.maxLiftStep).toBeLessThan(0.01);
    expect(Math.abs(r.plantU[0] - Math.round(r.plantU[0]))).toBeLessThan(0.02);
  });
  it.each([['reader', 'henry'], ['librarian', 'henry'], ['council', 'henry']])('arrives at Henry\'s commons from the %s on time and feet together (R1: no end-of-route crawl)', (from, to) => {
    const r = drive(station(from), station(to)), seconds = r.frames * DT, ideal = r.len / stationFor('henry').pace;
    expect(r.arrived).toBe(true); expect(r.plantFrames).toHaveLength(1 + r.stops);
    expect(seconds).toBeLessThanOrEqual(ideal * 1.12 + 1.2 + r.stops * 2.2);
    expect(Math.abs(r.plantU[r.plantU.length - 1] - Math.round(r.plantU[r.plantU.length - 1]))).toBeLessThan(0.02);
  });
  it('re-commanding mid-walk to a goal behind the agent is a planned stop at the next feet-together (no dead stop), then a turn and go', () => {
    const r = drive(HABITAT_START, station('watcher'), { recommand: { frame: 420, to: HABITAT_START } });
    expect(r.arrived).toBe(true);
    expect(r.plantFrames).toHaveLength(2);
    expect(Math.abs(r.plantU[0] - Math.round(r.plantU[0]))).toBeLessThan(0.02); // a dead stop at frame 421 would plant mid-step
    expect(r.maxYawRate).toBeLessThan(4);
    expect(r.plantFrames[0]).toBeGreaterThan(420); expect(r.plantFrames[0]).toBeLessThan(420 + 100); // within a stride and a half
    expect(r.dropouts).toBe(0); expect(r.uBackwards).toBe(0);
    expect(r.maxStraightMm).toBeLessThan(0.2);
    expect(r.maxDipStep).toBeLessThan(0.0065); expect(r.maxLiftStep).toBeLessThan(0.01);
  });
  it('re-commanding mid-walk to a goal at a right angle arcs out of the stride: one plant (the arrival), phase kept', () => {
    const turnTo = (m: { x: number; y: number; z: number }, dx: number, dz: number): Point3 => {
      let best: Point3 | null = null, bestErr = 9;
      for (const st of HABITAT_STATIONS) {
        const route = findHabitatPath([m.x, m.y, m.z], st.position); if (!route || route.length < 2) continue;
        const first = route.find(p => Math.hypot(p[0] - m.x, p[2] - m.z) > 1.5) ?? route[0];
        const ang = Math.abs(wrapAngle(Math.atan2(first[0] - m.x, first[2] - m.z) - Math.atan2(dx, dz)));
        if (Math.abs(ang - 1.2) < bestErr) { bestErr = Math.abs(ang - 1.2); best = st.position; }
      }
      return best!;
    };
    const r = drive(HABITAT_START, station('watcher'), { recommand: { frame: 420, to: turnTo } });
    expect(r.arrived).toBe(true);
    expect(r.plantFrames).toHaveLength(1);
    expect(r.maxCurvedMm).toBeLessThan(18); expect(r.maxYawRate).toBeLessThan(Math.sqrt(K.lateralAccel / K.cornerMinRadiusM) * 1.6); // an arc at the minimum radius turns at v/r = 2.2 rad/s; a snap would be tens
    expect(r.dropouts).toBe(0); expect(r.uBackwards).toBe(0);
    expect(r.maxStraightMm).toBeLessThan(0.2);
    expect(r.maxDipStep).toBeLessThan(0.0065); expect(r.maxLiftStep).toBeLessThan(0.01);
  });
  it('a re-command back toward a walking agent never spins it (R2): planned stop or arc, yaw rate bounded, whole-step plant', () => {
    const r = drive(HABITAT_START, station('watcher'), { recommand: { frame: 600, to: HABITAT_START } });
    expect(r.arrived).toBe(true); expect(r.maxYawRate).toBeLessThan(4); // the spin measured 25 rad/s
    expect(Math.abs(r.plantU[0] - Math.round(r.plantU[0]))).toBeLessThan(0.02);
  });
  it('stays exact with non-uniform proportions (reach differs from leg length) and a stride override', () => {
    const r = drive(HABITAT_START, station('watcher'), { id: 'strix' });
    expect(r.arrived).toBe(true); expect(r.maxStraightMm).toBeLessThan(0.2); // a 5% reach error would show as 0.9 mm
  });
  it.each([['watcher'], ['reader'], ['strix'], ['council']])('arrives within the time bound at the %s (no extra seconds at corners)', name => {
    const r = drive(HABITAT_START, station(name)), pace = stationFor('henry').pace;
    const seconds = r.frames * DT, ideal = r.len / pace;
    expect(r.arrived).toBe(true);
    expect(seconds).toBeGreaterThanOrEqual(ideal);
    // Anticipate + ramp + deceleration + curvature slowdown, plus a turn-in-place and anticipate for each planned stop.
    expect(seconds).toBeLessThanOrEqual(ideal * 1.12 + 1.2 + r.stops * 2.2);
  });
});

describe('routes: fillets over every station-to-station route', () => {
  const pts = (): Point3[] => [HABITAT_START, ...HABITAT_STATIONS.map(s => s.position), ORCHESTRATOR_TABLE_SEAT];
  it('arcs every corner; planned stops are at most 5 of the 182 routes; no arc point sits within the arrival radius of the end of its leg', () => {
    const all = pts();
    let routes = 0, corners = 0, filleted = 0, fallbacks = 0, withStop = 0, nearEnd = 0;
    for (let i = 0; i < all.length; i++) for (let j = 0; j < all.length; j++) {
      if (i === j) continue;
      HABITAT_STATIONS.forEach((s, k) => { const o = getForumMotion(s.id)!; o.x = s.id === 'henry' ? all[i][0] : 300 + k * 3; o.y = all[i][1]; o.z = s.id === 'henry' ? all[i][2] : 300; });
      if (!commandHabitatAgent('henry', all[j])) continue;
      const f = getLastHabitatFillet()!, t = getHabitatTravel('henry')!; routes++; corners += f.corners; filleted += f.filleted; fallbacks += f.fallbacks; if (f.stops.size) withStop++;
      // R1 invariant: from every non-stop point to the end of its leg (a stop or the destination) there is more than the arrival radius.
      let end = t.path.length - 1; for (let k = t.path.length - 1; k >= 0; k--) { if (t.stops.has(t.path[k])) end = k; }
      for (let k = 0; k < end; k++) { let rem = 0; for (let q = k; q < end; q++) rem += Math.hypot(t.path[q + 1][0] - t.path[q][0], t.path[q + 1][2] - t.path[q][2]); if (rem < K.arriveM) nearEnd++; }
      // No two consecutive points coincide (a duplicated point after a stop made a turn that was no turn at all).
      for (let k = 1; k < t.path.length; k++) expect(Math.hypot(t.path[k][0] - t.path[k - 1][0], t.path[k][2] - t.path[k - 1][2]), `${i}->${j} point ${k}`).toBeGreaterThan(1e-3);
    }
    expect(routes).toBe(182);
    expect(filleted + fallbacks).toBe(corners);
    expect(withStop).toBeLessThanOrEqual(5); // before the one-sided arcs: 35 of 182, all at obstacle corners with the outside open
    expect(nearEnd).toBe(0);
  });
  it('walks every filleted route against the real colliders in 0.1 m steps (no test path is raw A*)', () => {
    const all = pts();
    for (let i = 0; i < all.length; i++) for (let j = 0; j < all.length; j++) {
      if (i === j) continue;
      HABITAT_STATIONS.forEach((s, k) => { const o = getForumMotion(s.id)!; o.x = s.id === 'henry' ? all[i][0] : 300 + k * 3; o.y = all[i][1]; o.z = s.id === 'henry' ? all[i][2] : 300; });
      if (!commandHabitatAgent('henry', all[j])) continue;
      const path = getHabitatTravel('henry')!.path, feet = new Vector3(...all[i]);
      for (const p of path) {
        let guard = 0;
        while (Math.hypot(feet.x - p[0], feet.z - p[2]) > 1e-4 && guard++ < 400) {
          const dx = p[0] - feet.x, dz = p[2] - feet.z, d = Math.hypot(dx, dz), step = Math.min(0.1, d);
          if (!attemptWalk(feet, dx / d * step, dz / d * step)) throw new Error(`${i}->${j} blocked at ${feet.toArray()} toward ${p}`);
        }
      }
    }
  });
  it('arrives within the time bound on every route into Henry\'s commons and every route from START', () => {
    const all = pts();
    for (const [i, j] of [[3, 1], [2, 1], [9, 1], [0, 1], [0, 4], [0, 3], [5, 12], [12, 5], [8, 2]]) {
      HABITAT_STATIONS.forEach((s, k) => { const o = getForumMotion(s.id)!; o.x = s.id === 'henry' ? all[i][0] : 300 + k * 3; o.y = all[i][1]; o.z = s.id === 'henry' ? all[i][2] : 300; });
      expect(commandHabitatAgent('henry', all[j])).toBe(true);
      const t = getHabitatTravel('henry')!, m = getForumMotion('henry')!; let len = 0, x = m.x, z = m.z; for (const p of t.path) { len += Math.hypot(p[0] - x, p[2] - z); x = p[0]; z = p[2]; }
      const frames = walk(0.05, 4000), seconds = frames * 0.05, ideal = len / stationFor('henry').pace;
      expect(t.label, `${i}->${j}`).not.toMatch(/occupied/);
      expect(seconds, `${i}->${j}: ${seconds.toFixed(1)} s against ${ideal.toFixed(1)} s`).toBeLessThanOrEqual(ideal * 1.12 + 1.2 + t.stops.size * 2.2);
      expect(Math.abs(t.loco.u - Math.round(t.loco.u)), `${i}->${j} lands feet together`).toBeLessThan(0.03);
    }
  });
});

describe('sim-level regressions that do not depend on how the route was built', () => {
  it('R1: a non-final point within the arrival radius of the end of the route does not make the agent crawl', () => {
    const m = getForumMotion('henry')!, t0 = HABITAT_START;
    HABITAT_STATIONS.forEach((s, k) => { if (s.id !== 'henry') { const o = getForumMotion(s.id)!; o.x = 300 + k * 3; o.z = 300; } });
    m.x = t0[0]; m.y = t0[1]; m.z = t0[2];
    expect(commandHabitatAgent('henry', dest)).toBe(true);
    const t = getHabitatTravel('henry')!, end = t.path[t.path.length - 1];
    // The route's last point is reached through a point only 4 cm before it (what an arc ending at the destination leaves behind).
    const dx = end[0] - m.x, dz = end[2] - m.z, d = Math.hypot(dx, dz);
    t.path = [[end[0] - dx / d * 0.04, end[1], end[2] - dz / d * 0.04], end]; t.stops.clear(); t.radius.clear(); t.arcStarts.clear();
    const frames = walk(0.05, 4000), ideal = d / stationFor('henry').pace;
    expect(frames * 0.05).toBeLessThanOrEqual(ideal * 1.12 + 1.2); // it crawled for 12 s before
    expect(Math.abs(t.loco.u - Math.round(t.loco.u))).toBeLessThan(0.03);
  });
  it('R3: an agent standing inside the 0.47 m planning margin (but clear of the 0.3 m collider radius) is still routable', () => {
    const m = getForumMotion('henry')!; HABITAT_STATIONS.forEach((st, k) => { if (st.id !== 'henry') { const o = getForumMotion(st.id)!; o.x = 300 + k * 3; o.z = 300; } });
    let found: [number, number] | null = null;
    for (let x = -6; x < -3 && !found; x += 0.02) for (let z = -11; z < -8.5 && !found; z += 0.02) if (!habitatWalkable(x, z) && habitatWalkable(x, z, 0.3)) found = [x, z];
    expect(found).not.toBeNull();
    m.x = found![0]; m.z = found![1]; m.y = habitatElevation(found![0], found![1]);
    expect(findHabitatPath([m.x, m.y, m.z], HABITAT_START)).not.toBeNull();
    expect(commandHabitatAgent('henry', HABITAT_START)).toBe(true);
  });
  it('R2: setRoute drops leading points that sit on the agent, so a start corner always has a direction', () => {
    const m = getForumMotion('henry')!, t = getHabitatTravel('henry')!;
    expect(commandHabitatAgent('henry', dest)).toBe(true);
    const far: Point3 = [m.x + 3, m.y, m.z + 3];
    setRoute('henry', t, m, [[m.x + 0.0004, m.y, m.z], far]);
    expect(Math.hypot(t.path[0][0] - m.x, t.path[0][2] - m.z)).toBeGreaterThan(1e-3);
  });
  it('R2: a re-command back toward the agent at dt 1/30 (as measured) turns at a bounded rate', () => {
    HABITAT_STATIONS.forEach((s, k) => { if (s.id !== 'henry') { const o = getForumMotion(s.id)!; o.x = 300 + k * 3; o.z = 300; } });
    const m = getForumMotion('henry')!; m.x = HABITAT_START[0]; m.y = HABITAT_START[1]; m.z = HABITAT_START[2];
    expect(commandHabitatAgent('henry', station('watcher'))).toBe(true);
    let peak = 0, prev = m.heading;
    for (let f = 0; f < 4000 && getHabitatTravel('henry')!.moving; f++) {
      if (f === 300) expect(commandHabitatAgent('henry', HABITAT_START)).toBe(true);
      advanceHabitatAgent('henry', 1 / 30);
      if (f > 300 && getHabitatTravel('henry')!.loco.striding && m.walking) peak = Math.max(peak, Math.abs(wrapAngle(m.heading - prev)) * 30);
      prev = m.heading;
    }
    expect(peak).toBeLessThan(4); // 25.6 rad/s before the fix
  });
});

describe('speed: the curvature cap applies on the arc, with a slope-in ahead of it (R6)', () => {
  it('does not slow the straight that leads into an arc, slows smoothly ahead of it, caps on it and lifts afterwards', () => {
    const l = newLoco(); startStride(l); for (let i = 0; i < 40; i++) stepSpeed(l, 1, 50, DT, 0, 0);
    expect(stepSpeed(l, 1, 50, DT, 0.3, 30)).toBeCloseTo(1, 6); // 30 m ahead: v_arc^2 + 2 a d is far above the pace
    let v = 1; for (let d = 6; d >= 0; d -= 0.05) { const next = stepSpeed(l, 1, 50, DT, 0.3, d); expect(next).toBeLessThanOrEqual(v + 1e-9 + 1 / K.rampS * DT); v = next; }
    expect(v).toBeCloseTo(Math.sqrt(K.lateralAccel * 0.3), 3);
    for (let i = 0; i < 90; i++) v = stepSpeed(l, 1, 50, DT, 0, 0);
    expect(v).toBeCloseTo(1, 6);
  });
  it('a real route spends its straights at full pace', () => {
    const r = drive(HABITAT_START, station('watcher')), ideal = r.len / stationFor('henry').pace;
    expect(r.frames * DT).toBeLessThanOrEqual(ideal * 1.12 + 1.2);
  });
});

describe('brake never strands an agent off the navmesh', () => {
  it('stopping mid-stride at (-2.75, -9.25) on START to reader drops the brake and leaves a routable agent', () => {
    const m = getForumMotion('henry')!; HABITAT_STATIONS.forEach((s, i) => { if (s.id !== 'henry') { const o = getForumMotion(s.id)!; o.x = 300 + i * 3; o.z = 300; } });
    m.x = -2.75; m.y = habitatElevation(-2.75, -9.25); m.z = -9.25;
    expect(commandHabitatAgent('henry', station('reader'))).toBe(true);
    const l = getHabitatTravel('henry')!.loco;
    Object.assign(l, { striding: true, u: 5.02, stepM: K.stepM, dirX: -Math.SQRT1_2, dirZ: -Math.SQRT1_2, speed: 1, rampT: K.rampS });
    stopHabitatAgent('henry');
    for (let i = 0; i < 200 && l.brake; i++) advanceHabitatAgent('henry', DT);
    expect(habitatWalkable(m.x, m.z)).toBe(true);
    expect(commandHabitatAgent('henry', HABITAT_START)).toBe(true);
  });
  it('Stop at every 25th frame of two real routes leaves the agent routable every time (R3)', () => {
    for (const [from, to] of [[HABITAT_START, station('reader')], [HABITAT_START, station('watcher')], [station('reader'), station('henry')]] as [Point3, Point3][]) {
      HABITAT_STATIONS.forEach((s, k) => { const o = getForumMotion(s.id)!; o.x = s.id === 'henry' ? from[0] : 300 + k * 3; o.y = from[1]; o.z = s.id === 'henry' ? from[2] : 300; });
      expect(commandHabitatAgent('henry', to)).toBe(true);
      const m = getForumMotion('henry')!; let stops = 0;
      for (let f = 0; f < 6000 && getHabitatTravel('henry')!.moving; f++) {
        advanceHabitatAgent('henry', 0.05);
        if (f % 25 === 24 && getHabitatTravel('henry')!.loco.striding) {
          stopHabitatAgent('henry'); stops++;
          for (let b = 0; b < 100 && getHabitatTravel('henry')!.loco.brake; b++) advanceHabitatAgent('henry', 0.05);
          for (let b = 0; b < 4; b++) advanceHabitatAgent('henry', 0.05); // let the stride come to rest
          expect(commandHabitatAgent('henry', to), `stop ${stops} at (${m.x.toFixed(2)}, ${m.z.toFixed(2)})`).toBe(true);
        }
      }
      expect(stops).toBeGreaterThan(10);
    }
  });
  it('a clear brake still runs, and ends on the navmesh', () => {
    expect(commandHabitatAgent('henry', [0.5, habitatElevation(0.5, 12), 12])).toBe(true);
    const l = getHabitatTravel('henry')!.loco;
    for (let i = 0; i < 400 && !(l.striding && l.u > 3.15 && l.u % 1 > 0.25 && l.u % 1 < 0.6); i++) advanceHabitatAgent('henry', DT);
    stopHabitatAgent('henry'); expect(l.brake).not.toBeNull();
    const m = getForumMotion('henry')!; for (let i = 0; i < 200 && l.brake; i++) advanceHabitatAgent('henry', DT);
    expect(habitatWalkable(m.x, m.z)).toBe(true); expect(findHabitatPath([m.x, m.y, m.z], HABITAT_START)).not.toBeNull();
  });
  it('an ambient cancel brakes out the stride instead of stopping dead', () => {
    const m = getForumMotion('henry')!;
    expect(commandHabitatAgent('henry', [0.5, habitatElevation(0.5, 12), 12], 'Strolling', false, 'ambient')).toBe(true);
    const l = getHabitatTravel('henry')!.loco;
    for (let i = 0; i < 400 && !(l.striding && l.u > 3.15 && l.u % 1 > 0.25 && l.u % 1 < 0.6); i++) advanceHabitatAgent('henry', DT);
    clearAmbientHabitatTravel('henry'); expect(l.brake).not.toBeNull(); expect(getHabitatTravel('henry')!.moving).toBe(false);
    for (let i = 0; i < 200 && l.brake; i++) advanceHabitatAgent('henry', DT);
    expect(Math.abs(l.u - Math.round(l.u))).toBeLessThan(0.02); expect(habitatWalkable(m.x, m.z)).toBe(true);
  });
});

describe('heading target, seat and Reduce Motion', () => {
  it('setting a heading target the agent already faces is a no-op, so a seated agent settles', () => {
    const m = getForumMotion('henry')!; m.heading = 0.004;
    setHabitatHeadingTarget('henry', 0); expect(getHabitatTravel('henry')!.loco.headingTarget).toBeNull();
    m.heading = 0.5; setHabitatHeadingTarget('henry', 0); expect(getHabitatTravel('henry')!.loco.headingTarget).toBe(0);
    for (let i = 0; i < 120; i++) { advanceHabitatAgent('henry', DT); setHabitatHeadingTarget('henry', 0); }
    expect(getHabitatTravel('henry')!.loco.headingTarget).toBeNull(); expect(getHabitatTravel('henry')!.loco.turnGoal).toBeNull();
    // Presented: with the turn done and nothing asserting a goal, the pose settles.
    const mo = createAgentMotion(), s = createSignals(); s.ambientOn = false; s.seated = true; s.sim.heading = m.heading;
    let p = stepAgentMotion(mo, s, DT); for (let i = 0; i < 120; i++) { s.t += DT; p = stepAgentMotion(mo, s, DT); }
    expect(p.settled).toBe(true);
  });
  it('under Reduce Motion the heading target lands at once and the seat settles too', () => {
    reduce.on = true; const m = getForumMotion('henry')!; m.heading = 2;
    setHabitatHeadingTarget('henry', 0); advanceHabitatAgent('henry', DT);
    expect(m.heading).toBe(0); expect(getHabitatTravel('henry')!.loco.headingTarget).toBeNull();
    setHabitatHeadingTarget('henry', 0); expect(getHabitatTravel('henry')!.loco.headingTarget).toBeNull();
  });
  it('an agent already walking when Reduce Motion turns on relocates to its destination', () => {
    expect(commandHabitatAgent('henry', dest)).toBe(true);
    for (let i = 0; i < 80; i++) advanceHabitatAgent('henry', DT);
    expect(getHabitatTravel('henry')!.moving).toBe(true);
    reduce.on = true; advanceHabitatAgent('henry', DT);
    const m = getForumMotion('henry')!, t = getHabitatTravel('henry')!;
    expect([m.x, m.z]).toEqual([dest[0], dest[2]]); expect(t.moving).toBe(false); expect(t.label).toBe('Arrived'); expect(m.walking).toBe(false); expect(t.loco.striding).toBe(false);
  });
});
