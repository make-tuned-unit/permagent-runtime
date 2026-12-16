import { wrapAngle } from './agentStride';

/** Eye-to-target offset in the same space as the body heading. The rig faces
 * +Z, so positive X rotation looks down. Relax the neck as the target passes
 * behind the agent, before the signed azimuth changes sides. */
export function targetAgentGaze(out: { lookYaw: number; lookPitch: number },
  x: number, y: number, z: number, heading: number) {
  const horizontal = Math.hypot(x, z);
  const yaw = horizontal < 1e-5 ? 0 : wrapAngle(Math.atan2(x, z) - heading);
  const t = Math.min(1, Math.max(0, (Math.abs(yaw) - 1.9) / 1.1));
  const visible = 1 - t * t * (3 - 2 * t);
  out.lookYaw = Math.max(-.6, Math.min(.6, yaw)) * visible;
  out.lookPitch = Math.max(-.28, Math.min(.24, Math.atan2(-y, horizontal))) * visible;
}
