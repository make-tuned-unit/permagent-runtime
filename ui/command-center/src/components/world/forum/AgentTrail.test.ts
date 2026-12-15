import { expect, it } from 'vitest';
import { gardenFogDensity } from './HabitatScene';
import { sampleTrail } from './AgentTrail';
import { gardenLightPositions } from './GardenLight';
import { habitatElevation, type Point3 } from './habitatLayout';

it('anchors route lights to the destination, across corners and changes in elevation', () => {
  const path: Point3[] = [[0, 0, -5], [0, 3.4, -15]];
  const dots = new Float32Array(192);
  const count = sampleTrail(dots, path, { x: -2, z: -5 });
  expect(count).toBe(42);
  for (let i = 0; i < count; ++i) {
    const [x, y, z] = dots.slice(i * 3, i * 3 + 3);
    expect(y).toBeCloseTo(habitatElevation(x, z) + .05, 4);
    expect(x === 0 || z === -5).toBe(true);
  }
  const previous = dots.slice();
  const fewer = sampleTrail(dots, path.slice(1), { x: 0, z: -8 });
  expect(fewer).toBeLessThan(count);
  expect(dots.slice(0, fewer * 3)).toEqual(previous.slice(0, fewer * 3));
  expect(sampleTrail(dots, [], { x: 0, z: 0 })).toBe(0);
  expect(sampleTrail(new Float32Array(6), path, { x: 0, z: 0 })).toBe(2);
});

it('keeps garden lights deterministic and bounded', () => {
  const lights = gardenLightPositions();
  expect(lights).toEqual(gardenLightPositions());
  expect(lights.length / 3).toBeLessThan(400);
  expect(lights.every(Number.isFinite)).toBe(true);
});

it.each([true, false])('preserves aerial perspective as overview pulls back (day %s)', day => {
  const depth = (d: number) => 1 - Math.exp(-((d * gardenFogDensity(day, d)) ** 2));
  expect(depth(22)).toBeGreaterThan(depth(3));
  expect(depth(80)).toBeCloseTo(depth(480));
  expect(depth(480)).toBeLessThan(.15);
});
