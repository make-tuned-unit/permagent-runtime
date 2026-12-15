import { dialPivot } from './skyIslandGeometry';

export const islandVertex = `
uniform float seconds;
varying vec3 cliff, pigment;
varying vec2 finish;
void main() {
  cliff = position;
  // Counter-rotate the meridian and planetary ring around the same spindle.
  // Geometry stays in one draw, including the fixed outer calibration marks.
  float rotor = floor(uv.x*.25);
  if (rotor > .5) {
    const vec3 pivot = vec3(${dialPivot.map(n => n.toFixed(6)).join(',')});
    float angle = seconds * (rotor < 1.5 ? .172 : -.12);
    float s = sin(angle), c = cos(angle);
    cliff.xz = pivot.xz + mat2(c,-s,s,c) * (position.xz-pivot.xz);
  }
  pigment = color;
  finish = vec2(mod(uv.x,4.),uv.y);
  if (finish.x > 2.5) cliff.x += .038 * sin(1.14 * seconds + position.z + position.y * .36);
  gl_Position = projectionMatrix * modelViewMatrix * vec4(cliff,1.);
}`;

export const islandFragment = `
uniform vec3 sun;
uniform float night;
varying vec3 cliff, pigment;
varying vec2 finish;
void main() {
  vec3 n = normalize(cross(dFdx(cliff),dFdy(cliff)));
  vec3 eye = cameraPosition - cliff;
  vec3 view = normalize(eye);
  vec3 key = normalize(mix(sun, vec3(-.5,.8,-.3), night));
  float side = max(0., dot(n,key));
  float rim = pow(1.-clamp(dot(n,view),0.,1.),3.);
  float dusk = smoothstep(2.,17.,cliff.y);
  vec3 sky = mix(vec3(.42,.65,.88),vec3(.085,.16,.32),night);
  vec3 light = sky*(.53+.39*n.y) + mix(vec3(2.8,1.65,.7),vec3(.46,.71,1.45),night)*side;
  vec3 color = pigment * light * finish.y * mix(.51,1.,dusk);
  color += rim * sky * .09;
  if (finish.x > .5 && finish.x < 1.5) {
    float glint = pow(max(0.,dot(n,normalize(view + key))),28.);
    color += pigment * (.38 + .65*rim + glint*3.) + vec3(.4,.29,.22)*glint;
  } else if (finish.x > 1.5 && finish.x < 2.5) {
    color = mix(vec3(4.,1.89,.34),vec3(6.,2.43,.44),night);
  } else if (finish.x > 2.5) {
    color += pigment * max(0.,dot(-n,key)) * vec3(.82,.58,.22) * (1.-night);
  }
  vec3 mist = mix(vec3(.62,.71,.75),vec3(.043,.098,.195),night);
  float haze = smoothstep(13.,143.,length(eye))*.41 + .11*(1.-dusk);
  gl_FragColor = vec4(mix(color,mist,haze),1.);
  #include <tonemapping_fragment>
  #include <colorspace_fragment>
}`;

export const fallsVertex = `
uniform float seconds;
varying vec2 stream;
void main() {
  stream = uv;
  vec3 p = position;
  if (uv.x < 0.) {
    p.x += .51*sin(seconds*.72+position.z*.62);
    p.y += .28*cos(seconds*.91+position.x);
  } else {
    p.x += uv.y*uv.y*.17*sin(seconds*1.4+position.z);
  }
  gl_Position = projectionMatrix * modelViewMatrix * vec4(p,1.);
}`;

export const fallsFragment = `
uniform float seconds, night;
varying vec2 stream;
void main() {
  vec3 foam = mix(vec3(1.3,1.73,1.61), vec3(.32,.91,1.36),night);
  float alpha;
  if (stream.x < 0.) {
    vec2 c = vec2(stream.x+1.5,stream.y-.5);
    float turbulence = .033*sin(c.x*17.+seconds*1.4)*cos(c.y*26.-seconds*1.2);
    alpha = .28*(1.-smoothstep(.02,.47,length(c)+turbulence));
  } else {
    float t = stream.y*33.-seconds*6.4;
    float x = stream.x;
    float turbulence = sin(x*9. + t*.68) + .4*cos(x*31.-t*.48);
    float strands = .5+.27*sin(x*68.+turbulence*1.6)+.23*cos(x*127.+t*.37);
    float eddies = .5+.5*sin(t+turbulence+sin(x*17.+t*.25)*2.4);
    float edge = smoothstep(0.,.09,min(x,1.-x));
    alpha = edge*(.54+.3*strands+.13*eddies)*(1.-smoothstep(.75,1.,stream.y));
    foam = mix(vec3(.016,.24,.34),foam,.15+.37*strands+.19*eddies+.2*smoothstep(.61,.96,stream.y));
  }
  gl_FragColor = vec4(foam,alpha);
  #include <tonemapping_fragment>
  #include <colorspace_fragment>
}`;
