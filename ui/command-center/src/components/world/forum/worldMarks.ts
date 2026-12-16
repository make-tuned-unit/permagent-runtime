/** Cheap User Timing marks for World startup (`world:*`). Each name is marked once per page, so a
 * profile run (and the app's own devtools) can read when each piece of the scene became ready. */
export function worldMark(name: string, detail?: Record<string, unknown>) {
  try {
    const full = `world:${name}`;
    if (performance.getEntriesByName(full, 'mark').length === 0) performance.mark(full, detail ? { detail } : undefined);
  } catch { /* performance marks are best-effort */ }
}
