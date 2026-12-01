/**
 * Closed-form second-order springs (design 2.4). Exact for any dt, so a
 * spring reaches the same state at 30, 60 or 144 fps by construction. dt is
 * clamped to 0.1 s (as agentSpeech does), and a spring at rest is snapped so
 * the layer can report `settled`.
 */
import { SPRING_TOKENS, type SpringName, type SpringToken } from './agentMotionTokens';

export interface Spring { x: number; v: number }
export interface SpringParams { zeta: number; omega: number }

export const MAX_DT = 0.1;
/** Rest rule: closer than this to the target (rad or m) ... */
export const REST_POSITION = 1e-3;
/** ... and slower than this (per s). */
export const REST_VELOCITY = 1e-2;
/** The settle band: the decay envelope falls to 2%. */
const BAND = 0.02;
/** (1 + w t) e^(-w t) = 0.02 at w t = 5.8335. */
const CRITICAL_SETTLE = 5.8335;

/** Angular frequency for a token: its 2% settle time pins omega. */
export function omegaFor(token: SpringToken): number {
  const t = token.settleMs / 1000;
  if (token.zeta >= 1) return CRITICAL_SETTLE / t;
  return Math.log(1 / (BAND * Math.sqrt(1 - token.zeta * token.zeta))) / (token.zeta * t);
}

/** Time (s) at which the decay envelope of a spring falls to 2%. */
export function settleSeconds(p: SpringParams): number {
  if (p.zeta >= 1) return CRITICAL_SETTLE / p.omega;
  return Math.log(1 / (BAND * Math.sqrt(1 - p.zeta * p.zeta))) / (p.zeta * p.omega);
}

const cache = new Map<SpringName, SpringParams>();
export function springParams(name: SpringName): SpringParams {
  let p = cache.get(name);
  if (!p) { const token = SPRING_TOKENS[name]; p = { zeta: token.zeta, omega: omegaFor(token) }; cache.set(name, p); }
  return p;
}

export const createSpring = (x = 0): Spring => ({ x, v: 0 });

/** Advance one spring toward `goal`. Returns true when it is at rest on the goal. */
export function stepSpring(s: Spring, goal: number, p: SpringParams, rawDt: number): boolean {
  // A NaN or Infinity anywhere would poison the spring for good: recover onto the goal (or hold if the goal is bad).
  if (!Number.isFinite(s.x) || !Number.isFinite(s.v)) { s.x = Number.isFinite(goal) ? goal : 0; s.v = 0; }
  if (!Number.isFinite(goal)) return true;
  const dt = Math.min(Math.max(rawDt, 0), MAX_DT);
  if (dt > 0) {
    const y = s.x - goal, w = p.omega;
    if (p.zeta >= 1) {
      const e = Math.exp(-w * dt), k = s.v + w * y;
      s.x = goal + (y + k * dt) * e;
      s.v = (s.v - w * k * dt) * e;
    } else {
      const zw = p.zeta * w, wd = w * Math.sqrt(1 - p.zeta * p.zeta), e = Math.exp(-zw * dt);
      const c = Math.cos(wd * dt), n = Math.sin(wd * dt), b = (s.v + zw * y) / wd;
      s.x = goal + e * (y * c + b * n);
      s.v = e * (s.v * c - ((zw * s.v + w * w * y) / wd) * n);
    }
  }
  if (Math.abs(s.x - goal) < REST_POSITION && Math.abs(s.v) < REST_VELOCITY) { s.x = goal; s.v = 0; return true; }
  return false;
}
