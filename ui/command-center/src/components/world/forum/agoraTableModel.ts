import { DataTexture, LinearFilter, MathUtils, Mesh, MeshBasicMaterial, PlaneGeometry, Vector3 } from 'three';
import { DetailBuilder, finishDetails, material } from './habitatGeometry';
import type { AgentPose } from './agentPose';

export const seat = 1.37;
export const tableZ = -7.5;
export const lamp = 0xffd388;
export const water = 0x79ece5;

// Baked soft contact follows the table to the far side of the portal, even
// when dynamic shadow maps are off. One alpha texture covers all three feet.
function tableShadow() {
  const w = 144, h = 80, data = new Uint8Array(w*h*4);
  for (let j=0;j<h;j++) for (let i=0;i<w;i++) {
    const x = ((i+.5)/w-.5)*5.6, z = (.5-(j+.5)/h)*3.2;
    const pedestal = Math.hypot(x,z)-.62;
    const side = Math.hypot(Math.abs(x)-seat,z-.08)-.53;
    const edge = Math.max(0,Math.min(pedestal,side));
    data[(j*w+i)*4+3] = Math.round(150*Math.exp(-edge*8) + 66*Math.exp(-edge*edge*4));
  }
  const map = new DataTexture(data,w,h);
  map.magFilter = map.minFilter = LinearFilter;
  map.needsUpdate = true;
  const shadow = new Mesh(new PlaneGeometry(5.6,3.2),new MeshBasicMaterial({map,transparent:true,depthWrite:false}));
  shadow.name = 'Table contact';
  shadow.rotation.x = -Math.PI/2;
  shadow.position.y = .004;
  shadow.raycast = () => {};
  return shadow;
}

/** The speaking surface is a brass astrolabe. All the etched marks, feet
 * and inlays are merged by finish, independent of the animation. */
export function buildAgoraTable() {
  const b = new DetailBuilder();
  const jade = material('#12414c', .32, .25), gold = material('#d3914b', .28, .62);
  const ink = material('#101b32', .48, .18);
  const light = new MeshBasicMaterial({ color: lamp, toneMapped: false });
  const enamel = new MeshBasicMaterial({ color: water, toneMapped: false });
  b.cylinder([0,.055,0], .66, .11, ink, .58);
  b.ring([0,.112,0], .55, .018, gold);
  b.cylinder([0,.38,0], .48, .61, jade, .23);
  b.cylinder([0,.71,0], .33, .22, gold, .86);
  b.cylinder([0,.88,0], .86, .13, ink, .93);
  b.cylinder([0,.948,0], .89, .018, jade);
  for (const [y,r] of [[.94,.92],[.84,.87],[.75,.49],[.625,.28],[.22,.45]]) b.ring([0,y,0],r,.025,gold);
  b.ring([0,.889,0],.9,.009,enamel);
  for (const radius of [.22,.28,.65,.79,.87]) b.ring([0,.956,0],radius,.007,radius === .28 ? enamel : gold);
  for (let i = 0; i < 48; i++) {
    const a = i*Math.PI/24, x = Math.sin(a), z = Math.cos(a);
    b.box([x*.724,.958,z*.724],[i%6 ? .009 : .021,.006,i%6 ? .06 : .106], i%6 ? gold : light,[0,a,0]);
    if (i%6) continue;
    b.tube([[.51*x,.12,.51*z],[.42*x,.47,.42*z],[.72*x,.78,.72*z]],.026,gold,8);
    b.box([x*.44,.957,z*.44],[.017,.008,.264],gold,[0,a,0]);
    b.sphere([x*.6,.96,z*.6],[.025,.009,.025],enamel,[6,4]);
  }
  for (const side of [-1,1]) {
    b.cylinder([side*seat,.029,.08],.55,.058,ink);
    b.ring([side*seat,.053,.08],.53,.016,gold);
    b.ring([side*seat,.06,.08],.46,.007,side > 0 ? light : enamel);
  }
  const group = b.finish('Brass and jade • meeting table');
  const grounding = tableShadow();
  return { group, grounding, dispose() {
    finishDetails(group);
    grounding.material.map?.dispose();
    grounding.geometry.dispose();
    [gold,jade,ink,enamel,light,grounding.material].forEach(m => m.dispose());
  } };
}

// The note leaves the sender's hand, rises over the dial and settles into
// the opposite hand. The only inputs are the direction and time of a turn.
export function notePosition(p: Vector3, direction: number, t: number) {
  const u = MathUtils.smoothstep(t, .35, 1.67);
  const arc = Math.sin(u*Math.PI);
  return p.set(direction * (1 - 2*u)*.94, 1.34 + arc*.65, -.51 + .14*arc);
}

export function poseAtTable(pose: AgentPose, side: number, together: boolean, sending: boolean,
  elapsed: number, time: number, reduced: boolean) {
  const t = reduced ? 0 : time;
  // Raise the open hand first. Keep it still for a short transfer window,
  // then lower it independently of the other agent's catch and release.
  const cue = together && !reduced && elapsed >= 0 && elapsed < 2.4;
  const reach = !cue ? 0 : sending
    ? MathUtils.smoothstep(elapsed,0,.32)*(1-MathUtils.smoothstep(elapsed,.45,1.14))
    : MathUtils.smoothstep(elapsed,1.04,1.63)*(1-MathUtils.smoothstep(elapsed,1.89,2.4));
  const follow = cue ? MathUtils.smoothstep(elapsed,.14,.47)*(1-MathUtils.smoothstep(elapsed,1.69,2.3)) : 0;
  const arc = Math.sin(Math.PI*MathUtils.smoothstep(elapsed,.35,1.67));
  const blink = (t + (side > 0 ? .45 : 1.3)) % (side > 0 ? 4.1 : 3.45);
  pose.eyesY = 1 - .94 * Math.max(0, 1 - Math.abs(blink - 2.6)/.102);
  pose.eyesX = together ? side * (.005 + .003*arc*follow - .011*reach) : 0;
  pose.head.yaw = (together ? (.29-.22*reach) * side : 0) + .045 * Math.sin(t * .83 + side) * Number(!reduced);
  pose.head.roll = side * (.05 + reach * .1);
  pose.head.pitch = .038 * Math.sin(t*1.6) + .19*reach - .18*arc*follow;
  pose.root.lean = reach * .075;
  pose.root.dip = .008 * Math.sin(t*1.95) + reach*.043;
  for (let i = 0; i < 2; i++) {
    const sign = i === 0 ? 1 : -1;
    const gesture = sign === side ? reach : 0;
    pose.arms[i].x = -.16 - gesture*1.74;
    pose.arms[i].z = sign * (.065 + gesture*.43);
  }
}
