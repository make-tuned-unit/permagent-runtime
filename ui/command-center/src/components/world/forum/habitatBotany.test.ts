import { describe, expect, it } from 'vitest';
import { Color, Matrix4, ShaderLib, Vector3 } from 'three';
import { BotanicalBatches, botanicalMaterial, foldedLeaf, gardenWeather, hibiscus } from './habitatBotany';

describe('Habitat planting', () => {
  it('models the blade, fluted petals and raised stamens without alpha cutouts', () => {
    const blade = foldedLeaf(), bloom = hibiscus();
    try {
      for (const geometry of [blade, bloom]) {
        geometry.computeBoundingBox();
        const size = geometry.boundingBox!.getSize(new Vector3());
        expect(Math.min(size.x, size.y, size.z)).toBeGreaterThan(.23);
        const { position, normal, uv } = geometry.attributes;
        const normalAt = new Vector3();
        for (let i = 0; i < normal.count; i++) {
          expect(normalAt.fromBufferAttribute(normal, i).length()).toBeCloseTo(1, 4);
          if (position.getY(i) === 0) expect(uv.getY(i)).toBe(0);
        }
        expect(Math.max(...geometry.index!.array)).toBeLessThan(position.count);
      }
      expect(blade.index!.count / 3).toBeLessThanOrEqual(16);
      expect(bloom.index!.count / 3).toBeLessThan(250);
      expect(bloom.boundingBox!.max.y).toBeGreaterThan(.8);
    } finally {
      blade.dispose();
      bloom.dispose();
    }
  });

  it('keeps each stem anchored, batches by cell and preserves distinct hues', () => {
    const batches = new BotanicalBatches();
    for (const x of [1, 2, 13]) {
      batches.add(x < 12 ? 'west' : 'east', x, .7, 3, .4, .32, .4, x, .15, new Color(x / 20, .7, .5));
    }
    const geometry = foldedLeaf(), material = botanicalMaterial('leaf', gardenWeather());
    const meshes = [...batches.meshes(geometry, material)];
    try {
      expect(meshes.map(mesh => mesh.count)).toEqual([2, 1]);
      const matrix = new Matrix4();
      meshes[0].getMatrixAt(1, matrix);
      expect(new Vector3().applyMatrix4(matrix).distanceTo(new Vector3(2, .7, 3))).toBeLessThan(.0001);
      expect(meshes[0].instanceColor!.getX(0)).not.toBe(meshes[0].instanceColor!.getX(1));
    } finally {
      meshes.forEach(mesh => mesh.dispose());
      geometry.dispose();
      material.dispose();
    }
  });

  it('freezes wind in place while still responding to night lighting and caps resume steps', () => {
    const weather = gardenWeather();
    const materials = [botanicalMaterial('leaf', weather), botanicalMaterial('flower', weather)];
    try {
      for (const material of materials) {
        const shader = { ...ShaderLib.standard, uniforms: {} } as Parameters<typeof material.onBeforeCompile>[0];
        material.onBeforeCompile(shader, undefined as never);
        expect(material.map).toBeNull();
        expect(material.alphaTest).toBe(0);
        expect(shader.uniforms.gardenTime).toBe(weather.time);
        expect(shader.uniforms.gardenNight).toBe(weather.night);
        expect(shader.vertexShader).toContain('sway * objectNormal.yz');
        expect(shader.vertexShader).toContain('sway * transformed.yz');
      }
      weather.advance(.02, false, false);
      weather.advance(.03, true, true);
      expect(weather.time.value).toBe(.02);
      expect(weather.night.value).toBe(1);
      for (const delta of [Infinity, NaN, -1, 60]) weather.advance(delta, false, false);
      expect(weather.time.value).toBeCloseTo(.07);
      expect(weather.night.value).toBe(0);
    } finally {
      materials.forEach(material => material.dispose());
    }
  });
});
