import { describe, expect, it } from 'vitest';
import { avatarCue, NO_CUE } from './agentCue';
import { createAgentMotion, createSignals, deriveAttention, deriveBase, requestReseed, stepAgentMotion, type AgentMotion, type MotionSignals } from './agentMotionState';
import { BEAT_MS, GAIT_DEFAULTS, LOCOMOTION } from './agentMotionTokens';
import type { GaitGeometry } from './agentStride';
import { createAgentPose, motionDemand } from './agentPose';

const DT = 1 / 60;
/** The measured hero kit (agentStride.test pins these against the GLB). */
const GEO: GaitGeometry = { reach: 0.68, legLength: 0.68, hipHalf: 0.125, style: GAIT_DEFAULTS };
function rig() {
  const m = createAgentMotion(), s = createSignals();
  let frames = 0;
  const run = (seconds: number, patch: Partial<MotionSignals> = {}) => {
    Object.assign(s, patch);
    for (let i = 0; i < Math.round(seconds * 60); i++) { s.t += DT; frames++; stepAgentMotion(m, s, DT); }
    return m.pose;
  };
  const step = (patch: Partial<MotionSignals> = {}) => { Object.assign(s, patch); s.t += DT; stepAgentMotion(m, s, DT); return m.pose; };
  return { m, s, run, step, frames: () => frames };
}
const fired = (m: AgentMotion) => [...m.fired];

describe('base and attention layers', () => {
  const s = createSignals();
  it('derives exactly one base with seated > walk > work > error > rest', () => {
    expect(deriveBase(s)).toBe('rest');
    expect(deriveBase({ ...s, hudError: true, live: true })).toBe('error');
    expect(deriveBase({ ...s, hudError: true, live: false })).toBe('rest');
    expect(deriveBase({ ...s, hudError: true, live: true, atDeskWorking: true })).toBe('work');
    expect(deriveBase({ ...s, atDeskWorking: true, moving: true })).toBe('walk');
    expect(deriveBase({ ...s, moving: true, seated: true })).toBe('seated');
  });
  it('ranks attention speak > listen > think > selected > hover > none', () => {
    expect(deriveAttention({ ...s, attention: 'hover' })).toBe('hover');
    expect(deriveAttention({ ...s, attention: 'selected' })).toBe('selected');
    expect(deriveAttention({ ...s, attention: 'selected', voice: 'processing' })).toBe('think');
    expect(deriveAttention({ ...s, attention: 'selected', voice: 'recording' })).toBe('listen');
    expect(deriveAttention({ ...s, attention: 'selected', voice: 'playing' })).toBe('speak');
  });
});

