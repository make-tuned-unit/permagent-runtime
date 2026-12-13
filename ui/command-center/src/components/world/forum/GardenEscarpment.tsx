import { useEffect, useMemo } from 'react';
import { BufferGeometry, Color, DoubleSide, Float32BufferAttribute } from 'three';
import type { Point3 } from './habitatLayout';

type Crag = {x: number; z: number; rx: number; rz: number; rim: number; phase: number; far?: boolean};
const CRAGS: Crag[] = [
  {x:-54,z:-54,rx:20,rz:12,rim:8,phase:1.4},
  {x:-17,z:-90,rx:11,rz:17,rim:10,phase:2.8},
  {x:59,z:-70,rx:24,rz:15,rim:14,phase:4.2},
  {x:-70,z:-128,rx:29,rz:16,rim:23,phase:5.7,far:true},
  {x:37,z:-154,rx:30,rz:16,rim:19,phase:2.1,far:true},
];

/** The far rim is genuinely three-dimensional, so its cliffs and aqueduct
 * separate in parallax when the camera leaves the arrival terrace. A single
 * vertex-coloured surface carries the entire silhouette and its bedding. */
function escarpmentGeometry() {
  const positions: number[] = [], colors: number[] = [];
  const strata = ['#324747','#525d58','#81776b','#625f59','#b6a28a','#75816c','#859077'].map(c=>new Color(c));
  const haze = new Color('#a9bab7'), aqueduct = new Color('#a59579'), cap = new Color('#616c60');
  function triangle(a:Point3,b:Point3,c:Point3,tint:Color) {
    positions.push(...a,...b,...c);
    for(let i=0;i<3;i++)colors.push(tint.r,tint.g,tint.b);
  }
  function quad(a:Point3,b:Point3,c:Point3,d:Point3,tint:Color) {
    triangle(a,b,c,tint); triangle(a,c,d,tint);
  }
  const sections = 23;
  for(const crag of CRAGS){
    // Adjacent layers share the same ledges. The two narrow undercuts cast a
    // dark horizontal line without adding a shadow map or material pass.
    const rings = [[.43,-32],[.67,-17],[.82,-10],[.80,-8],[.99,-3],[1,-.65],[.93,0]];
    const vertices = rings.map(([scale,y])=>Array.from({length:sections},(_,i):Point3=>{
      const a=i*2*Math.PI/sections, p=crag.phase;
      const outline=1+.12*Math.sin(3*a+p)+.07*Math.cos(5*a-p)+.045*Math.sin(9*a+2*p);
      const relief=2.1*Math.cos(2*a+p)+1.2*Math.sin(5*a+p);
      return [crag.x+crag.rx*scale*outline*Math.cos(a),crag.rim+y+relief,crag.z+crag.rz*scale*outline*Math.sin(a)];
    }));
    for(let layer=0;layer<rings.length-1;layer++){
      for(let i=0;i<sections;i++){
        const next=(i+1)%sections;
        const tint=strata[layer].clone().multiplyScalar(.92+.12*Math.sin(i*4.2+crag.phase));
        if(crag.far)tint.lerp(haze,.45);
        quad(vertices[layer][i],vertices[layer+1][i],vertices[layer+1][next],vertices[layer][next],tint);
      }
    }
    const rim=vertices[vertices.length-1],summit:Point3=[crag.x,crag.rim+2,crag.z];
    for(let i=0;i<sections;i++){
      const tint=strata[6].clone().multiplyScalar(.91+.13*Math.sin(i*1.7+crag.phase));
      if(crag.far)tint.lerp(haze,.45);
      triangle(rim[i],summit,rim[(i+1)%sections],tint);
    }
  }
  // A slender watercourse runs over a chain of masonry arches at the western
  // skyline. True openings preserve glimpses of sky through each bay.
  const start:Point3=[-50,12,-54], end:Point3=[-17,12,-90];
  const length=Math.hypot(end[0]-start[0],end[2]-start[2]);
  const dx=(end[0]-start[0])/length, dz=(end[2]-start[2])/length;
  const p=(u:number,h:number,v:number):Point3=>[start[0]+u*dx-v*dz,h,start[2]+u*dz+v*dx];
  const bays=8, width=length/bays;
  for(let i=0;i<bays;i++){
    const left=i*width;
    for(let step=0;step<12;step++){
      const a=step*Math.PI/12,b=(step+1)*Math.PI/12;
      const xa=left+width*(1-Math.cos(a))/2,xb=left+width*(1-Math.cos(b))/2;
      const ya=8.8+Math.sin(a)*2.4,yb=8.8+Math.sin(b)*2.4;
      for(const side of [-.52,.52])quad(p(xa,ya,side),p(xb,yb,side),p(xb,12.25,side),p(xa,12.25,side),aqueduct);
      quad(p(xa,ya,-.52),p(xa,ya,.52),p(xb,yb,.52),p(xb,yb,-.52),cap);
    }
    for(const side of [-.52,.52])quad(p(left-.37,-13,side),p(left+.37,-13,side),p(left+.37,9,side),p(left-.37,9,side),aqueduct);
    for(const dir of [-.37,.37])quad(p(left+dir,-13,-.52),p(left+dir,9,-.52),p(left+dir,9,.52),p(left+dir,-13,.52),cap);
    quad(p(left,12.25,-.63),p(left,12.25,.63),p(left+width,12.25,.63),p(left+width,12.25,-.63),cap);
  }
  const geometry=new BufferGeometry();
  geometry.setAttribute('position',new Float32BufferAttribute(positions,3));
  geometry.setAttribute('color',new Float32BufferAttribute(colors,3));
  geometry.computeVertexNormals(); geometry.computeBoundingSphere();
  return geometry;
}

export function GardenEscarpment({night}:{night:boolean}) {
  const geometry=useMemo(escarpmentGeometry,[]);
  useEffect(()=>()=>geometry.dispose(),[geometry]);
  return <mesh name="Western aqueduct and garden escarpments" geometry={geometry} raycast={()=>{}}>
    <meshStandardMaterial vertexColors color={night?'#819da5':'#e4e3d5'} roughness={1} side={DoubleSide}/>
  </mesh>;
}
