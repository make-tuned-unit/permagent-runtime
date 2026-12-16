// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { BoxGeometry, Group, Mesh, MeshStandardMaterial, Object3D } from 'three';
import { useCommandCenter } from '../../../lib/store';
import { beginPlayback, clearPlayback, ENVELOPE_BIN_MS, type PlaybackSegment } from '../../../lib/voicePlaybackClock';
import { createAgentMotionDriver, type MotionFrame, type MotionProps } from './useAgentMotion';
import { applyPoseToPivots, buildHeroRobot, disposeHeroRobot } from './heroRobot';
import { getAmbientScheduler, resetAmbientScheduler } from './agentAmbient';
import { createAgentPose } from './agentPose';

const base: MotionProps = { selected: false, hovered: false, following: false, hud: 'idle', live: false, authError: false, conversation: false };
function frame(t: number, patch: Partial<MotionFrame> = {}): MotionFrame {
  return { dt: 1 / 60, t, camera: { x: 0, y: 1.6, z: 6 }, sim: { x: 0, y: 0, z: 0, heading: 0, walking: false, strideDistance: 0, engaged: 'none' }, travelMoving: false, atDesk: true, seated: false, gesture: 'type', ...patch };
}
function drive(id: string, props: { current: MotionProps }, seconds: number, from = 0, patch: Partial<MotionFrame> = {}) {
  const d = createAgentMotionDriver(id, 0, props); let pose = createAgentPose(), t = from;
  for (let i = 0; i < seconds * 60; i++) { t += 1 / 60; pose = d.step(frame(t, patch)); }
  return { d, pose, t };
}
const engine = (state: string) => ({ state, error: null, handsFree: false, getAnalyser: () => null }) as never;

