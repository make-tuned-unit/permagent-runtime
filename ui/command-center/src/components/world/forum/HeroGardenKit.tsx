import { Suspense, useCallback, useEffect, useMemo, useRef } from 'react';
import { useGLTF } from '@react-three/drei';
import { useFrame } from '@react-three/fiber';
import { CylinderGeometry, Group, InstancedMesh, Mesh, MeshStandardMaterial, Object3D } from 'three';
import { useCommandCenter } from '../../../lib/store';
import { registerForumActorCollisions } from './walkCollision';
import { extendForumLoader } from './forumGltf';
import { AgentStateSources, ROSTER } from '../agents';
import { useAgentRuntimeStates } from '../shared/agentStatus';
import { STATE } from '../shared/palette';
import { getForumMotion } from './ForumInhabitants';
import { HABITAT_DECOR, stationFor } from './habitatLayout';
import { instanceGardenDecor } from './staticGardenInstances';
import { createFoliageLod } from './gardenInstanceLod';
import { GardenAssetBoundary } from './GardenAssetBoundary';
import { worldMark } from './worldMarks';
import { GardenFerns } from './GardenFerns';
import type { GardenDecorPlacement } from './gardenLayout';
import { AgentCompass } from './AgentCompass';
import { createAgentContacts, contactFragment, contactVertex, type AgentContacts } from './agentContacts';
import { createGroundMarker } from './groundMarker';
import { HabitatNameplate } from './HabitatNameplate';
import { beginWorldFrame, endWorld, gaitGeometryFor, isUserBusy, syncAgentState, useHeroAgentController } from './heroAgentController';
import { resetAmbientScheduler } from './agentAmbient';
import { tickWorldSocial } from './worldSocialTick';
import { resetHabitatSocial, scheduleHabitatSocialPreparation, setHabitatSocialActive } from './habitatSocial';
import { latchedWorldRig } from './heroRigInstanced';
import { HeroRigInstanced } from './HeroRigInstancedMount';
import { HERO_KIT_URL, agentKitUrl, applyPoseToPivots, buildHeroRobot, disposeHeroRobot, getWorldAgents, heroProportions, setHeroEyeMaterial, withKitAttempt } from './heroRobot';

// Retain the bounded foreground flower population and all authored foliage.
let flowerCount = 0;
const decorPlacements = HABITAT_DECOR.filter(p => p.asset !== 'flowers' || flowerCount++ % 8 === 0);
const craftedDecor = [
  {asset:'table',file:'table-v1.glb',hash:'16f3b0596e91'},
  {asset:'planter',file:'planter-v2.glb',hash:'2cc1122dfa67'},
  {asset:'instrument',file:'instrument-v1.glb',hash:'987b0b741ce2'},
  {asset:'bench',file:'bench-v1.glb',hash:'e3c6d5eca5c0'},
].map(asset=>({...asset,url:`${import.meta.env.BASE_URL}world/garden-crafted/${asset.file}?v=${asset.hash}`,placements:decorPlacements.filter(p=>p.asset===asset.asset)}));
const fernPlacements=decorPlacements.filter(p=>p.asset==='fern');
const otherPlacements = decorPlacements.filter(p => p.asset!=='fern'&&!craftedDecor.some(asset=>asset.asset===p.asset));
const keepFallback = () => {};

/** Shadow-pass budget (2026-11-30): thin shrub branches sit under their own leaf
 * crown, whose shadow already covers them, yet cost 0.8 M triangles in the 2048 px
 * shadow pass. Tree trunks and all leaf crowns still cast. */
