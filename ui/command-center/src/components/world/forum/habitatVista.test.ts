import { expect, it } from 'vitest';
import { buildHeadlands, HABITAT_SUN_DIR } from './habitatVista';
import { SEA_LEVEL } from './gardenSea';

it('opens a channel through the headlands towards the low western sun', () => {
  expect(HABITAT_SUN_DIR.length()).toBeCloseTo(1, 6);
  expect(HABITAT_SUN_DIR.x).toBeLessThan(-.8);
  const terrain = buildHeadlands();
  const points = terrain.getAttribute('position');
  const bands = new Set<number>();
  let sunGap = 0;
  for (let i = 0; i < points.count; i++) {
    const x = points.getX(i), y = points.getY(i), z = points.getZ(i) + 16;
    const radius = Math.hypot(x,z);
    if (!(radius > 160 && radius < 530 && Number.isFinite(y))) throw new Error('Invalid coastal geometry');
    if (y > SEA_LEVEL + 2) bands.add(radius < 250 ? 1 : radius < 380 ? 2 : 3);
    if ((HABITAT_SUN_DIR.x * x + HABITAT_SUN_DIR.z * z) / radius > .995) {
      expect(y / radius).toBeLessThan(.025);
      sunGap++;
    }
  }
  expect(sunGap).toBeGreaterThan(0);
  expect(bands.size).toBe(3);
  expect(terrain.index!.count / 3).toBeLessThan(16000);
  terrain.dispose();
});
