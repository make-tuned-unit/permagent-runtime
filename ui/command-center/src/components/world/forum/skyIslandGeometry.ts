import { BufferAttribute, BufferGeometry, Color, Sphere, Vector3 } from 'three';

type P = [number, number, number];
type UV = [number, number];
const tau = 2 * Math.PI, sin = Math.sin, cos = Math.cos;
const add = (a: P, b: P, k = 1): P => [a[0]+b[0]*k, a[1]+b[1]*k, a[2]+b[2]*k];
const cross = (a: P, b: P): P => [a[1]*b[2]-a[2]*b[1], a[2]*b[0]-a[0]*b[2], a[0]*b[1]-a[1]*b[0]];
const unit = (v: P): P => { const k = 1/Math.hypot(...v); return [v[0]*k, v[1]*k, v[2]*k]; };
const up: P = [0,1,0], east: P = [1,0,0], north: P = [0,0,1];
const polar = (p: P, r: number, a: number, h = 0): P => [p[0]+r*cos(a), p[1]+h, p[2]+r*sin(a)];

// The two ridgelines share a palette and metalwork. UV.x selects the finish
// (stone, brass, luminous glass, leaf), UV.y carries baked ambient occlusion.
const stone = 0xe6cf9d, edge = 0xffebbf, gold = 0xf5af45, bronze = 0xb36727;
const patina = 0x248287, shade = 0x193845, lamp = 0xffb64e;
const pine = [0x116255, 0x287550, 0x407f53, 0x1d564a], leaves = [0x719843,0x9ca943,0x598645,0x407f53];
const colors = new Map<number,Color>();

/** Emit straight into one triangle batch per island. No object per leaf,
 * column, or strut, no merge pass, and no geometry work on module load. */
class Island {
  private positions: Float32Array;
  private colors: Float32Array;
  private uv: Float32Array;
  private count = 0;
  private c: number;
  private s: number;
  private seed = 4217;
  rotor = 0;
  constructor(private origin: P, yaw: number, vertexBudget = 32768) {
    this.c = cos(yaw); this.s = sin(yaw);
    this.positions = new Float32Array(vertexBudget*3);
    this.colors = new Float32Array(vertexBudget*3);
    this.uv = new Float32Array(vertexBudget*2);
  }

  rand() {
    this.seed = (Math.imul(this.seed, 1664525) + 1013904223) >>> 0;
    return this.seed / 4294967296;
  }

  vertex([x,y,z]: P, tint: number, [kind, light]: UV) {
    const i = this.count++, j = i*3;
    if (j >= this.positions.length) throw new RangeError('Sky island vertex budget exceeded');
    this.positions[j] = this.origin[0]+this.c*x+this.s*z;
    this.positions[j+1] = this.origin[1]+y;
    this.positions[j+2] = this.origin[2]+this.c*z-this.s*x;
    let color = colors.get(tint);
    if (!color) { color = new Color(tint); colors.set(tint,color); }
    this.colors[j] = color.r;
    this.colors[j+1] = color.g;
    this.colors[j+2] = color.b;
    this.uv[i*2] = kind + this.rotor*4;
    this.uv[i*2+1] = light;
  }

  triangle(a: P, b: P, c: P, tint: number, kind = 0, light = 1) {
    const uv: UV = [kind,light];
    this.vertex(a,tint,uv); this.vertex(b,tint,uv); this.vertex(c,tint,uv);
  }