describe('motion driver on real signals', () => {
  beforeEach(() => { resetAmbientScheduler(); try { localStorage.setItem('permagent-reduce-motion', 'false'); } catch { /* */ } });
  afterEach(() => { useCommandCenter.setState({ voiceEngine: null }); clearPlayback(); vi.restoreAllMocks(); });

  it('turns the voice engine into listening and thinking cues for the orchestrator in conversation only', () => {
    useCommandCenter.setState({ voiceEngine: engine('recording') });
    const henry = drive('henry', { current: { ...base, conversation: true } }, 1.6);
    expect(henry.pose.head.roll).toBeCloseTo(0.1, 1); expect(henry.pose.root.lean).toBeCloseTo(0.04, 2);
    // Another agent, or Henry outside a conversation, ignores the engine.
    expect(drive('reader', { current: { ...base, conversation: true } }, 1.6).pose.head.roll).toBeCloseTo(0, 2);
    expect(drive('henry', { current: base }, 1.6).pose.head.roll).toBeCloseTo(0, 2);
    useCommandCenter.setState({ voiceEngine: engine('processing') });
    const thinking = drive('henry', { current: { ...base, conversation: true } }, 1.6).pose;
    expect(thinking.head.yaw).toBeCloseTo(0.2, 1); expect(thinking.eyesY).toBeLessThan(0.95);
  });

  it('holds the station gesture only for a live working agent at its desk; sim and non-live agents never work', () => {
    const live = drive('reader', { current: { ...base, hud: 'working', live: true } }, 1.5).pose;
    expect(live.arms[0].x).toBeLessThan(-1); expect(live.head.pitch).toBeGreaterThan(0.1);
    const notLive = drive('reader', { current: { ...base, hud: 'working', live: false } }, 1.5).pose;
    expect(notLive.arms[0].x).toBeCloseTo(0, 2);
    const away = drive('reader', { current: { ...base, hud: 'working', live: true } }, 1.5, 0, { atDesk: false }).pose;
    expect(away.arms[0].x).toBeCloseTo(0, 2);
  });

  it('looks at the camera when selected or hovered and not walking; walking keeps the gaze forward', () => {
    const sel = drive('librarian', { current: { ...base, selected: true } }, 1.5, 0, { camera: { x: 3, y: 1.6, z: 3 } }).pose;
    expect(sel.head.yaw).toBeCloseTo(0.6, 2); // atan2(3,3)=0.785 clamped to 0.6
    const walk = drive('librarian', { current: { ...base, hovered: true } }, 1.5, 0, { camera: { x: 3, y: 1.6, z: 3 }, sim: { x: 0, y: 0, z: 0, heading: 0, walking: true, strideDistance: 0, engaged: 'none' } }).pose;
    expect(walk.head.yaw).toBeCloseTo(0, 1);
  });

  it('keeps eye contact across the heading seam and looks up at an elevated viewer', () => {
    const sim = { ...frame(0).sim, heading: Math.PI - .05 };
    const look = (x: number, y: number, z: number) => drive('reader', { current: { ...base, selected: true } },
      1.5, 0, { sim, camera: { x, y, z } }).pose.head;
    const above = look(-.3, 4, -3);
    expect(above.yaw).toBeCloseTo(.05 + Math.atan(.1), 2);
    expect(above.pitch).toBeCloseTo(-.28, 2);
    expect(look(.3, .1, -3).pitch).toBeCloseTo(.24, 2);
    for (const x of [-.01,.01]) expect(look(x, 1.6, 3).yaw).toBeCloseTo(0, 3);
  });

  it('an auth-error flip while working stops claiming work but fires no release or gather beat; a selection acks', () => {
    const props = { current: { ...base, hud: 'working', live: true } }; const d = createAgentMotionDriver('reader', 0, props); let t = 0;
    let lean = 0;
    const run = (s: number, patch: Partial<MotionFrame> = {}) => { let p = createAgentPose(); for (let i = 0; i < s * 60; i++) { p = d.step(frame(t += 1 / 60, patch)); lean = Math.max(lean, Math.abs(p.root.lean)); } return p; };
    expect(run(1.5).arms[0].x).toBeCloseTo(-1.11, 1);
    props.current = { ...props.current, authError: true, live: false }; expect(run(1.5).arms[0].x).toBeCloseTo(0, 1);
    props.current = { ...props.current, authError: false, live: true }; expect(run(1.5).arms[0].x).toBeCloseTo(-1.11, 1);
    expect(lean).toBeLessThan(1e-3); // release leans -0.02 and gather +0.03: neither fired
    props.current = { ...props.current, selected: true }; let max = 0; for (let i = 0; i < 20; i++) max = Math.max(max, d.step(frame(t += 1 / 60)).head.pitch);
    expect(max).toBeGreaterThan(0.05);
  });

  it('reseeds on request (visibility return): no catch-up animation', () => {
    const props = { current: { ...base } }; const d = createAgentMotionDriver('reader', 0, props); let t = 0;
    for (let i = 0; i < 60; i++) d.step(frame(t += 1 / 60));
    props.current = { ...base, selected: true }; d.reseed(); const p = d.step(frame(t += 1 / 60), );
    expect(p.head.yaw).toBeCloseTo(0, 3); // look-at is snapped in one frame, not replayed
    expect(p.head.pitch).toBeCloseTo(0, 1); // no ack nod on a reseed
  });

  it('speaks: accents start before the word and peak on it; the mouth is stepped by the unchanged agentSpeech', () => {
    let now = 10_000; vi.spyOn(performance, 'now').mockImplementation(() => now);
    const words = [['Hello', 0, 450], ['everyone', 600, 1300], ['today', 1400, 1900], ['wonderful', 2000, 2800], ['people', 2900, 3400], ['gathered', 3500, 4200]] as const;
    const env = new Float32Array(Math.ceil(4500 / ENVELOPE_BIN_MS)).fill(1);
    const seg: PlaybackSegment = { segmentId: 1, startedAtMs: now, durationMs: 4500, text: '', words: words.map(([word, startMs, endMs]) => ({ word, startMs, endMs })), envelope: env, binMs: ENVELOPE_BIN_MS, reference: 1 };
    beginPlayback(seg); useCommandCenter.setState({ voiceEngine: engine('playing') });
    const props = { current: { ...base, conversation: true } }; const d = createAgentMotionDriver('henry', 0, props);
    let t = 0, minArm = 0, maxMouth = 0, lastPitch = 0;
    for (let i = 0; i < 4.5 * 60; i++) { now += 1000 / 60; const p = d.step(frame(t += 1 / 60)); minArm = Math.min(minArm, p.arms[0].x, p.arms[1].x); maxMouth = Math.max(maxMouth, p.mouth.h); lastPitch = p.head.pitch; }
    expect(minArm).toBeLessThan(-0.1); expect(maxMouth).toBeGreaterThan(0.01); expect(lastPitch).toBeDefined();
    // Reduce Motion: the mouth still follows speech (information), the accents are off.
    localStorage.setItem('permagent-reduce-motion', 'true'); now = seg.startedAtMs; const r = createAgentMotionDriver('henry', 0, props); let rMin = 0, rMouth = 0;
    for (let i = 0; i < 4.5 * 60; i++) { now += 1000 / 60; const p = r.step(frame(100 + (t += 1 / 60))); rMin = Math.min(rMin, p.arms[0].x, p.arms[1].x); rMouth = Math.max(rMouth, p.mouth.h); }
    expect(rMin).toBeCloseTo(0, 6); expect(rMouth).toBeGreaterThan(0.01);
  });
});

