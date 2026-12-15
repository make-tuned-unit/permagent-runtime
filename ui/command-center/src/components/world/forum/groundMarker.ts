import type { Mesh } from 'three';
import { habitatElevation, onGardenBridge } from './habitatLayout';

/** A mesh ref for a horizontal dial under a translated, yawed host. Update
 * after the rig presents its pose, so even a stepped turn stays on the paving.
 * Only local Z changes. XY remain the compass shader's undistorted dial. */
export function createGroundMarker() {
  let previous = -1, lastX = 0, lastZ = 0, lastYaw = 0;
  const marker = {
    current: null as Mesh | null,
    align(x: number, z: number, yaw = 0) {
      const mesh = marker.current;
      if (!mesh || (previous === mesh.id && lastX === x && lastZ === z && lastYaw === yaw)) return;
      previous = mesh.id; lastX = x; lastZ = z; lastYaw = yaw;
      const positions = mesh.geometry.attributes.position;
      const centre = habitatElevation(x, z), c = Math.cos(yaw), s = Math.sin(yaw);
      // Extend the deck laterally under the dial at a railing. Sampling the
      // water below would fold its outer edge down the side of the bridge.
      const bridge = onGardenBridge(x, z);
      let changed = false;
      for (let i = 0; i < positions.count; i++) {
        const u = positions.getX(i), v = positions.getY(i);
        const px = x + c * u - s * v, pz = z - s * u - c * v;
        const height = Math.fround(habitatElevation(px, bridge ? z : pz) - centre);
        if (height !== positions.getZ(i)) {
          positions.setZ(i, height);
          changed = true;
        }
      }
      if (changed) positions.needsUpdate = true;
    },
  };
  return marker;
}
