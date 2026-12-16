import { Color, MathUtils, type PointLight } from 'three';
import { lamp, water, notePosition, poseAtTable, seat } from './agoraTableModel';
import { baseStep, liftFade, sampleGait, type GaitGeometry, type GaitSample } from './agentStride';
import type { AgentPose } from './agentPose';
import type { FaceCue } from './agentFace';
import type { AgoraMeeting } from './agoraMeeting';

const WALK = .76;
const STILL = 10;
const COOL = new Color(water);
export const createTableMotion = () => ({
  visitor: '', arrival: STILL, attention: 0, work: 0, time: 0, reduced: false,
  cueId: undefined as string | undefined, direction: 0, elapsed: STILL,
});
export type TableMotion = ReturnType<typeof createTableMotion>;

// One timeline for the label, joints, envelope and light, including when a GLB
// resolves partway through an exchange. No room text enters the motion state.
export function advanceTableMotion(m: TableMotion, meeting: AgoraMeeting, dt: number, reduced: boolean) {
  const { visitor, cue } = meeting;
  const identity = visitor && visitor.type !== 'guest' ? visitor.type + '/' + visitor.avatar : '';
  const direction = !identity || !cue ? 0 : cue.direction === 'sent' ? 1 : -1;
  const delta = Number.isFinite(dt) && dt > 0 ? dt : 0;
  if (identity !== m.visitor) {
    m.visitor = identity;
    m.arrival = identity ? 0 : STILL;
    m.cueId = undefined;
  }
  if (direction !== m.direction || cue?.id !== m.cueId) {
    m.direction = direction;
    m.cueId = cue?.id;
    // An immediate inbound message waits for the sender to plant both feet.
    // Even a simultaneous join and send completes inside the 3 s cue lifetime.
    m.elapsed = direction === 0 ? STILL : direction < 0 ? Math.min(0, m.arrival - WALK) : 0;
  }
  m.reduced = reduced;
  m.arrival = reduced ? STILL : Math.min(STILL, m.arrival + delta);
  m.elapsed = reduced ? STILL : Math.min(STILL, m.elapsed + delta);
  if (!reduced) m.time += delta;
  const active = visitor ? 1 : 0;
  const working = visitor?.type === 'verified' && meeting.working ? 1 : 0;
  m.attention = reduced ? active : MathUtils.damp(m.attention, active, 7, delta);
  m.work = reduced || visitor?.type !== 'verified' ? working : MathUtils.damp(m.work, working, 6, delta);
}

// Keep a steady stride through the middle of the two steps. The hip moves
// along the final facing direction, so a planted foot stays put in world space.
export function approachPhase(m: TableMotion) {
  const t = MathUtils.clamp(m.arrival / WALK, 0, 1);
  const ramp = .18;
  const edge = Math.min(t, 1 - t);
  const u = (edge < ramp ? edge * edge / (2 * ramp) : edge - ramp / 2) / (1 - ramp);
  return 2 * (t < .5 ? u : 1 - u);
}

const FACING = .64;

/** Stay on the same clock as the approach, handoff and acknowledgement.
 * A note changes where a delegate looks, never their speech track. */
export function delegateFace(side: number, together: boolean, m: TableMotion): FaceCue {
  if (!together) return 'neutral';
  if (!m.reduced) {
    if (m.direction && m.elapsed >= 0 && m.elapsed < 2.46) {
      if (m.direction === side) return m.elapsed < 1.14 ? 'intent' : 'attentive';
      return m.elapsed < 1.91 ? 'curious' : 'greeting';
    }
    if (side < 0 && m.arrival < .63) return 'intent';
    if (m.arrival < (side > 0 ? .65 : 1.09)) return 'greeting';
  }
  return m.work > .5 ? 'focused' : 'attentive';
}

export function placeDelegate(p: { x: number; y: number; z: number }, side: number, m: TableMotion, step: number) {
  const distance = side < 0 ? (2 - approachPhase(m)) * step : 0;
  p.x = side * (seat + Math.sin(FACING) * distance);
  p.z = .08 + Math.cos(FACING) * distance;
  // Cross the low brass lip on the first stride.
  p.y = .06 * (1 - MathUtils.smoothstep(distance, .44, .69));
}