describe('beats fire once per live change and never on a reseed', () => {
  it('seeds from current signals: no beat on mount even if already selected and working at the desk', () => {
    const r = rig();
    r.run(0.5, { attention: 'selected', atDeskWorking: true, workIntent: true, live: true, seated: true });
    expect(fired(r.m)).toEqual([]);
    expect(r.m.pose.seated).toBe(true);
  });
  it('acks a selection once (nod plus a blink), not a hover', () => {
    const r = rig(); r.run(0.2);
    r.run(0.3, { attention: 'hover' }); expect(fired(r.m)).toEqual([]);
    const pitch: number[] = [], eyes: number[] = [];
    r.s.attention = 'selected';
    for (let i = 0; i < 30; i++) { const p = r.step(); pitch.push(p.head.pitch); eyes.push(p.eyesY); }
    expect(fired(r.m)).toEqual(['ack']);
    expect(Math.max(...pitch)).toBeGreaterThan(0.01); expect(Math.min(...eyes)).toBeLessThan(0.5);
    r.run(1); expect(fired(r.m)).toEqual(['ack']);
    r.run(0.3, { attention: 'none' }); r.run(0.3, { attention: 'selected' }); expect(fired(r.m)).toEqual(['ack', 'ack']);
  });
  it('gathers into the work pose, and releases on working -> idle without any celebration', () => {
    const r = rig(); r.run(0.3, { live: true });
    r.run(0.2, { workIntent: true, atDeskWorking: true });
    expect(fired(r.m)).toEqual(['gather']);
    r.run(1, { gesture: 'type' });
    r.run(0.4, { workIntent: false, atDeskWorking: false });
    expect(fired(r.m)).toEqual(['gather', 'release']);
    expect(fired(r.m)).not.toContain('doneNod');
  });
  it('does not fire beats on auth-error or liveness flips', () => {
    const r = rig(); r.run(0.3, { live: true, workIntent: true, atDeskWorking: true });
    r.m.fired.length = 0;
    r.run(0.3, { authError: true, live: false, workIntent: false, atDeskWorking: false });
    r.run(0.3, { authError: false, live: true, workIntent: true, atDeskWorking: true });
    expect(fired(r.m)).toEqual([]);
  });
  it('does not replay on a visibility-return reseed or a long frame gap', () => {
    const r = rig(); r.run(0.3);
    r.run(0.1, { attention: 'selected' }); r.m.fired.length = 0;
    r.m.pose.head.pitch = 9;
    requestReseed(r.m); r.run(0.05, { attention: 'selected' });
    expect(fired(r.m)).toEqual([]);
    // Across a 30 s gap the agent was deselected and a work state started: none of it is replayed, the pose is adopted.
    r.s.t += 30; r.s.attention = 'none'; r.s.atDeskWorking = true; r.s.workIntent = true; r.s.live = true; r.s.gesture = 'type'; r.s.looking = false;
    r.m.fired.length = 0; const jumped = stepAgentMotion(r.m, r.s, 30);
    expect(fired(r.m)).toEqual([]); expect(jumped.arms[0].x).toBeCloseTo(-1.11, 2); expect(jumped.head.pitch).toBeCloseTo(0.14, 2);
    expect(r.m.pose.settled).toBe(true);
    // A clock that jumps BACK (R3F resets elapsedTime on a frameloop toggle) is a gap too.
    r.s.t = 0.2; r.s.atDeskWorking = false; r.s.workIntent = false; stepAgentMotion(r.m, r.s, 1 / 60);
    expect(fired(r.m)).toEqual([]); expect(r.m.pose.arms[0].x).toBeCloseTo(0, 3);
  });
  it('doneNod fires only for a new confirmed done revision, once; failed never nods; old history is not replayed', () => {
    const r = rig(); r.run(0.3, { terminal: { kind: 'done', revision: 4 } });
    expect(fired(r.m)).toEqual([]);
    r.run(0.1, { terminal: { kind: 'done', revision: 5 } }); expect(fired(r.m)).toEqual(['doneNod']);
    r.run(0.5, { terminal: { kind: 'done', revision: 5 } }); expect(fired(r.m)).toEqual(['doneNod']);
    r.run(0.1, { terminal: { kind: 'failed', revision: 6 } }); expect(fired(r.m)).toEqual(['doneNod']);
  });
  it('sit/stand dips and swaps the seat at the lowest point of the dip', () => {
    const r = rig(); r.run(0.3);
    r.s.seated = true; let shownAt = -1, maxDip = 0;
    for (let i = 0; i < 60; i++) { const p = r.step(); maxDip = Math.max(maxDip, p.root.dip); if (p.seated && shownAt < 0) shownAt = i; }
    expect(fired(r.m)).toEqual(['sitDip']);
    expect(shownAt * 1000 / 60).toBeGreaterThan(BEAT_MS.sitDip / 2 - 40); expect(shownAt * 1000 / 60).toBeLessThan(BEAT_MS.sitDip / 2 + 40);
    expect(maxDip).toBeGreaterThan(0.005); expect(maxDip).toBeLessThan(0.03);
  });
});

