/**
 * Gentle idle ("calm ambient, capped", design 4.3). Deterministic, seeded per
 * agent, and kept under what the sun-shadow governor reacts to:
 *
 *   no root bob      the old +-6 mm bob exceeded the governor's 4 mm floor
 *   blink            eyes do not cast, so it is free; every 3-7 s, near the camera only
 *   glance           ONE agent at a time, globally, every 10-18 s: the eyes dart (free) with a hint of head turn, then hold
 *                  (see AMBIENT.glanceYaw for why it is not the design's 0.10 rad head turn)
 *   work bursts      working agents hold the gesture pose; ONE global 1.5 s window every 8-14 s that every
 *                    working agent near the camera shares (so N workers cost the refresh time of one);
 *                    continuous only for the selected or followed agent
 *   breath           a garment offset only (consumed by S5), free
 *
 * `off` (and Reduce Motion) returns neutral values: nothing is generated.
 */
import { AMBIENT } from './agentMotionTokens';

export type WorldAmbient = 'lively' | 'calm' | 'off';
const STORAGE_KEY = 'permagent.world.ambient';
const LEVEL_STORAGE_KEY = 'permagent.world.ambientLevel';

function readWorldAmbient(): WorldAmbient {
  try {
    const q = new URLSearchParams(window.location.search).get('worldAmbient');
    if (q === 'off' || q === 'calm' || q === 'lively') return q;
    const s = window.localStorage.getItem(STORAGE_KEY);
    if (s === 'off' || s === 'calm' || s === 'lively') return s;
    const level = window.localStorage.getItem(LEVEL_STORAGE_KEY);
    if (level === 'calm' || level === 'lively') return level;
  } catch { /* storage unavailable */ }
  return 'lively';
}

/** The ambient switch, uncached: `?worldAmbient=off|calm|lively`, then localStorage, default lively. */
export function getWorldAmbient(): WorldAmbient { return readWorldAmbient(); }

let cachedAmbient: WorldAmbient = 'lively', cachedSearch: string | null = null, ambientDirty = true, listening = false;
/** Drop the cached switch value (a same-tab write does not fire `storage`; tests and a future settings toggle call this). */
export function invalidateWorldAmbient(): void { ambientDirty = true; }
function currentSearch(): string { try { return window.location.search; } catch { return ''; } }

/**
 * The ambient switch for per-frame callers. It re-reads URL and localStorage only when the query string changed, a
 * `storage` event arrived (another tab), or `invalidateWorldAmbient()` was called, not every frame.
 */
export function getWorldAmbientCached(): WorldAmbient {
  if (!listening && typeof window !== 'undefined') {
    listening = true;
    try {
      window.addEventListener('storage', e => {
        if (e.key === null || e.key === STORAGE_KEY || e.key === LEVEL_STORAGE_KEY) ambientDirty = true;
      });
    } catch { /* no window */ }
  }
  const search = currentSearch();
  if (ambientDirty || search !== cachedSearch) { cachedSearch = search; ambientDirty = false; cachedAmbient = readWorldAmbient(); }
  return cachedAmbient;
}

/** Deterministic hash to [0, 1). */
export function hashUnit(a: number, b = 0, c = 0): number {
  let h = Math.imul(a | 0, 0x9e3779b1) ^ Math.imul((b | 0) + 0x7f4a7c15, 0x85ebca6b) ^ Math.imul((c | 0) + 0x165667b1, 0xc2b2ae35);
  h ^= h >>> 15; h = Math.imul(h, 0x2c1b3c6d); h ^= h >>> 12; h = Math.imul(h, 0x297a2d39); h ^= h >>> 15;
  return (h >>> 0) / 4294967296;
}
const between = (range: readonly [number, number] | readonly number[], u: number) => range[0] + (range[1] - range[0]) * u;