function beat(t: number, start: number, peak: number, end: number) {
  return MathUtils.smoothstep(t, start, peak) * (1 - MathUtils.smoothstep(t, peak, end));
}

export function animateDelegate(pose: AgentPose, id: string, side: number, m: TableMotion,
  geometry: GaitGeometry | null, gait: GaitSample) {
  const sending = side === m.direction;
  const attention = side > 0 ? m.attention : 1;
  const t = m.time;
  poseAtTable(pose, side, attention > 0, sending, m.elapsed, t, m.reduced);
  pose.root.yaw = Math.PI + side * (.19 + (FACING - .19) * attention);
  pose.head.yaw *= attention;
  pose.eyesX *= attention;
  pose.root.roll = 0;
  for (const leg of pose.legs) { leg.x = 0; leg.lift = 1; }
  if (m.reduced) {
    pose.head.pitch = .21 * m.work;
    return;
  }
  if (side < 0 && m.arrival < WALK && geometry) {
    const phase = approachPhase(m);
    sampleGait(geometry, phase, baseStep(geometry.style), gait, liftFade(phase, 2));
    pose.root.dip += gait.dip;
    for (let i = 0; i < 2; i++) {
      pose.legs[i].x = gait.legX[i];
      pose.legs[i].lift = gait.lift[i];
      pose.arms[i].x += gait.armX[i];
    }
  } else if (side > 0) {
    const pivot = Math.sin(Math.PI * attention);
    pose.legs[0].x = .09 * pivot;
    pose.legs[0].lift = 1 - .06 * pivot;
    pose.root.roll = -.028 * pivot;
  }

  // A host acknowledges the approach first. The visitor answers after the
  // second footfall. Reader responds eagerly, the sentinels more sparingly.
  const energy = id === 'reader' || id === 'picker' ? 1.23 : id === 'strix' || id === 'watcher' ? .65 : 1;
  const exchange = m.direction ? MathUtils.smoothstep(m.elapsed, 0, .18) *
    (1 - MathUtils.smoothstep(m.elapsed, 2.16, 2.46)) : 0;
  const welcome = side > 0 ? beat(m.arrival, .1, .34, .65) : beat(m.arrival, .63, .81, 1.09);
  const received = !sending && m.direction ? beat(m.elapsed, 1.91, 2.14, 2.48) : 0;
  const nod = (welcome * (1 - exchange) + received) * energy;
  pose.head.pitch += nod * .18;
  pose.root.lean += nod * .042;
  pose.eyesY *= 1 - .22 * nod;
  if (side > 0) {
    pose.arms[0].x -= .86 * welcome * (1 - exchange);
    pose.arms[0].z += .18 * welcome * (1 - exchange);
  }

  // Shared computation is indicated only while the verified split job runs.
  // Both concentrate on the dial and take turns reaching over its rim. A
  // message owns the hands until the note has settled.
  const focus = m.work * (1 - exchange) * MathUtils.smoothstep(m.arrival, WALK, 1.1);
  const inspect = focus * (.5 + .5 * side * Math.sin(t * 2.45));
  const arm = pose.arms[side > 0 ? 0 : 1];
  arm.x -= 1.03 * focus + .31 * inspect;
  arm.z += side * (.16 * focus + .14 * inspect);
  pose.head.pitch += .19 * focus + .075 * inspect;
  pose.head.yaw += side * (.16 * focus - .09 * inspect);
  pose.root.lean += .055 * inspect;
}

// Reuse the table's existing light so a passing note casts its own warmth
// onto sleeves and polished brass without another shadow map or draw call.
export function illuminateTable(light: PointLight, m: TableMotion) {
  const u = m.reduced || !m.direction ? 0 : MathUtils.smoothstep(m.elapsed, .14, .33) *
    (1 - MathUtils.smoothstep(m.elapsed, 1.86, 2.19));
  const p = notePosition(light.position, m.direction, m.elapsed);
  p.set(p.x * u, MathUtils.lerp(1.43, p.y, u), MathUtils.lerp(-.75, p.z, u));
  const blue = m.work * (1 - u) + (m.direction < 0 ? u : 0);
  light.color.setHex(lamp).lerp(COOL, blue);
  light.intensity = 2.7 + 1.25 * u + .48 * m.work;
}
