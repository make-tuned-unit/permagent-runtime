import { expect, it, vi } from 'vitest';
import { FrontSide, Mesh, MeshBasicMaterial, PerspectiveCamera, Raycaster, RepeatWrapping, Vector2 } from 'three';
import { marineField } from './marineField';
import { SEA_LEVEL, seaGeometry } from './gardenSea';
import { gullGeometry } from './skyFlock';
import { habitatOverviewCamera } from './habitatLayout';
import { cascadeMaterial } from './cascadeMaterial';

it('keeps the sea below the walk surface and under every downward overview ray', () => {
  const geometry = seaGeometry();
  const water = new Mesh(geometry, new MeshBasicMaterial({ side: FrontSide }));
  const ray = new Raycaster();
  for (const aspect of [.25, .52, 1.6, 2.2]) {
    const view = habitatOverviewCamera(aspect);
    const camera = new PerspectiveCamera(view.fov, aspect, .25, 6000);
    camera.position.set(...view.position);
    camera.lookAt(...view.target);
    camera.updateMatrixWorld();
    for (const x of [-1,0,1]) for (const y of [-1,-.5,0]) {
      ray.setFromCamera(new Vector2(x, y), camera);
      const [hit] = ray.intersectObject(water);
      expect(hit.point.y).toBeCloseTo(SEA_LEVEL);
      expect(hit.distance).toBeLessThan(camera.far);
    }
  }
  expect(SEA_LEVEL + .3).toBeLessThan(0);
  expect(geometry.getAttribute('position').count).toBeLessThan(33000);
  geometry.dispose();
  water.material.dispose();
});

it('shares the field data without sharing texture lifetimes between renderers', () => {
  const weather = marineField(), t = { value: 3 };
  const falls = cascadeMaterial(t, false);
  const flow = falls.uniforms.wind.value;
  expect(flow).not.toBe(weather);
  expect(flow.image.data).toBe(weather.image.data);
  expect(weather.wrapS).toBe(RepeatWrapping);
  expect(weather.wrapT).toBe(RepeatWrapping);
  expect(weather.generateMipmaps).toBe(true);
  expect(falls.uniforms.uTime).toBe(t);
  const disposed = vi.spyOn(flow, 'dispose');
  const skyDisposed = vi.spyOn(weather, 'dispose');
  falls.dispose();
  expect(disposed).toHaveBeenCalledTimes(1);
  expect(skyDisposed).not.toHaveBeenCalled();
  weather.dispose();
});

it('keeps both flocks in one bounded geometry with a color for every vertex', () => {
  const birds = gullGeometry();
  expect(birds.isInstancedBufferGeometry).toBe(true);
  expect(birds.instanceCount).toBe(13);
  expect(birds.getAttribute('position').count).toBe(birds.getAttribute('color').count);
  expect(birds.getAttribute('position').count % 3).toBe(0);
  expect(birds.boundingSphere!.radius).toBeGreaterThan(60);
  birds.dispose();
});
