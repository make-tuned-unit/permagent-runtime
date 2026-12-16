import { Suspense, useEffect, useMemo, useRef } from 'react';
import { useFrame } from '@react-three/fiber';
import { Html, useGLTF } from '@react-three/drei';
import { Group, InstancedMesh, Mesh, Object3D, MathUtils, PointLight, Vector3 } from 'three';
import { getReduceMotion } from '../../../styles/tokens';
import { createAgentPose } from './agentPose';
import { targetAgentGaze } from './agentGaze';
import { extendForumLoader } from './forumGltf';
import { agentKitUrl, applyPoseToPivots, buildHeroRobot, disposeHeroRobot, heroProportions } from './heroRobot';
import { GardenAssetBoundary } from './GardenAssetBoundary';
import { buildAgoraTable, lamp, notePosition, seat, tableZ, water } from './agoraTableModel';
import { createAgoraLetter, placeAgoraLetter } from './agoraLetter';
import type { AgoraMeeting, TableCue } from './agoraMeeting';
import { baseStep, createGaitSample, gaitFor, measureGaitGeometry } from './agentStride';
import {
  advanceTableMotion, animateDelegate, createTableMotion, illuminateTable, placeDelegate, type TableMotion,
} from './agoraMotion';

function Delegate({ id, side, together, cue, turn }: { id: string; side: number; together: boolean; cue: TableCue | null; turn: TableMotion }) {
  const { scene } = useGLTF(agentKitUrl(), false, false, extendForumLoader);
  const robot = useMemo(() => buildHeroRobot(scene, id), [scene,id]);
  const pose = useMemo(createAgentPose, []);
  const body = useRef<Group>(null);
  const proportions = useMemo(() => heroProportions(id), [id]);
  const geometry = useMemo(() => measureGaitGeometry(robot.limbs, proportions, gaitFor(id)), [id,robot,proportions]);
  const gait = useMemo(createGaitSample, []);
  const gaze = useMemo(() => ({ eye: new Vector3(), lookYaw: 0, lookPitch: 0, yaw: 0, pitch: 0, shift: 0 }), []);
  useEffect(() => () => disposeHeroRobot(robot), [robot]);
  useFrame(({ camera }, delta) => {
    const dt = Math.min(delta,.05), reduced = turn.reduced;
    const sending = cue?.direction === (side > 0 ? 'sent' : 'received');
    animateDelegate(pose,id,side,turn,geometry,gait);
    if (body.current) {
      body.current.rotation.y = pose.root.yaw;
      // At a private table the host meets the viewer's gaze during an orbit.
      // Once another person joins, attention passes to them and the note.
      if (side > 0 && !reduced && turn.attention < .999) {
        const eye = body.current.worldToLocal(camera.getWorldPosition(gaze.eye));
        targetAgentGaze(gaze, eye.x, eye.y - 1.55, eye.z, 0);
        const weight = 1 - turn.attention;
        gaze.yaw = MathUtils.damp(gaze.yaw, gaze.lookYaw, 9, dt);
        gaze.pitch = MathUtils.damp(gaze.pitch, gaze.lookPitch, 9, dt);
        gaze.shift = MathUtils.damp(gaze.shift, gaze.lookYaw * .016, 25, dt);
        pose.head.yaw += weight * gaze.yaw;
        pose.head.pitch += weight * gaze.pitch;
        pose.eyesX += weight * gaze.shift;
      } else {
        gaze.shift = gaze.yaw = gaze.pitch = 0;
      }
    }
    robot.opticBinding?.greet?.(together && (reduced || !cue || turn.elapsed > (sending ? .25 : 1.35)),dt,reduced);
    applyPoseToPivots(robot,pose);
  });
  return <group ref={body} scale={proportions}>
    <primitive object={robot.object} dispose={null}/>
  </group>;
}

