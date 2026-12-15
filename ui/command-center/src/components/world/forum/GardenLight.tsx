import { useMemo, useRef } from 'react';
import { useFrame } from '@react-three/fiber';
import { AdditiveBlending, DoubleSide } from 'three';
import { getReduceMotion } from '../../../styles/tokens';
import { GARDEN_GATE } from './meshPortal';
import { HABITAT_BEDS, habitatHeight } from './habitatLayout';
import { useForumActivity } from './ForumActivity';

// Advance a local phase instead of wall time. Resuming a hidden World, or
// turning off Reduce Motion, must not jump the lights to a different pose.
function useGardenTime() {
  const active = useForumActivity();
  const time = useRef({ value: 0 });
  useFrame((_, dt) => {
    if (active && !getReduceMotion()) time.current.value += Math.min(dt, .08);
  });
  return time.current;
}

const gateVertex = `
varying vec2 local;
varying float approach;
void main() {
  local = position.xy;
  approach = distance(cameraPosition, modelMatrix[3].xyz);
  gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.);
}`;

// Distance to the two jambs and circular soffit. The sky parts as the
// visitor approaches, keeping the actual landing and walking path visible.
const gateFragment = `
uniform float time;
uniform float night;
uniform float radius;
varying vec2 local;
varying float approach;
float star(vec2 q) {
  vec2 cell = floor(q);
  float seed = fract(sin(dot(cell, vec2(42.61, 76.23))) * 4324.3);
  vec2 offset = fract(q) - .18 - .64 * vec2(seed, fract(seed * 27.));
  float size = .014 + .042 * seed;
  return step(.86, seed) * (1. - smoothstep(size, size + fwidth(q.x), length(offset)));
}
void main() {
  float edge = radius - length(vec2(local.x, max(local.y, 0.)));
  if (edge < 0.) discard;
  float h = local.y + 2.45;
  float x = local.x;
  float arc = h - 1.48 - .42 * sin(1.73 * x + time * .27) - .23 * x;
  float drape = .50 + .23 * cos(28. * x + time * .38)
                     + .15 * sin(65. * x - time * .47) + .12 * cos(13. * x);
  float band = exp(-abs(arc) * (arc < 0. ? 9. : 1.9)) * drape;
  float pin = exp(-abs(arc) * 32.);
  float rim = exp(-edge * 8.) + .3 * exp(-edge * 2.);
  vec3 sky = mix(vec3(.008,.024,.103), vec3(.018,.25,.36), exp(-h * 1.45));
  sky += vec3(.20,.20,.60) * exp(-abs(arc + .34) * 4.);
  sky += mix(vec3(.04,.90,.96), vec3(.56,.38,1.), smoothstep(-.6,1.3,x)) * (band + .32 * pin);
  sky += vec3(.26,1.14,1.23) * rim + vec3(.08,.58,.66) * exp(-h * 6.);
  sky += vec3(1.4,1.25,.89) * star(local * 9. + vec2(.04 * time, 0.));
  float alpha = smoothstep(.42, 3.4, approach) * smoothstep(0., .1, h);
  gl_FragColor = vec4(sky, alpha * mix(.86,.92,night));
  #include <tonemapping_fragment>
  #include <colorspace_fragment>
}`;

export function AuroraGate({ night }: { night: boolean }) {
  const time = useGardenTime();
  const radius = GARDEN_GATE.postX - .335;
  const uniforms = useMemo(() => ({
    time, night: { value: Number(night) }, radius: { value: radius },
  }), [time, night, radius]);
  return <mesh name="Aurora behind the Agora" position={[0, 2.45, -.06]} raycast={() => {}}>
    <planeGeometry args={[radius * 2, 4.9]}/>
    <shaderMaterial uniforms={uniforms} vertexShader={gateVertex} fragmentShader={gateFragment}
      side={DoubleSide} transparent depthWrite={false} forceSinglePass />
  </mesh>;
}

// A single point cloud, restricted to the planted borders and water court.
// Seeded coordinates keep the same lights in place across appearance changes.
export function gardenLightPositions() {
  const positions: number[] = [];
  let seed = 417;
  const sample = () => {
    seed = (Math.imul(1664525, seed) + 1013904223) >>> 0;
    return seed / 4294967296;
  };
  for (const bed of [...HABITAT_BEDS, { x: 4, z: -2, rx: 1.75, rz: 2.85 }]) {
    for (let i = 0; i < 22; i++) {
      const angle = sample() * Math.PI * 2, r = Math.sqrt(sample());
      const z = bed.z + Math.cos(angle) * bed.rz * r;
      positions.push(bed.x + Math.sin(angle) * bed.rx * r, habitatHeight(z) + .58 + sample() ** 2 * 2.5, z);
    }
  }
  return new Float32Array(positions);
}

const pollenVertex = `
uniform float time;
uniform float night;
varying float light;
void main() {
  float seed = dot(position, vec3(15.61, 13.17, 94.1));
  vec3 p = position + vec3(sin(seed + time * .24), sin(seed * 3. + time * .48), cos(seed + time * .21)) * .21;
  vec4 view = modelViewMatrix * vec4(p, 1.);
  float d = -view.z;
  light = smoothstep(.7, 2.3, d) * (1. - smoothstep(16., 32., d))
          * (.60 + .40 * sin(seed + time * 1.12)) * mix(.46, 1., night);
  gl_PointSize = clamp(95. / max(d, .1), 3., 30.);
  gl_Position = projectionMatrix * view;
}`;
const pollenFragment = `
varying float light;
void main() {
  float r = length(gl_PointCoord - .5) * 2.;
  float glow = pow(max(0., 1. - r), 3.);
  vec3 color = vec3(1.,.49,.06) * glow + vec3(3.,2.3,.85) * (1. - smoothstep(.06,.22,r));
  gl_FragColor = vec4(color, light);
  #include <tonemapping_fragment>
  #include <colorspace_fragment>
}`;

export function GardenLights({ night }: { night: boolean }) {
  const time = useGardenTime();
  const positions = useMemo(gardenLightPositions, []);
  const uniforms = useMemo(() => ({ time, night: { value: Number(night) } }), [time, night]);
  return <points name="Garden lights" raycast={() => {}}>
    <bufferGeometry>
      <bufferAttribute attach="attributes-position" args={[positions, 3]} />
    </bufferGeometry>
    <shaderMaterial uniforms={uniforms} transparent depthWrite={false} blending={AdditiveBlending}
      vertexShader={pollenVertex} fragmentShader={pollenFragment}/>
  </points>;
}