describe('pivot adapter', () => {
  it('writes the pose onto the joints, hides limbs when seated, and offsets lean/dip on the robot object only', () => {
    const scene = new Group(), robot = new Object3D(), head = new Group(); robot.name = 'robot'; head.name = 'Head'; scene.add(robot); robot.add(head);
    for (const n of ['Arm.L', 'Arm.R', 'Leg.L', 'Leg.R']) { const g = new Group(); g.name = n; robot.add(g); }
    head.add(new Mesh(new BoxGeometry(), Object.assign(new MeshStandardMaterial(), { name: 'Eyes • c' })));
    const parts = buildHeroRobot(scene, 'henry'), pose = createAgentPose();
    pose.arms[0] = { x: -1.1, z: -0.1 }; pose.legs[1] = { x: 0.3, lift: 0.96 }; pose.head = { yaw: 0.2, pitch: -0.1, roll: 0.05 }; pose.eyesY = 0.5;
    pose.mouth = { w: 0.04, h: 0.02 }; pose.root.lean = 0.04; pose.root.dip = 0.01;
    applyPoseToPivots(parts, pose);
    expect(parts.limbs[0]!.rotation.x).toBe(-1.1); expect(parts.limbs[0]!.rotation.z).toBe(-0.1);
    expect(parts.limbs[3]!.rotation.x).toBe(0.3); expect(parts.limbs[3]!.scale.y).toBe(0.96);
    expect(parts.head!.rotation.y).toBe(0.2); expect(parts.head!.rotation.x).toBe(-0.1); expect(parts.head!.rotation.z).toBe(0.05);
    expect(parts.eyes[0].scale.y).toBe(0.5); expect(parts.mouth.scale.x).toBe(0.04); expect(parts.mouth.scale.z).toBe(0.013);
    expect(parts.eyes[0].position.x).toBe(0); pose.eyesX = 0.01; applyPoseToPivots(parts, pose); expect(parts.eyes[0].position.x).toBe(0.01); pose.eyesX = 0; applyPoseToPivots(parts, pose);
    expect(parts.object.rotation.x).toBe(0.04); expect(parts.object.position.y).toBe(-0.01);
    expect(parts.limbs.every(l => l!.visible)).toBe(true); expect(parts.seatedBody.visible).toBe(false);
    pose.seated = true; applyPoseToPivots(parts, pose);
    expect(parts.limbs.every(l => !l!.visible)).toBe(true); expect(parts.seatedBody.visible).toBe(true);
    // Test doubles without joints must not crash the frame.
    expect(() => applyPoseToPivots({ object: new Group() } as never, createAgentPose())).not.toThrow();
    disposeHeroRobot(parts);
  });
});

