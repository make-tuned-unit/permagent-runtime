import { useEffect, useLayoutEffect, useMemo } from 'react';
import { type ThreeEvent } from '@react-three/fiber';
import {
  BufferGeometry, CanvasTexture, DoubleSide, Float32BufferAttribute,
  LinearFilter, MeshStandardMaterial, SRGBColorSpace, TorusGeometry,
} from 'three';
import { AuroraGate } from './GardenLight';
import { DetailBuilder, finishDetails } from './habitatGeometry';
import { GARDEN_GATE, MESH_GATE, gateYaw } from './meshPortal';

const SPRING = 2.45;
const RADIUS = GARDEN_GATE.postX;

function archStone(start: number, end: number, inner: number, outer: number, depth: number) {
  const positions:number[]=[],indices:number[]=[],uv:number[]=[];
  const point = (radius:number, angle:number, z:number) => [radius*Math.cos(angle),radius*Math.sin(angle),z];
  function face(a:number[],b:number[],c:number[],d:number[]) {
    const i=positions.length/3;
    positions.push(...a,...b,...c,...d);indices.push(i,i+1,i+2,i,i+2,i+3);uv.push(0,0,1,0,1,1,0,1);
  }
  const front=depth/2,back=-front;
  for(let i=0;i<3;i++){
    const a=start+(end-start)*i/3,b=start+(end-start)*(i+1)/3;
    face(point(inner,a,front),point(outer,a,front),point(outer,b,front),point(inner,b,front));
    face(point(inner,b,back),point(outer,b,back),point(outer,a,back),point(inner,a,back));
    face(point(outer,a,back),point(outer,b,back),point(outer,b,front),point(outer,a,front));
    face(point(inner,b,back),point(inner,a,back),point(inner,a,front),point(inner,b,front));
  }
  face(point(inner,start,back),point(outer,start,back),point(outer,start,front),point(inner,start,front));
  face(point(outer,end,back),point(inner,end,back),point(inner,end,front),point(outer,end,front));
  const stone=new BufferGeometry();
  stone.setAttribute('position',new Float32BufferAttribute(positions,3));
  stone.setAttribute('uv',new Float32BufferAttribute(uv,2));
  stone.setIndex(indices);stone.computeVertexNormals();
  return stone;
}

function makeThreshold() {
  const stone = new MeshStandardMaterial({ color: '#e2d3b8', roughness: .88 });
  const band = new MeshStandardMaterial({ color: '#35564f', roughness: .56, metalness: .43 });
  const bronze = new MeshStandardMaterial({ color: '#ad774a', roughness: .38, metalness: .65 });
  const light = new MeshStandardMaterial({
    color: '#d3f4db', emissive: '#85dcca', emissiveIntensity: .55, roughness: .32, metalness: .18,
  });
  const builder = new DetailBuilder();
  for (const hand of [-1, 1]) {
    const x = hand * RADIUS;
    builder.box([x,.12,0],[GARDEN_GATE.postWidth,.24,GARDEN_GATE.postDepth],stone);
    builder.box([x,1.34,-.07],[.52,2.20,.63],band);
    builder.box([x,1.35,.22],[.39,2.20,.19],stone);
    builder.box([x,1.35,.329],[.038,1.83,.025],bronze);
    builder.box([x,1.35,.347],[.015,1.78,.009],light);
    builder.box([x,2.37,0],[.65,.15,.81],bronze);
  }
  // The outer drum is assembled from individual cut voussoirs. Deep radial
  // joints stay legible in flat light; the inner copper lip catches the sun.
  for (let i = 0; i < 15; i++) {
    const from = i * Math.PI / 15 + .008, to = (i + 1) * Math.PI / 15 - .008;
    const key = i === 7;
    builder.add(archStone(from,to,RADIUS-.27,RADIUS+(key ? .51 : .28),key ? .84 : .65),
      [0,SPRING,0],[1,1,1],stone);
    builder.add(archStone(from,to,RADIUS-.20,RADIUS+.19,.045),
      [0,SPRING,.354],[1,1,1],i % 3 === 1 ? bronze : band);
  }
  for (const [r, thickness, z, mat] of [
    [RADIUS-.29,.044,.30,bronze], [RADIUS-.335,.028,.34,light], [RADIUS+.31,.029,-.08,bronze],
  ] as const) {
    builder.add(new TorusGeometry(r,thickness,6,52,Math.PI),[0,SPRING,z],[1,1,1],mat);
  }
  // The meridian and its fixed sight pin identify the gate as a civic instrument.
  const crest = SPRING + RADIUS + .46;
  builder.ring([0,crest,.01],.47,.052,bronze,[0,0,0]);
  builder.ring([0,crest,.01],.377,.018,light,[0,.56,0]);
  builder.sphere([0,crest,.01],[.10,.10,.10],band);
  builder.box([0,crest,.01],[.023,.94,.024],bronze);
  builder.box([0,2.74,.02],[3.52,.29,.34],band);
  builder.box([0,2.902,.02],[3.62,.035,.37],bronze);

  // Flush brass inlays continue the aperture across the terrace floor. The
  // arcade can be crossed at floor level by walkers and autonomous agents.
  for (const side of [-1,1]) {
    builder.box([side*.94,.015,2.22],[.026,.012,4.20],bronze);
    for (let i=0;i<5;i++) builder.box([side*1.02,.021,.5+i*.78],[.14,.009,.032],bronze);
  }
  const group = builder.finish('Agora meridian gate');
  const materials = [stone, band, bronze, light];
  return { group, stone, light, dispose() { finishDetails(group); materials.forEach(m=>m.dispose()); } };
}