  // Tapered strut between arbitrary 3D endpoints. The island's distant,
  // faceted surfaces use screen derivatives for their visible face normals.
  strut(a: P, b: P, r: number, tip: number, tint: number, n = 5, kind = 0, caps = false) {
    const axis = unit(add(b,a,-1));
    const u = unit(cross(axis, Math.abs(axis[1]) > .95 ? east : up)), v = cross(u,axis);
    let prevA = add(a,u,r), prevB = add(b,u,tip);
    for (let i = 1; i <= n; i++) {
      const angle = tau*i/n;
      const radial = add(add([0,0,0],u,cos(angle)),v,sin(angle));
      const nextA = add(a,radial,r), nextB = add(b,radial,tip);
      if (r) this.triangle(prevA,nextA,nextB,tint,kind);
      if (tip) this.triangle(prevA,nextB,prevB,tint,kind);
      if (caps && tip) this.triangle(b,prevB,nextB,tint,kind);
      if (caps && r) this.triangle(a,nextA,prevA,tint,kind,.55);
      prevA = nextA; prevB = nextB;
    }
  }

  drum(p: P, h: number, r: number, tip: number, tint: number, n = 24, kind = 0) {
    this.strut(p,add(p,up,h),r,tip,tint,n,kind,true);
  }

  jewel(p: P, r: number, tint: number, kind = 2) {
    this.strut(add(p,up,-r),p,0,r,tint,7,kind);
    this.strut(p,add(p,up,r),r,0,tint,7,kind);
  }

  orbit(p: P, u: P, v: P, r: number, thickness: number, tint = gold, n = 48) {
    let last = add(p,u,r);
    for (let i = 1; i <= n; i++) {
      const a = tau*i/n, next = add(add(p,u,r*cos(a)),v,r*sin(a));
      this.strut(last,next,thickness,thickness,tint,4,1);
      last = next;
    }
  }

  finish() {
    const g = new BufferGeometry();
    g.setAttribute('position',new BufferAttribute(this.positions.subarray(0,this.count*3),3));
    g.setAttribute('color',new BufferAttribute(this.colors.subarray(0,this.count*3),3));
    g.setAttribute('uv',new BufferAttribute(this.uv.subarray(0,this.count*2),2));
    // Includes the waterfall spray and its maximum shader displacement.
    g.boundingSphere = new Sphere(new Vector3(...this.origin),28);
    return g;
  }
}

function crag(g: Island, p: P, radius: number, depth: number, count: number) {
  const ring = (r: number, h: number, shift: number): P[] => Array.from({ length: count }, (_, i) => {
    const a = (i + shift)*tau/count, scale = radius*r*(.9 + .18*g.rand());
    return [p[0]+scale*cos(a), p[1]+depth*h*(.82+.28*g.rand()), p[2]+.75*scale*sin(a)];
  });
  let rim = ring(1,0,0);
  for (let i = 0; i < count; i++) g.triangle(p,rim[i],rim[(i+1)%count],0x57793c);
  for (const [r,y,shift,tint] of [
    [1.03,-.05,0,0x60823b], [1,-.16,.07,0x467347],
    [.93,-.29,.22,0x766b55], [.78,-.39,.26,0x43414b],
    [.83,-.48,.3,0x614f44], [.71,-.57,.36,0x494150],
    [.55,-.65,.48,0x393341], [.48,-.76,.56,0x584c41],
    [.36,-.84,.6,0x383542], [.08,-1,.72,0x2a303d],
  ]) {
    const inner = ring(r,y,shift);
    for (let i = 0; i < count; i++) {
      const j = (i+1)%count;
      g.triangle(rim[i],rim[j],inner[i],tint,0,.72+g.rand()*.28);
      g.triangle(inner[i],rim[j],inner[j],tint,0,.55+g.rand()*.42);
    }
    rim = inner;
  }
  const foot = add(p,up,-depth*1.12);
  for (let i = 0; i < count; i++) {
    g.triangle(rim[i],rim[(i+1)%count],foot,shade);
    const a = i*tau/count;
    const tooth = polar(p,radius*.76,a);
    tooth[2] = p[2] + (tooth[2]-p[2])*.73;
    tooth[1] -= depth*.12;
    g.strut(tooth,add(tooth,up,-depth*(.28+.51*g.rand())),radius*.115,0,i%2 ? 0x514751 : 0x473e43);
    const vine = polar(p,radius*.995,a);
    vine[2] = p[2] + (vine[2]-p[2])*.75;
    g.strut(vine,add(vine,up,-depth*(.09+.32*g.rand())),radius*.056,0,pine[i%4],5,3);
  }
}

