import { useMemo, useRef } from 'react';
import { useFrame } from '@react-three/fiber';
import { Color, DynamicDrawUsage, Group, Points } from 'three';
import { getForumMotion } from './ForumInhabitants';
import { habitatElevation, stationFor, type Point3 } from './habitatLayout';
import { createGroundMarker } from './groundMarker';
import { getHabitatTravel } from './habitatMotion';
import { useForumActivity } from './ForumActivity';

const SPACING = .28;
const CAPACITY = 320;

// Sample backwards from the destination, so dots stay fixed to the paving as
// the walker advances. Read the planner's fillets and any replanned detours.
export function sampleTrail(out: Float32Array, path: Point3[], agent: { x: number; z: number }) {
  if (!path.length) return 0;
  let [x, , z] = path[path.length - 1];
  let skip = SPACING, count = 0;
  for (let i = path.length - 2; i >= -1; --i) {
    const tx = i < 0 ? agent.x : path[i][0], tz = i < 0 ? agent.z : path[i][2];
    const length = Math.hypot(tx - x, tz - z);
    for (; skip < length; skip += SPACING) {
      if ((count + 1) * 3 > out.length) return count;
      const px = x + (tx - x) * skip / length, pz = z + (tz - z) * skip / length;
      out[count * 3] = px;
      out[count * 3 + 1] = habitatElevation(px, pz) + .05;
      out[count * 3 + 2] = pz;
      count++;
    }
    skip -= length;
    x = tx;
    z = tz;
  }
  return count;
}

const dotVertex = `
void main(){
  vec4 view = modelViewMatrix * vec4(position, 1.);
  gl_Position = projectionMatrix * view;
  gl_PointSize = clamp(88. / max(.1, -view.z), 3., 24.);
}`;
const dotFragment = `
uniform vec3 ink;
void main(){
  float r = 2. * length(gl_PointCoord - .5);
  gl_FragColor = vec4(ink * 1.6, 1. - smoothstep(.28, .95, r));
  #include <tonemapping_fragment>
  #include <colorspace_fragment>
}`;

/** Only show a path for an explicit movement command. Ambient travel is not a job. */
export function AgentTrail({ id }: { id: string }) {
  const active = useForumActivity();
  const host = useRef<Group>(null), goal = useRef<Group>(null), dots = useRef<Points>(null);
  const ring = useMemo(createGroundMarker, []);
  const positions = useMemo(() => new Float32Array(CAPACITY * 3), []);
  const ink = useMemo(() => ({ ink: { value: new Color(stationFor(id).color) } }), [id]);
  useFrame(() => {
    if (!host.current || !dots.current || !goal.current) return;
    const route = getHabitatTravel(id), agent = getForumMotion(id);
    if (!active || !agent || route?.source !== 'user' || !route.moving || !route.destination) {
      host.current.visible = false;
      return;
    }
    host.current.visible = true;
    const geometry = dots.current.geometry;
    geometry.setDrawRange(0, sampleTrail(positions, route.path, agent));
    geometry.attributes.position.needsUpdate = true;
    const [x, , z] = route.destination;
    goal.current.position.set(x, habitatElevation(x, z) + .05, z);
    ring.align(x, z);
  });
  return <group ref={host} visible={false} name="Selected agent route">
    <points ref={dots} frustumCulled={false} raycast={() => {}}>
      <bufferGeometry>
        <bufferAttribute attach="attributes-position" args={[positions, 3]} usage={DynamicDrawUsage} />
      </bufferGeometry>
      <shaderMaterial vertexShader={dotVertex} fragmentShader={dotFragment}
        uniforms={ink} transparent depthWrite={false} />
    </points>
    <group ref={goal}>
      <mesh ref={ring} rotation-x={-Math.PI / 2} raycast={() => {}}>
        <ringGeometry args={[.26, .29, 40]} />
        <meshBasicMaterial color={ink.ink.value} />
      </mesh>
      <mesh position-y={.26} raycast={() => {}}>
        <octahedronGeometry args={[.095]} />
        <meshStandardMaterial color={ink.ink.value} emissive={ink.ink.value} emissiveIntensity={1.25} />
      </mesh>
    </group>
  </group>;
}
