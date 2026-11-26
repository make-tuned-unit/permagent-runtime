/** @vitest-environment jsdom */
import { expect, it, vi } from 'vitest';
import { createNavTimer } from './navTimer';

it('fires after the delay, and End cancels it', () => {
  vi.useFakeTimers();
  const t = createNavTimer(); const go = vi.fn();
  t.schedule(go, 120); vi.advanceTimersByTime(120);
  expect(go).toHaveBeenCalledTimes(1);
  t.schedule(go, 120); t.cancel(); vi.advanceTimersByTime(500);
  expect(go).toHaveBeenCalledTimes(1);
  vi.useRealTimers();
});
