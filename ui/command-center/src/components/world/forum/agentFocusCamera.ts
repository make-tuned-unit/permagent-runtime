import type { Point3 } from './habitatLayout';

/** A small three-quarter view from in front of the agent, in its local heading. */
export function agentFocusCamera(
  at: Point3,
  heading: number,
  cameraHeight: number,
  targetHeight: number,
  distance = 5.1,
): { position: Point3; target: Point3 } {
  // Agents face local +Z at heading zero. A modest angle off that axis keeps
  // the face readable while showing enough side to give the portrait depth.
  const angle = heading + 0.38;
  return {
    position: [at[0] + Math.sin(angle) * distance, at[1] + cameraHeight, at[2] + Math.cos(angle) * distance],
    target: [at[0], at[1] + targetHeight, at[2]],
  };
}
