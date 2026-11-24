import { describe, expect, it } from 'vitest';
import { heroSparkPoints } from './GrowHero';

describe('heroSparkPoints', () => {
  it('needs two points', () => {
    expect(heroSparkPoints([])).toEqual([]);
    expect(heroSparkPoints([3])).toEqual([]);
  });
  it('puts the max at the top and the min at the bottom, left to right', () => {
    const p = heroSparkPoints([1, 5, 3]);
    expect(p[1].y).toBeLessThan(p[2].y);
    expect(p[2].y).toBeLessThan(p[0].y);
    expect(p[0].x).toBeLessThan(p[2].x);
  });
  it('a flat series does not divide by zero', () => {
    expect(heroSparkPoints([2, 2, 2]).every((q) => Number.isFinite(q.y))).toBe(true);
  });
});
