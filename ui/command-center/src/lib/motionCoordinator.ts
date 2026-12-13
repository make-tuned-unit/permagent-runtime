/**
 * motionCoordinator: admission control for the motion layer (live containers,
 * 2026-11-24). It never animates anything and never delays data; it answers
 * ONE question per signal: "may this play, and in which form?"
 *
 *  - concurrency: at most `maxSurfaces` containers in attention motion and
 *    `maxElements` moving or fading elements at once. A higher priority may
 *    preempt a lower one; otherwise the signal is quiet (the state it
 *    decorates is still shown, it just does not animate);
 *  - cooldown: one signal per surface per `cooldownMs`;
 *  - duplicates: a `key` (entity id + revision) plays once (bounded store);
 *  - pause: while hidden / unfocused nothing plays, and what plays is
 *    cancelled and settles on its final state;
 *  - preemption: user input cancels background choreography;
 *  - Reduce Motion: admitted as `reduced` (a fade of at most 150 ms, no
 *    travel); Reduce Transparency: `optical: false` (no highlight or strip).
 *
 * No React, no clock of its own: time comes from the caller's `now`, and
 * nothing here schedules a timer or a frame, so an idle coordinator is inert.
 * The one frame scheduler the layer needs (the cursor light) goes through
 * `scheduleFrame`, which counts, so the idle proof can attribute every rAF.
 */
import { surfaceMotion } from '../styles/tokens';

export type SignalKind = string;

export interface AdmitRequest {
  surfaceId: string;
  kind: SignalKind;
  /** Dedupe key: entity id and revision. Omit for signals with no identity. */
  key?: string;
  /** Higher wins capacity. Default 1. */
  priority?: number;
  /** Moving or fading elements this signal uses. Default 1. */
  elements?: number;
  /** Called when the signal is preempted or paused: settle on the final state. */
  cancel?: () => void;
}

export type AdmitResult =
  | { admitted: true; mode: 'full' | 'reduced'; optical: boolean; done: () => void }
  | { admitted: false; reason: 'duplicate' | 'cooldown' | 'capacity' | 'paused' };

export interface CoordinatorOptions {
  now?: () => number;
  reduceMotion?: () => boolean;
  reduceTransparency?: () => boolean;
  cooldownMs?: number;
  maxSurfaces?: number;
  maxElements?: number;
  /** Bound of the duplicate-key store. */
  keyLimit?: number;
}

interface Active { id: number; surfaceId: string; priority: number; elements: number; cancel?: () => void }

export interface CoordinatorStats {
  running: number;
  runningSurfaces: number;
  runningElements: number;
  paused: boolean;
  admitted: number;
  quiet: number;
  framesScheduled: number;
  framesPending: number;
}

export class MotionCoordinator {
  private readonly now: () => number;
  private readonly reduceMotion: () => boolean;
  private readonly reduceTransparency: () => boolean;
  private readonly cooldownMs: number;
  private readonly maxSurfaces: number;
  private readonly maxElements: number;
  private readonly keyLimit: number;
  private active: Active[] = [];
  private lastAdmit = new Map<string, number>();
  private keys: string[] = [];
  private paused = false;
  private nextId = 1;
  private admitted = 0;
  private quiet = 0;
  private frames = 0;
  private pendingFrames = new Set<number>();

  constructor(opts: CoordinatorOptions = {}) {
    this.now = opts.now ?? (() => Date.now());
    this.reduceMotion = opts.reduceMotion ?? (() => false);
    this.reduceTransparency = opts.reduceTransparency ?? (() => false);
    this.cooldownMs = opts.cooldownMs ?? surfaceMotion.signalCooldown;
    this.maxSurfaces = opts.maxSurfaces ?? surfaceMotion.maxActiveSurfaces;
    this.maxElements = opts.maxElements ?? surfaceMotion.maxAnimatedElements;
    this.keyLimit = opts.keyLimit ?? 256;
  }

