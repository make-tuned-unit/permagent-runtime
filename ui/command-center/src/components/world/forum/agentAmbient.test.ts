// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { AmbientScheduler, getWorldAmbientCached, hashUnit, invalidateWorldAmbient, NEUTRAL_AMBIENT, type AmbientContext, type AmbientSample } from './agentAmbient';
import { AMBIENT } from './agentMotionTokens';
import { SHADOW_MOTION } from './shadowGovernor';
import { createAgentMotion, createSignals, stepAgentMotion } from './agentMotionState';

const DT = 1 / 30;
const ctx = (patch: Partial<AmbientContext> = {}): AmbientContext => ({ enabled: true, working: false, continuous: false, cameraDistance: 5, glanceEligible: true, ...patch });
const out = (): AmbientSample => ({ blink: 1, glanceYaw: 0, glanceEyes: 0, burstGain: 0, breath: 0, active: false });

describe('gentle idle', () => {
  it('hashUnit is deterministic and in [0, 1)', () => {
    expect(hashUnit(3, 4, 5)).toBe(hashUnit(3, 4, 5));
    for (let i = 0; i < 200; i++) { const u = hashUnit(i, 2); expect(u).toBeGreaterThanOrEqual(0); expect(u).toBeLessThan(1); }
  });

  it('off / reduced produce nothing', () => {
    const s = new AmbientScheduler(1), o = out();
    for (let t = 0; t < 120; t += 0.1) { s.sample(0, t, ctx({ enabled: false }), o); expect(o).toEqual(NEUTRAL_AMBIENT); }
    expect(s.glanceLog).toEqual([]);
  });

  it('glances are global, one at a time, 10-18 s apart, <= the capped yaw, then hold and return', () => {
    const s = new AmbientScheduler(7), o = out(), who: number[] = []; let maxYaw = 0, maxEyes = 0, overlap = 0;
    for (let t = 0; t < 600; t += DT) {
      let active = 0;
      for (let i = 0; i < 12; i++) { s.sample(i, t, ctx(), o); if (o.glanceYaw !== 0) { active++; maxYaw = Math.max(maxYaw, Math.abs(o.glanceYaw)); maxEyes = Math.max(maxEyes, Math.abs(o.glanceEyes)); if (!who.length || who[who.length - 1] !== i) who.push(i); } }
      overlap = Math.max(overlap, active);
    }
    expect(overlap).toBe(1); expect(maxEyes).toBeLessThanOrEqual(AMBIENT.glanceEyesM[1] + 1e-9); expect(maxYaw).toBeLessThanOrEqual(AMBIENT.glanceYaw[1] + 1e-9);
    const log = s.glanceLog; expect(log.length).toBeGreaterThan(25);
    for (let i = 1; i < log.length; i++) expect(log[i] - log[i - 1]).toBeGreaterThanOrEqual(AMBIENT.glanceEverySec[0] + AMBIENT.glanceHoldSec[0] - 0.2);
    expect(new Set(who).size).toBeGreaterThan(6); // spread over the cast, not stuck on one agent
  });

  it('never glances an agent that is working, attended or walking', () => {
    const s = new AmbientScheduler(3), o = out();
    for (let t = 0; t < 300; t += DT) { s.sample(0, t, ctx({ glanceEligible: false }), o); expect(o.glanceYaw).toBe(0); }
    expect(s.glanceLog).toEqual([]);
  });

  it('blinks every 3-7 s, only near the camera, and only the eyes change', () => {
    const s = new AmbientScheduler(5), o = out(); const starts: number[] = []; let prev = 1;
    for (let t = 0; t < 300; t += 1 / 60) { s.sample(2, t, ctx({ glanceEligible: false }), o); if (o.blink < 1 && prev === 1) starts.push(t); prev = o.blink; expect(o.blink).toBeGreaterThanOrEqual(AMBIENT.blinkClosed - 1e-9); }
    for (let i = 1; i < starts.length; i++) { expect(starts[i] - starts[i - 1]).toBeGreaterThan(AMBIENT.blinkEverySec[0] - 0.1); expect(starts[i] - starts[i - 1]).toBeLessThan(AMBIENT.blinkEverySec[1] + 0.5); }
    expect(starts.length).toBeGreaterThan(40);
    const far = new AmbientScheduler(5); let blinked = false;
    for (let t = 0; t < 120; t += 1 / 60) { far.sample(2, t, ctx({ cameraDistance: 40, glanceEligible: false }), o); if (o.blink < 1) blinked = true; }
    expect(blinked).toBe(false);
  });

  it('work rhythm comes in ONE shared 1.5 s window: N workers cost the burst time of one; selected or followed is continuous', () => {
    const run = (workers: number) => {
      const s = new AmbientScheduler(9), o = out(); let windowSeconds = 0, someBursting = 0; const perAgent: number[] = new Array(workers).fill(0);
      for (let t = 0; t < 240; t += DT) {
        let any = false;
        for (let i = 0; i < workers; i++) { s.sample(i, t, ctx({ working: true, glanceEligible: false }), o); if (o.burstGain > 0) { any = true; perAgent[i] += DT; } }
        if (any) windowSeconds += DT; someBursting += any ? 1 : 0;
      }
      return { windowSeconds, perAgent };
    };
    const one = run(1), twelve = run(12);
    expect(Math.abs(twelve.windowSeconds - one.windowSeconds)).toBeLessThan(2);
    for (const w of twelve.perAgent) expect(w).toBeCloseTo(twelve.windowSeconds, 0); // everyone shares the same window
    const duty = one.windowSeconds / 240; expect(duty).toBeGreaterThan(0.05); expect(duty).toBeLessThan(0.25);
    const c = new AmbientScheduler(9), o = out(); c.sample(0, 0, ctx({ working: true, continuous: true }), o); expect(o.burstGain).toBe(1);
  });

  it('agents far from the camera get no burst, and the window does not open for them', () => {
    const s = new AmbientScheduler(9), o = out(); let far = 0;
    for (let t = 0; t < 120; t += DT) { s.sample(0, t, ctx({ working: true, glanceEligible: false, cameraDistance: AMBIENT.nearCameraM + 1 }), o); far += o.burstGain; }
    expect(far).toBe(0);
    // First worker after a quiet spell still waits like it always did.
    let first = -1; for (let t = 200; t < 230 && first < 0; t += DT) { s.sample(0, t, ctx({ working: true, glanceEligible: false }), o); if (o.burstGain > 0) first = t - 200; }
    expect(first).toBeGreaterThanOrEqual(AMBIENT.burstFirstSec[0] - 0.1);
  });

  it('a clock that goes backwards (R3F resets elapsedTime on a frameloop toggle) rebases: ambient keeps running and an in-flight glance ends', () => {
    const s = new AmbientScheduler(5), o = out(); let t = 0, glancing = false;
    for (; t < 400 && !glancing; t += DT) { s.sample(0, t, ctx(), o); glancing = o.glanceYaw !== 0; }
    expect(glancing).toBe(true);
    // The reset: the clock starts over mid-glance.
    s.sample(0, 0.5, ctx(), o); expect(o.glanceYaw).toBe(0); expect(o.glanceEyes).toBe(0);
    const before = s.glanceTotal; let again = -1;
    for (let u = 0.5; u < 60 && again < 0; u += DT) { s.sample(0, u, ctx(), o); if (o.glanceYaw !== 0) again = u; }
    expect(again).toBeGreaterThanOrEqual(0.5 + AMBIENT.glanceEverySec[0] - 0.1); // a fresh interval from the NEW time, not a deadline from the old clock
    expect(s.glanceTotal).toBe(before + 1);
    // Blinks restart too (old absolute deadlines would stall them for minutes).
    const b = new AmbientScheduler(5); let blinked = false;
    for (let u = 0; u < 900; u += 1 / 60) b.sample(1, u, ctx({ glanceEligible: false }), o);
    for (let u = 0; u < 12 && !blinked; u += 1 / 60) { b.sample(1, u, ctx({ glanceEligible: false }), o); blinked = o.blink < 1; }
    expect(blinked).toBe(true);
  });

  it('a glance ends the moment its agent stops being eligible (selected, starts walking)', () => {
    const s = new AmbientScheduler(5), o = out(); let t = 0, glancing = false;
    for (; t < 400 && !glancing; t += DT) { s.sample(0, t, ctx(), o); glancing = o.glanceYaw !== 0; }
    expect(glancing).toBe(true);
    s.sample(0, t, ctx({ glanceEligible: false }), o); expect(o.glanceYaw).toBe(0); expect(o.glanceEyes).toBe(0);
    s.sample(0, t + DT, ctx(), o); expect(o.glanceYaw).toBe(0); // and it does not resume at once
  });

  it('glance targets come from the roster size, not a fixed 12', () => {
    const s = new AmbientScheduler(3), o = out(), who = new Set<number>();
    for (let t = 0; t < 1200; t += DT) for (let i = 0; i < 3; i++) { s.sample(i, t, ctx({ agentCount: 3 }), o); if (o.glanceYaw !== 0) who.add(i); }
    expect([...who].sort()).toEqual([0, 1, 2]);
    const solo = new AmbientScheduler(3); let n = 0;
    for (let t = 0; t < 400; t += DT) { solo.sample(0, t, ctx({ agentCount: 1 }), o); if (o.glanceYaw !== 0) { n++; break; } }
    expect(n).toBe(1); // a roster of one still glances (it was never picked when the target was drawn from 12)
  });

  it('bounds the glance log', () => {
    const s = new AmbientScheduler(2), o = out();
    for (let t = 0; t < 12000; t += 0.1) s.sample(0, t, ctx({ agentCount: 1 }), o);
    expect(s.glanceTotal).toBeGreaterThan(300); expect(s.glanceLog.length).toBeLessThanOrEqual(256);
  });

  it('breath is not activity (nothing renders it until S5)', () => {
    const s = new AmbientScheduler(1), o = out();
    for (let t = 0.3; t < 2; t += 0.1) { s.sample(0, t, ctx({ glanceEligible: false, cameraDistance: 99 }), o); expect(o.breath).not.toBe(0); expect(o.active).toBe(false); }
  });

  it('breath is a sub-centimetre garment offset only', () => {
    const s = new AmbientScheduler(1), o = out(); let max = 0;
    for (let t = 0; t < 40; t += 0.05) { s.sample(0, t, ctx(), o); max = Math.max(max, Math.abs(o.breath)); }
    expect(max).toBeLessThanOrEqual(0.01 + 1e-9); expect(max).toBeGreaterThan(0.005);
  });
});

