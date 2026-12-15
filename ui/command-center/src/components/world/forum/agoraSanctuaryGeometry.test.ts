import { afterAll, expect, it } from 'vitest';
import { DoubleSide, Mesh, MeshBasicMaterial, Raycaster, Vector3 } from 'three';
import { MESH_GATE } from './meshPortal';
import { buildAgoraSanctuary } from './agoraSanctuaryGeometry';

const g = buildAgoraSanctuary();
const court = new Mesh(g,new MeshBasicMaterial({side:DoubleSide}));
afterAll(() => { g.dispose(); court.material.dispose(); });

it('keeps the entire staircase and clear floor at their collision heights', () => {
  const height = (x: number,z: number) =>
    new Raycaster(new Vector3(x,2,z),new Vector3(0,-1,0)).intersectObject(court)[0]?.point.y;
  const { radii, top } = MESH_GATE.dais;
  expect(height(0,-7.5)).toBeCloseTo(0);
  expect(height(3.2,MESH_GATE.exedra.offset+2.2)).toBeCloseTo(0);
  for (let i=0; i<radii.length; i++) {
    const radius = (radii[i]+(radii[i+1]??0))/2;
    expect(height(radius,0)).toBeCloseTo((i+1)*top/3);
    expect(height(radii[i]-.03,0)).toBeCloseTo((i+1)*top/3);
  }
});

it('keeps the gate, table and peer position in direct view from entry', () => {
  const eye = new Vector3(0,2.5,-14);
  for(const point of [[0,1,-7.5],[0,MESH_GATE.center[1],0],[3.2,1.45,10.2],[0,3.05,13.9]]) {
    const direction = new Vector3(...point).sub(eye);
    const distance = direction.length();
    const ray = new Raycaster(eye,direction.normalize(),0,distance);
    expect(ray.intersectObject(court)).toHaveLength(0);
  }
});

it('batches the architecture without adding an object per stone or lamp', () => {
  const { position, uv } = g.attributes;
  expect(position.count).toBeLessThan(65535);
  expect(position.count).toBe(uv.count);
  expect(g.index!.count/3).toBeLessThan(18000);
  expect(position.array.every(Number.isFinite)).toBe(true);
  expect(g.index!.array.every(i=>i<position.count)).toBe(true);
});