  admit(req: AdmitRequest): AdmitResult {
    const refuse = (reason: 'duplicate' | 'cooldown' | 'capacity' | 'paused'): AdmitResult => {
      this.quiet++;
      return { admitted: false, reason };
    };
    if (this.paused) return refuse('paused');
    if (req.key !== undefined && this.keys.includes(req.key)) return refuse('duplicate');
    const t = this.now();
    const last = this.lastAdmit.get(req.surfaceId);
    if (last !== undefined && t - last < this.cooldownMs) return refuse('cooldown');

    const priority = req.priority ?? 1;
    // Reduced motion uses a single fading element, however rich the full form is.
    const reduced = this.reduceMotion();
    const elements = reduced ? 1 : Math.max(1, req.elements ?? 1);
    if (elements > this.maxElements) return refuse('capacity');

    // Make room by evicting strictly lower priorities, lowest first.
    while (!this.fits(req.surfaceId, elements)) {
      const victim = this.active
        .filter(a => a.priority < priority)
        .sort((a, b) => a.priority - b.priority || a.id - b.id)[0];
      if (!victim) return refuse('capacity');
      this.finish(victim.id, true);
    }

    const id = this.nextId++;
    this.active.push({ id, surfaceId: req.surfaceId, priority, elements, cancel: req.cancel });
    this.lastAdmit.set(req.surfaceId, t);
    if (req.key !== undefined) {
      this.keys.push(req.key);
      if (this.keys.length > this.keyLimit) this.keys.splice(0, this.keys.length - this.keyLimit);
    }
    if (this.lastAdmit.size > 512) {
      for (const [s, at] of this.lastAdmit) if (t - at >= this.cooldownMs && !this.active.some(a => a.surfaceId === s)) this.lastAdmit.delete(s);
    }
    this.admitted++;
    return {
      admitted: true,
      mode: reduced ? 'reduced' : 'full',
      optical: !this.reduceTransparency(),
      done: () => this.finish(id, false),
    };
  }

  private fits(surfaceId: string, elements: number): boolean {
    const surfaces = new Set(this.active.map(a => a.surfaceId));
    const sameSurface = surfaces.has(surfaceId);
    if (!sameSurface && surfaces.size >= this.maxSurfaces) return false;
    return this.active.reduce((n, a) => n + a.elements, 0) + elements <= this.maxElements;
  }

  private finish(id: number, cancelled: boolean) {
    const i = this.active.findIndex(a => a.id === id);
    if (i < 0) return;
    const [a] = this.active.splice(i, 1);
    if (cancelled) a.cancel?.();
  }

  /** The window is hidden or unfocused: cancel what plays, admit nothing. */
  setPaused(paused: boolean) {
    this.paused = paused;
    if (paused) this.cancelAll();
  }

  /** User input outranks background choreography. */
  preempt() {
    this.cancelAll();
  }

  private cancelAll() {
    for (const a of [...this.active]) this.finish(a.id, true);
  }

  isPaused() { return this.paused; }

  /** Forget everything (tests, and a new window). */
  reset() {
    this.cancelAll();
    this.lastAdmit.clear();
    this.keys = [];
    this.paused = false;
    this.admitted = 0;
    this.quiet = 0;
    this.frames = 0;
    this.pendingFrames.clear();
  }

  /** The ONE frame scheduler of the motion layer; counted for the idle proof. */
  scheduleFrame(cb: () => void): number {
    this.frames++;
    const raf = typeof requestAnimationFrame === 'function' ? requestAnimationFrame : (f: () => void) => setTimeout(f, 16) as unknown as number;
    const handle: number = raf(() => { this.pendingFrames.delete(handle); cb(); }) as number;
    this.pendingFrames.add(handle);
    return handle;
  }

  cancelFrame(handle: number) {
    if (typeof cancelAnimationFrame === 'function') cancelAnimationFrame(handle);
    this.pendingFrames.delete(handle);
  }

  stats(): CoordinatorStats {
    return {
      running: this.active.length,
      runningSurfaces: new Set(this.active.map(a => a.surfaceId)).size,
      runningElements: this.active.reduce((n, a) => n + a.elements, 0),
      paused: this.paused,
      admitted: this.admitted,
      quiet: this.quiet,
      framesScheduled: this.frames,
      framesPending: this.pendingFrames.size,
    };
  }
}
