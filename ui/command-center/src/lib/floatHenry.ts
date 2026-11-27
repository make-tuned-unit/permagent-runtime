/**
 * The floating Henry widget: pure policy so it is testable without a renderer.
 * When voice is live and Henry is not on screen (the owner left World, or the
 * main window is hidden / minimised) his full-body avatar floats in a small
 * transparent always-on-top window. The voice engine stays in VoiceHost; the
 * widget only mirrors it (lib/voiceHandoff).
 */
import type { PresencePhase } from './voicePresence';

export const FLOAT_LABEL = 'henry-float';
export const FLOAT_ENABLED_KEY = 'permagent.floatHenry';
export const FLOAT_MODE_KEY = 'permagent.floatHenry.mode';
export type FloatMode = 'off' | 'voice-only' | 'pinned';
export const FLOAT_POS_KEY = 'permagent.floatHenry.pos';

/** Window options for the widget. Never activates, never in the Dock. */
export const FLOAT_WINDOW = {
  width: 200,
  height: 260,
  transparent: true,
  decorations: false,
  alwaysOnTop: true,
  skipTaskbar: true,
  focus: false,
  focusable: false,
  acceptFirstMouse: true,
  shadow: false,
  resizable: false,
  visibleOnAllWorkspaces: true,
} as const;

export function floatEnabled(): boolean { return getFloatMode() !== 'off'; }
export function setFloatEnabled(on: boolean): void { setFloatMode(on ? 'voice-only' : 'off'); }
export function getFloatMode(): FloatMode {
  try {
    const mode = localStorage.getItem(FLOAT_MODE_KEY);
    if (mode === 'off' || mode === 'voice-only' || mode === 'pinned') return mode;
    // Migrate the existing boolean without changing prior opt-out/voice-only choices.
    return localStorage.getItem(FLOAT_ENABLED_KEY) === 'false' ? 'off' : 'voice-only';
  } catch { return 'voice-only'; }
}
export function setFloatMode(mode: FloatMode): void {
  try { localStorage.setItem(FLOAT_MODE_KEY, mode); localStorage.setItem(FLOAT_ENABLED_KEY, mode === 'off' ? 'false' : 'true'); } catch { /* private mode */ }
  if (typeof window !== 'undefined') window.dispatchEvent(new Event('permagent-float-setting'));
}

export function subscribeFloatMode(onChange: () => void): () => void {
  if (typeof window === 'undefined') return () => undefined;
  window.addEventListener('permagent-float-setting', onChange);
  window.addEventListener('storage', onChange);
  return () => { window.removeEventListener('permagent-float-setting', onChange); window.removeEventListener('storage', onChange); };
}

export interface FloatInputs {
  enabled: boolean;
  mode?: FloatMode;
  voiceLive: boolean;
  phase: PresencePhase;
  /** The main window is hidden or minimised (document.visibilityState). */
  windowHidden: boolean;
  /** Actual ForumView visibility, independent of seated conversation state. */
  worldVisible?: boolean;
  /** This live session has observed the World as its visible surface. */
  worldSession?: boolean;
}

/** Whether the widget should be on screen right now. */
export function shouldFloat(i: FloatInputs): boolean {
  if (!i.enabled) return false;
  // Pinned stays visible when idle and in other apps; World owns its own Henry.
  if (i.mode === 'pinned') return !i.worldVisible || i.windowHidden;
  if (!i.voiceLive) return false;
  // A live session that was started on the visible World follows actual World
  // visibility, including dock voice with no seated conversation. This avoids
  // guessing from workspace identity or floating unrelated voice sessions.
  if (i.worldSession) return !i.worldVisible || i.windowHidden;
  if (i.phase === 'returning') return false;
  return i.phase === 'away' || i.windowHidden;
}

/** Once a live session visits visible World, its later departures can float. */
export function observesWorldForVoiceSession(voiceLive: boolean, worldVisible: boolean): boolean {
  return voiceLive && worldVisible;
}

/** Serialize asynchronous native window transitions and reconcile stale opens. */
export function createFloatWindowController(ops: { open: () => Promise<void>; close: () => Promise<void>; active: (v: boolean) => void }) {
  let wanted = false;
  let opened = false;
  let queue = Promise.resolve();
  const reconcile = () => {
    const run = async () => {
      if (!wanted) {
        ops.active(false);
        try { await ops.close(); } catch { /* later desired state still gets a chance to recover */ }
        opened = false;
        return;
      }
      if (opened) { ops.active(true); return; }
      try {
        await ops.open();
        opened = true;
        if (wanted) ops.active(true);
        else {
          ops.active(false);
          try { await ops.close(); } catch { /* swallowed so a subsequent open can run */ }
          opened = false;
        }
      } catch { ops.active(false); }
    };
    // Keep the queue usable even if an injected/native operation rejects.
    queue = queue.then(run, run).catch(() => undefined);
    return queue;
  };
  return {
    setWanted(v: boolean) { wanted = v; return reconcile(); },
    // Effect cleanup makes the current owner unwanted, but StrictMode may
    // immediately set up the same component again; this controller is reusable.
    dispose() { wanted = false; return reconcile(); },
  };
}

// ── Position memory ─────────────────────────────────────────────────────────
export interface FloatPos { x: number; y: number }
export function loadFloatPos(): FloatPos | null {
  try {
    const p = JSON.parse(localStorage.getItem(FLOAT_POS_KEY) ?? 'null') as FloatPos | null;
    return p && Number.isFinite(p.x) && Number.isFinite(p.y) ? { x: p.x, y: p.y } : null;
  } catch { return null; }
}
export function saveFloatPos(p: FloatPos): void {
  try { localStorage.setItem(FLOAT_POS_KEY, JSON.stringify({ x: Math.round(p.x), y: Math.round(p.y) })); } catch { /* ignore */ }
}

// ── Frame policy: 30 fps while animating, nothing when idle ────────────────
export const FLOAT_FPS = 30;

/** Henry moves only while he listens (captures) or speaks. Hover, thinking and idle are still. */
export function floatAnimating(state: string | null, reduceMotion: boolean): boolean {
  if (reduceMotion) return false;
  return state === 'recording' || state === 'playing';
}

export function floatFrameDue(now: number, last: number): boolean {
  return now - last >= 1000 / FLOAT_FPS - 1;
}

/**
 * On-demand render loop. `setActive(true)` runs frames at <= FLOAT_FPS;
 * `setActive(false)` renders one settled still frame and cancels the rAF, so
 * an idle widget schedules no work at all.
 */
export function createFloatLoop(deps: {
  raf: (cb: (t: number) => void) => number;
  caf: (id: number) => void;
  render: (t: number) => void;
}) {
  let id: number | null = null;
  let last = -Infinity;
  const tick = (t: number) => {
    id = deps.raf(tick);
    if (!floatFrameDue(t, last)) return;
    last = t;
    deps.render(t);
  };
  return {
    setActive(active: boolean, now = 0) {
      if (active && id === null) { last = -Infinity; id = deps.raf(tick); }
      if (!active) {
        if (id !== null) { deps.caf(id); id = null; }
        deps.render(now); // one still frame
      }
    },
    isRunning: () => id !== null,
    dispose() { if (id !== null) { deps.caf(id); id = null; } },
  };
}

/** Voice-state ring: label and colour role for the pill's button. */
export function floatRing(state: string | null): 'listening' | 'thinking' | 'speaking' | 'idle' {
  if (state === 'recording' || state === 'ready') return 'listening';
  if (state === 'processing') return 'thinking';
  if (state === 'playing') return 'speaking';
  return 'idle';
}
