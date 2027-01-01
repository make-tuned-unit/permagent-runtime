import { expect, it, vi } from 'vitest';
import { SplitTimer } from './splitTiming';

it('excludes the stop token and measures nearest-rank gaps from acceptance', () => {
  const now = vi.spyOn(performance, 'now').mockReturnValue(100);
  try {
    const timer = new SplitTimer();
    timer.sent(1800, 1);
    for (const time of [140, 170, 180, 200, 400]) {
      now.mockReturnValue(time);
      timer.returned();
    }
    expect(timer.finish(4)).toEqual({
      firstTokenMs: 40, decodeTokensPerSecond: 50, totalMs: 300, medianGapMs: 20, p95GapMs: 30,
      generatedTokens: 4, promptPositions: 1, activationPacketBytes: 1800,
    });
    expect(timer.finish(1).medianGapMs).toBeNull();
    expect(timer.finish(1).decodeTokensPerSecond).toBeNull();
    expect(timer.finish(0).decodeTokensPerSecond).toBeNull();
    expect(timer.finish(0).firstTokenMs).toBeNull();
  } finally { now.mockRestore(); }
});
