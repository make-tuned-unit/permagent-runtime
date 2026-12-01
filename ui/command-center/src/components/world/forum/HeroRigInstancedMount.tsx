import { useEffect, useMemo, useRef } from 'react';
import { useGLTF } from '@react-three/drei';
import { useFrame } from '@react-three/fiber';
import { Frustum, type Group } from 'three';
import { extendForumLoader } from './forumGltf';
import { AgentStateSources, ROSTER } from '../agents';
import { STATE } from '../shared/palette';
import { ORCHESTRATOR_TABLE_SEAT, stationFor } from './habitatLayout';
import { HabitatNameplate } from './HabitatNameplate';
import { workReturnDue } from './workReturnGate';
import { createAgentMotionDriver, type MotionProps } from './useAgentMotion';
import { advanceHabitatAgent, canHabitatWorkReturn, commandHabitatAgent, getHabitatTravel, initializeHabitatAgent } from './habitatMotion';
import { HERO_KIT_URL } from './heroRobot';
import { buildHeroBlueprint } from './heroBlueprint';
import { assembleHeroRig, heroFrustum } from './heroRigInstanced';
import { heroRigStats, resetHeroRigStats } from '../shared/heroRigStats';

export interface HeroRigInstancedProps {
  states: readonly { id: string; hudState?: keyof typeof STATE; source?: string }[];
  authError: boolean;
  selected: string; hovered: string | null;
  orchestratorName: string;
  conversation: boolean;
  following: string | null; directing: string | null;
  onSelect: (id: string) => void;
  onHover: (id: string | null) => void;
}

/** One agent's slice of HeroRobot's state effect. Applies the eye state, and commands the return to the workstation when
 * the agent is live and working. Only agents whose own key (state, live, shared inputs) changed since `applied` are
 * touched, so one agent flipping state does not re-route or relabel the others. */
export function syncAgentStates(a: {
  ids: readonly string[]; live: readonly { state: string; live: boolean }[]; shared: string; applied: string[];
  busy: (id: string) => boolean; setEye: (i: number, live: boolean, state: string) => void; canReturn: (id: string) => boolean; returnToDesk: (id: string) => void;
}) {
  a.ids.forEach((id, i) => {
    const k = `${a.live[i].state}|${a.live[i].live}|${a.shared}`;
    if (a.applied[i] === k) return;
    a.applied[i] = k;
    a.setEye(i, a.live[i].live, a.live[i].state);
    if (!a.busy(id) && a.live[i].state === 'working' && a.live[i].live && a.canReturn(id)) a.returnToDesk(id);
  });
}

/**
 * The instanced rig's World mount (flag `worldRig=instanced`). One group frame does what twelve `HeroRobot` frames do
 * on the pivot path: advance the simulation, step the motion layer, write each pose into the rig, then compact and
 * upload. The simulation glue below is a deliberate copy of HeroRobot's frame (HeroGardenKit.tsx); any change there
 * (S3's heading targets and seated snap) must be ported here.
 */