describe('driver gating and switches', () => {
  beforeEach(() => {
    resetAmbientScheduler();
    localStorage.setItem('permagent-reduce-motion', 'false');
    localStorage.removeItem('permagent.world.ambient');
    localStorage.removeItem('permagent.world.ambientLevel');
  });
  afterEach(() => {
    useCommandCenter.setState({ voiceEngine: null });
    clearPlayback();
    vi.restoreAllMocks();
    localStorage.removeItem('permagent.world.ambient');
    localStorage.removeItem('permagent.world.ambientLevel');
  });

  function speak(now0: number) {
    const words = [['Hello', 0, 450], ['everyone', 600, 1300], ['wonderful', 1400, 2300], ['gathered', 2400, 3300], ['together', 3400, 4200]] as const;
    const env = new Float32Array(Math.ceil(4500 / ENVELOPE_BIN_MS)).fill(1);
    beginPlayback({ segmentId: 2, startedAtMs: now0, durationMs: 4500, text: '', words: words.map(([word, startMs, endMs]) => ({ word, startMs, endMs })), envelope: env, binMs: ENVELOPE_BIN_MS, reference: 1 });
    useCommandCenter.setState({ voiceEngine: engine('playing') });
  }

  it('Henry\'s mouth follows the voice engine outside the table conversation (dock voice, left mid-sentence); cue, attention and accents do not', () => {
    let now = 20_000; vi.spyOn(performance, 'now').mockImplementation(() => now); speak(now);
    const d = createAgentMotionDriver('henry', 0, { current: { ...base, conversation: false } }); let t = 0, maxMouth = 0, minArm = 0, maxPitch = 0;
    for (let i = 0; i < 4.5 * 60; i++) { now += 1000 / 60; const p = d.step(frame(t += 1 / 60, { seated: false })); maxMouth = Math.max(maxMouth, p.mouth.h); minArm = Math.min(minArm, p.arms[0].x, p.arms[1].x); maxPitch = Math.max(maxPitch, p.head.pitch); }
    expect(maxMouth).toBeGreaterThan(0.01); expect(minArm).toBeCloseTo(0, 6); expect(maxPitch).toBeLessThan(0.01);
    // A listening engine outside the conversation gives no cue either.
    useCommandCenter.setState({ voiceEngine: engine('recording') });
    expect(drive('henry', { current: { ...base, conversation: false } }, 1.6).pose.head.roll).toBeCloseTo(0, 3);
    // Other agents never use the engine for the mouth.
    now = 20_000; speak(now);
    const other = createAgentMotionDriver('reader', 0, { current: { ...base, conversation: true } }); let om = 0;
    for (let i = 0; i < 120; i++) { now += 1000 / 60; om = Math.max(om, other.step(frame(t += 1 / 60)).mouth.h); }
    expect(om).toBeLessThan(0.006); expect(maxMouth).toBeGreaterThan(om * 2);
  });

  it('seated speech nods the head (arms are hidden)', () => {
    let now = 30_000; vi.spyOn(performance, 'now').mockImplementation(() => now); speak(now);
    const d = createAgentMotionDriver('henry', 0, { current: { ...base, conversation: true } }); let t = 0, maxPitch = 0, maxRoll = 0;
    for (let i = 0; i < 4.5 * 60; i++) { now += 1000 / 60; const p = d.step(frame(t += 1 / 60, { seated: true })); maxPitch = Math.max(maxPitch, p.head.pitch); maxRoll = Math.max(maxRoll, Math.abs(p.head.roll)); }
    expect(maxPitch).toBeGreaterThan(0.03); expect(maxRoll).toBeGreaterThan(0.01);
  });

  it('a selected or hovered agent never glances; an idle one does (eyes and a hint of head)', () => {
    resetAmbientScheduler();
    const sel = drive('reader', { current: { ...base, selected: true } }, 120, 0, { camera: { x: 0, y: 1.6, z: 3 } });
    expect(getAmbientScheduler().glanceTotal).toBe(0); expect(sel.pose.eyesX).toBe(0);
    resetAmbientScheduler();
    const d = createAgentMotionDriver('reader', 0, { current: { ...base } }, 1); let t = 0, maxEyes = 0;
    for (let i = 0; i < 60 * 60; i++) maxEyes = Math.max(maxEyes, Math.abs(d.step(frame(t += 1 / 60, { camera: { x: 0, y: 1.6, z: 6 } })).eyesX));
    expect(getAmbientScheduler().glanceTotal).toBeGreaterThan(1); expect(maxEyes).toBeGreaterThan(0.005);
  });

  it('worldAmbient=off switches every generator off: no glances, blinks, eye shifts or bursts', () => {
    localStorage.setItem('permagent.world.ambient', 'off'); resetAmbientScheduler();
    const d = createAgentMotionDriver('reader', 0, { current: { ...base, hud: 'working', live: true } }, 1); let t = 5000, eyes = 0, blink = 0, burst = 0, active = 0;
    for (let i = 0; i < 90 * 60; i++) {
      const p = d.step(frame(t += 1 / 60, { atDesk: true })); eyes = Math.max(eyes, Math.abs(p.eyesX)); blink = Math.max(blink, 1 - p.eyesY);
      if (i > 120) burst = Math.max(burst, Math.abs(p.arms[0].x + 1.11)); active += p.ambient ? 1 : 0;
    }
    expect(getAmbientScheduler().glanceTotal).toBe(0); expect(eyes).toBe(0); expect(blink).toBeCloseTo(0, 6); expect(burst).toBeLessThan(0.002); expect(active).toBe(0);
  });

  it('a clock reset (frameloop toggle) keeps the shared scheduler alive', () => {
    const d = createAgentMotionDriver('reader', 0, { current: { ...base } }, 1); let t = 5000;
    for (let i = 0; i < 60 * 30; i++) d.step(frame(t += 1 / 60));
    const before = getAmbientScheduler().glanceTotal; t = 0;
    for (let i = 0; i < 60 * 60; i++) d.step(frame(t += 1 / 60));
    expect(getAmbientScheduler().glanceTotal).toBeGreaterThan(before);
  });

  it('Henry speaking through the dock voice (no table conversation) does not glance mid-sentence', () => {
    let now = 40_000; vi.spyOn(performance, 'now').mockImplementation(() => now); speak(now);
    resetAmbientScheduler();
    const d = createAgentMotionDriver('henry', 0, { current: { ...base, conversation: false } }, 1); let t = 20; // glance already due
    for (let i = 0; i < 4.2 * 60; i++) { now += 1000 / 60; d.step(frame(t += 1 / 60)); }
    expect(getAmbientScheduler().glanceTotal).toBe(0);
  });
});
