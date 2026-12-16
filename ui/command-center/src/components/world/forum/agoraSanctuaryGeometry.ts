import { BufferAttribute, BufferGeometry, Sphere, Vector3 } from 'three';
import { MESH_GATE } from './meshPortal';

type Point = [number, number, number];
const { sin, cos, PI } = Math;
const tau = PI*2;
const rock = 0, marble = 1, metal = 2, glass = 3, pavement = 4, step = 5;
const point = ([x,y,z]: Point, radius: number, angle: number, dy = 0): Point =>
  [x+radius*cos(angle), y+dy, z+radius*sin(angle)];

/** One indexed batch. Face normals come from screen derivatives so adjoining
 * stones can share a position without rounding their cut edges. */
class Masonry {
  xyz: number[] = [];
  finish: number[] = [];
  index: number[] = [];
  lamps: Point[] = [];

  quad(a: Point, b: Point, c: Point, d: Point, kind: number, value = 1) {
    const i = this.xyz.length/3;
    this.xyz.push(...a,...b,...c,...d);
    this.finish.push(kind,value,kind,value,kind,value,kind,value);
    this.index.push(i,i+1,i+2,i,i+2,i+3);
  }

  /** Vertical lathe, also used for the open bands beneath the vault. */
  band(base: Point, height: number, r: number, top: number, kind: number, sides = 12, cap = false) {
    for (let i=0; i<sides; i++) {
      const a = i*tau/sides, b = (i+1)*tau/sides;
      const p = point(base,top,a,height), q = point(base,top,b,height);
      if (height) this.quad(point(base,r,a),point(base,r,b),q,p,kind);
      if (cap) {
        const k = this.xyz.length/3;
        this.xyz.push(base[0],base[1]+height,base[2],...p,...q);
        this.finish.push(kind,1,kind,1,kind,1);
        this.index.push(k,k+1,k+2);
      }
    }
  }

  pier(x: number, z: number, spring: number) {
    const part = (y: number,h: number,r: number,top: number,kind: number) =>
      this.band([x,y,z],h,r,top,kind);
    part(-.7,1.04,.89,.89,rock);
    part(.34,.14,.91,.9,metal);
    part(.48,.38,.87,.64,marble);
    part(.86,.19,.68,.68,metal);
    part(1.05,spring-1.99,.57,.48,marble);
    part(spring-.94,.16,.56,.56,metal);
    part(spring-.78,.56,.56,.87,marble);
    part(spring-.22,.22,.92,.92,metal);
    // Copper flutes and a second blue stone shaft beyond the main arcade.
    for (let j=0;j<6;j++) {
      const a = tau*j/6;
      const p: Point = [x,0,z];
      this.quad(point(p,.57,a-.038,1.05),point(p,.57,a+.038,1.05),
        point(p,.485,a+.038,spring-.94),point(p,.485,a-.038,spring-.94),metal);
    }
  }

  /** A vaulted span with a recessed soffit, individually shaded voussoirs,
   * a pair of gilt archivolts and an inset capstone. */
  arch(a: Point, b: Point, rise: number) {
    const dx = b[0]-a[0], dz = b[2]-a[2], length = Math.hypot(dx,dz);
    const pt = (t: number,r: number,offset: number): Point => {
      const u = .5+(.5+r/length)*cos(t);
      return [a[0]+u*dx-offset*dz/length,a[1]+(rise+r)*sin(t),a[2]+u*dz+offset*dx/length];
    };
    for(let j=0;j<15;j++) {
      const t = j*PI/15, u = (j+1)*PI/15;
      const key = j===7;
      this.quad(pt(t,-.44,-.4),pt(u,-.44,-.4),pt(u,-.44,.4),pt(t,-.44,.4),rock);
      this.quad(pt(t,.3,-.4),pt(u,.3,-.4),pt(u,.3,.4),pt(t,.3,.4),marble);
      for(const side of [-.4,.4]) {
        for(const [inner,outer,kind] of [[-.44,-.35,metal],[-.35,.23,key?metal:marble],[.23,.3,metal]]) {
          this.quad(pt(t,inner,side),pt(u,inner,side),pt(u,outer,side),pt(t,outer,side),kind,.81+.08*(j%3));
        }
      }
    }
  }

  pendant(x: number,z: number,y: number, ceiling: number) {
    this.lamps.push([x,y+.72,z]);
    const band = (start: number,h: number,r: number,top: number,kind: number) =>
      this.band([x,start,z],h,r,top,kind,8);
    band(y+1.4,ceiling-y-1.4,.029,.029,metal);
    band(y,.39,.025,.31,metal);
    band(y+.39,.69,.31,.31,glass);
    band(y+1.08,.32,.41,.045,metal);
    for(let i=0;i<6;i++) {
      const a = i*tau/6;
      this.band([x+.31*cos(a),y+.37,z+.31*sin(a)],.73,.03,.03,metal,4);
    }
  }

