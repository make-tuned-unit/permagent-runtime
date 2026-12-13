/**
 * The World agent's per-frame controller, shared by both rigs (design 2.1; S4 review M2).
 *
 * Everything that is not "apply a pose" lives here: the simulation advance, the ~1 Hz work-return poll, the seat
 * (a heading target, then sitting once it faces the table), the motion driver with its gait geometry and loco
 * signals, the presented root, and the per-agent eye/state sync. The pivot rig (`applyPoseToPivots`) and the
 * instanced rig (`rig.write`) then differ only in how they apply the returned pose and host transform.
 */
import { useEffect, useMemo, useRef } from 'react';
import { getReduceMotion } from '../../../styles/tokens';
import { gaitFor, measureGaitGeometry, wrapAngle, type GaitGeometry } from './agentStride';
import { LOCOMOTION } from './agentMotionTokens';
import type { AgentPose } from './agentPose';
import { createAgentMotionDriver, type MotionProps } from './useAgentMotion';
import { ORCHESTRATOR_TABLE_SEAT, stationFor } from './habitatLayout';
import { advanceHabitatAgent, canHabitatWorkReturn, commandHabitatAgent, getHabitatTravel, initializeHabitatAgent, setHabitatHeadingTarget, setHabitatReducedMotion } from './habitatMotion';
import { workReturnDue } from './workReturnGate';
import { heroIdentity, type HeroPivot } from './heroBlueprint';

export interface AgentControllerProps extends MotionProps {
  /** The agent is being directed by the user (work return and routing stay out of the way). */
  directing: boolean;
}
export interface HostTransform { x: number; y: number; z: number; yaw: number }
export interface HeroAgentController {
  id: string;
  /** The simulation record (position, heading); camera and collision follow it. */
  sim: ReturnType<typeof initializeHabitatAgent>;
  /** The presented root for the host group (and the instanced rig): stepped yaw and pivot offset, on the simulation's y. */
  host: HostTransform;
  gait: GaitGeometry | null;
  frame(dt: number, t: number, camera: { x: number; y: number; z: number }): AgentPose;
  reseed(): void;
}

const userBusy = (id: string, p: AgentControllerProps) => p.following || p.directing || (p.conversation && id === 'henry');

/** Gait geometry for an agent from any rig's leg joints (kit pivots on both paths measure the same legs). */
export function gaitGeometryFor(id: string, limbs: Parameters<typeof measureGaitGeometry>[0]) {
  return measureGaitGeometry(limbs, heroIdentity(id).proportions, gaitFor(id));
}
/** Same, from a blueprint's pivots (the instanced rig builds no limb objects). */
export function gaitGeometryFromPivots(id: string, pivots: Record<HeroPivot, { position: { x: number; y: number } }>) {
  return gaitGeometryFor(id, [undefined, undefined, pivots['Leg.L'], pivots['Leg.R']]);
}

export function createHeroAgentController(id: string, index: number, props: { current: AgentControllerProps }, gait: GaitGeometry | null, rosterSize?: number): HeroAgentController {
  const station = stationFor(id), sim = initializeHabitatAgent(id), driver = createAgentMotionDriver(id, index, props, rosterSize);
  const host: HostTransform = { x: sim.x, y: sim.y, z: sim.z, yaw: sim.heading }, workReturnAt = { current: 0 };
  return {
    id, sim, host, gait, reseed: () => driver.reseed(),
    frame(dt, t, camera) {
      const p = props.current;
      advanceHabitatAgent(id, dt);
      // After user travel/Stop clears, retry live work return at most ~1 Hz (not every failed frame).
      const busy = userBusy(id, p), travel = getHabitatTravel(id);
      const atDesk = Math.hypot(sim.x - station.position[0], sim.z - station.position[2]) < .8;
      if (p.live && p.hud === 'working' && !busy && !atDesk && canHabitatWorkReturn(id) && travel?.source !== 'work') {
        if (workReturnDue(workReturnAt, t)) commandHabitatAgent(id, [...station.position], 'Returning to workstation', true, 'work');
      }
      const atSeat = p.conversation && id === 'henry' && !travel?.moving && Math.hypot(sim.x - ORCHESTRATOR_TABLE_SEAT[0], sim.z - ORCHESTRATOR_TABLE_SEAT[2]) < .25;
      // At the seat the agent turns to face the table (a heading target, never a snap); it sits once it faces it.
      if (atSeat) setHabitatHeadingTarget(id, 0);
      const seated = atSeat && Math.abs(wrapAngle(sim.heading)) < LOCOMOTION.turnEps;
      // Presentation only from here: signals -> state machine -> springs -> pose.
      const out = driver.step({ dt, t, camera, sim, travelMoving: !!travel?.moving, atDesk, seated, gesture: station.gesture, gait, loco: travel?.loco });
      // The presented root (stepped yaw, pivot offset); the simulation root stays with the camera and collision.
      host.x = out.root.x; host.y = sim.y; host.z = out.root.z; host.yaw = out.root.yaw;
      return out;
    },
  };
}

/** One controller per agent, props kept fresh by the caller; reseeded on mount and whenever the page returns to view. */
export function useHeroAgentController(id: string, index: number, props: AgentControllerProps, gait: GaitGeometry | null, rosterSize?: number) {
  const ref = useRef(props); ref.current = props;
  const controller = useMemo(() => createHeroAgentController(id, index, ref, gait, rosterSize), [id, index, gait, rosterSize]);
  useEffect(() => reseedOnVisible([controller]), [controller]);
  return controller;
}
/** Reseed now and on every return to view; returns the cleanup. */
export function reseedOnVisible(controllers: readonly { reseed(): void }[]) {
  controllers.forEach(c => c.reseed());
  const onVisible = () => { if (!document.hidden) controllers.forEach(c => c.reseed()); };
  document.addEventListener('visibilitychange', onVisible);
  return () => document.removeEventListener('visibilitychange', onVisible);
}

/** Once per frame, before any agent advances: the Reduce Motion flag the locomotion planner reads. */
export function beginWorldFrame() { setHabitatReducedMotion(getReduceMotion()); }
export function endWorld() { setHabitatReducedMotion(null); }

/** One agent's state effect (HeroRobot's, per agent): the eye state, and the return to the workstation when the agent
 * is live and working and not busy with the user. Both rigs call it, each only when that agent's inputs changed. */
export function syncAgentState(a: {
  id: string; live: boolean; state: string; busy: boolean;
  setEye: (live: boolean, state: string) => void; canReturn?: (id: string) => boolean; returnToDesk?: (id: string) => void;
}) {
  a.setEye(a.live, a.state);
  const canReturn = a.canReturn ?? canHabitatWorkReturn;
  const go = a.returnToDesk ?? ((id: string) => commandHabitatAgent(id, [...stationFor(id).position], 'Returning to workstation', true, 'work'));
  if (!a.busy && a.state === 'working' && a.live && canReturn(a.id)) go(a.id);
}
export const isUserBusy = (id: string, o: { following: boolean; directing: boolean; conversation: boolean }) => o.following || o.directing || (o.conversation && id === 'henry');
