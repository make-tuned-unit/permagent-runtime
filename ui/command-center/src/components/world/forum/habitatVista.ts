import { BufferGeometry, Float32BufferAttribute, Vector3 } from 'three';
import { SEA_LEVEL } from './gardenSea';

/** Single light direction for the sky, shadows, waves and distant landscape. */
export const HABITAT_SUN_DIR = new Vector3(-.977, .094, .191).normalize();

export const daylight = `
vec3 atmosphere(vec3 d, vec3 light) {
  float elevation = max(d.y, 0.);
  float distanceToSun = length(d - light);
  float scatter = exp(-distanceToSun * 1.85);
  vec3 zenith = mix(vec3(.04,.356,.544), vec3(.012,.078,.25), smoothstep(.18,.92,elevation));
  vec3 horizon = mix(vec3(.99,.765,.476), vec3(1.28,.54,.19), scatter);
  vec3 color = mix(zenith,horizon,exp(-elevation*6.7));
  color += vec3(1.4,.51,.163) * scatter * exp(-elevation * 1.5);
  color += vec3(1.,.54,.19) * (.46 * exp(-distanceToSun * 9.) + 1.2 * exp(-distanceToSun * 38.));
  return color;
}`;

export const dayFragment = `
uniform vec3 sun;
varying vec3 direction;
${daylight}
void main(){
  vec3 d = normalize(direction);
  float disc = 1. - smoothstep(.018,.020,length(d - sun));
  gl_FragColor = vec4(mix(atmosphere(d,sun),vec3(1.45,1.32,1.04),disc),1.);
  #include <colorspace_fragment>
}`;

// Successive ridgelines are separate folded surfaces. Peaks taper down into
// the sea, leaving channels of open water including the path of the sun.
export function buildHeadlands() {
  const geometry = new BufferGeometry();
  const positions: number[] = [], indices: number[] = [];
  const sectors = 640, rows = 4;
  for (const [layer, radius] of [475, 337, 222].entries()) {
    for (let i = 0; i < sectors; i++) {
      const angle = 2 * Math.PI * i / sectors, x = Math.sin(angle), z = -Math.cos(angle);
      const t = angle + 1.83 * layer;
      const gap = Math.min(1, Math.hypot(x - HABITAT_SUN_DIR.x, z - HABITAT_SUN_DIR.z) * 2);
      const cliff = .045 + .043 * Math.sin(5*t) + .027 * Math.sin(11*t+2.2) + .014 * Math.cos(29*t)
        + .008 * Math.sin(53*t) + .005 * Math.sin(119*t) + .002 * Math.cos(235*t);
      const peak = radius * (gap * (cliff + .034 - layer * .043) - .005);
      for (let j = 0; j <= rows; j++) {
        const u = j / rows;
        const r = radius * (.86 + .14 * u + .046 * Math.cos(8*t) + .024 * Math.cos(23*t + u) + .009 * Math.sin(67*t - u));
        const height = Math.max(-1, peak) * u + u * (1-u) * radius * .032 * Math.sin(38*t + j) - (1-u)*2;
        const a = positions.length / 3;
        positions.push(r * x, SEA_LEVEL + height, r * z - 16);
        if (j === rows) continue;
        const b = i === sectors - 1 ? a - i * (rows + 1) : a + rows + 1;
        indices.push(a, b, a + 1, b, b + 1, a + 1);
      }
    }
  }
  geometry.setAttribute('position',new Float32BufferAttribute(positions,3));
  geometry.setIndex(indices);
  return geometry;
}

export const headlandVertex = `
varying vec3 point;
void main(){
  point = position;
  gl_Position = projectionMatrix * modelViewMatrix * vec4(position,1.);
}`;

export const headlandFragment = `
varying vec3 point;
uniform float night;
uniform vec3 sun;
void main(){
  vec3 ray = normalize(point - cameraPosition);
  vec3 slope = normalize(cross(dFdx(point),dFdy(point)));
  float ridge = smoothstep(186.,465.,length(point.xz));
  float lit = smoothstep(-.13,.88,dot(slope,sun));
  float glow = pow(max(0.,dot(ray,sun)),4.);
  float snow = smoothstep(43.,63.,point.y + 6. * lit);
  vec3 stone = mix(vec3(.024,.147,.18),vec3(.26,.39,.45),ridge);
  stone += vec3(.34,.22,.126) * lit * (.19+snow);
  stone += snow * vec3(.24,.19,.16);
  vec3 mist = mix(vec3(.62,.75,.77),vec3(1.,.62,.35),glow);
  float haze = .106 + ridge*.38 + exp(-max(point.y,0.)*.144)*.27;
  vec3 day = mix(stone,mist,haze) + vec3(.25,.121,.058)*glow;
  vec3 dusk = mix(stone * vec3(.032,.035,.10),vec3(.034,.077,.15),haze);
  gl_FragColor = vec4(mix(day,dusk,night),1.);
  #include <colorspace_fragment>
}`;