describe('ambient amplitudes against the shadow-refresh floor', () => {
  it('moves no caster at all while idle: no root bob, and blink / breath touch only non-casters', () => {
    // Drive the whole layer for 5 minutes with 12 idle agents. Between glances every casting joint
    // (root dip and lean, head, arms, legs) must be EXACTLY constant: nothing for the governor to see.
    const sched = new AmbientScheduler(11), motions = Array.from({ length: 12 }, () => createAgentMotion()), sigs = Array.from({ length: 12 }, () => createSignals());
    const c = ctx(); let glancing = 0, observed = 0, maxDipSeen = 0;
    const ref = motions.map(() => null as null | string);
    for (let t = DT; t < 300; t += DT) {
      for (let i = 0; i < 12; i++) {
        const s = sigs[i]; s.t = t; sched.sample(i, t, c, s.ambient); const p = stepAgentMotion(motions[i], s, DT);
        maxDipSeen = Math.max(maxDipSeen, Math.abs(p.root.dip), Math.abs(p.root.lean), Math.abs(p.root.roll));
        if (s.ambient.glanceYaw !== 0 || p.head.yaw !== 0) { glancing++; ref[i] = null; continue; }
        const key = JSON.stringify([p.head, p.arms, p.legs, p.root.dip, p.root.lean]);
        if (ref[i] === null) ref[i] = key; else { expect(key).toBe(ref[i]); observed++; }
      }
    }
    expect(maxDipSeen).toBe(0); expect(observed).toBeGreaterThan(50000); expect(glancing).toBeGreaterThan(0);
  });

  it('keeps glances within the budget: rate and per-glance travel bounded by the governor floor', () => {
    // Governor facts (shadowGovernor.ts): nothing below ignore (4 mm); drift accumulates against the last map and
    // refreshes at <= 15 Hz while under half a texel. A glance moves the head's far point yaw * 0.6 m out and back
    // (measured: a 0.025 rad glance cost ~10 refreshes in the page). The eye shift moves a non-caster: free.
    const sched = new AmbientScheduler(21), o = out();
    for (let t = 0; t < 3600; t += 0.1) for (let i = 0; i < 12; i++) sched.sample(i, t, ctx(), o);
    const perSec = sched.glanceTotal / 3600, tipMetres = AMBIENT.glanceYaw[1] * AMBIENT.headLeverM;
    const worstRefreshesPerGlance = 2 * Math.ceil(tipMetres / SHADOW_MOTION.ignore);
    expect(perSec * worstRefreshesPerGlance).toBeLessThanOrEqual(0.5);
  });
});