export function decorCastsShadow(asset:string,sourceName:string|undefined){
  if(['flowers','fern','vine'].includes(asset))return false;
  return !(asset==='shrub'&&/woody/i.test(sourceName??''));
}
function GardenDecorInstances({scene,placements}:{scene:Object3D;placements:readonly GardenDecorPlacement[]}) {
  const decor=useMemo(()=>{
    const result=instanceGardenDecor(scene,placements);
    result.group.children.forEach(mesh=>{if(!decorCastsShadow(mesh.userData.asset,mesh.userData.sourceName))mesh.castShadow=false;});
    const lod=createFoliageLod(result.group.children.filter((m):m is InstancedMesh=>m instanceof InstancedMesh));
    return {...result,lod,dispose:()=>{lod.dispose();result.dispose();}};
  },[scene,placements]);
  useEffect(()=>()=>decor.dispose(),[decor]);
  useFrame(({camera})=>decor.lod.update(camera));
  return <primitive object={decor.group} dispose={null}/>;
}
function CraftedGardenAsset({url,placements}:{url:string;placements:readonly GardenDecorPlacement[]}) {
  const {scene}=useGLTF(url,false,false,extendForumLoader);
  return <GardenDecorInstances scene={scene} placements={placements}/>;
}
export function HeroGardenDecor({night=false,onBuilt,attempt=0}:{night?:boolean;onBuilt?:()=>void;attempt?:number}){
  const {scene}=useGLTF(withKitAttempt(HERO_KIT_URL,attempt),false,false,extendForumLoader);
  useEffect(()=>{worldMark('decor');onBuilt?.();},[onBuilt]);
  return <>
    <GardenDecorInstances scene={scene} placements={otherPlacements}/>
    <GardenAssetBoundary onFailure={keepFallback} fallback={<GardenDecorInstances scene={scene} placements={fernPlacements}/>}>
      <GardenFerns placements={fernPlacements} night={night}/>
    </GardenAssetBoundary>
    {craftedDecor.map(asset=>{
      const fallback=<GardenDecorInstances scene={scene} placements={asset.placements}/>;
      return <GardenAssetBoundary key={asset.asset} onFailure={keepFallback} fallback={fallback}>
        <Suspense fallback={fallback}><CraftedGardenAsset url={asset.url} placements={asset.placements}/></Suspense>
      </GardenAssetBoundary>;
    })}
  </>;
}
function HeroRobot({attempt,onBuilt,contacts,id,index,state,live,authError,selected,hovered,name,conversation,following,directing,onSelect,onHover}:{attempt:number;onBuilt:(id:string)=>void;contacts:AgentContacts;id:string;index:number;state:keyof typeof STATE;live:boolean;authError:boolean;selected:boolean;hovered:boolean;name:string;conversation:boolean;following:string|null;directing:string|null;onSelect:(id:string)=>void;onHover:(id:string|null)=>void}){
  const {scene}=useGLTF(agentKitUrl(attempt),false,false,extendForumLoader),root=useRef<Group>(null),station=stationFor(id);
  const compass=useMemo(createGroundMarker,[]);
  const owned=useMemo(()=>buildHeroRobot(scene,id),[scene,id]);
  const gait=useMemo(()=>gaitGeometryFor(id,owned.limbs),[owned,id]);
  const ctl=useHeroAgentController(id,index,{selected,hovered,following:following===id,directing:directing===id,hud:state,live,authError,conversation},gait,ROSTER.length);
  useEffect(()=>{onBuilt(id);},[owned,id,onBuilt]);
  useEffect(()=>()=>disposeHeroRobot(owned),[owned]);
  useEffect(()=>{syncAgentState({id,live,state,busy:isUserBusy(id,{following:following===id,directing:directing===id,conversation}),setEye:(l,s)=>setHeroEyeMaterial(owned,id,l,s)});
  },[owned,state,live,id,conversation,following,directing]);
  useFrame(({clock,camera},dt)=>{
    // Simulation advance, work return, seat, motion layer: one controller shared with the instanced rig. This rig only applies the pose.
    const out=ctl.frame(dt,clock.elapsedTime,camera.position);
    applyPoseToPivots(owned,out);
    const host=root.current;if(host){host.position.set(ctl.host.x,ctl.host.y,ctl.host.z);host.rotation.y=ctl.host.yaw;}
    contacts.align(index, ctl.host.x, ctl.host.y, ctl.host.z, ctl.host.yaw);
    if(selected)compass.align(ctl.host.x,ctl.host.z,ctl.host.yaw);
  });
  const proportions=heroProportions(id);
  return <group ref={root} onClick={e=>{e.stopPropagation();onSelect(id);}} onPointerOver={e=>{e.stopPropagation();onHover(id);}} onPointerOut={()=>onHover(null)}>
    <group scale={proportions as [number,number,number]}><primitive object={owned.object} dispose={null}/></group>
    {selected && <AgentCompass marker={compass} color={station.color} working={live && state === 'working'} />}
    {!conversation&&(selected||hovered)&&<HabitatNameplate position={[0,2.05,0]}><b>{name}</b><span>{live?state:'Ambient presence'}</span></HabitatNameplate>}
  </group>;
}
export function HeroGardenAgents({onSelect,onHover,selected='',hovered='',orchestratorName='Your orchestrator',conversation=false,following=null,directing=null,socialActive=true,onBuilt,attempt=0}:{onSelect:(id:string)=>void;onHover:(id:string|null)=>void;selected?:string;hovered?:string|null;orchestratorName?:string;conversation?:boolean;following?:string|null;directing?:string|null;socialActive?:boolean;onBuilt?:()=>void;attempt?:number}){
  const states=useAgentRuntimeStates(),authError=useCommandCenter(s=>s.daemonAuthError);
  const contacts = useMemo(() => createAgentContacts(ROSTER.length), []);
  useEffect(() => () => contacts.geometry.dispose(), [contacts]);
  const bodies=useMemo(()=>{const geometry=new CylinderGeometry(.33,.33,1.85,16),material=new MeshStandardMaterial();return {geometry,material,meshes:ROSTER.map(a=>{const body=new Mesh(geometry,material);body.name=`${a.id} moving body`;return body;})};},[]);
  useEffect(()=>{
    resetHabitatSocial();
    // Route proving for ambient strolls costs 0.4-1.6 s of main thread in the
    // native WebView. Run it in background slices: synchronously here it landed
    // right after World mounted and blocked the first click out (r34 exit stall).
    scheduleHabitatSocialPreparation();
    const release=registerForumActorCollisions(bodies.meshes);
    return()=>{release();endWorld();resetHabitatSocial();resetAmbientScheduler();bodies.geometry.dispose();bodies.material.dispose();};
  },[bodies]);
  // The frame loop stops while the World is off screen, so a frame can never report it: tell the planner directly.
  useEffect(()=>{setHabitatSocialActive(socialActive);},[socialActive]);
  // One group scheduler tick before per-agent locomotion (priority -2 < robot frames).
  useFrame(({camera},dt)=>{
    const liveWorking=new Set<string>();
    for(const state of states){if(!authError&&state.source==='daemon'&&state.hudState==='working')liveWorking.add(state.id);}
    const voice=useCommandCenter.getState().voiceEngine;
    beginWorldFrame();
    tickWorldSocial({dt,active:socialActive,conversation,liveWorking,following,directing,camera,voiceBusy:!!voice&&['recording','processing','playing'].includes(voice.state)});
  },-2);
  useFrame(()=>{bodies.meshes.forEach((body,i)=>{const pose=getForumMotion(ROSTER[i].id);if(pose){body.position.set(pose.x,pose.y+.925,pose.z);body.updateMatrixWorld(true);}});},-1);

  // Agents count as built once every robot has its body; the instanced rig (v3 only) builds its own.
  const builtIds=useRef(new Set<string>());
  const robotBuilt=useCallback((id:string)=>{builtIds.current.add(id);if(builtIds.current.size>=ROSTER.length){worldMark('agents');onBuilt?.();}},[onBuilt]);
  const instancedRig=!(getWorldAgents()==='v4')&&latchedWorldRig()==='instanced';
  useEffect(()=>{if(instancedRig){worldMark('agents');onBuilt?.();}},[instancedRig,onBuilt]);
  if(getWorldAgents()==='v4' && latchedWorldRig()==='instanced'){
    if(!(window as Window & { __worldAgentsV4RigWarned?: boolean }).__worldAgentsV4RigWarned){
      (window as Window & { __worldAgentsV4RigWarned?: boolean }).__worldAgentsV4RigWarned=true;
      console.info('worldRig=instanced ignored while worldAgents=v4; using pivot rig');
    }
  } else if(latchedWorldRig()==='instanced') return <HeroRigInstanced states={states} authError={!!authError} selected={selected} hovered={hovered} orchestratorName={orchestratorName} conversation={conversation} following={following} directing={directing} onSelect={onSelect} onHover={onHover}/>;
  return <group><AgentStateSources/>
    <mesh name="Garden foot contact" geometry={contacts.geometry} raycast={() => {}} frustumCulled={false} renderOrder={-1}>
      <shaderMaterial vertexShader={contactVertex} fragmentShader={contactFragment} transparent depthWrite={false}/>
    </mesh>
    {ROSTER.map((a,i)=>{const state=states.find(s=>s.id===a.id);return <HeroRobot attempt={attempt} onBuilt={robotBuilt} contacts={contacts} key={a.id} id={a.id} index={i} conversation={conversation} following={following} directing={directing} name={a.isHenry?orchestratorName:a.name} selected={selected===a.id} hovered={hovered===a.id} state={state?.hudState??'idle'} live={!authError&&state?.source==='daemon'} authError={!!authError} onSelect={onSelect} onHover={onHover}/>;})}</group>;
}
export const getHeroPosition=getForumMotion;
