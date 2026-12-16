import { Mesh, Raycaster, Vector3 } from 'three';
import { afterAll, expect, it } from 'vitest';
import { habitatAgentCamera } from './habitatAgentCamera';
import { HABITAT_STATIONS, habitatCollisionSource, habitatElevation } from './habitatLayout';

const world = habitatCollisionSource();
afterAll(() => world.traverse(o => {
  if (o instanceof Mesh) { o.geometry.dispose(); o.material.dispose(); }
}));

it.each(HABITAT_STATIONS)('has a clear sightline to $id at their workstation', ({ id, position, heading }) => {
  const [x, y, z] = position;
  const p = { x, y, z, heading };
  const camera = habitatAgentCamera(id, p), eye = new Vector3(), target = new Vector3();
  camera.place(p, eye, target);
  expect(target.toArray()).toEqual([x, y + 1, z]);
  expect(eye.y - habitatElevation(eye.x, eye.z)).toBeGreaterThan(.79);
  const direction = eye.clone().sub(target);
  expect(direction.length()).toBeGreaterThan(2);
  const sight = new Raycaster(target, direction.clone().normalize(), 0, direction.length() + .25);
  expect(sight.intersectObject(world).map(hit => hit.object.name)).toEqual([]);
});

it('pulls in at the archive and eases back out after leaving it', () => {
  const p = { x: -10, y: 3.4, z: -15, heading: Math.PI };
  const camera = habitatAgentCamera('librarian', p), eye = new Vector3(), target = new Vector3();
  camera.place(p, eye, target);
  const full = eye.distanceTo(target);
  p.z = -19;
  camera.place(p, eye, target, .016);
  const inside = eye.distanceTo(target);
  expect(inside).toBeLessThan(full);
  p.z = -15;
  camera.place(p, eye, target, .016);
  expect(eye.distanceTo(target)).toBeGreaterThan(inside);
  expect(eye.distanceTo(target)).toBeLessThan(full);
  camera.place(p, eye, target, 2);
  expect(eye.distanceTo(target)).toBeCloseTo(full);
});
