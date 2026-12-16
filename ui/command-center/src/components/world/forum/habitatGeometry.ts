import { BoxGeometry, BufferGeometry, CatmullRomCurve3, CylinderGeometry, Euler, Group, InstancedMesh, LineCurve3, Matrix4, Mesh, MeshStandardMaterial, Quaternion, SphereGeometry, TorusGeometry, TubeGeometry, Vector3, type Material } from 'three';
import { mergeGeometries } from 'three/addons/utils/BufferGeometryUtils.js';
import type { Point3 } from './habitatLayout';
/** Merge authored static details by material, keeping the scene inexpensive to draw. */
export class DetailBuilder {
  private parts=new Map<Material,BufferGeometry[]>();
  /** cell: edge in metres of the XZ grid that batches are split on, so frustum
   * culling can drop batches that are off screen. Unset keeps one batch stream per
   * material (small props); a habitat-wide scatter needs it, or each batch's bounds
   * span the whole habitat and nothing is ever culled. */
  constructor(private readonly cell?:number){}
  add(g:BufferGeometry,at:Point3,scale:Point3,m:Material,rotate:Point3=[0,0,0]) {
    g.applyMatrix4(new Matrix4().compose(new Vector3(...at),new Quaternion().setFromEuler(new Euler(...rotate)),new Vector3(...scale)));
    const list=this.parts.get(m)??[];list.push(g);this.parts.set(m,list);
  }
  box(at:Point3,size:Point3,m:Material,rotate:Point3=[0,0,0]){this.add(new BoxGeometry(1,1,1),at,size,m,rotate);}
  sphere(at:Point3,size:Point3,m:Material,segments:[number,number]=[16,10]){this.add(new SphereGeometry(1,segments[0],segments[1]),at,size,m);}
  cylinder(at:Point3,r:number,h:number,m:Material,top=r,rotate:Point3=[0,0,0]){this.add(new CylinderGeometry(top,r,h,24),at,[1,1,1],m,rotate);}
  ring(at:Point3,r:number,t:number,m:Material,rotate:Point3=[Math.PI/2,0,0]){this.add(new TorusGeometry(r,t,6,40),at,[1,1,1],m,rotate);}
  tube(points:Point3[],r:number,m:Material,tubularSegments?:number){
    // A straight coping or rail only needs its end rings. Keep the six-sided
    // profile, including on the hundreds of short pieces around the terrace.
    const straight=points.length===2;
    const path=straight
      ? new LineCurve3(new Vector3(...points[0]),new Vector3(...points[1]))
      : new CatmullRomCurve3(points.map(p=>new Vector3(...p)));
    const segments=tubularSegments??(straight?1:Math.max(12,points.length*3));
    this.add(new TubeGeometry(path,segments,r,6,false),[0,0,0],[1,1,1],m);
  }
  private byCell(parts:BufferGeometry[]){
    const cell=this.cell!;
    return parts.map(p=>{
      p.computeBoundingBox();const c=p.boundingBox!.getCenter(new Vector3());
      return {p,key:`${Math.floor(c.x/cell)},${Math.floor(c.z/cell)}`};
    }).sort((a,b)=>a.key<b.key?-1:a.key>b.key?1:0);
  }
  dispose(){for(const parts of this.parts.values())parts.forEach(g=>g.dispose());this.parts.clear();}
  finish(name:string){
    const steps=this.finishSteps(name);let next=steps.next();
    while(!next.done)next=steps.next();return next.value;
  }
  *finishSteps(name:string):Generator<void,Group>{
    const group=new Group();group.name=name;let completed=false;
    try {
      for(const [material,parts] of this.parts){
        // Bound merge/upload buffers as well as construction. A material with
        // thousands of stems used to make a single enormous blocking merge.
        let batch:BufferGeometry[]=[],vertices=0,cellKey='';
        const merge=()=>{
          if(!batch.length)return;
          const geometry=mergeGeometries(batch,false);batch.forEach(g=>g.dispose());batch=[];vertices=0;
          if(geometry){const mesh=new Mesh(geometry,material);mesh.castShadow=true;mesh.receiveShadow=true;group.add(mesh);}
        };
        const ordered=this.cell?this.byCell(parts):parts.map(p=>({p,key:''}));
        for(const {p,key:next} of ordered){
          if(batch.length&&next!==cellKey){merge();yield;}
          cellKey=next;
          for(const key of Object.keys(p.attributes))if(!['position','normal','uv'].includes(key))p.deleteAttribute(key);
          batch.push(p);vertices+=p.getAttribute('position').count;
          if(vertices>=32768){merge();yield;}
        }
        merge();yield;
      }
      this.parts.clear();completed=true;return group;
    } finally {if(!completed){this.dispose();finishDetails(group);}}
  }
}
export const finishDetails=(group:Group)=>{group.traverse(o=>{if(o instanceof Mesh){o.geometry.dispose();if(o instanceof InstancedMesh)o.dispose();}});};
export const material=(color:string,roughness=.75,metalness=0)=>new MeshStandardMaterial({color,roughness,metalness});
