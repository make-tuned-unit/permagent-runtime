import { createFacePose, type FacePose } from './agentFace';

/**
 * The pose contract between the motion layer and a rig (design 2.1, section 3).
 *
 * The motion layer emits one AgentPose per agent per frame. The pivot rig
 * (heroRobot.applyPoseToPivots) and the future instanced rig both consume it,
 * so an A/B compares rendering only. This file is types plus neutral
 * defaults and is kept stable: S4 (instanced rig) and S5 (grounding,
 * secondary motion) build on it without changing it. Fields S2 does not drive
 * sit at their neutral value (garment, feet, lift, fade, roll).
 *
 * Units: metres and radians. `dip` is metres DOWN from the simulation root.
 */
export interface RootPose {
  /** Presented root: simulation position plus presentation offsets. */
  x: number; y: number; z: number;
  /** Heading (rad). The simulation owns it until S3 introduces heading targets. */
  yaw: number;
  /** Lean about the local x axis (forward positive). */
  lean: number;
  roll: number;
  dip: number;
}
export interface HeadPose { yaw: number; pitch: number; roll: number }
export interface ArmPose { x: number; z: number }
/** `lift` is the y-scale of a telescoping swing leg (1 = neutral). */
export interface LegPose { x: number; lift: number }
export interface FootPose { x: number; z: number; y: number; /** 0 airborne .. 1 planted */ contact: number }
export interface AgentPose {
  root: RootPose;
  head: HeadPose;
  arms: [ArmPose, ArmPose];
  legs: [LegPose, LegPose];
  /** Eye height multiplier (blink and cue included). */
  eyesY: number;
  /** Sideways shift of the eyes mesh in metres (a glance; the eyes do not cast shadows). */
  eyesX: number;
  face: FacePose;
  mouth: { w: number; h: number };
  seated: boolean;
  /** 0..1, Reduce Motion relocation dither (instanced rig). */
  fade: number;
  /** Garment offset in metres (S5). */
  garment: { x: number; y: number; z: number };
  feet: [FootPose, FootPose];
  /** Every spring is at rest and no beat is running. */
  settled: boolean;
  /** An ambient generator (blink, glance, burst, breath) is non-zero now, or its spring is still settling. */
  ambient: boolean;
}

export function createAgentPose(): AgentPose {
  return {
    root: { x: 0, y: 0, z: 0, yaw: 0, lean: 0, roll: 0, dip: 0 },
    head: { yaw: 0, pitch: 0, roll: 0 },
    arms: [{ x: 0, z: 0 }, { x: 0, z: 0 }],
    legs: [{ x: 0, lift: 1 }, { x: 0, lift: 1 }],
    eyesY: 1,
    eyesX: 0,
    face: createFacePose(),
    mouth: { w: 0, h: 0 },
    seated: false,
    fade: 1,
    garment: { x: 0, y: 0, z: 0 },
    feet: [{ x: 0, z: 0, y: 0, contact: 1 }, { x: 0, z: 0, y: 0, contact: 1 }],
    settled: true,
    ambient: false,
  };
}

/** What the frame policy (S6) reads: responsive while real signals still move, ambient while only generators run. */
export type MotionDemand = 'responsive' | 'ambient' | 'none';
export function motionDemand(poses: readonly AgentPose[]): MotionDemand {
  let ambient = false;
  // A spring still chasing an ambient generator (its tail) is ambient, not responsive.
  for (const p of poses) { if (!p.settled && !p.ambient) return 'responsive'; if (p.ambient) ambient = true; }
  return ambient ? 'ambient' : 'none';
}
