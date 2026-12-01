import { describe, expect, it } from 'vitest';
import { SPRING_TOKENS, type SpringName } from './agentMotionTokens';
import { createSpring, MAX_DT, omegaFor, settleSeconds, springParams, stepSpring } from './agentSprings';

const names = Object.keys(SPRING_TOKENS) as SpringName[];

/** Reference: RK4 on x'' = -2 zeta w x' - w^2 (x - goal), fine step. */
function rk4(x0: number, v0: number, goal: number, zeta: number, w: number, T: number) {
  let x = x0, v = v0; const h = 1e-4, a = (x: number, v: number) => -2 * zeta * w * v - w * w * (x - goal);
  for (let t = 0; t < T - 1e-12; t += h) {
    const k1x = v, k1v = a(x, v), k2x = v + h / 2 * k1v, k2v = a(x + h / 2 * k1x, v + h / 2 * k1v);
    const k3x = v + h / 2 * k2v, k3v = a(x + h / 2 * k2x, v + h / 2 * k2v), k4x = v + h * k3v, k4v = a(x + h * k3x, v + h * k3v);
    x += h / 6 * (k1x + 2 * k2x + 2 * k3x + k4x); v += h / 6 * (k1v + 2 * k2v + 2 * k3v + k4v);
  }
  return { x, v };
}

describe('closed-form springs', () => {
  it('pins every token pair to the design table (zeta, omega)', () => {
    const table: Record<SpringName, [number, number]> = { gaze: [1, 14.6], tilt: [1, 14.6], limb: [0.85, 11.6], worldBody: [1, 9.7], worldPlant: [1, 23.3], worldCloth: [0.35, 8.1] };
    for (const n of names) {
      const p = springParams(n);
      expect(p.zeta).toBe(table[n][0]);
      expect(p.omega).toBeGreaterThan(table[n][1] * 0.99); expect(p.omega).toBeLessThan(table[n][1] * 1.01);
    }
  });

  it('settles at the token time within 5% (decay envelope reaches 2%)', () => {
    for (const n of names) expect(Math.abs(settleSeconds(springParams(n)) * 1000 / SPRING_TOKENS[n].settleMs - 1)).toBeLessThan(0.05);
    expect(omegaFor({ zeta: 1, settleMs: 400 })).toBeCloseTo(5.8335 / 0.4, 6);
  });

  it('matches RK4 within 1e-4 for critical and underdamped springs', () => {
    for (const n of ['gaze', 'limb', 'worldCloth'] as const) {
      const p = springParams(n), s = { x: 0.3, v: -0.7 };
      for (let i = 0; i < 20; i++) stepSpring(s, 1, p, 0.05);
      const ref = rk4(0.3, -0.7, 1, p.zeta, p.omega, 1);
      expect(s.x).toBeCloseTo(ref.x, 4); expect(s.v).toBeCloseTo(ref.v, 3);
    }
  });

  it('reaches the same state at 30, 60 and 144 fps (frame-rate independent by construction)', () => {
    for (const n of ['gaze', 'limb', 'worldBody', 'worldCloth'] as const) {
      const ends = [30, 60, 144].map(fps => {
        const s = { x: 0, v: 0.4 }, p = springParams(n), dt = 1 / fps;
        // Stop before the rest snap so the comparison is on the pure dynamics.
        for (let i = 0; i < Math.round(0.5 * fps); i++) stepSpring(s, 1, p, dt);
        return s;
      });
      for (const e of ends) { expect(e.x).toBeCloseTo(ends[0].x, 9); expect(e.v).toBeCloseTo(ends[0].v, 8); }
    }
  });

  it('never overshoots when critically damped, from rest or with velocity toward the goal', () => {
    for (const n of names.filter(k => SPRING_TOKENS[k].zeta === 1)) {
      const s = { x: 0, v: 0 }, p = springParams(n); let max = 0;
      for (let i = 0; i < 400; i++) { stepSpring(s, 1, p, 1 / 144); max = Math.max(max, s.x); }
      expect(max).toBeLessThanOrEqual(1 + 1e-12);
    }
  });

  it('underdamped limb overshoots only slightly (snappy)', () => {
    const s = { x: 0, v: 0 }, p = springParams('limb'); let max = 0;
    for (let i = 0; i < 400; i++) { stepSpring(s, 1, p, 1 / 144); max = Math.max(max, s.x); }
    expect(max).toBeGreaterThan(1); expect(max).toBeLessThan(1.02);
  });

  it('snaps to the goal at rest and reports it, and a spring in motion is not at rest', () => {
    const s = createSpring(0), p = springParams('gaze'); let rested = -1;
    for (let i = 0; i < 300; i++) if (stepSpring(s, 1, p, 1 / 60) && rested < 0) rested = i;
    expect(rested).toBeGreaterThan(0); expect(s.x).toBe(1); expect(s.v).toBe(0);
    const moving = { x: 0.5, v: 3 }; expect(stepSpring(moving, 1, p, 1 / 60)).toBe(false);
    // 2% settle time, then the 1e-3 rest band: well inside 1.2 s for gaze.
    expect(rested / 60).toBeLessThan(1.2);
  });

  it('clamps dt to 0.1 s and ignores negative dt', () => {
    const a = { x: 0, v: 0 }, b = { x: 0, v: 0 }, p = springParams('gaze');
    stepSpring(a, 1, p, 5); stepSpring(b, 1, p, MAX_DT); expect(a).toEqual(b);
    const c = { x: 0.2, v: 0.1 }; stepSpring(c, 1, p, -1); expect(c).toEqual({ x: 0.2, v: 0.1 });
  });
});
