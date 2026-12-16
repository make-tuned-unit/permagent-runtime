import { describe, expect, it } from 'vitest';
import { createAgentContacts } from './agentContacts';
import { habitatElevation } from './habitatLayout';

describe('receivers under moving agents', () => {
  it('batches the twelve agents, leaves unmoved feet alone and retains adjacent patches', () => {
    const {geometry, align} = createAgentContacts(12);
    const p = geometry.getAttribute('position');
    expect(geometry.index!.count / 3).toBeLessThan(900);
    expect(geometry.groups).toHaveLength(0);
    align(0, 2, 0, 3, 0);
    const first = p.array.slice(0, p.count * 3 / 12);
    const before = geometry.attributes.position;
    if (!('version' in before)) throw new Error('Expected a single position buffer');
    const version = before.version;
    align(0, 2, 0, 3, 0);
    expect(before.version).toBe(version);
    align(11, 2, 0, 4, 1);
    expect(before.version).toBe(version + 1);
    expect(p.array.slice(0, first.length)).toEqual(first);
    geometry.dispose();
  });

  it.each([[0,-10, .52],[1.5,-1.25,1.1],[6.55,-3.1,-.3],[-1.1,3.1,1.4]])(
    'conforms to the terrace, ramps and bridge lips at (%i, %i)', (x,z,yaw) => {
      const {geometry, align} = createAgentContacts(1);
      align(0,x,habitatElevation(x,z),z,yaw);
      const p = geometry.getAttribute('position');
      for (let i = 0; i < p.count; i++) {
        // The top of the bridge, extended laterally at its narrow rail.
        expect(p.getY(i)).toBeCloseTo(habitatElevation(p.getX(i),z < -1 && z > -3.2 ? z : p.getZ(i)) + .012, 5);
      }
      geometry.dispose();
    });
});
