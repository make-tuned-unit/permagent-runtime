/** Henry's float-off and return as pure curves (transform and opacity only). */
export const DEPART_MS = 280;
export const RETURN_MS = 250;
export const FADE_MS = 150;
export const NAV_OVERLAP_MS = 120;
export const FLOAT_RISE_M = 1.2;
export const FLOAT_DRIFT_M = 1.6;

export interface HenryFrame { x: number; y: number; scale: number; opacity: number }

const clamp01 = (v: number) => Math.min(1, Math.max(0, v));
const easeOut = (t: number) => 1 - (1 - t) ** 3;

/** 0 = seated, 1 = fully away. */
export function departureFrame(elapsedMs: number, direction: 'left' | 'right', fadeOnly: boolean): HenryFrame {
  const dur = fadeOnly ? FADE_MS : DEPART_MS;
  const p = easeOut(clamp01(elapsedMs / dur));
  const sign = direction === 'right' ? 1 : -1;
  return fadeOnly
    ? { x: 0, y: 0, scale: 1, opacity: 1 - p }
    : { x: sign * FLOAT_DRIFT_M * p, y: FLOAT_RISE_M * p, scale: 1 - 0.02 * p, opacity: 1 - p };
}

/** Return mirrors the departure edge: 0.97 -> 1 plus opacity. */
export function returnFrame(elapsedMs: number, direction: 'left' | 'right', fadeOnly: boolean): HenryFrame {
  const p = easeOut(clamp01(elapsedMs / (fadeOnly ? FADE_MS : RETURN_MS)));
  const sign = direction === 'right' ? 1 : -1;
  return fadeOnly
    ? { x: 0, y: 0, scale: 1, opacity: p }
    : { x: sign * FLOAT_DRIFT_M * (1 - p) + 0, y: FLOAT_RISE_M * (1 - p), scale: 0.97 + 0.03 * p, opacity: p };
}

export function reducedMotion(): boolean {
  try {
    return window.matchMedia('(prefers-reduced-motion: reduce)').matches
      || document.documentElement.getAttribute('data-reduce-motion') === 'true';
  } catch { return false; }
}