describe('work bursts against the shadow governor (simulation)', () => {
  /** Typing agents at their desks for 10 minutes; counts sun-shadow refreshes per second with the governor's own rules. */
  function refreshesPerSecond(workers: number, gesture: 'type' | 'read' = 'type'): number {
    const sched = new AmbientScheduler(4), motions = Array.from({ length: workers }, () => createAgentMotion()), sigs = Array.from({ length: workers }, () => createSignals());
    const c = ctx({ working: true, glanceEligible: false }), LEVER = 0.6, texel = SHADOW_MOTION.fallbackTexel;
    const tip = (i: number, arm: number) => motions[i].pose.arms[arm].x * LEVER;
    const map = new Array(workers * 2).fill(0); let last = -Infinity, refreshes = 0;
    const step = 1 / 60, total = 600;
    for (let t = step; t < total; t += step) {
      let motion = 0;
      for (let i = 0; i < workers; i++) {
        const sg = sigs[i]; sg.t = t; sg.atDeskWorking = true; sg.workIntent = true; sg.live = true; sg.gesture = gesture;
        sched.sample(i, t, c, sg.ambient); stepAgentMotion(motions[i], sg, step);
        motion = Math.max(motion, Math.abs(tip(i, 0) - map[i * 2]), Math.abs(tip(i, 1) - map[i * 2 + 1]));
      }
      const interval = motion >= texel * .5 ? SHADOW_MOTION.strollIntervalMs : SHADOW_MOTION.microIntervalMs;
      if (t > 5 && (motion >= texel || (motion >= Math.min(SHADOW_MOTION.ignore, texel * .25) && t * 1000 - last >= interval))) {
        refreshes++; last = t * 1000; for (let i = 0; i < workers; i++) { map[i * 2] = tip(i, 0); map[i * 2 + 1] = tip(i, 1); }
      } else if (t <= 5) for (let i = 0; i < workers; i++) { map[i * 2] = tip(i, 0); map[i * 2 + 1] = tip(i, 1); }
    }
    return refreshes / (total - 5);
  }

  it('records the expected refreshes/s for 1 and 3 typing agents; a shared window keeps 3 near 1', () => {
    const one = refreshesPerSecond(1), three = refreshesPerSecond(3);
    // eslint-disable-next-line no-console
    console.log(`burst refreshes/s: 1 typing agent ${one.toFixed(3)}, 3 typing agents ${three.toFixed(3)}`);
    expect(one).toBeGreaterThan(0); expect(three).toBeLessThanOrEqual(one * 1.25);
    // Bounded by the 15 Hz micro rate over the shared window duty, never the multiplied per-agent cost.
    expect(three).toBeLessThan(15 * 1.5 / 8);
  });
});

