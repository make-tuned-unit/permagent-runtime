/**
 * windowActivity: ONE shared answer to "is anyone looking?" for the motion
 * layer (live containers, 2026-11-24).
 *
 * Active means the document is visible AND the window is key. Both facts are
 * already maintained elsewhere: `document.visibilityState`, and
 * `<html data-inactive>` from styles/windowFocus.ts (the Tauri window focus,
 * with DOM fallbacks). This module only OBSERVES them (an event and an
 * attribute observer: no timer, no rAF), so it costs nothing while nothing
 * changes. Native occlusion is not exposed to the webview; a covered but
 * visible window is treated as active (a gap, reported).
 *
 * Pausing is for decoration only. Agent execution, network mutations and
 * approval deadlines never read this.
 */

type Listener = (active: boolean) => void;

const listeners = new Set<Listener>();
let teardown: (() => void) | null = null;
let last: boolean | null = null;

export function readWindowActive(): boolean {
  if (typeof document === 'undefined') return true;
  if (document.visibilityState === 'hidden') return false;
  return document.documentElement.dataset.inactive !== 'true';
}

function emit() {
  const now = readWindowActive();
  if (now === last) return;
  last = now;
  for (const l of [...listeners]) l(now);
}

function start() {
  if (teardown || typeof document === 'undefined') return;
  last = readWindowActive();
  document.addEventListener('visibilitychange', emit);
  const mo = typeof MutationObserver === 'function' ? new MutationObserver(emit) : null;
  mo?.observe(document.documentElement, { attributes: true, attributeFilter: ['data-inactive'] });
  teardown = () => {
    document.removeEventListener('visibilitychange', emit);
    mo?.disconnect();
    teardown = null;
    last = null;
  };
}

/** Subscribe to active/inactive changes. The source attaches on the first subscriber and detaches with the last. */
export function subscribeWindowActivity(l: Listener): () => void {
  listeners.add(l);
  start();
  return () => {
    listeners.delete(l);
    if (listeners.size === 0) teardown?.();
  };
}