function inscription() {
  const canvas = document.createElement('canvas');
  canvas.width = 768; canvas.height = 80;
  const ctx = canvas.getContext('2d');
  if (!ctx) return null;
  ctx.font = '500 58px Georgia, serif'; ctx.textAlign = 'center'; ctx.textBaseline = 'middle';
  ctx.fillStyle = '#fff2cd'; ctx.fillText('A G O R A',384,43);
  const texture = new CanvasTexture(canvas);
  texture.colorSpace = SRGBColorSpace;
  texture.minFilter = LinearFilter;
  return texture;
}

export function AgoraThreshold({compact, night, onEnter}: {
  compact: boolean; night: boolean; onEnter: () => void;
}) {
  const gate = useMemo(() => compact ? makeThreshold() : null,[compact]);
  useLayoutEffect(()=>{
    if (!gate) return;
    gate.light.emissiveIntensity=night ? 1.65 : .55;
    gate.stone.color.set(night ? '#b6a99c' : '#e2d3b8');
  },[gate,night]);
  const label = useMemo(inscription,[]);
  useEffect(()=>()=>gate?.dispose(),[gate]);
  useEffect(()=>()=>label?.dispose(),[label]);
  const activate = (event: ThreeEvent<MouseEvent>) => {
    if (event.delta > 4) return;
    event.stopPropagation(); onEnter();
  };
  // The campus ring already has a physical footprint in the GLB. Its new
  // inlaid band follows that ring without narrowing the authored opening.
  if (!compact) return <group name="Campus Agora gate" onClick={activate}
    position={[MESH_GATE.center[0],MESH_GATE.center[1],MESH_GATE.center[2]]} rotation-y={gateYaw()+Math.PI}>
    <mesh position-z={.37}><torusGeometry args={[MESH_GATE.radius-.33,.065,6,80]}/>
      <meshStandardMaterial color="#bcdecc" emissive="#73c4b7" emissiveIntensity={night ? 1.6 : .48}/></mesh>
    <mesh position={[0,MESH_GATE.radius+.78,0]}><boxGeometry args={[3.6,.52,.22]}/>
      <meshStandardMaterial color="#3a5955" metalness={.42} roughness={.57}/></mesh>
    {label && <mesh position={[0,MESH_GATE.radius+.78,.12]}><planeGeometry args={[3.4,.36]}/>
      <meshBasicMaterial map={label} transparent depthWrite={false} toneMapped={false}/></mesh>}
    <mesh><circleGeometry args={[MESH_GATE.radius-MESH_GATE.tube,48]}/>
      <meshBasicMaterial colorWrite={false} depthWrite={false} side={DoubleSide}/></mesh>
  </group>;
  return <group name="Garden Agora entrance" onClick={activate} position={[GARDEN_GATE.x,0,GARDEN_GATE.z]}>
    <AuroraGate night={night} />
    {gate && <primitive object={gate.group} dispose={null}/>}
    {label && <mesh position={[0,2.74,.20]}>
      <planeGeometry args={[2.55,.266]}/>
      <meshBasicMaterial map={label} transparent depthWrite={false} toneMapped={false}/>
    </mesh>}
    <mesh position={[0,1.35,0]}>
      <planeGeometry args={[GARDEN_GATE.openingHalfWidth*2,2.64]}/>
      <meshBasicMaterial colorWrite={false} depthWrite={false} side={DoubleSide}/>
    </mesh>
  </group>;
}
