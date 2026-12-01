import { Suspense, useEffect, useMemo, useRef } from 'react';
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
import { HABITAT_DECOR, ORCHESTRATOR_TABLE_SEAT, stationFor } from './habitatLayout';
import { instanceGardenDecor } from './staticGardenInstances';
import { createFoliageLod } from './gardenInstanceLod';
import { GardenAssetBoundary } from './GardenAssetBoundary';
import { GardenFerns } from './GardenFerns';
import type { GardenDecorPlacement } from './gardenLayout';
import { HabitatNameplate } from './HabitatNameplate';
import { getReduceMotion } from '../../../styles/tokens';
import { workReturnDue } from './workReturnGate';
import { useAgentMotion } from './useAgentMotion';
import { resetAmbientScheduler } from './agentAmbient';
import { advanceHabitatAgent, canHabitatWorkReturn, commandHabitatAgent, getHabitatTravel, initializeHabitatAgent, setHabitatHeadingTarget, setHabitatReducedMotion } from './habitatMotion';
import { gaitFor, measureGaitGeometry, wrapAngle } from './agentStride';
import { LOCOMOTION } from './agentMotionTokens';
import { tickWorldSocial } from './worldSocialTick';
import { resetHabitatSocial, scheduleHabitatSocialPreparation, setHabitatSocialActive } from './habitatSocial';
import { latchedWorldRig } from './heroRigInstanced';
import { HeroRigInstanced } from './HeroRigInstancedMount';
import { applyPoseToPivots, buildHeroRobot, disposeHeroRobot, HERO_KIT_URL, heroProportions, setHeroEyeMaterial } from './heroRobot';

