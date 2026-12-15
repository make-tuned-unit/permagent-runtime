import { PlaneGeometry } from 'three';

// Concentrate triangles along the sea wall. The far edge fades to mist well
// before the last row of vertices, even in the narrowest Overview.
export const SEA_LEVEL = -1.65;
export function seaGeometry() {
  const grid = new PlaneGeometry(2, 2, 176, 176);
  const pos = grid.getAttribute('position');
  const stretch = (s: number) => 91*s + 1650*Math.pow(s,11);
  for (let i=0;i<pos.count;i++) {
    pos.setXYZ(i, stretch(pos.getX(i)), SEA_LEVEL, -stretch(pos.getY(i))-15);
  }
  grid.computeBoundingSphere();
  grid.boundingSphere!.radius += 1;
  return grid;
}

export const seaVertex = `
uniform float seconds;
varying vec3 vSea;
varying vec2 gradient;
void swell(inout vec3 p, vec2 axis, float k, float height) {
  float a=k*dot(position.xz,axis)-sqrt(9.81*k)*seconds;
  p.xz += axis*(.68*height*cos(a));
  p.y += height*sin(a);
  gradient += height*k*axis*cos(a);
}
void main(){
  vec3 p=position;
  gradient=vec2(0.);
  swell(p,vec2(.8,.6),.59,.128);
  swell(p,vec2(-.38,.925),.86,.071);
  swell(p,vec2(.24,.97),1.55,.032);
  swell(p,vec2(.96,-.28),1.23,.026);
  vSea=p;
  gl_Position=projectionMatrix*modelViewMatrix*vec4(p,1.);
}`;

export const seaFragment = `
uniform float seconds, night;
uniform vec3 sun;
uniform sampler2D wind;
varying vec3 vSea;
varying vec2 gradient;
float edgeDistance(vec2 p,vec2 halfExtent,float r){
  vec2 d=abs(p)-halfExtent+r;
  return length(max(d,0.))+min(max(d.x,d.y),0.)-r;
}
void main(){
  vec2 p=vSea.xz;
  vec3 incident=vSea-cameraPosition;
  float dist=length(incident);
  vec3 V=-incident/max(dist,.01);
  vec2 flow=seconds*vec2(.035,.021);
  vec4 chop=texture2D(wind,p*.027-flow*.31);
  vec4 ripple=texture2D(wind,p*vec2(.077,.123)+flow*.53);
  vec4 fine=texture2D(wind,p*vec2(.218,.341)-flow);
  float shore=edgeDistance(p+vec2(0.,6.),vec2(16.,22.),4.);
  float shoal=edgeDistance(p-vec2(4.,-44.),vec2(14.,11.),4.);
  float edge=min(shore,shoal);
  float crest=1.-smoothstep(-1.68,-1.46,vSea.y);
  float nearField=1.-smoothstep(65.,285.,dist);
  vec2 strain=(chop.rg-.5)*.27+(ripple.rg-.5)*.185+(fine.rg-.5)*.154;
  vec2 swell=gradient*nearField;
  vec3 N=normalize(vec3(-swell.x,1.,-swell.y)+vec3(strain.x,0.,strain.y)*nearField);
  vec3 R=reflect(-V,N);
  float mu=clamp(dot(V,N),0.,1.);
  float fresnel=.02+.98*pow(1.-mu,5.);
  vec3 horizon=mix(vec3(.68,.84,.91),vec3(.039,.09,.18),night);
  vec3 overhead=mix(vec3(.086,.39,.54),vec3(.006,.014,.061),night);
  vec3 reflection=mix(horizon,overhead,smoothstep(-.08,.62,R.y));
  vec2 skyUV=R.xz*(.183/(max(R.y,0.)+.19))-seconds*vec2(.0068,.0018);
  float cloud=texture2D(wind,skyUV).b;
  reflection=mix(reflection,mix(vec3(1.03,.9,.74),vec3(.09,.16,.27),night),.44*smoothstep(.45,.72,cloud));
  float shallow=1.-smoothstep(1.,18.,edge+chop.b*6.+ripple.a*1.6);
  float sandbar=smoothstep(.26,.77,texture2D(wind,p*.006+strain*.036).b);
  vec3 deep=mix(vec3(.002,.046,.084),vec3(.001,.009,.042),night);
  vec3 reef=mix(vec3(.024,.42,.397),vec3(.006,.14,.176),night);
  vec3 body=mix(deep,reef,clamp(shallow*.76+sandbar*.26,0.,1.));
  body*=.83+.29*chop.b+.19*dot(N,sun)-.17*crest;
  // The undercroft occludes skylight. Bright, broken lines follow the
  // incoming swell along the sunlit face of the sea wall.
  float occlusion=smoothstep(-1.7,3.7,edge+strain.x);
  vec3 sea=mix(body,reflection,.09+.88*fresnel)*(.31+.69*occlusion);
  vec3 lightDir=mix(sun,normalize(vec3(-.42,.43,-1.2)),night);
  vec3 shine=mix(vec3(1.65,.94,.43),vec3(.51,.84,1.28),night);
  float spec=max(0.,dot(R,lightDir));
  float glint=pow(spec,1300.)*5.+pow(spec,170.)*.49+pow(spec,14.)*.14;
  sea+=shine*glint*occlusion;
  // A second low-lying reflection from the northern aurora.
  sea+=night*vec3(.012,.24,.22)*smoothstep(.41,.76,cloud)*smoothstep(.21,.42,R.y)*(1.-smoothstep(.42,.65,R.y));
  float wash=abs(edge-.52+.23*sin(2.3*seconds+chop.b*5.)+ripple.b*.78);
  float bubbles=chop.a*.34+ripple.a*.41+fine.b*.25;
  float foam=(1.-smoothstep(.09,1.16,wash))*smoothstep(.34,.70,bubbles);
  foam+=smoothstep(.63,.8,bubbles)*(1.-smoothstep(.2,3.,edge));
  sea=mix(sea,mix(vec3(.82,1.,.94),vec3(.07,.53,.57),night),clamp(foam*.8,0.,1.));
  float haze=smoothstep(55.,310.,dist);
  vec3 mist=mix(vec3(.56,.69,.71),vec3(.024,.055,.113),night);
  sea=mix(sea,mist,haze*.93);
  // Leave the distant valley visible through the mist. Hold coverage at
  // steep angles for the most distant, portrait-aspect overview cameras.
  float fogBank=smoothstep(125.,455.,dist)*(1.-smoothstep(.025,.20,V.y));
  gl_FragColor=vec4(sea,1.-fogBank);
  #include <tonemapping_fragment>
  #include <colorspace_fragment>
}`;
