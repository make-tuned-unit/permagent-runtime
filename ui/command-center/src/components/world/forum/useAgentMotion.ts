/**
 * The World agent motion driver: collects REAL signals for one agent, steps the
 * motion layer, and returns the pose for the rig adapter (design 2.1, 2.2).
 *
 * The simulation (habitatMotion / habitatSocial) stays authoritative for
 * position and heading; this layer only presents. It owns what the old
 * per-robot useFrame did with sine blocks: look-at, listening and speaking
 * cues, work gestures, the mouth. Everything rides on springs, beats and
 * accents instead.
 */
import { useEffect, useMemo, useRef } from 'react';
import { useCommandCenter } from '../../../lib/store';
import { getReduceMotion } from '../../../styles/tokens';
import { avatarCue, NO_CUE } from './agentCue';
import { sampleAccents } from './agentAccents';
import { getAmbientScheduler, getWorldAmbient, type AmbientContext } from './agentAmbient';
import { createAgentMotion, createSignals, requestReseed, stepAgentMotion, type Gesture, type VoiceSignal } from './agentMotionState';
import type { AgentPose } from './agentPose';
import type { GaitGeometry, LocoState } from './agentStride';
import { createAnalyserEnergy, createMouthState, sampleMouth, stepMouth } from './agentSpeech';

export interface MotionProps {
  selected: boolean; hovered: boolean; following: boolean;
  /** The hud state ('working', 'idle', ...). */
  hud: string;
  /** daemon-backed and not under auth error. */
  live: boolean;
  authError: boolean;
  conversation: boolean;
}
export interface MotionFrame {
  /** Seconds since the previous frame. */
  dt: number;
  /** Clock seconds. */
  t: number;
  camera: { x: number; y: number; z: number };
  sim: { x: number; y: number; z: number; heading: number; walking: boolean; strideDistance?: number; engaged: string };
  /** The travel record says it is moving (gates the working pose, as before). */
  travelMoving: boolean;
  /** Near the workstation (today's `atDesk` gate for working). */
  atDesk: boolean;
  seated: boolean;
  gesture: Gesture;
  /** Leg geometry measured from the kit (agentStride.measureGaitGeometry). Null: the legs stay at rest. */
  gait?: GaitGeometry | null;
  /** The simulation's locomotion state for this agent (stride phase, turn goal, anticipation). */
  loco?: Pick<LocoState, 'u' | 'stepM' | 'nEnd' | 'striding' | 'anticipating' | 'turnGoal' | 'headingTarget'>;
}

let reducedT = NaN, reducedValue = false;
/** getReduceMotion() reads storage and a media query: once per frame, not once per agent. */
function reducedAt(t: number): boolean {
  if (t !== reducedT) { reducedT = t; reducedValue = getReduceMotion(); }
  return reducedValue;
}
let ambientT = NaN, ambientValue = true;
function ambientOn(t: number): boolean {
  if (t !== ambientT) { ambientT = t; ambientValue = getWorldAmbient() === 'calm'; }
  return ambientValue;
}

const clamp = (v: number, lo: number, hi: number) => Math.max(lo, Math.min(hi, v));
const VOICE: Record<string, VoiceSignal> = { recording: 'recording', processing: 'processing', playing: 'playing' };

export interface AgentMotionDriver {
  step(frame: MotionFrame): AgentPose;
  reseed(): void;
}

