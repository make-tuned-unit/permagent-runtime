import { BufferAttribute, BufferGeometry, DynamicDrawUsage } from 'three';
import { habitatElevation, onGardenBridge } from './habitatLayout';

// One moving patch per actor in a single batch. The long light from the
// horizon is a poor approximation for the occlusion directly under a boot.
// Project in world metres so a broad torso never stretches a contact patch.
const cells = 6;
const stride = cells + 1;
const span = stride * stride;
export function createAgentContacts(count: number) {
  const geometry = new BufferGeometry();
  const positions = new BufferAttribute(new Float32Array(count * span * 3), 3)
    .setUsage(DynamicDrawUsage);
  const local = new BufferAttribute(new Float32Array(count * span * 2), 2);
  const indices: number[] = [];
  const last = new Float64Array(count * 4).fill(NaN);
  for (let actor = 0; actor < count; actor++) {
    for (let j = 0; j <= cells; j++) for (let i = 0; i <= cells; i++) {
      const at = actor * span + j * stride + i;
      local.setXY(at, (i / cells - .5) * 1.52, (j / cells - .5) * 1.28);
      if (i < cells && j < cells) {
        indices.push(at, at + stride, at + 1, at + 1, at + stride, at + stride + 1);
      }
    }
  }
  geometry.setAttribute('position', positions);
  geometry.setAttribute('uv', local);
  geometry.setIndex(indices);
  function align(index: number, x: number, y: number, z: number, yaw: number) {
    const slot = index * 4;
    if (last[slot] === x && last[slot+1] === y && last[slot+2] === z && last[slot+3] === yaw) return;
    last[slot] = x; last[slot+1] = y; last[slot+2] = z; last[slot+3] = yaw;
    const c = Math.cos(yaw), s = Math.sin(yaw);
    const bridge = onGardenBridge(x, z);
    const centre = habitatElevation(x, z);
    for (let i = index * span; i < (index + 1) * span; i++) {
      const u = local.getX(i), v = local.getY(i);
      const px = x + c * u + s * v, pz = z - s * u + c * v;
      const height = habitatElevation(px, bridge ? z : pz);
      // Stay on the same deck near a vertical drop or an adjacent bridge.
      const rise = Math.abs(height - centre) <= .6 * Math.hypot(u, v) ? height - centre : 0;
      positions.setXYZ(i, px, y + rise + .012, pz);
    }
    positions.needsUpdate = true;
  }
  return { geometry, align };
}
export type AgentContacts = ReturnType<typeof createAgentContacts>;

export const contactVertex = /* glsl */`
varying vec2 ground;
void main() {
  ground = uv;
  gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.);
}`;
export const contactFragment = /* glsl */`
varying vec2 ground;
void main() {
  vec2 sole = vec2(abs(ground.x) - .133, ground.y - .045) / vec2(.126, .204);
  vec2 body = ground / vec2(.65, .51);
  float under = max(0., 1. - dot(body, body));
  float shade = .32 * under * under + .48 * exp(-dot(sole, sole));
  gl_FragColor = vec4(.009, .011, .019, shade);
  #include <tonemapping_fragment>
  #include <colorspace_fragment>
}`;