// The rim follows the irregular basalt rather than replacing it. Jewel
// pendants hang between a pair of narrow elliptical brass bands.
function filigree(g: Island, radius: number, depth: number) {
  const band: P = [0,-depth*.39,0], tilt: P = [0,.058,.75];
  g.orbit(band,east,tilt,radius*.93,.065);
  g.orbit(add(band,up,-.31),east,tilt,radius*.93,.046,bronze);
  for (let i=0; i<28; i++) {
    const a = i*tau/28;
    const p = add(add(band,east,radius*.93*cos(a)),tilt,radius*.93*sin(a));
    const q = add(p,up,i%4 ? -.43 : -1.2);
    g.strut(p,q,.053,.052,bronze,4,1);
    g.jewel(q,i%4 ? .119 : .21,lamp);
  }
  for (let i=0; i<13; i++) {
    const a = i*2.39996, r = radius*(.69+.47*g.rand());
    const p: P = [r*cos(a), -depth*(.53+.5*g.rand()), r*.73*sin(a)];
    const size = .15+g.rand()*.52;
    g.strut(p,add(p,up,-size*1.7),size,.02,0x4b4252,6);
    g.strut(p,add(p,up,size*.54),size,0,0x6d6053,6);
  }
}

function tree(g: Island, p: P, h: number, tall: boolean) {
  g.strut(p,add(p,up,h*.71),h*.052,h*.023,0x5c4536,4);
  if (tall) {
    g.strut(add(p,up,h*.12),add(p,up,h*.47),h*.065,h*.14,pine[0],6,3);
    g.strut(add(p,up,h*.47),add(p,up,h),h*.14,0,pine[Math.floor(g.rand()*4)],6,3);
  } else {
    for (let i = 0; i < 4; i++) {
      const c = polar(p, i ? .24*h : 0, i*2.1, h*(i ? .58 : .81));
      const r = h*(i ? .28 : .36);
      g.strut(add(c,up,-r*.56),c,r*.36,r,pine[i],6,3);
      g.strut(c,add(c,up,r*.67),r,r*.2,leaves[i],6,3);
    }
  }
}

function grove(g: Island, radius: number, left: boolean) {
  for (let i = 0; i < 44; i++) {
    const a = i*tau/44, r = radius*(.68+g.rand()*.22);
    const p: P = [cos(a)*r,0,sin(a)*r*.73];
    if (left && p[2]>0 && Math.abs(p[0]-1.5)<4) continue;
    const h = (p[2] > 0 ? 2.2 : 3.8) * (.5 + g.rand()*1.12);
    tree(g,p,h,i%3 !== 0);
  }
}

// Brass meridians hung between marble piers. The inclined ring is open
// between its two rims so the sky, inner dial and stars show through it.
function armillary(g: Island) {
  const center = dial, r = 7.75;
  const u = unit([1,.28,-.09]), v = unit([-.28,1,0]);
  g.orbit(center,u,v,r,.18);
  g.orbit(center,u,v,r-.55,.09,bronze);
  for (let i = 0; i < 64; i++) {
    const a = i*tau/64, radial = add(add([0,0,0],u,cos(a)),v,sin(a));
    const end = add(center,radial,r);
    g.strut(add(center,radial,r-(i%4 ? .56 : .98)),end,.052,.052,gold,4,1);
    if (i%8 === 0) g.jewel(end,.28,lamp);
  }
  const axis = unit([.53,1,.38]);
  g.rotor = 1;
  g.orbit(center,unit([-.4,.1,.91]),axis,6.22,.16,gold);
  g.orbit(center,east,north,4.4,.08,bronze);
  g.jewel(add(center,east,-4.4),.44,lamp);
  g.jewel(add(center,east,4.4),.33,patina,1);
  g.strut(add(center,axis,-7.4),add(center,axis,8.3),.095,.095,bronze,6,1);
  g.jewel(add(center,axis,8.55),.48,lamp);
  g.jewel(center,1.4,lamp);
  g.orbit(center,east,up,1.85,.105);
  g.rotor = 2;
  g.orbit(center,unit([1,-.32,.15]),unit([.06,.32,1]),8.84,.15,gold);
  g.jewel(add(center,unit([1,-.32,.15]),8.84),.74,patina,1);
  g.rotor = 0;
  for (const x of [-8,4]) {
    const foot: P = [x,0,-1.7];
    g.drum(foot,1.2,1.6,1.16,stone,8);
    g.drum(add(foot,up,1.2),3.65,1.04,.54,edge,8);
    g.drum(add(foot,up,4.85),.28,.68,.76,gold,8,1);
    g.jewel(add(foot,up,5.7),.61,lamp);
  }
}

