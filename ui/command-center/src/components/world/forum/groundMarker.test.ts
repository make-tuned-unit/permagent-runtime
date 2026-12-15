import { type BufferAttribute, Group, Mesh, MeshBasicMaterial, PlaneGeometry, RingGeometry, Vector3 } from 'three';
import { expect, it } from 'vitest';
import { createGroundMarker } from './groundMarker';
import { habitatElevation } from './habitatLayout';

it.each([
  ['terrace slope', -3, -11, Math.PI / 3],
  ['upper seam', 3, -13.9, .12],
  ['bridge incline', 1.4, -2.2, -2],
  ['bridge crest', 6, -2.2, 1.05],
] as const)('keeps the heading dial and destination ring on the %s', (_, x, z, yaw) => {
  const host = new Group();
  const marker = createGroundMarker();
  for (const geometry of [new PlaneGeometry(1.28, 1.28, 16, 16), new RingGeometry(.26, .29, 40)]) {
    const mesh = marker.current = new Mesh(geometry, new MeshBasicMaterial());
    host.add(mesh);
    host.position.set(x, habitatElevation(x, z), z);
    host.rotation.y = yaw;
    mesh.rotation.x = -Math.PI / 2;
    mesh.position.y = .028;
    host.updateMatrixWorld();
    const positions = geometry.getAttribute('position');
    const original = positions.clone();
    marker.align(x, z, yaw);
    const point = new Vector3();
    let worst = 0;
    for (let i = 0; i < positions.count; i++) {
      point.fromBufferAttribute(positions, i).applyMatrix4(mesh.matrixWorld);
      worst = Math.max(worst, Math.abs(point.y - habitatElevation(point.x, point.z) - .028));
    }
    expect(worst).toBeLessThan(1e-6);
    marker.align(0, 0, yaw);
    expect(positions.array).toEqual(original.array);
    geometry.dispose();
    mesh.material.dispose();
  }
});

it('leaves the GPU buffer alone on flat paving and while stationary', () => {
  const marker = createGroundMarker();
  const mesh = marker.current = new Mesh(new PlaneGeometry(1.28, 1.28, 16, 16), new MeshBasicMaterial());
  const positions = mesh.geometry.attributes.position as BufferAttribute;
  marker.align(0, 0);
  marker.align(.5, 0, .9);
  expect(positions.version).toBe(0);
  marker.align(1.5, -2.2);
  marker.align(1.5, -2.2);
  expect(positions.version).toBe(1);
  mesh.geometry.dispose();
  mesh.material.dispose();
});