describe('real-state poses', () => {
  it('looks at the camera when selected, clamped, and returns to rest after', () => {
    const r = rig(); r.run(0.3);
    const p = r.run(1.5, { attention: 'selected', looking: true, lookYaw: 0.5, lookPitch: 0.2 });
    expect(p.head.yaw).toBeCloseTo(0.5, 2); expect(p.head.pitch).toBeGreaterThan(0.15);
    expect(r.run(1.5, { attention: 'none', looking: false }).head.yaw).toBeCloseTo(0, 3);
  });
  it('holds the station gesture while working; head lowers; error adds head pitch and arm drop', () => {
    const r = rig();
    const typing = r.run(1.5, { live: true, workIntent: true, atDeskWorking: true, gesture: 'type' });
    expect(typing.arms[0].x).toBeCloseTo(-1.11, 1); expect(typing.arms[0].z).toBeCloseTo(-0.10, 1); expect(typing.arms[1].z).toBeCloseTo(0.10, 1);
    expect(typing.head.pitch).toBeCloseTo(0.14, 1);
    const scan = r.run(1.5, { gesture: 'scan' }); expect(scan.arms[1].x).toBeCloseTo(-0.30, 1);
    const err = r.run(1.5, { workIntent: false, atDeskWorking: false, hudError: true });
    expect(err.head.pitch).toBeCloseTo(0.12, 1); expect(err.arms[0].x).toBeCloseTo(-0.05, 2);
  });
  it('walks with the stride-matched gait: legs inside the measured swing, arms counter-swinging at 0.82, hip dipping (never bobbing up)', () => {
    const r = rig(); let legMax = 0, armMax = 0, dipMax = 0, dipMin = 0;
    const stepM = LOCOMOTION.stepM, theta = Math.asin(stepM / (2 * GEO.reach));
    for (let i = 0; i < 240; i++) {
      const p = r.step({ moving: true, gait: { geo: GEO, u: i * 0.02, stepM } });
      legMax = Math.max(legMax, Math.abs(p.legs[0].x)); armMax = Math.max(armMax, Math.abs(p.arms[0].x)); dipMax = Math.max(dipMax, p.root.dip); dipMin = Math.min(dipMin, p.root.dip);
    }
    // Peak is a little past theta: stance extends for double support and the swing reaches forward before the strike.
    expect(legMax).toBeGreaterThan(theta * 0.95); expect(legMax).toBeLessThan(theta * 1.25);
    expect(armMax).toBeGreaterThan(LOCOMOTION.armRatio * theta * 0.9 * 0.5); expect(armMax).toBeLessThan(LOCOMOTION.armRatio * theta * 1.25);
    expect(dipMin).toBeGreaterThanOrEqual(-1e-9); expect(dipMax).toBeLessThan(0.045); expect(dipMax).toBeGreaterThan(0.02);
    expect(r.m.pose.settled).toBe(false);
  });
  it('listening tilts, lowers the head and leans in a little; thinking looks up and aside; speaking adds an arm accent', () => {
    const r = rig();
    const listen = r.run(1.5, { voice: 'recording', cue: avatarCue('recording', 1, true) });
    expect(listen.head.roll).toBeCloseTo(0.1, 2); expect(listen.head.pitch).toBeCloseTo(-0.05, 2); expect(listen.root.lean).toBeCloseTo(0.04, 2);
    const think = r.run(1.5, { voice: 'processing', cue: avatarCue('processing', 1, true) });
    expect(think.head.yaw).toBeCloseTo(0.2, 2); expect(think.head.pitch).toBeCloseTo(0.1, 2); expect(think.eyesY).toBeLessThan(0.9);
    const calm = r.run(1.5, { voice: 'idle', cue: NO_CUE });
    expect(Math.abs(calm.head.roll) + Math.abs(calm.root.lean)).toBeLessThan(1e-3);
    r.s.accent.left = -0.22; r.run(1, {}); expect(r.m.pose.arms[0].x).toBeLessThan(-0.15);
  });
  it('passes the mouth through untouched', () => {
    const r = rig(); const p = r.run(0.1, { mouth: { w: 0.05, h: 0.03 } }); expect(p.mouth).toEqual({ w: 0.05, h: 0.03 });
  });
});

