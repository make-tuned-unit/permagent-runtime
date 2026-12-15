/** Requester-only elapsed times. Never retain token IDs, text or peer identifiers. */
export interface SplitTiming {
  promptPositions: number;
  generatedTokens: number;
  activationPacketBytes: number;
  firstTokenMs: number | null;
  medianGapMs: number | null;
  p95GapMs: number | null;
  totalMs: number;
}

export class SplitTimer {
  private readonly start = performance.now();
  private readonly arrivals: number[] = [];
  private promptPositions = 0;
  private activationPacketBytes = 0;

  sent(bytes: number, prefillPositions: number) {
    this.activationPacketBytes += bytes;
    this.promptPositions += prefillPositions;
  }

  returned() { this.arrivals.push(performance.now() - this.start); }

  finish(generatedTokens: number): SplitTiming {
    // Rank 0 removes a final stop token before reporting its count.
    const visible = this.arrivals.slice(0, generatedTokens);
    const gaps = visible.slice(1).map((time, i) => time - visible[i]).sort((a, b) => a - b);
    const percentile = (q: number) => gaps.length ? gaps[Math.ceil(q * gaps.length) - 1] : null;
    return {
      promptPositions: this.promptPositions, generatedTokens,
      activationPacketBytes: this.activationPacketBytes,
      firstTokenMs: visible[0] ?? null,
      medianGapMs: percentile(0.5), p95GapMs: percentile(0.95),
      totalMs: performance.now() - this.start,
    };
  }
}
