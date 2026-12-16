import { Box3, Ray, Vector3 } from 'three';
import { agentFocusCamera } from './agentFocusCamera';
import { habitatElevation, navigationSolids } from './habitatLayout';

type Subject = { x: number; y: number; z: number; heading: number };

let obstacles: Box3[] | undefined;
function cameraObstacles() {
  return obstacles ??= navigationSolids.map(({ at, size }) =>
    new Box3().setFromCenterAndSize(new Vector3(...at), new Vector3(...size)));
}

/** Preserve the heading at selection. Turning a corner should turn the agent
 * in the frame without swinging the viewer around them. */
export function habitatAgentCamera(id: string, subject: Subject) {
  const frame = agentFocusCamera([subject.x, subject.y, subject.z], subject.heading, 2.05, 1);
  const offset = new Vector3(...frame.position).sub(new Vector3(...frame.target));
  const last = new Vector3(subject.x, subject.y, subject.z);
  const ray = new Ray(), hit = new Vector3();
  const boxes = cameraObstacles();
  let distance = Infinity, limit = Infinity;

  function place(p: Subject, eye: Vector3, target: Vector3, dt = Infinity) {
    // Reuse the last collision result while the subject stands still.
    target.set(p.x, p.y + 1, p.z);
    if (!ray.origin.equals(target) || !Number.isFinite(limit)) limit = clearance(eye, target);
    // Pull in immediately at a wall, then ease back out when it clears.
    distance = distance + .001 < limit ? limit + (distance - limit) * Math.exp(-dt * 5) : limit;
    eye.copy(target).addScaledVector(ray.direction, distance);
    last.set(p.x, p.y, p.z);
  }

  function clearance(eye: Vector3, target: Vector3) {
    eye.copy(target).add(offset);
    // Check the sightline over the crest as well as the camera's own footing.
    // The conservatory agent faces directly uphill at the foot of the slope.
    for (let i = 1; i <= 10; i++) {
      const t = i / 10;
      const ground = habitatElevation(target.x + offset.x * t, target.z + offset.z * t);
      eye.y = Math.max(eye.y, target.y + (ground + .8 - target.y) / t);
    }

    // Reuse the authored collision proxies. No scene traversal, mesh raycasts
    // or allocation on the follow path. Keep the near plane clear of shelves.
    ray.origin.copy(target);
    ray.direction.subVectors(eye, target);
    let available = ray.direction.length();
    ray.direction.normalize();
    for (const box of boxes) {
      if (ray.intersectBox(box, hit)) available = Math.min(available, hit.distanceTo(target) - .35);
    }
    return Math.max(1, available);
  }

  function translate(p: Subject, eye: Vector3, target: Vector3) {
    // A manual orbit or pan owns the framing. Preserve the user's offset.
    hit.set(p.x, p.y, p.z).sub(last);
    eye.add(hit);
    target.add(hit);
    last.set(p.x, p.y, p.z);
  }

  return { id, place, translate };
}
