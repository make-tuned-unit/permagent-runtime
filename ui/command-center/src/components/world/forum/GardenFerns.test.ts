import { describe, expect, it } from 'vitest';
import { Matrix4, Vector3 } from 'three';
import { buildGardenFerns, fernFrond } from './GardenFerns';

describe('pinnate garden ferns', () => {
  it('cuts the silhouette into paired leaflets within the 48-triangle budget', () => {
    const g = fernFrond();
    try {
      const p = g.getAttribute('position');
      const points = Array.from({ length: p.count }, (_, i) => new Vector3().fromBufferAttribute(p, i));
      expect(g.index!.count / 3).toBe(48);
      expect(points.filter(v => v.x < -.10)).toHaveLength(5);
      expect(points.filter(v => v.x > .10)).toHaveLength(5);
      expect(Math.max(...points.map(v => v.z))).toBeCloseTo(.57);
      for (let i = 0; i < g.index!.count; i += 3) {
        const [a, b, c] = [0, 1, 2].map(j => points[g.index!.getX(i + j)]);
        expect(b.clone().sub(a).cross(c.clone().sub(a)).lengthSq()).toBeGreaterThan(1e-12);
      }
    } finally {
      g.dispose();
    }
  });

  it('keeps one instanced batch with fixed planter roots and no texture or alpha mask', () => {
    const { mesh, geometry, material, weather } = buildGardenFerns([
      { asset: 'fern', position: [4, .30, -3], scale: .7, heading: .64, supportY: .41 },
    ]);
    try {
      expect(mesh.count).toBe(15);
      expect(material.map).toBeNull();
      expect(material.alphaTest).toBe(0);
      const pose = new Matrix4();
      for (let i = 0; i < mesh.count; i++) {
        mesh.getMatrixAt(i, pose);
        expect(pose.elements[13]).toBeCloseTo(.404, 5);
      }
      weather.advance(.04, true, true);
      expect(weather.time.value).toBe(0);
      expect(weather.night.value).toBe(1);
    } finally {
      mesh.dispose();
      geometry.dispose();
      material.dispose();
    }
  });
});
