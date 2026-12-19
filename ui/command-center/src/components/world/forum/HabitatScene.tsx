import { useForumBuild } from './useForumBuild';
import { Suspense, lazy, useEffect, useMemo, useRef } from 'react';
import { OrbitControls } from '@react-three/drei';
import { useFrame, useThree, type ThreeEvent } from '@react-three/fiber';
import { FogExp2, Mesh, MeshStandardMaterial, Object3D, PerspectiveCamera, Vector3 } from 'three';
import { loadForumModule, measureForumStartup } from './forumStartup';
const HabitatArchitecture=lazy(()=>loadForumModule('architecture module',async()=>({default:(await import('./HabitatArchitecture')).HabitatArchitecture})));
const HabitatPlanting=lazy(()=>loadForumModule('planting module',async()=>({default:(await import('./HabitatPlanting')).HabitatPlanting})));
import { habitatArrivalCamera, WATER_GARDEN_CAMERA, HABITAT_STATIONS, habitatOverviewCamera, TABLE_CONVERSATION_CAMERA, habitatCollisionSource, habitatElevation, terrainGeometry, type Point3 } from './habitatLayout';
import { prepareForumCollision } from './walkCollision';
import { getForumMotion } from './ForumInhabitants';
import { commandHabitatAgent } from './habitatMotion';
import { SkyIslands } from './SkyIslands';
import { MarineWeather } from './MarineWeather';
import { HabitatSky } from './HabitatSky';
import { ShadowGovernor } from './ShadowGovernorEffect';
import { GardenLights } from './GardenLight';
import { HabitatWater } from './HabitatWater';
import type { ForumDistrict } from './districts';
import { useForumReducedMotion } from './useForumReducedMotion';
import { useForumActivity } from './ForumActivity';
import { HABITAT_SUN_DIR } from './habitatVista';
import { habitatAgentCamera } from './habitatAgentCamera';

function* prepareHabitat(){
  const ground=measureForumStartup('terrain',terrainGeometry);let cleanup:(()=>void)|undefined,completed=false;
  try {
    yield;
    const source=measureForumStartup('collision source',habitatCollisionSource);
    try {yield;cleanup=yield* prepareForumCollision(source);}
    finally {const materials=new Set<MeshStandardMaterial>();source.traverse(o=>{if(o instanceof Mesh){o.geometry.dispose();for(const m of Array.isArray(o.material)?o.material:[o.material])materials.add(m as MeshStandardMaterial);}});materials.forEach(m=>m.dispose());}
    completed=true;return{ground,dispose(){ground.dispose();cleanup?.();}};
  }finally{if(!completed){ground.dispose();cleanup?.();}}
}
export function HabitatScene({directing,onDirected,onReady,onArchitecture,onPlanting,night=false}:{night?:boolean;directing:string|null;onDirected:(point:Point3,ok:boolean)=>void;onReady?:()=>void;onArchitecture?:()=>void;onPlanting?:()=>void}){
  const built=useForumBuild('HabitatScene terrain / collision',prepareHabitat,[],value=>value.dispose());
  // Stage readiness means the walkable ground and its collision data exist.
  // Architecture and planting are progressive details and report their own
  // asset health; waiting for both here kept the full-screen startup overlay
  // over a usable scene while those optional builders continued.
  useEffect(()=>{if(built)onReady?.();},[built,onReady]);
  const direct=(e:ThreeEvent<MouseEvent>)=>{if(!directing)return;e.stopPropagation();const p:Point3=[e.point.x,habitatElevation(e.point.x,e.point.z),e.point.z];onDirected(p,commandHabitatAgent(directing,p));};
  return <group onClick={direct}>
    {built&&<mesh geometry={built.ground} position={[0,-.06,0]} receiveShadow><meshStandardMaterial color="#ac9f87" roughness={1}/></mesh>}
    <Suspense fallback={null}><HabitatArchitecture night={night} onReady={onArchitecture}/></Suspense><Suspense fallback={null}><HabitatPlanting night={night} onReady={onPlanting}/></Suspense><HabitatWater night={night}/>
    <GardenLights night={night}/>
  </group>;
}
// A portrait overview travels several hundred metres back. Keep the same
// optical depth at the garden centre instead of fogging out the whole island.
export function gardenFogDensity(day: boolean, distance: number) {
  return (day ? .009 : .015) * Math.min(1, 24 / Math.max(1, distance));
}

function GardenHaze({ day }: { day: boolean }) {
  const fog = useRef<FogExp2>(null);
  useFrame(({ camera }) => {
    const p = camera.position;
    if (fog.current) fog.current.density = gardenFogDensity(day, Math.hypot(p.x, p.y, p.z + 12));
  });
  return <fogExp2 ref={fog} attach="fog" args={[day ? '#f1d3b1' : '#223c62', 0]} />;
}