describe('Reduce Motion', () => {
  it('lands every target in one frame with no beats, bob, rhythm or ambient', () => {
    // live is seeded BEFORE the changes: a live flip is adopted silently and would hide the Reduce Motion guard.
    const r = rig(); r.run(0.2, { reduced: true, live: true });
    const p = r.step({ attention: 'selected', looking: true, lookYaw: 0.4, lookPitch: 0.1, atDeskWorking: true, workIntent: true, gesture: 'type', seated: false });
    expect(p.head.yaw).toBeCloseTo(0.4, 6); expect(p.arms[0].x).toBeCloseTo(-1.11, 6);
    expect(fired(r.m)).toEqual([]); expect(p.settled).toBe(true);
    const walk = r.step({ moving: true, gait: { geo: GEO, u: 0.25, stepM: LOCOMOTION.stepM }, atDeskWorking: false, looking: false });
    expect(walk.root.dip).toBe(0); expect(walk.legs[0].x).toBe(0); expect(r.m.fired).toEqual([]); expect(walk.settled).toBe(false);
    r.run(0.2, { ambient: { blink: 0.12, glanceYaw: 0.1, glanceEyes: 0.01, burstGain: 1, breath: 0.01, active: true } });
    expect(r.m.pose.head.yaw).toBeCloseTo(0, 6); expect(r.m.pose.garment.y).toBe(0); expect(r.m.pose.ambient).toBe(false);
  });
  it('swaps the seat at once', () => {
    const r = rig(); r.run(0.2, { reduced: true }); expect(r.step({ seated: true }).seated).toBe(true); expect(fired(r.m)).toEqual([]);
  });
  it('the same changes DO fire beats when motion is not reduced (the guard is what keeps them quiet)', () => {
    const r = rig(); r.run(0.2, { live: true });
    r.step({ attention: 'selected', atDeskWorking: true, workIntent: true, gesture: 'type' });
    expect(fired(r.m)).toEqual(['ack', 'gather']);
  });
});

describe('settled and demand', () => {
  it('with constant inputs and ambient off, settled within 1.2 s and stays settled', () => {
    const r = rig(); r.run(0.1);
    r.s.attention = 'selected'; r.s.looking = true; r.s.lookYaw = 0.5; r.s.lookPitch = 0.1;
    let at = -1; for (let i = 0; i < 300; i++) { r.step(); if (r.m.pose.settled && at < 0) at = i; if (at >= 0) expect(r.m.pose.settled).toBe(true); }
    expect(at).toBeGreaterThan(0); expect(at / 60).toBeLessThan(1.2);
    expect(motionDemand([r.m.pose])).toBe('none');
  });
  it('is responsive while a real signal moves and ambient while only generators run', () => {
    const r = rig(); r.run(0.5);
    r.step({ attention: 'selected', looking: true, lookYaw: 0.5 }); expect(motionDemand([r.m.pose])).toBe('responsive');
    r.run(2); r.run(0.1, { ambient: { blink: 1, glanceYaw: 0.08, glanceEyes: 0.01, burstGain: 0, breath: 0, active: true } });
    expect(motionDemand([r.m.pose])).toBe('ambient');
    // A spring chasing a REAL change is responsive even while an ambient generator is active.
    r.step({ looking: true, lookYaw: -0.5, ambient: { blink: 0.5, glanceYaw: 0.08, glanceEyes: 0.01, burstGain: 0, breath: 0.004, active: true } });
    expect(motionDemand([r.m.pose])).toBe('responsive');
    r.run(3, { attention: 'none', looking: false, ambient: { blink: 1, glanceYaw: 0, glanceEyes: 0, burstGain: 0, breath: 0.004, active: false } });
    expect(motionDemand([r.m.pose])).toBe('none');
    expect(motionDemand([createAgentPose()])).toBe('none');
  });
  it('dt-independent: 30, 60 and 120 fps reach the same head pose', () => {
    const out = [30, 60, 120].map(fps => { const m = createAgentMotion(), s = createSignals(); s.looking = true; s.lookYaw = 0.4; stepAgentMotion(m, s, 1 / fps); s.lookYaw = -0.3;
      for (let i = 0; i < fps * 0.3; i++) { s.t += 1 / fps; stepAgentMotion(m, s, 1 / fps); } return m.pose.head.yaw; });
    expect(out[1]).toBeCloseTo(out[0], 6); expect(out[2]).toBeCloseTo(out[0], 6);
  });
});