function observatory(g: Island) {
  const base: P = [0,0,-1.1];
  const tier = (y: number, h: number, r: number, top: number, color: number, kind = 0) =>
    g.drum(add(base,up,y),h,r,top,color,32,kind);
  tier(0,1,6,5.8,stone);
  tier(1,.22,6.2,6.2,gold,1);
  tier(1.22,3.2,3.62,3.62,shade);
  for (let i = 0; i < 20; i++) {
    const a = i*tau/20;
    const column = polar(base,5.24,a,1.22);
    g.drum(column,2.76,.29,.22,edge,8);
    g.drum(add(column,up,2.76),.43,.22,.56,stone,8);
    g.strut(polar(base,3.66,a,1.61),polar(base,3.66,a,4.16),.15,.15,lamp,5,2);
    const post = polar(base,6,a,1.2);
    g.strut(post,add(post,up,.82),.068,.052,bronze,4,1);
  }
  g.orbit(add(base,up,2.02),east,north,6,.08);
  tier(4.4,.51,5.8,6.1,edge);
  tier(4.91,.2,6.21,6.1,gold,1);
  tier(5.11,.88,4.91,4.71,stone);
  tier(5.99,.2,4.95,4.96,bronze,1);
  const dome = (a: number, theta: number): P => polar(base,4.75*cos(theta),a,6.19+4.15*sin(theta));
  for (let j = 0; j < 16; j++) {
    const a = tau*j/16;
    for (let k = 0; k < 7; k++) {
      const t = k*1.47/7, u = (k+1)*1.47/7;
      const p = dome(a,t), q = dome(a,u), b = a+tau/16;
      g.triangle(p,q,dome(b,t),patina,1);
      g.triangle(q,dome(b,t),dome(b,u),patina,1);
      g.strut(p,q,.094,.093,gold,4,1);
    }
  }
  tier(10.24,.35,.95,.78,gold,1);
  tier(10.59,1.36,.45,.45,lamp,2);
  tier(11.95,.89,.92,.16,patina,1);
  tier(12.84,1.8,.135,0,gold,1);
  g.jewel(add(base,up,14.6),.3,lamp);
  const axis = unit([.85,.49,.38]);
  const start = add(base,up,7.1);
  g.strut(start,add(start,axis,9),.68,.95,bronze,16,1);
  for (const d of [4.55,6.25,8.9]) {
    g.strut(add(start,axis,d),add(start,axis,d+.34),1.1,1.1,gold,16,1);
  }
  g.strut(add(start,axis,9.2),add(start,axis,9.25),1.04,1.04,patina,16,1,true);
  g.orbit(add(base,up,6.9),unit([1,.37,0]),unit([.12,-.36,1]),8,.08);
}