/** Non-React core of the driver, so tests and the in-page benchmark can run it. */
export function createAgentMotionDriver(id: string, index: number, props: { current: MotionProps }, rosterSize?: number): AgentMotionDriver {
  const motion = createAgentMotion(), signals = createSignals(), mouthState = createMouthState(), energyOf = createAnalyserEnergy();
  const ctx: AmbientContext = { enabled: true, working: false, continuous: false, cameraDistance: 0, glanceEligible: false };
  return {
    reseed: () => requestReseed(motion),
    step(f) {
      const p = props.current, s = signals, reduced = reducedAt(f.t);
      const attended = p.selected || p.hovered;
      // The voice engine belongs to the orchestrator. The MOUTH follows it whenever it speaks (dock or float voice,
      // or after leaving the table mid-sentence); the listening/thinking cue, speaking attention and accents are the
      // table conversation's, so they are gated on it.
      const engine = id === 'henry' ? useCommandCenter.getState().voiceEngine : null, cued = p.conversation ? engine : null;
      const heardVoice: VoiceSignal = engine ? VOICE[engine.state] ?? 'idle' : 'idle', nowMs = performance.now();
      const voice: VoiceSignal = cued ? heardVoice : 'idle', speaking = heardVoice === 'playing', accenting = voice === 'playing';
      // Mouth: shape from the server's word timings, PCM loudness only scales it.
      const heard = speaking ? sampleMouth(nowMs) : null;
      let energy = heard?.energy ?? 0, shape = heard?.shape ?? null;
      if (speaking && !heard?.active) { energy = energyOf(engine?.getAnalyser() ?? null); shape = null; }
      stepMouth(mouthState, f.dt, nowMs, { speaking: speaking && (!!heard?.active || energy > 0), shape, energy });
      s.mouth.w = mouthState.w; s.mouth.h = mouthState.h;
      // Real signals.
      s.t = f.t; s.reduced = reduced; s.attention = p.selected ? 'selected' : p.hovered ? 'hover' : 'none'; s.voice = voice;
      s.live = p.live; s.authError = p.authError; s.workIntent = p.hud === 'working' && p.live; s.hudError = p.hud === 'error';
      s.atDeskWorking = s.workIntent && !f.travelMoving && f.atDesk; s.moving = f.loco ? f.loco.striding : f.sim.walking; s.gait.geo = f.gait ?? null; s.gait.u = f.loco?.u ?? 0; s.gait.stepM = f.loco?.stepM ?? 0; s.gait.nEnd = f.loco?.nEnd ?? 0;
      s.anticipating = f.loco?.anticipating ?? false; s.turnGoal = f.loco?.turnGoal ?? f.loco?.headingTarget ?? null;
      s.engagedStanding = !s.atDeskWorking && f.sim.engaged === 'standing'; s.seated = f.seated; s.gesture = f.gesture;
      s.terminal = null; // No confirmed terminal-event source exists yet: doneNod stays off (design 2.2).
      s.sim.x = f.sim.x; s.sim.y = f.sim.y; s.sim.z = f.sim.z; s.sim.heading = f.sim.heading;
      // Look-at: the camera, clamped to today's limits, while not walking.
      s.looking = attended && !s.moving;
      if (s.looking) {
        const dx = f.camera.x - f.sim.x, dz = f.camera.z - f.sim.z;
        s.lookYaw = clamp(Math.atan2(dx, dz) - f.sim.heading, -.6, .6);
        s.lookPitch = clamp(Math.atan2(f.camera.y - (f.sim.y + 1.55), Math.hypot(dx, dz)), -.28, .24);
      }
      s.cue = cued ? avatarCue(cued.state, f.t, reduced) : NO_CUE;
      if (accenting && !reduced) sampleAccents(nowMs, s.accent); else { s.accent.left = 0; s.accent.right = 0; s.accent.pitch = 0; }
      // Ambient: blink, glance, work bursts, breath. Frozen under Reduce Motion or when switched off.
      ctx.enabled = !reduced && ambientOn(f.t); s.ambientOn = ctx.enabled; ctx.agentCount = rosterSize; ctx.working = s.atDeskWorking; ctx.continuous = p.selected || p.following;
      ctx.cameraDistance = Math.hypot(f.camera.x - f.sim.x, f.camera.y - f.sim.y, f.camera.z - f.sim.z);
      ctx.glanceEligible = !attended && !s.atDeskWorking && !f.seated && heardVoice === 'idle' && !f.sim.walking;
      getAmbientScheduler().sample(index, f.t, ctx, s.ambient);
      return stepAgentMotion(motion, s, f.dt);
    },
  };
}

/** One motion driver per agent, reseeded on mount and whenever the page returns to view. */
export function useAgentMotion(id: string, index: number, props: MotionProps, rosterSize?: number): AgentMotionDriver {
  const ref = useRef(props); ref.current = props;
  const driver = useMemo(() => createAgentMotionDriver(id, index, ref, rosterSize), [id, index, rosterSize]);
  useEffect(() => {
    driver.reseed();
    const onVisible = () => { if (!document.hidden) driver.reseed(); };
    document.addEventListener('visibilitychange', onVisible);
    return () => document.removeEventListener('visibilitychange', onVisible);
  }, [driver]);
  return driver;
}