describe('seated, accents, caps and switches', () => {
  it('a same-frame auth-error flip and stand does not leave Henry stuck seated or a flip pending', () => {
    const r = rig(); r.run(0.3, { live: true, seated: true });
    expect(r.m.pose.seated).toBe(true);
    const p = r.step({ live: false, authError: true, seated: false });
    expect(p.seated).toBe(false); expect(r.m.seatPending).toBeNull(); expect(r.run(0.5).seated).toBe(false);
    const q = rig(); q.run(0.3, { live: true }); q.step({ seated: true });
    expect(q.m.seatPending).toBe(true); expect(q.step({ live: false, seated: false }).seated).toBe(false); expect(q.m.seatPending).toBeNull();
  });
  it('standing up while walking swaps the chair away at once (no 125 ms glide)', () => {
    const r = rig(); r.run(0.3, { seated: true }); expect(r.m.pose.seated).toBe(true);
    expect(r.step({ seated: false, moving: true }).seated).toBe(false);
    const q = rig(); q.run(0.3); q.step({ seated: true }); expect(q.m.pose.seated).toBe(false);
    expect(q.step({ moving: true }).seated).toBe(true);
  });
  it('listening does not lean the seated body, but a standing agent still leans', () => {
    const cue = avatarCue('recording', 1, true);
    const seated = rig(); seated.run(1.5, { seated: true, voice: 'recording', cue });
    expect(seated.m.pose.root.lean).toBe(0); expect(seated.m.pose.head.roll).toBeCloseTo(0.1, 2);
    const standing = rig(); expect(standing.run(1.5, { voice: 'recording', cue }).root.lean).toBeCloseTo(0.04, 2);
  });
  it('seated speech accents show on the head (nod and a tilt toward the accented side); standing speech still uses the arms', () => {
    const seated = rig(); seated.run(0.5, { seated: true });
    seated.s.accent.left = -0.22; seated.s.accent.pitch = 0.04; seated.run(0.6);
    expect(seated.m.pose.head.pitch).toBeGreaterThan(0.04); expect(seated.m.pose.head.roll).toBeLessThan(-0.015);
    seated.s.accent.left = 0; seated.s.accent.right = -0.22; seated.run(0.6); expect(seated.m.pose.head.roll).toBeGreaterThan(0.015);
    const standing = rig(); standing.run(0.5); standing.s.accent.left = -0.22; standing.s.accent.pitch = 0.04; standing.run(0.8);
    expect(standing.m.pose.arms[0].x).toBeLessThan(-0.1); expect(standing.m.pose.head.roll).toBeCloseTo(0, 3);
  });
  it('four quick selections do not stack the ack nod', () => {
    // n selections, each deselected after 6 frames and re-selected 3 frames later; the last stays selected.
    const peak = (n: number) => {
      const r = rig(); r.run(0.3); let max = 0;
      for (let k = 0; k < n; k++) {
        for (let i = 0; i < 6; i++) max = Math.max(max, r.step({ attention: 'selected' }).head.pitch);
        if (k < n - 1) for (let i = 0; i < 3; i++) max = Math.max(max, r.step({ attention: 'none' }).head.pitch);
      }
      for (let i = 0; i < 40; i++) max = Math.max(max, r.step({ attention: 'selected' }).head.pitch); return max;
    };
    expect(peak(1)).toBeGreaterThan(0.03); expect(peak(4)).toBeLessThan(peak(1) * 1.3);
  });
  it('NaN in a signal does not poison the pose', () => {
    const r = rig(); r.run(0.3); r.step({ lookYaw: NaN, looking: true, gait: { geo: GEO, u: NaN, stepM: NaN } });
    const p = r.run(0.5, { lookYaw: 0.2, gait: { geo: GEO, u: 0, stepM: LOCOMOTION.stepM } });
    expect(Number.isFinite(p.head.yaw)).toBe(true); expect(p.head.yaw).toBeCloseTo(0.2, 2);
  });
  it('the standing greeting rhythm is a self-driven ambient: gone under worldAmbient=off', () => {
    const swing = (ambientOn: boolean) => {
      const r = rig(); r.run(0.5, { engagedStanding: true, ambientOn }); let lo = 9, hi = -9;
      for (let i = 0; i < 120; i++) { const x = r.step().arms[0].x; lo = Math.min(lo, x); hi = Math.max(hi, x); } return hi - lo;
    };
    expect(swing(true)).toBeGreaterThan(0.05); expect(swing(false)).toBeLessThan(1e-6);
  });
  it('bounds the fired log', () => {
    const r = rig(); r.run(0.3);
    for (let k = 0; k < 200; k++) { r.run(0.5, { attention: 'selected' }); r.run(0.5, { attention: 'none' }); }
    expect(r.m.fired.length).toBeLessThanOrEqual(64);
  });
});
