/**
 * Measurement only (World Phase 1 S1): process-wide counts of the sun-shadow governor's decisions. `decisions` is the
 * number of main renders it looked at, `refreshes` the number of those that re-rendered the shadow map, so the
 * refresh duty is refreshes / decisions over any window. Written by forum/shadowGovernor, read by shared/perf
 * (__worldPerf). Nothing in the app reads these to decide anything.
 */
export const shadowRefreshStats = { refreshes: 0, decisions: 0 };
export function resetShadowRefreshStats() { shadowRefreshStats.refreshes = 0; shadowRefreshStats.decisions = 0; }

/** Why each refresh happened (forced, structure, motion, interval), process-wide, for receipts. Separate from the
 * counters above so their shape stays fixed. */
export const shadowRefreshReasons = { forced: 0, structure: 0, motion: 0, interval: 0 };
export function resetShadowRefreshReasons() { shadowRefreshReasons.forced = 0; shadowRefreshReasons.structure = 0; shadowRefreshReasons.motion = 0; shadowRefreshReasons.interval = 0; }
