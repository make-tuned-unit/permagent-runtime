import { expect, it } from 'vitest';
import { agentFocusCamera } from './agentFocusCamera';

it.each([0, Math.PI / 2, Math.PI, -Math.PI / 2, 2.4])(
  'places the focus camera in front of the agent at heading %s', heading => {
    const at: [number, number, number] = [3, 1.5, -7];
    const frame = agentFocusCamera(at, heading, 2.05, 1);
    const dx = frame.position[0] - at[0], dz = frame.position[2] - at[2];
    expect(Math.hypot(dx, dz)).toBeCloseTo(5.1);
    const angularError = Math.atan2(Math.sin(Math.atan2(dx, dz) - heading - 0.38), Math.cos(Math.atan2(dx, dz) - heading - 0.38));
    expect(angularError).toBeCloseTo(0);
    expect(frame.position[1]).toBeCloseTo(3.55);
    expect(frame.target).toEqual([3, 2.5, -7]);
  },
);