describe('cached ambient switch', () => {
  afterEach(() => {
    localStorage.removeItem('permagent.world.ambient');
    localStorage.removeItem('permagent.world.ambientLevel');
    window.history.replaceState(null, '', '/');
    invalidateWorldAmbient();
    vi.restoreAllMocks();
  });
  it('does not touch storage every frame, and refreshes on a storage event, an invalidate and a URL change', () => {
    localStorage.removeItem('permagent.world.ambient'); invalidateWorldAmbient();
    const get = vi.spyOn(Storage.prototype, 'getItem');
    expect(getWorldAmbientCached()).toBe('lively');
    for (let i = 0; i < 100; i++) getWorldAmbientCached();
    expect(get.mock.calls.length).toBeLessThanOrEqual(2);
    localStorage.setItem('permagent.world.ambient', 'off');
    expect(getWorldAmbientCached()).toBe('lively');
    window.dispatchEvent(new StorageEvent('storage', { key: 'permagent.world.ambient' }));
    expect(getWorldAmbientCached()).toBe('off');
    localStorage.setItem('permagent.world.ambient', 'calm'); invalidateWorldAmbient();
    expect(getWorldAmbientCached()).toBe('calm');
    localStorage.removeItem('permagent.world.ambient');
    localStorage.setItem('permagent.world.ambientLevel', 'calm');
    window.dispatchEvent(new StorageEvent('storage', { key: 'permagent.world.ambientLevel' }));
    expect(getWorldAmbientCached()).toBe('calm');
    window.history.replaceState(null, '', '/?worldAmbient=off');
    expect(getWorldAmbientCached()).toBe('off');
  });
});
