import { Color, Float32BufferAttribute, InstancedBufferGeometry, Sphere, Vector3 } from 'three';

// Each bird has a swept leading edge, a forked tail and flexible primaries.
// Share one draw for the entire flock, including in the pool reflection.
export function gullGeometry() {
  const points: number[] = [], colors: number[] = [];
  const tips=new Color('#22324c'), feather=new Color('#fff1c7'), back=new Color('#b0c7cb');
  type V=[number,number,number];
  function face(a: V,b: V,c: V,tint: Color) {
    points.push(...a,...b,...c);
    for(let i=0;i<3;i++)colors.push(tint.r,tint.g,tint.b);
  }
  for(const side of [-1,1]){
    const stations = [[0,.04,-.16,.22],[.41,.18,-.25,.095],[.79,.22,-.07,.19],
      [1.06,.15,.13,.234],[1.27,.102,.274,.28]];
    for(let i=1;i<stations.length;i++){
      const [x,y,z,t]=stations[i-1], [u,v,w,k]=stations[i];
      const a:V=[side*x,y,z], b:V=[side*u,v,w], c:V=[side*u,v-.03,k], d:V=[side*x,y-.08,t];
      face(a,b,c,i>=4?tips:feather);
      face(a,c,d,i>=3?tips:back);
    }
    face([0,0,.18],[side*.19,.05,.63],[0,.04,.53],feather);
    const flank:V=[side*.095,.01,-.01], nose:V=[0,.062,-.51], tail:V=[0,0,.46];
    for(const height of [-.11,.11]){
      face(nose,flank,[0,height,0],feather);
      face(tail,flank,[0,height,0],feather);
    }
  }
  const flock=new InstancedBufferGeometry();
  flock.setAttribute('position',new Float32BufferAttribute(points,3));
  flock.setAttribute('color',new Float32BufferAttribute(colors,3));
  flock.instanceCount=13;
  flock.boundingSphere=new Sphere(new Vector3(0,15,-9),74);
  return flock;
}

export const gullVertex = `
uniform float seconds;
uniform float night;
varying vec3 tint;
void main(){
  float i=float(gl_InstanceID);
  float other=step(6.5,i);
  float rank=i-7.*other;
  float r=fract(sin(i*32.14)*104.53);
  float arc=seconds*mix(.145,.084,other)-.66+other*2.6-rank*.092+.03*r;
  float span=mix(29.,47.,other)+mod(rank,2.)*3.7+rank*.81;
  vec3 center=vec3(sin(arc)*span,11.+other*8.+r*2.+1.65*sin(arc*2.+i*.3),-cos(arc)*span-9.);
  float bank=.23+.1*sin(arc*3.+r);
  float t=seconds*6.1+r*11.;
  float beat=smoothstep(-.3,.65,sin(seconds*1.48+2.3*i));
  vec3 p=position;
  float wing=abs(p.x);
  p.y+=beat*(wing*.3*sin(t)+max(0.,wing-.62)*.41*sin(t-1.1));
  p.x*=1.-beat*.075*(1.+cos(t*2.));
  p.xy=mat2(cos(bank),-sin(bank),sin(bank),cos(bank))*p.xy;
  vec2 forward=vec2(cos(arc),sin(arc));
  p.xz=vec2(-forward.y,forward.x)*p.x-forward*p.z;
  vec3 world=center+p*(.68+.17*r);
  tint=color*mix(vec3(.92,.83,.71),vec3(.096,.17,.29),night);
  tint*=.53+.35*wing+.16*sin(t)*beat;
  gl_Position=projectionMatrix*modelViewMatrix*vec4(world,1.);
}`;
export const gullFragment = `
varying vec3 tint;
void main(){
  gl_FragColor=vec4(tint,1.);
  #include <tonemapping_fragment>
  #include <colorspace_fragment>
}`;