  finishGeometry() {
    const g = new BufferGeometry();
    g.setAttribute('position',new BufferAttribute(new Float32Array(this.xyz),3));
    g.setAttribute('uv',new BufferAttribute(new Float32Array(this.finish),2));
    g.setIndex(this.index);
    g.userData.lamps = this.lamps;
    g.boundingSphere = new Sphere(new Vector3(0,3,1),34);
    return g;
  }
}

export function buildAgoraSanctuary() {
  const court = new Masonry();
  court.quad([-11,0,-23],[11,0,-23],[11,0,27],[-11,0,27],pavement);
  const h = MESH_GATE.dais.top/3;
  MESH_GATE.dais.radii.forEach((r,i) => {
    court.band([0,i*h,0],h-.046,r,r,rock,64);
    court.band([0,(i+1)*h-.046,0],.046,r,r,metal,64);
    court.band([0,(i+1)*h,0],0,r,r,step,64,true);
  });
  for(const side of [-1,1]) {
    const x = side*11.96;
    // Outer ledge and open bronze balustrade. All uprights are outside the
    // original walkable rectangle, even at the broad base of a column.
    for (const [y,rise,kind] of [[-.81,.96,rock],[.15,.075,metal],[.84,.085,metal]]) {
      const x0 = side*11.03;
      court.quad([x0,y,-23],[x0,y,27],[x0,y+rise,27],[x0,y+rise,-23],kind);
      court.quad([x0,y+rise,-23],[x0,y+rise,27],[x,y+rise,27],[x,y+rise,-23],kind);
    }
    for(let j=0; j<74; j++) {
      const z = -22.8+j*.68;
      court.band([side*11.31,.22,z],.62,.053,.05,metal,5);
    }
    for(let i=0; i<=7; i++) {
      const z = -21 + i*6.45;
      court.pier(x,z,7.15);
      if (i === 7) break;
      court.arch([x,7.15,z],[x,7.15,z+6.45],4.4);
      court.pendant(x,z+3.225,5.86,11.2);
    }
  }
  const { radius, offset } = MESH_GATE.exedra;
  const center: Point = [0,0,offset];
  for (let i=0;i<=6;i++) {
    const a = PI*i/6, b = PI*(i+1)/6;
    const p = point(center,radius+.74,a,6.2);
    court.pier(p[0],p[2],6.2);
    if(i===6) break;
    court.arch(p,point(center,radius+.74,b,6.2),3.86);
    const q = point(center,radius+.74,(a+b)/2);
    court.pendant(q[0],q[2],3.82,9.69);
    for(let j=0;j<8;j++) {
      const t = a+(b-a)*j/8,u = a+(b-a)*(j+1)/8;
      for (const [y,h,kind] of [[0,.81,rock],[.81,.09,metal],[.9,.17,marble]]) {
        court.quad(point(center,radius,t,y),point(center,radius,u,y),point(center,radius,u,y+h),point(center,radius,t,y+h),kind);
      }
      court.quad(point(center,radius,t,1.07),point(center,radius,u,1.07),
        point(center,radius+.54,u,1.07),point(center,radius+.54,t,1.07),marble);
    }
  }
  // A gallery spanning the gate, with a high open oculus overhead.
  for(const z of [-1.65,4.8,11.25]) court.arch([-11.96,7.15,z],[11.96,7.15,z],7.8);
  for(const [y,r,h,kind] of [[13,6,.11,metal],[13.11,6,.72,rock],[13.83,6,.15,metal],[14.36,5.2,.13,metal]]) {
    court.band([0,y,1.575],h,r,r,kind,64);
  }
  for(let i=0;i<24;i++) {
    const p = point([0,0,1.575],6,i*tau/24,13);
    court.band(p,1,.056,.056,metal,5);
    if(i%3===0) court.pendant(p[0],p[2],10.75,13);
  }
  return court.finishGeometry();
}

// An independent batch for the decorated gallery. Plants and textiles share
// the clock, never a work signal. All dimensions are in gate-local metres.
const leaf = 6, blossom = 7, silk = 10, island = 13, windowLight = 14;
function urn(batch: Masonry, center: Point, seed: number, scale: number) {
  const at = (height: number) => point(center,0,0,height*scale);
  const course = (y: number,h: number,r: number,tip: number,kind: number) =>
    batch.band(at(y),h*scale,r*scale,tip*scale,kind,9);
  course(0,.12,.42,.42,metal);
  course(.12,.21,.36,.23,rock);
  course(.33,.29,.23,.55,marble);
  course(.62,.09,.55,.58,metal);
  course(.71,.35,.58,.47,rock);
  course(1.06,.09,.51,.52,metal);
  // Folded, curling leaves sweep over the lip of each planter.
  for(let i=0; i<24; i++) {
    const a = i*2.39996+seed, size = .78+.21*sin(i*9+seed);
    const span = i<10 ? .94 : 1.45;
    const reach = scale*span*size;
    const length = size*(i<10 ? 1.93 : .82);
    const root = point(at(.96),.21*scale,a);
    const tip = point(at(1.21+length-(i<10 ? .16 : .63+.48*cos(seed+i))),reach,a);
    const mid = point(at(1.01+length*.74),reach*.65,a);
    const left = point(mid,.215*scale,a+PI/2);
    const right = point(mid,.215*scale,a-PI/2);
    const fold = point(mid,.073*scale,a,.13*scale);
    batch.quad(left,tip,fold,root,leaf,size);
    batch.quad(right,root,fold,tip,leaf,size*.83);
    if (i%4===0) {
      const p = point(mid,0,0,.14*scale);
      batch.band(p,.12*scale,.036*scale,.116*scale,blossom,5);
      batch.band(point(p,0,0,.12*scale),.1*scale,.116*scale,.033*scale,blossom,5);
    }
  }
}