// Retain the bounded foreground flower population and all authored foliage.
let flowerCount = 0;
const decorPlacements = HABITAT_DECOR.filter(p => p.asset !== 'flowers' || flowerCount++ % 8 === 0);
const craftedDecor = [
  {asset:'table',file:'table-v1.glb',hash:'7b1136d250a1'},
  {asset:'planter',file:'planter-v2.glb',hash:'b7f512af50ce'},
  {asset:'instrument',file:'instrument-v1.glb',hash:'db902c9726a8'},
  {asset:'bench',file:'bench-v1.glb',hash:'9fc2dbcc56f5'},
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
export function HeroGardenDecor(){
  const {scene}=useGLTF(HERO_KIT_URL,false,false,extendForumLoader);
  return <>
    <GardenDecorInstances scene={scene} placements={otherPlacements}/>
    <GardenAssetBoundary onFailure={keepFallback} fallback={<GardenDecorInstances scene={scene} placements={fernPlacements}/>}>
      <Suspense fallback={<GardenDecorInstances scene={scene} placements={fernPlacements}/>}><GardenFerns placements={fernPlacements}/></Suspense>
    </GardenAssetBoundary>
    {craftedDecor.map(asset=>{
      const fallback=<GardenDecorInstances scene={scene} placements={asset.placements}/>;
      return <GardenAssetBoundary key={asset.asset} onFailure={keepFallback} fallback={fallback}>
        <Suspense fallback={fallback}><CraftedGardenAsset url={asset.url} placements={asset.placements}/></Suspense>
      </GardenAssetBoundary>;
    })}
  </>;
}
function HeroRobot({id,index,state,live,authError,selected,hovered,name,conversation,following,directing,onSelect,onHover}:{id:string;index:number;state:keyof typeof STATE;live:boolean;authError:boolean;selected:boolean;hovered:boolean;name:string;conversation:boolean;following:string|null;directing:string|null;onSelect:(id:string)=>void;onHover:(id:string|null)=>void}){
  const {scene}=useGLTF(HERO_KIT_URL,false,false,extendForumLoader),root=useRef<Group>(null),station=stationFor(id);
  const owned=useMemo(()=>buildHeroRobot(scene,id),[scene,id]);
  const pose=useMemo(()=>initializeHabitatAgent(id),[id]);
  const motion=useAgentMotion(id,index,{selected,hovered,following:following===id,hud:state,live,authError,conversation},ROSTER.length);
  const gait=useMemo(()=>measureGaitGeometry(owned.limbs,heroProportions(id),gaitFor(id)),[owned,id]);
  const workReturnAt=useRef(0);
  useEffect(()=>()=>disposeHeroRobot(owned),[owned]);
  useEffect(()=>{setHeroEyeMaterial(owned,id,live,state);
    const userBusy=following===id||directing===id||(conversation&&id==='henry');
    if(!userBusy&&state==='working'&&live&&canHabitatWorkReturn(id))commandHabitatAgent(id,[...station.position],'Returning to workstation',true,'work');
  },[owned,state,live,id,station,conversation,following,directing]);
  useFrame(({clock,camera},dt)=>{
    advanceHabitatAgent(id,dt);const host=root.current;if(!host)return;host.position.set(pose.x,pose.y,pose.z);host.rotation.y=pose.heading;
    // After user travel/Stop clears, retry live work return at most ~1 Hz (not every failed frame).
    const userBusy=following===id||directing===id||(conversation&&id==='henry');
    const travel=getHabitatTravel(id);
    const atDesk=Math.hypot(pose.x-station.position[0],pose.z-station.position[2])<.8;
    if(live&&state==='working'&&!userBusy&&!atDesk&&canHabitatWorkReturn(id)&&travel?.source!=='work'){
      if(workReturnDue(workReturnAt,clock.elapsedTime)){
        commandHabitatAgent(id,[...station.position],'Returning to workstation',true,'work');
      }
    }
    const atSeat=conversation&&id==='henry'&&!travel?.moving&&Math.hypot(pose.x-ORCHESTRATOR_TABLE_SEAT[0],pose.z-ORCHESTRATOR_TABLE_SEAT[2])<.25;
    // At the seat the agent turns to face the table (a heading target, never a snap); it sits once it faces it.
    if(atSeat)setHabitatHeadingTarget(id,0);
    const seated=atSeat&&Math.abs(wrapAngle(pose.heading))<LOCOMOTION.turnEps;
    // Presentation only from here: signals -> state machine -> springs -> pose -> pivots.
    const out=motion.step({dt,t:clock.elapsedTime,camera:camera.position,sim:pose,travelMoving:!!travel?.moving,atDesk,seated,gesture:station.gesture,gait,loco:travel?.loco});
    applyPoseToPivots(owned,out);
    // The presented root (stepped yaw, pivot offset); the simulation root above stays with the camera and collision.
    host.position.set(out.root.x,pose.y,out.root.z);host.rotation.y=out.root.yaw;
  });
  const proportions=heroProportions(id);
  return <group ref={root} onClick={e=>{e.stopPropagation();onSelect(id);}} onPointerOver={e=>{e.stopPropagation();onHover(id);}} onPointerOut={()=>onHover(null)}>
    <group scale={proportions as [number,number,number]}><primitive object={owned.object} dispose={null}/></group>
    {selected&&<mesh rotation-x={-Math.PI/2} position={[0,.028,0]}><ringGeometry args={[.46,.49,48]}/><meshBasicMaterial color={station.color} transparent opacity={.7} depthWrite={false}/></mesh>}
    {!conversation&&(selected||hovered)&&<HabitatNameplate position={[0,2.05,0]}><b>{name}</b><span>{live?state:'Ambient presence'}</span></HabitatNameplate>}
  </group>;
}
export function HeroGardenAgents({onSelect,onHover,selected='',hovered='',orchestratorName='Your orchestrator',conversation=false,following=null,directing=null,socialActive=true}:{onSelect:(id:string)=>void;onHover:(id:string|null)=>void;selected?:string;hovered?:string|null;orchestratorName?:string;conversation?:boolean;following?:string|null;directing?:string|null;socialActive?:boolean}){
  const states=useAgentRuntimeStates(),authError=useCommandCenter(s=>s.daemonAuthError);
  const bodies=useMemo(()=>{const geometry=new CylinderGeometry(.33,.33,1.85,16),material=new MeshStandardMaterial();return {geometry,material,meshes:ROSTER.map(a=>{const body=new Mesh(geometry,material);body.name=`${a.id} moving body`;return body;})};},[]);
  useEffect(()=>{
    resetHabitatSocial();
    // Route proving for ambient strolls costs 0.4-1.6 s of main thread in the
    // native WebView. Run it in background slices: synchronously here it landed
    // right after World mounted and blocked the first click out (r34 exit stall).
    scheduleHabitatSocialPreparation();
    const release=registerForumActorCollisions(bodies.meshes);
    return()=>{release();setHabitatReducedMotion(null);resetHabitatSocial();resetAmbientScheduler();bodies.geometry.dispose();bodies.material.dispose();};
  },[bodies]);
  // The frame loop stops while the World is off screen, so a frame can never report it: tell the planner directly.
  useEffect(()=>{setHabitatSocialActive(socialActive);},[socialActive]);
  // One group scheduler tick before per-agent locomotion (priority -2 < robot frames).
  useFrame(({camera},dt)=>{
    const liveWorking=new Set<string>();
    for(const state of states){if(!authError&&state.source==='daemon'&&state.hudState==='working')liveWorking.add(state.id);}
    const voice=useCommandCenter.getState().voiceEngine;
    setHabitatReducedMotion(getReduceMotion());
    tickWorldSocial({dt,active:socialActive,conversation,liveWorking,following,directing,camera,voiceBusy:!!voice&&['recording','processing','playing'].includes(voice.state)});
  },-2);
  useFrame(()=>{bodies.meshes.forEach((body,i)=>{const pose=getForumMotion(ROSTER[i].id);if(pose){body.position.set(pose.x,pose.y+.925,pose.z);body.updateMatrixWorld(true);}});},-1);

  if(latchedWorldRig()==='instanced')return <HeroRigInstanced states={states} authError={!!authError} selected={selected} hovered={hovered} orchestratorName={orchestratorName} conversation={conversation} following={following} directing={directing} onSelect={onSelect} onHover={onHover}/>;
  return <group><AgentStateSources/>{ROSTER.map((a,i)=>{const state=states.find(s=>s.id===a.id);return <HeroRobot key={a.id} id={a.id} index={i} conversation={conversation} following={following} directing={directing} name={a.isHenry?orchestratorName:a.name} selected={selected===a.id} hovered={hovered===a.id} state={state?.hudState??'idle'} live={!authError&&state?.source==='daemon'} authError={!!authError} onSelect={onSelect} onHover={onHover}/>;})}</group>;
}
export const getHeroPosition=getForumMotion;