function Seat({ meeting, local, turn }: { meeting: AgoraMeeting; local: boolean; turn: TableMotion }) {
  const person = local ? meeting.host : meeting.visitor;
  const side = local ? 1 : -1;
  const station = useRef<Group>(null);
  const step = person ? baseStep(gaitFor(person.avatar)) : 0;
  useFrame(() => {
    if (station.current) placeDelegate(station.current.position, side, turn, step);
  }, -1);
  if (!person) return null;
  const guest = !local && meeting.visitor?.type === 'guest';
  const sending = meeting.cue?.direction === (local ? 'sent' : 'received');
  const fallback = <group position-y={1.05}>
    <mesh><octahedronGeometry args={[.28]}/><meshStandardMaterial color="#83b7d0" metalness={.36} roughness={.29}/></mesh>
    <mesh rotation={[.72,.24,.2]}><torusGeometry args={[.41,.016,6,48]}/><meshBasicMaterial color={lamp}/></mesh>
  </group>;
  return <group ref={station} position={[side*seat,.06,.08]}>
    {guest ? fallback : <GardenAssetBoundary key={person.avatar} onFailure={() => {}} fallback={fallback}>
      <Suspense fallback={fallback}><Delegate id={person.avatar} side={side} together={!!meeting.visitor} cue={meeting.cue} turn={turn}/></Suspense>
    </GardenAssetBoundary>}
    <Html position={[0,guest ? 1.72 : 2.33,0]} center zIndexRange={[6,1]} style={{pointerEvents:'none'}}>
      <span className="agora-seat" data-turn={sending} data-side={local ? 'local' : 'remote'}>
        <small>{local ? 'You' : guest ? 'Guest' : meeting.visitor?.type === 'preview' ? 'Preview' : 'Group peer'}</small>
        <bdi>{person.name}</bdi>
      </span>
    </Html>
  </group>;
}

function Passage({ cue, turn }: { cue: TableCue; turn: TableMotion }) {
  const body = useRef<InstancedMesh>(null);
  const node = useMemo(() => new Object3D(), []);
  const direction = cue.direction === 'sent' ? 1 : -1;
  const letter = useMemo(() => createAgoraLetter(direction), [direction]);
  useEffect(() => () => { letter.geometry.dispose(); letter.material.dispose(); }, [letter]);
  useFrame(() => {
    const mesh = body.current;
    if (!mesh) return;
    const reduced = getReduceMotion();
    placeAgoraLetter(letter,direction,reduced ? 1.8 : turn.elapsed);
    mesh.visible = !reduced && turn.elapsed < 2.46;
    if (!mesh.visible) return;
    for (let index = 0; index < mesh.count; index++) {
      const t = turn.elapsed - (index+1)*.026;
      notePosition(node.position,direction,t);
      node.rotation.set(t*1.4,t*2.3,t*.4);
      node.scale.setScalar(.034*(1-(index+1)/14) *
        MathUtils.smoothstep(t,.16,.34)*(1-MathUtils.smoothstep(t,1.84,2.17)));
      node.updateMatrix();
      mesh.setMatrixAt(index,node.matrix);
    }
    mesh.instanceMatrix.needsUpdate = true;
  });
  return <>
    <primitive object={letter} dispose={null}/>
    <instancedMesh ref={body} args={[undefined,undefined,11]} frustumCulled={false}>
      <octahedronGeometry args={[1]}/>
      <meshBasicMaterial color={direction > 0 ? lamp : water} toneMapped={false}/>
    </instancedMesh>
  </>;
}

function Dial({ working }: { working: boolean }) {
  const pivot = useRef<Mesh>(null);
  useFrame((_,dt) => {
    if (pivot.current && working && !getReduceMotion()) pivot.current.rotation.z += Math.min(dt,.05)*1.6;
  });
  return <mesh ref={pivot} position-y={1.17}>
    <icosahedronGeometry args={[.13]}/><meshBasicMaterial color={working ? water : lamp} toneMapped={false}/>
    {working && [-1,1].map(sign => <mesh key={sign} rotation={[.95,sign*.82,0]}>
      <torusGeometry args={[.28,.014,6,36]}/><meshBasicMaterial color={sign > 0 ? lamp : water}/>
    </mesh>)}
  </mesh>;
}

export function AgoraTable({ meeting, walking }: { meeting: AgoraMeeting; walking: boolean }) {
  const table = useMemo(buildAgoraTable, []);
  const turn = useMemo(createTableMotion, []);
  const light = useRef<PointLight>(null);
  useFrame((_,dt) => {
    advanceTableMotion(turn,meeting,dt,getReduceMotion());
    if (light.current) illuminateTable(light.current,turn);
  },-2);
  useEffect(() => () => table.dispose(),[table]);
  return <group position={[0,0,walking ? 8 : tableZ]}>
    <primitive object={table.group} dispose={null}/>
    <primitive object={table.grounding} dispose={null}/>
    <Seat meeting={meeting} local turn={turn}/>
    <Seat meeting={meeting} local={false} turn={turn}/>
    <Dial working={meeting.working}/>
    {meeting.cue && <Passage cue={meeting.cue} turn={turn}/>}
    <pointLight ref={light} position={[0,1.43,-.75]} color={lamp} intensity={2.7} distance={4} decay={2}/>
  </group>;
}