function textile(batch: Masonry, center: Point, angle: number, width: number, drop: number) {
  const columns = 10, rows = 9, start = batch.xyz.length/3;
  for(let i=0;i<=rows;i++) for(let j=0;j<=columns;j++) {
    const u=j/columns,v=i/rows;
    const pleat = sin(u*tau*2.6)*.071;
    const p = point(center,(u-.5)*width,angle,-drop*v + Math.abs(u-.5)*.87*v**6);
    batch.xyz.push(p[0]-pleat*sin(angle),p[1],p[2]+pleat*cos(angle));
    batch.finish.push(silk+u,v);
    if(i<rows && j<columns) {
      const k = start+i*(columns+1)+j;
      batch.index.push(k,k+1,k+columns+1,k+1,k+columns+2,k+columns+1);
    }
  }
}

export function buildAgoraGallery() {
  const batch = new Masonry();
  for(const side of [-1,1]) {
    for(let i=0; i<6; i++) {
      const z = -14.55+i*6.45;
      urn(batch,[side*11.47,.93,z+3.225],z,.68+.18*cos(z));
      textile(batch,[side*11.16,7.13,z],PI/2,1.46,4.53);
    }
  }
  const { radius, offset } = MESH_GATE.exedra;
  for(let i=0; i<7; i++) {
    const a = PI*i/6;
    if (i!==3) textile(batch,point([0,0,offset],radius+.064,a,6.2),a+PI/2,1.16,3.38);
    if (i<6) urn(batch,point([0,0,offset],radius+.25,a+PI/12,1.07),a,.55+.14*sin(a*7));
  }
  // A small settlement on the headlands beyond the water. Irregular terraces
  // and steady window lights give the open arches a distant scale reference.
  for(let i=0; i<17; i++) {
    const a = tau*i/17+.11;
    const p = point([0,-.9,0],52+23*(.5+.5*cos(i*4.39)),a);
    const r = 4.5+5*(.5+.5*sin(i*1.73));
    const height = r*(.35+.31*sin(3.42*i)**2);
    batch.band(p,height*.78,r,r*.61,island,9);
    batch.band(point(p,0,0,height*.78),height*.36,r*.61,r*.32,island,9,true);
    for(let j=0; j<6; j++) {
      const angle = a+PI+sin(j*2.42)*1.3;
      const h = .54+.78*cos(i*2.6+j*4.1)**2;
      const base = point(p,r*(.31+.27*sin(j*5.72)),angle,height*.65);
      batch.band(base,h+height*.52,.41,.39,island,4,true);
      const sill = point(base,.4,angle,h+height*.48);
      batch.band(sill,.18,.086,.076,windowLight,3);
    }
  }
  const geometry = batch.finishGeometry();
  geometry.boundingSphere = new Sphere(new Vector3(),88);
  return geometry;
}

/** One point batch for scattered lamplight and dust. The first entries
 * use the exact centres of the suspended lanterns in the masonry. */
export function buildAgoraLights(court: BufferGeometry) {
  const positions: number[] = [], uv: number[] = [];
  for(const lamp of court.userData.lamps as Point[]) {
    positions.push(...lamp);
    uv.push(0,0);
  }
  const scatter = (n: number) => {
    const v = sin(n*41.39)*43758.545;
    return v-Math.floor(v);
  };
  for(let i=0; i<310; i++) {
    const x = scatter(i+1)*21-10.5;
    const y = scatter(i+370)*8+.4;
    const z = scatter(i+741)*30-15;
    // Leave the tabletop and passing letter clearly legible.
    if (Math.abs(x)<3 && y<3.8) continue;
    positions.push(x,y,z);
    uv.push(1,scatter(i+1019));
  }
  const points = new BufferGeometry();
  points.setAttribute('position',new BufferAttribute(new Float32Array(positions),3));
  points.setAttribute('uv',new BufferAttribute(new Float32Array(uv),2));
  points.boundingSphere = new Sphere(new Vector3(),24);
  return points;
}
