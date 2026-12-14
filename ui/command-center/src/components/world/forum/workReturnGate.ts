/**
 * ~1 Hz gate for the live work-return retry. R3F resets clock.elapsedTime to 0 when the frameloop is toggled (panel
 * switch, tab hide), so a deadline kept in absolute clock time would stay blocked until the clock caught up: when the
 * clock goes backwards the gate rebases and allows the next try at once.
 */
export function workReturnDue(last: { current: number }, now: number): boolean {
  if (now < last.current) last.current = -Infinity;
  if (now - last.current < 1) return false;
  last.current = now;
  return true;
}
