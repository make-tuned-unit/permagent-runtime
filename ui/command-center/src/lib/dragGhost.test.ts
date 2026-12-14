import { describe, expect, it } from 'vitest';
import { createVelocityTracker, ghostPosition } from './dragGhost';
import { rubberBand } from './motion';

describe('ghostPosition (rules 6 and 10)', () => {
  const bounds = { w: 1000, h: 700 };
  const size = { w: 200, h: 40 };
  it('is exactly pointer + offset while inside the window', () => {
    expect(ghostPosition({ x: 300, y: 200 }, { x: -100, y: -20 }, size, bounds)).toEqual({ x: 200, y: 180 });
  });
  it('resists past the left/top edges: moves less than the pointer', () => {
    const p = ghostPosition({ x: -150, y: -60 }, { x: 0, y: 0 }, size, bounds);
    expect(p.x).toBeCloseTo(-rubberBand(150, 200), 6);
    expect(p.x).toBeGreaterThan(-150);
    expect(p.y).toBeGreaterThan(-60);
    expect(p.x).toBeLessThan(0);
  });
  it('resists past the right/bottom edges and never leaves by a full pointer distance', () => {
    const p = ghostPosition({ x: 1500, y: 900 }, { x: 0, y: 0 }, size, bounds);
    expect(p.x).toBeGreaterThan(800);
    expect(p.x).toBeLessThan(800 + 200);
    expect(p.y).toBeGreaterThan(660);
    expect(p.y).toBeLessThan(660 + 40);
  });
  it('is continuous at the edge', () => {
    const at = ghostPosition({ x: 800, y: 100 }, { x: 0, y: 0 }, size, bounds).x;
    const past = ghostPosition({ x: 801, y: 100 }, { x: 0, y: 0 }, size, bounds).x;
    expect(past - at).toBeGreaterThan(0);
    expect(past - at).toBeLessThanOrEqual(1);
  });
});

describe('createVelocityTracker (rule 9)', () => {
  it('is zero with fewer than two samples', () => {
    const t = createVelocityTracker();
    expect(t.velocity()).toEqual({ x: 0, y: 0 });
    t.push({ x: 0, y: 0 }, 0);
    expect(t.velocity()).toEqual({ x: 0, y: 0 });
  });
  it('is px/s from the last two samples, per axis', () => {
    const t = createVelocityTracker();
    t.push({ x: 0, y: 0 }, 0);
    t.push({ x: 10, y: -5 }, 20);
    t.push({ x: 30, y: -5 }, 40);
    expect(t.velocity(45)).toEqual({ x: 1000, y: 0 });
    t.reset();
    expect(t.velocity()).toEqual({ x: 0, y: 0 });
  });
});

describe('velocity staleness (rule 9)', () => {
  it('is zero when the pointer had stopped before release, and clamped when fast', () => {
    const t = createVelocityTracker();
    t.push({ x: 0, y: 0 }, 0);
    t.push({ x: 40, y: 0 }, 10);
    expect(t.velocity(20)).toEqual({ x: 4000, y: 0 });   // 4000 px/s: at the clamp
    expect(t.velocity(500)).toEqual({ x: 0, y: 0 });     // held still for 490 ms
    t.push({ x: 1000, y: 0 }, 11);
    expect(t.velocity(12).x).toBe(4000);                  // clamped
  });
});