export function HabitatLighting({appearance,skyAttempt=0}:{appearance:'day'|'night';skyAttempt?:number}){
  const day=appearance==='day';
  const sunTarget=useMemo(()=>{const target=new Object3D();target.position.set(1,0,-20);return target;},[]);
  const sunPosition=useMemo(()=>HABITAT_SUN_DIR.clone().multiplyScalar(52).add(sunTarget.position),[]);
  return <>
  <HabitatSky key={skyAttempt} appearance={appearance}/>
  <MarineWeather day={day}/>
  <SkyIslands appearance={appearance}/>
  <ShadowGovernor/>
  <color attach="background" args={[day?'#2A1E14':'#010208']}/>
  <GardenHaze day={day} />
  <hemisphereLight args={[day?'#deeeff':'#9ebaff', day?'#9d8070':'#383569', day?1.17:.84]}/>
  <primitive object={sunTarget}/>
  <directionalLight target={sunTarget} position={day?sunPosition.toArray():[-20,32,-10]} color={day?'#ffce94':'#90bcff'} intensity={day?4.15:1.53}
    castShadow shadow-mapSize={[2048,2048]} shadow-camera-left={-38} shadow-camera-right={38} shadow-camera-top={42} shadow-camera-bottom={-42} shadow-normalBias={day?.028:.025}/>
  <directionalLight position={[8,10,18]} color={day?'#addaf7':'#b3cdff'} intensity={day?.72:.46}/>
  <pointLight position={[4,7,-43]} color={day?'#A8C8D8':'#c3dce9'} intensity={day?5:11} distance={21} decay={2}/>
  <pointLight position={[-3,2.7,3]} color="#ffb35c" intensity={day?7:24} distance={10} decay={2}/>
  <pointLight position={[-.9,1.55,-5.15]} color="#51efe8" intensity={day?5:13} distance={5} decay={2}/>
  <pointLight position={[-10,5.6,-19]} color="#ffcf97" intensity={day?4.5:20} distance={11} decay={2}/>
  <pointLight position={[10,5.7,-19]} color="#ffd4a1" intensity={day?2.8:20} distance={10} decay={2}/>
</>;}
export function HabitatNavigation({district,focusAgent,overview,waterGarden=false,overviewRevision=0,follow,conversation=false}:{district:ForumDistrict;focusAgent:{id:string;revision:number}|null;overview:boolean;waterGarden?:boolean;overviewRevision?:number;follow:string|null;conversation?:boolean}){
  const camera=useThree(s=>s.camera),controls=useRef<React.ComponentRef<typeof OrbitControls>>(null);
  const portrait=useRef<ReturnType<typeof habitatAgentCamera>|null>(null);
  const size=useThree(s=>s.size),reducedMotion=useForumReducedMotion();
  const active=useForumActivity();
  const keyboardInput=useRef(false);
  useEffect(()=>{
    if(!active)return;
    const key=()=>{keyboardInput.current=true;},pointer=()=>{keyboardInput.current=false;};
    document.addEventListener('keydown',key,true);document.addEventListener('pointerdown',pointer,true);
    return()=>{document.removeEventListener('keydown',key,true);document.removeEventListener('pointerdown',pointer,true);};
  },[active]);
  const initialized=useRef(false);
  const previousView=useRef<{district:ForumDistrict;focusAgent:typeof focusAgent;overview:boolean;waterGarden:boolean;overviewRevision:number;conversation:boolean;aspect:number}|null>(null);
  const manuallyFramed=useRef(false);
  const transition=useRef<{elapsed:number;retargetedAt:number;from:Vector3;to:Vector3;lookFrom:Vector3;lookTo:Vector3;fovFrom:number;fovTo:number}|null>(null);
  useEffect(()=>{
    // Hidden canvases can report 0x0 on workspace leave. Neither that resize nor
    // returning to the workspace is a new camera command. Keep manual framing;
    // only the automatic Overview fit responds to a real aspect change.
    if(!active||size.width<=1||size.height<=1)return;
    const aspect=size.width/size.height,previous=previousView.current;
    const changed=!previous||previous.district!==district||previous.focusAgent!==focusAgent||previous.overview!==overview||previous.waterGarden!==waterGarden||previous.overviewRevision!==overviewRevision||previous.conversation!==conversation;
    const finishTravel=reducedMotion&&transition.current!==null;
    if(!changed&&!finishTravel&&(!overview||manuallyFramed.current||previous.aspect===aspect))return;
    previousView.current={district,focusAgent,overview,waterGarden,overviewRevision,conversation,aspect};
    if(changed)manuallyFramed.current=false;
    const id=!conversation&&!overview&&!waterGarden?focusAgent?.id:null;
    // An explicit selection can beat the progressively loaded agent rig.
    const motion=id?getForumMotion(id):undefined;
    const home=id&&!motion?HABITAT_STATIONS.find(s=>s.id===id):undefined;
    const p=motion??(home&&{x:home.position[0],y:home.position[1],z:home.position[2],heading:home.heading});
    const at=district.position,arrival=district.id==='commons'&&!p;
    // Approach the archive through its central bay. The generic side view puts
    // its near column directly between the camera and the furnished room.
    const archive=district.id==='gallery'&&!p;
    const framing = conversation ? TABLE_CONVERSATION_CAMERA
      : overview ? habitatOverviewCamera(aspect)
      : waterGarden ? WATER_GARDEN_CAMERA
      : arrival ? habitatArrivalCamera(aspect) : null;
    const genericPosition:Point3=[at[0]+2.9,at[1]+2.05,at[2]+4.1];
    const genericTarget:Point3=[at[0],at[1]+1.0,at[2]];
    const to=new Vector3(...(framing?.position ?? (archive ? [-10,5.7,-12.5] : genericPosition)) as Point3);
    const lookTo=new Vector3(...(framing?.target ?? (archive ? [-10,4.65,-20.7] : genericTarget)) as Point3);
    portrait.current=id&&p?habitatAgentCamera(id,p):null;
    if(p)portrait.current?.place(p,to,lookTo);
    const fovTo=framing?.fov ?? 58;
    if(initialized.current&&!reducedMotion&&!keyboardInput.current){
      // A ResizeObserver update refits the destination of the same command.
      // Start its remaining segment at the current pose, but keep the original
      // deadline: repeated narrow-shell measurements must not restart travel.
      const elapsed=changed?0:transition.current?.elapsed??0;
      transition.current={elapsed,retargetedAt:elapsed,from:camera.position.clone(),to,lookFrom:controls.current?.target.clone()??lookTo.clone(),lookTo,fovFrom:camera instanceof PerspectiveCamera?camera.fov:fovTo,fovTo};
    }else{
      transition.current=null;
      camera.position.copy(to);controls.current?.target.copy(lookTo);
      if(camera instanceof PerspectiveCamera){camera.fov=fovTo;camera.updateProjectionMatrix();}controls.current?.update();
    }
    initialized.current=true;
  },[camera,district,focusAgent,overview,waterGarden,overviewRevision,conversation,size.width,size.height,reducedMotion,active]);
  useFrame((_,dt)=>{
    if(!active)return;
    const travel=transition.current,subject=portrait.current;
    // Track a moving endpoint throughout the approach, including the last
    // frame. Only an explicit Follow continues to track after arrival.
    const p=subject&&(travel||follow===subject.id)?getForumMotion(subject.id):undefined;
    if(travel){
      if(subject&&p)subject.place(p,travel.to,travel.lookTo,reducedMotion?Infinity:dt);
      // This is a timed camera command, not a physics integrator. Capping dt
      // stretched the 0.85 s action over many seconds on slow native frames.
      travel.elapsed+=dt;const t=Math.min(1,(travel.elapsed-travel.retargetedAt)/(.85-travel.retargetedAt)),ease=t*t*(3-2*t);
      camera.position.lerpVectors(travel.from,travel.to,ease);controls.current?.target.lerpVectors(travel.lookFrom,travel.lookTo,ease);
      if(camera instanceof PerspectiveCamera){camera.fov=travel.fovFrom+(travel.fovTo-travel.fovFrom)*ease;camera.updateProjectionMatrix();}
      controls.current?.update();if(t===1)transition.current=null;return;
    }
    if(!subject||!p||!controls.current)return;
    if(manuallyFramed.current)subject.translate(p,camera.position,controls.current.target);
    else subject.place(p,camera.position,controls.current.target,reducedMotion?Infinity:dt);
    controls.current.update();
  });
  // ForumCanvasActivity owns hidden-control suspension and restores the prior
  // enabled value. Keep conversation ownership separate from that lifecycle.
  return <OrbitControls ref={controls} makeDefault enabled={!conversation} onStart={()=>{transition.current=null;manuallyFramed.current=true;}} minDistance={1} maxDistance={Math.max(110,110*1.6/Math.max(.25,size.width/Math.max(1,size.height)))} maxPolarAngle={Math.PI*.51}/>;
}