export interface AmbientContext {
  /** Calm ambient is on and Reduce Motion is not. */
  enabled: boolean;
  /** Working at the desk (gesture pose held). */
  working: boolean;
  /** Selected or followed: the work rhythm runs continuously. */
  continuous: boolean;
  /** Camera distance (m). */
  cameraDistance: number;
  /** Free to glance: not working, not attended, not walking, not seated. */
  glanceEligible: boolean;
  /** Roster size (glance targets). Defaults to the agents seen so far. */
  agentCount?: number;
}
export interface AmbientSample {
  /** Eye height multiplier, 1 open. */
  blink: number;
  glanceYaw: number;
  /** Sideways eye shift (m) of the same glance. */
  glanceEyes: number;
  /** Work-rhythm multiplier 0..1. */
  burstGain: number;
  /** Garment breath (m). */
  breath: number;
  /** Any generator non-zero. */
  active: boolean;
}
export const NEUTRAL_AMBIENT: Readonly<AmbientSample> = { blink: 1, glanceYaw: 0, glanceEyes: 0, burstGain: 0, breath: 0, active: false };

interface AgentAmbient { nextBlink: number; blinkCount: number }

/** Bounds for the diagnostic log. */
const LOG_MAX = 256;

const smooth = (x: number) => { const t = Math.min(1, Math.max(0, x)); return t * t * (3 - 2 * t); };

export class AmbientScheduler {
  private agents: AgentAmbient[] = [];
  private nextGlanceAt: number;
  private glanceAgent = -1;
  private glanceEnd = 0;
  private glanceYaw = 0;
  private glanceEyes = 0;
  private glanceCount = 0;
  private target = -1;
  /** Global work-burst window (shared by every working agent near the camera). */
  private burstStart = 0;
  private burstEnd = -1;
  private nextBurstAt: number;
  private burstCount = 0;
  private lastT = -Infinity;
  private lastWorkerT = -Infinity;
  /** Latest glance start times (bounded to LOG_MAX), exposed for tests and the budget trace. */
  readonly glanceLog: number[] = [];
  /** Glances started in total (the log is bounded). */
  glanceTotal = 0;
  constructor(private readonly seed = 1) {
    this.nextGlanceAt = between(AMBIENT.glanceEverySec, hashUnit(seed, 7));
    this.nextBurstAt = between(AMBIENT.burstFirstSec, hashUnit(seed, 101));
  }

  /**
   * The clock went backwards (R3F resets clock.elapsedTime when the frameloop is toggled, e.g. on a panel switch):
   * absolute deadlines are meaningless, so start over from the new time. An in-flight glance ends here.
   */
  private rebase(t: number): void {
    this.agents.length = 0;
    this.glanceAgent = -1; this.target = -1; this.glanceYaw = 0; this.glanceEyes = 0; this.glanceEnd = 0;
    this.nextGlanceAt = t + between(AMBIENT.glanceEverySec, hashUnit(this.seed, 7, this.glanceCount));
    this.burstEnd = -1; this.lastWorkerT = -Infinity; this.nextBurstAt = t + between(AMBIENT.burstFirstSec, hashUnit(this.seed, 101, this.burstCount));
  }

  private agent(index: number, t: number): AgentAmbient {
    let a = this.agents[index];
    if (!a) {
      a = { nextBlink: t + between(AMBIENT.blinkEverySec, hashUnit(this.seed, index, 0)), blinkCount: 0 };
      this.agents[index] = a;
    }
    return a;
  }

