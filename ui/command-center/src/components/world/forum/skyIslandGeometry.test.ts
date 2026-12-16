import { PerspectiveCamera, Vector3 } from 'three';
import { afterAll, expect, it } from 'vitest';
import { HABITAT_ARRIVAL, onHabitat } from './habitatLayout';
import { buildSkyIslands, dialPivot } from './skyIslandGeometry';

function assemble() {
  const steps = buildSkyIslands();
  let result = steps.next();
  while (!result.done) result = steps.next();
  return result.value;
}
const geometry = assemble();
afterAll(() => Object.values(geometry).forEach(g => g.dispose()));

it('bounds the three draws and keeps all geometry finite and inside its culling volume', () => {
  let triangles = 0;
  for (const g of Object.values(geometry)) {
    const { position, color, uv } = g.attributes;
    expect(position.count % 3).toBe(0);
    expect(color.count).toBe(position.count);
    expect(uv.count).toBe(position.count);
    triangles += position.count / 3;
    const p = new Vector3();
    let maxRadius = 0;
    for (let i = 0; i < position.count; i++) {
      p.fromBufferAttribute(position, i);
      maxRadius = Math.max(maxRadius, p.distanceTo(g.boundingSphere!.center));
    }
    expect(maxRadius).toBeLessThan(g.boundingSphere!.radius - .7);
    expect(color.array.every(Number.isFinite) && uv.array.every(Number.isFinite)).toBe(true);
  }
  expect(triangles).toBeLessThan(21000);
});

it.each(['armillary', 'observatory'] as const)('frames the volumetric %s off the walkable terraces', key => {
  const g = geometry[key];
  g.computeBoundingBox();
  expect(g.boundingBox!.getSize(new Vector3()).z).toBeGreaterThan(12);
  const { fov, position, target } = HABITAT_ARRIVAL;
  const camera = new PerspectiveCamera(fov, 1.32, .25, 6000);
  camera.position.set(...position);
  camera.lookAt(...target);
  camera.updateMatrixWorld();
  const p = new Vector3(), points = g.attributes.position;
  let maxNdc = 0, overlap = false;
  for (let i = 0; i < points.count; i++) {
    p.fromBufferAttribute(points, i);
    overlap ||= onHabitat(p.x, p.z, -2);
    p.project(camera);
    maxNdc = Math.max(maxNdc, Math.abs(p.x), Math.abs(p.y));
  }
  expect(overlap).toBe(false);
  expect(maxNdc).toBeLessThan(1);
});

it('isolates the two moving rings from the stone piers and keeps them above the floating cliff', () => {
  const { position, uv } = geometry.armillary.attributes;
  const counts = [0, 0, 0], center = new Vector3(...dialPivot), p = new Vector3();
  let farthest = 0, lowest = Infinity;
  for (let i = 0; i < position.count; i++) {
    const rotor = Math.floor(uv.getX(i) / 4);
    counts[rotor]++;
    if (!rotor) continue;
    p.fromBufferAttribute(position, i);
    farthest = Math.max(farthest, p.distanceTo(center));
    lowest = Math.min(lowest, p.y);
  }
  expect(counts.every(n => n > 200)).toBe(true);
  expect(farthest).toBeLessThan(10);
  expect(lowest).toBeGreaterThan(16);
});
