import { useEffect, useMemo, useRef } from 'react';
import { useGLTF } from '@react-three/drei';
import { useFrame } from '@react-three/fiber';
import { Frustum, type Group } from 'three';
import { extendForumLoader } from './forumGltf';
import { AgentStateSources, ROSTER } from '../agents';
import { STATE } from '../shared/palette';
import { stationFor } from './habitatLayout';
import { AgentCompass } from './AgentCompass';
import { createGroundMarker } from './groundMarker';
import { HabitatNameplate } from './HabitatNameplate';
import { canHabitatWorkReturn, commandHabitatAgent } from './habitatMotion';
import { createHeroAgentController, gaitGeometryFromPivots, isUserBusy, reseedOnVisible, syncAgentState, type AgentControllerProps } from './heroAgentController';
import { agentKitUrl } from './heroRobot';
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

/** Per-agent state sync for the instanced rig: `syncAgentState` (shared with the pivot rig) for only the agents whose own
 * key (state, live, shared inputs) changed since `applied`, so one agent flipping state does not re-route or relabel the others. */
export function syncAgentStates(a: {
  ids: readonly string[]; live: readonly { state: string; live: boolean }[]; shared: string; applied: string[];
  busy: (id: string) => boolean; setEye: (i: number, live: boolean, state: string) => void; canReturn: (id: string) => boolean; returnToDesk: (id: string) => void;
}) {
  a.ids.forEach((id, i) => {
    const k = `${a.live[i].state}|${a.live[i].live}|${a.shared}`;
    if (a.applied[i] === k) return;
    a.applied[i] = k;
    syncAgentState({ id, live: a.live[i].live, state: a.live[i].state, busy: a.busy(id), setEye: (l, s) => a.setEye(i, l, s), canReturn: a.canReturn, returnToDesk: a.returnToDesk });
  });
}

/**
 * The instanced rig's World mount (flag `worldRig=instanced`). One group frame steps every agent's shared controller
 * (heroAgentController: the same simulation advance, work return, seat and motion layer the pivot rig uses), writes
 * each pose into the rig, then compacts and uploads. The rigs differ only in how they apply the pose.
 */
export function HeroRigInstanced(props: HeroRigInstancedProps) {
  const { scene } = useGLTF(agentKitUrl(), false, false, extendForumLoader);
  const ids = useMemo(() => ROSTER.map(a => a.id), []);
  const rig = useMemo(() => { const blueprint = buildHeroBlueprint(scene); return { blueprint, built: assembleHeroRig(blueprint, ids) }; }, [scene, ids]);
  useEffect(() => () => { rig.built.dispose(); rig.blueprint.dispose(); resetHeroRigStats(); }, [rig]);
  const live = ids.map(id => { const s = props.states.find(x => x.id === id); return { state: (s?.hudState ?? 'idle') as keyof typeof STATE, live: !props.authError && s?.source === 'daemon' }; });
  const controllerProps = useRef<AgentControllerProps[]>([]);
  controllerProps.current = ids.map((id, i) => ({ selected: props.selected === id, hovered: props.hovered === id, following: props.following === id, directing: props.directing === id, hud: live[i].state, live: live[i].live, authError: props.authError, conversation: props.conversation }));
  const controllers = useMemo(() => ids.map((id, i) => createHeroAgentController(id, i, { get current() { return controllerProps.current[i]; } } as { current: AgentControllerProps }, gaitGeometryFromPivots(id, rig.blueprint.pivots), ROSTER.length)), [ids, rig]);
  useEffect(() => reseedOnVisible(controllers), [controllers]);
  // Per agent: an agent's eye state and work return re-run only when its own state/live or the shared
  // conversation/following/directing change, never because another agent changed.
  const applied = useRef<string[]>([]);
  const shared = `${props.conversation}|${props.following}|${props.directing}`;
  const key = live.map((l, i) => `${i}${l.state}${l.live}`).join();
  useEffect(() => { applied.current = []; }, [rig]);
  useEffect(() => {
    syncAgentStates({
      ids, live, shared, applied: applied.current,
      busy: id => isUserBusy(id, { following: props.following === id, directing: props.directing === id, conversation: props.conversation }),
      setEye: (i, isLive, state) => rig.built.setEyeState(i, isLive, state),
      canReturn: canHabitatWorkReturn,
      returnToDesk: id => commandHabitatAgent(id, [...stationFor(id).position], 'Returning to workstation', true, 'work'),
    });
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [rig, key, shared]);
  const compass = useMemo(createGroundMarker, []);
  const hosts = useRef<(Group | null)[]>([]);
  const frustum = useMemo(() => new Frustum(), []), census = useMemo(() => ({ meshes: 0, mainCalls: 0, shadowCalls: 0, mainTriangles: 0, shadowTriangles: 0 }), []);
  useFrame(({ clock, camera }, dt) => {
    controllers.forEach((ctl, i) => {
      const out = ctl.frame(dt, clock.elapsedTime, camera.position);
      // The host group and the instance matrices both take the presented root (stepped yaw, pivot offset), never sim.heading.
      const h = ctl.host, host = hosts.current[i];
      if (host) { host.position.set(h.x, h.y, h.z); host.rotation.y = h.yaw; }
      if (props.selected === ids[i]) compass.align(h.x, h.z, h.yaw);
      rig.built.write(i, { x: h.x, y: h.y, z: h.z, heading: h.yaw }, out);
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
        {selected && <AgentCompass marker={compass} color={station.color} working={live[i].live && live[i].state === 'working'} />}
        {!props.conversation && (selected || hovered) && <HabitatNameplate position={[0, 2.05, 0]}><b>{name}</b><span>{live[i].live ? live[i].state : 'Ambient presence'}</span></HabitatNameplate>}
      </group>;
    })}
  </group>;
}