export function HeroRigInstanced(props: HeroRigInstancedProps) {
  const { scene } = useGLTF(HERO_KIT_URL, false, false, extendForumLoader);
  const ids = useMemo(() => ROSTER.map(a => a.id), []);
  const rig = useMemo(() => { const blueprint = buildHeroBlueprint(scene); return { blueprint, built: assembleHeroRig(blueprint, ids) }; }, [scene, ids]);
  useEffect(() => () => { rig.built.dispose(); rig.blueprint.dispose(); resetHeroRigStats(); }, [rig]);
  const poses = useMemo(() => ids.map(initializeHabitatAgent), [ids]);
  const live = ids.map(id => { const s = props.states.find(x => x.id === id); return { state: (s?.hudState ?? 'idle') as keyof typeof STATE, live: !props.authError && s?.source === 'daemon' }; });
  const motionProps = useRef<MotionProps[]>([]);
  motionProps.current = ids.map((id, i) => ({ selected: props.selected === id, hovered: props.hovered === id, following: props.following === id, hud: live[i].state, live: live[i].live, authError: props.authError, conversation: props.conversation }));
  const drivers = useMemo(() => ids.map((id, i) => createAgentMotionDriver(id, i, { get current() { return motionProps.current[i]; } } as { current: MotionProps }, ROSTER.length)), [ids]);
  useEffect(() => {
    drivers.forEach(d => d.reseed());
    const onVisible = () => { if (!document.hidden) drivers.forEach(d => d.reseed()); };
    document.addEventListener('visibilitychange', onVisible);
    return () => document.removeEventListener('visibilitychange', onVisible);
  }, [drivers]);
  // COPY of HeroRobot's effect (HeroGardenKit.tsx:86-89), per agent: an agent's eye state and work return re-run only when
  // its own state/live or the shared conversation/following/directing change, never because another agent changed.
  const applied = useRef<string[]>([]);
  const shared = `${props.conversation}|${props.following}|${props.directing}`;
  const key = live.map((l, i) => `${i}${l.state}${l.live}`).join();
  useEffect(() => { applied.current = []; }, [rig]);
  useEffect(() => {
    syncAgentStates({
      ids, live, shared, applied: applied.current,
      busy: id => props.following === id || props.directing === id || (props.conversation && id === 'henry'),
      setEye: (i, isLive, state) => rig.built.setEyeState(i, isLive, state),
      canReturn: canHabitatWorkReturn,
      returnToDesk: id => commandHabitatAgent(id, [...stationFor(id).position], 'Returning to workstation', true, 'work'),
    });
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [rig, key, shared]);
  const hosts = useRef<(Group | null)[]>([]);
  const workReturnAt = useRef<number[]>(ids.map(() => 0));
  const frustum = useMemo(() => new Frustum(), []), census = useMemo(() => ({ meshes: 0, mainCalls: 0, shadowCalls: 0, mainTriangles: 0, shadowTriangles: 0 }), []);
  useFrame(({ clock, camera }, dt) => {
    ids.forEach((id, i) => {
      const pose = poses[i], station = stationFor(id);
      advanceHabitatAgent(id, dt);
      const host = hosts.current[i]; if (!host) return;
      host.position.set(pose.x, pose.y, pose.z); host.rotation.y = pose.heading;
      // COPY of HeroRobot's frame (HeroGardenKit.tsx): work return and the seated heading snap.
      const userBusy = props.following === id || props.directing === id || (props.conversation && id === 'henry');
      const travel = getHabitatTravel(id);
      const atDesk = Math.hypot(pose.x - station.position[0], pose.z - station.position[2]) < .8;
      if (live[i].live && live[i].state === 'working' && !userBusy && !atDesk && canHabitatWorkReturn(id) && travel?.source !== 'work') {
        const ref = { get current() { return workReturnAt.current[i]; }, set current(v: number) { workReturnAt.current[i] = v; } };
        if (workReturnDue(ref, clock.elapsedTime)) commandHabitatAgent(id, [...station.position], 'Returning to workstation', true, 'work');
      }
      const seated = props.conversation && id === 'henry' && !getHabitatTravel(id)?.moving && Math.hypot(pose.x - ORCHESTRATOR_TABLE_SEAT[0], pose.z - ORCHESTRATOR_TABLE_SEAT[2]) < .25;
      if (seated) { pose.heading = 0; host.rotation.y = 0; }
      const out = drivers[i].step({ dt, t: clock.elapsedTime, camera: camera.position, sim: pose, travelMoving: !!travel?.moving, atDesk, seated, gesture: station.gesture });
      rig.built.write(i, pose, out);
    });
    camera.updateMatrixWorld();
    rig.built.commit(heroFrustum(camera, frustum));
    const c = rig.built.census(census);
    Object.assign(heroRigStats, { rig: 'instanced', mainCalls: c.mainCalls, shadowCalls: c.shadowCalls, mainTriangles: c.mainTriangles, shadowTriangles: c.shadowTriangles, meshes: c.meshes, wardrobeMeshes: rig.built.wardrobe.meshes, wardrobeCasters: rig.built.wardrobe.casters });
  });
  return <group>
    <AgentStateSources />
    <primitive object={rig.built.group} dispose={null} />
    {ids.map((id, i) => {
      const station = stationFor(id), selected = props.selected === id, hovered = props.hovered === id;
      const name = ROSTER[i].isHenry ? props.orchestratorName : ROSTER[i].name;
      return <group key={id} ref={g => { hosts.current[i] = g; }} onClick={e => { e.stopPropagation(); props.onSelect(id); }} onPointerOver={e => { e.stopPropagation(); props.onHover(id); }} onPointerOut={() => props.onHover(null)}>
        <primitive object={rig.built.proxies[i]} dispose={null} />
        <primitive object={rig.built.anchors[i].root} dispose={null} />
        <primitive object={rig.built.anchors[i].head} dispose={null} />
        {selected && <mesh rotation-x={-Math.PI / 2} position={[0, .028, 0]}><ringGeometry args={[.46, .49, 48]} /><meshBasicMaterial color={station.color} transparent opacity={.7} depthWrite={false} /></mesh>}
        {!props.conversation && (selected || hovered) && <HabitatNameplate position={[0, 2.05, 0]}><b>{name}</b><span>{live[i].live ? live[i].state : 'Ambient presence'}</span></HabitatNameplate>}
      </group>;
    })}
  </group>;
}
