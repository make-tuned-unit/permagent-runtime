import { describe, expect, it } from 'vitest';
import { workReturnDue } from './workReturnGate';

describe('work-return retry gate', () => {
  it('allows at most one try per second', () => {
    const last = { current: 0 }; let n = 0;
    for (let t = 1; t < 10; t += 1 / 60) if (workReturnDue(last, t)) n++;
    expect(n).toBeGreaterThanOrEqual(8); expect(n).toBeLessThanOrEqual(9);
  });
  it('after a clock reset to 0 it retries at once instead of waiting for the clock to catch up', () => {
    const last = { current: 0 }; expect(workReturnDue(last, 500)).toBe(true);
    expect(workReturnDue(last, 0.02)).toBe(true); // clock reset: not blocked until t = 501
    expect(workReturnDue(last, 0.5)).toBe(false); expect(workReturnDue(last, 1.1)).toBe(true);
  });
});