function outlier(g: Island) {
  const p: P = [17.2,1,-2.5];
  crag(g,p,3.5,5.8,14);
  tree(g,[16.4,1,-3],4.2,true);
  tree(g,[18.4,1,-2],3.3,false);
  // A short cantilever crossing with a gilded rail and a hanging keel.
  for (const z of [-3.2,-1.8]) {
    const at = (t: number, h: number): P => [10+6.4*t, t+h+.29*sin(t*Math.PI),z];
    for (let i = 0; i < 9; i++) {
      const a = i/9, b = (i+1)/9;
      g.strut(at(a,0),at(b,0),.19,.19,stone,5);
      g.strut(at(a,.12),at(a,.93),.055,.055,bronze,4,1);
      g.strut(at(a,.93),at(b,.93),.064,.064,gold,4,1);
      g.strut(at(a,0),at(b,-1.49*sin(Math.PI*b)),.078,.078,gold,4,1);
    }
    g.strut(at(0,0),at(.5,-1.49),.13,.13,bronze,5,1);
    g.strut(at(.5,-1.49),at(1,0),.13,.13,bronze,5,1);
  }
}

const left: P = [-39,16,-56], right: P = [28,15,-65];
const leftYaw = .55, dial: P = [-2,6.7,-1.7];
export const dialPivot = [
  left[0] + cos(leftYaw)*dial[0] + sin(leftYaw)*dial[2],
  left[1] + dial[1],
  left[2] + cos(leftYaw)*dial[2] - sin(leftYaw)*dial[0],
];

function cataract(g: Island) {
  // Stream ribbons start on the mesa, bend over the rim, then accelerate
  // towards the sea. Separate layers with different widths break up the lip.
  for (const [x,z,width,drop] of [[.6,10.1,3.32,18.1],[-1.91,10.14,.93,17.5],[3.06,9.9,.68,17.7],[4.27,9.32,.36,14.9]]) {
    const point = (u: number, v: number): P => [
      x+(u-.5)*width*(1-.21*v)+.18*v*v,
      .17-v*v*drop,
      z - 2.15 * Math.exp(-v * 18) + 2.47 * v + .17 * sin(8 * u),
    ];
    for (let i=0; i<14; i++) for (let j=0; j<7; j++) {
      const a=i/14,b=(i+1)/14,c=j/7,d=(j+1)/7;
      for(const [u,v] of [[c,a],[d,a],[d,b],[c,a],[d,b],[c,b]]) {
        g.vertex(point(u,v),0xe1ffff,[u,v]);
      }
    }
  }
  // Crossed, soft-edged spray plumes stay anchored to the strike zone.
  for (let i = 0; i < 12; i++) {
    const a = i*2.39996;
    const p: P = [.6+2.6*cos(a),-16.4+g.rand()*2,12.5+1.8*sin(a)];
    for (const [u,v] of [[0,0],[1,0],[0,1],[0,1],[1,0],[1,1]]) {
      g.vertex([p[0]+(u-.5)*8*cos(a),p[1]+(v-.5)*6,p[2]+(u-.5)*8*sin(a)],0xd1faff,[u-2,v]);
    }
  }
}

export type SkyIslandGeometry = { armillary: BufferGeometry; observatory: BufferGeometry; falls: BufferGeometry };

export function* buildSkyIslands(): Generator<void, SkyIslandGeometry> {
  const west = new Island(left,leftYaw), eastIsland = new Island(right,-.45);
  const falls = new Island(left,leftYaw,3072);
  crag(west,[0,0,0],13.4,10.6,32);
  yield;
  filigree(west,13.4,10.6);
  yield;
  grove(west,13.4,true);
  yield;
  armillary(west);
  yield;
  outlier(west);
  yield;
  crag(eastIsland,[0,0,0],10.7,9.8,28);
  yield;
  filigree(eastIsland,10.7,9.8);
  yield;
  grove(eastIsland,10.7,false);
  yield;
  observatory(eastIsland);
  yield;
  cataract(falls);
  yield;
  // Build GPU resources only after the last yield. An interrupted startup
  // owns nothing beyond the partially filled arrays.
  return { armillary: west.finish(), observatory: eastIsland.finish(), falls: falls.finish() };
}