  /** One agent, one frame. `out` is overwritten. */
  sample(index: number, t: number, ctx: AmbientContext, out: AmbientSample): AmbientSample {
    if (!ctx.enabled) return Object.assign(out, NEUTRAL_AMBIENT);
    if (t < this.lastT) this.rebase(t);
    this.lastT = t;
    const count = Math.max(1, ctx.agentCount ?? this.agents.length);
    const a = this.agent(index, t);
    // Blink: near the camera only, seeded per agent.
    let blink = 1;
    if (ctx.cameraDistance <= AMBIENT.nearCameraM) {
      if (t >= a.nextBlink) {
        const age = t - a.nextBlink;
        if (age < AMBIENT.blinkSec) blink = 1 - (1 - AMBIENT.blinkClosed) * Math.sin(Math.PI * age / AMBIENT.blinkSec);
        else { a.blinkCount++; a.nextBlink = t + between(AMBIENT.blinkEverySec, hashUnit(this.seed, index, a.blinkCount)); }
      }
    } else if (t >= a.nextBlink) a.nextBlink = t + between(AMBIENT.blinkEverySec, hashUnit(this.seed, index, a.blinkCount));
    // Glance: global, one at a time.
    let glanceYaw = 0, glanceEyes = 0;
    if (this.glanceAgent === index) {
      if (t >= this.glanceEnd || !ctx.glanceEligible) { this.glanceAgent = -1; this.nextGlanceAt = t + between(AMBIENT.glanceEverySec, hashUnit(this.seed, 11, this.glanceCount)); }
      else { glanceYaw = this.glanceYaw; glanceEyes = this.glanceEyes; }
    } else if (this.glanceAgent === -1 && t >= this.nextGlanceAt) {
      if (this.target < 0) this.target = Math.floor(hashUnit(this.seed, 13, this.glanceCount) * count);
      if (index === this.target) {
        if (ctx.glanceEligible) {
          this.glanceAgent = index; this.glanceCount++; this.glanceTotal++; this.target = -1;
          this.glanceEnd = t + between(AMBIENT.glanceHoldSec, hashUnit(this.seed, 17, this.glanceCount));
          const side = hashUnit(this.seed, 23, this.glanceCount) < 0.5 ? -1 : 1;
          this.glanceYaw = between(AMBIENT.glanceYaw, hashUnit(this.seed, 19, this.glanceCount)) * side;
          this.glanceEyes = between(AMBIENT.glanceEyesM, hashUnit(this.seed, 29, this.glanceCount)) * side;
          this.glanceLog.push(t); if (this.glanceLog.length > LOG_MAX) this.glanceLog.shift();
          glanceYaw = this.glanceYaw; glanceEyes = this.glanceEyes;
        } else this.target = (this.target + 1) % count;
      }
    }
    // Work bursts: one global window. It opens only when a working agent near the camera is there to use it.
    let burstGain = 0;
    if (ctx.working) {
      if (ctx.continuous) burstGain = 1;
      else if (ctx.cameraDistance <= AMBIENT.nearCameraM) {
        // First worker after a quiet spell: the first burst waits like it always did.
        if (t - this.lastWorkerT > 1) this.nextBurstAt = Math.max(this.nextBurstAt, t + between(AMBIENT.burstFirstSec, hashUnit(this.seed, 101, this.burstCount + 1)));
        this.lastWorkerT = t;
        if (this.burstEnd <= t && t >= this.nextBurstAt) {
          this.burstStart = t; this.burstEnd = t + AMBIENT.burstSec; this.burstCount++;
          this.nextBurstAt = this.burstEnd + between(AMBIENT.burstEverySec, hashUnit(this.seed, 200, this.burstCount));
        }
        if (this.burstEnd > t) {
          const age = t - this.burstStart;
          burstGain = smooth(age / AMBIENT.burstRampSec) * smooth((AMBIENT.burstSec - age) / AMBIENT.burstRampSec);
        }
      }
    }
    // Breath is a garment offset nothing renders until S5, so it does not count as activity (frame demand).
    const breath = AMBIENT.breathM * Math.sin(2 * Math.PI * AMBIENT.breathHz * t + index * 1.7);
    out.blink = blink; out.glanceYaw = glanceYaw; out.glanceEyes = glanceEyes; out.burstGain = burstGain; out.breath = breath;
    out.active = blink < 1 || glanceYaw !== 0 || glanceEyes !== 0 || burstGain > 0;
    return out;
  }
}

let shared: AmbientScheduler | null = null;
export function getAmbientScheduler(): AmbientScheduler { return shared ?? (shared = new AmbientScheduler(1)); }
export function resetAmbientScheduler(): void { shared = null; invalidateWorldAmbient(); }
