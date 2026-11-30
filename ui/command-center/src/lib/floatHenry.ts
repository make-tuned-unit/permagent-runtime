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
export interface FloatPos { x: number; y: number; scaleFactor?: number }
/** Shape returned by Tauri's availableMonitors(). Coordinates and sizes are physical pixels. */
export interface FloatMonitor {
  position: { x: number; y: number };
  size: { width: number; height: number };
  workArea: { position: { x: number; y: number }; size: { width: number; height: number } };
  scaleFactor: number;
}
export interface FloatPlacement { x: number; y: number; monitor: FloatMonitor }

/**
 * Tauri's window builder accepts logical desktop coordinates, while moved
 * events and monitor rectangles are physical. On macOS each monitor reports
 * physical geometry at its own backing scale, so convert each candidate with
 * that monitor's factor before comparing global desktop coordinates.
 */
export function placeFloatWindow(
  savedPhysical: FloatPos | null,
  monitors: readonly FloatMonitor[],
  activeMonitor: FloatMonitor | null,
  width = FLOAT_WINDOW.width,
  height = FLOAT_WINDOW.height,
  initialLogical?: FloatPos,
): FloatPlacement | null {
  if (!monitors.length) return null;
  const logicalRect = (m: FloatMonitor, rect = { position: m.position, size: m.size }) => ({
    x: rect.position.x / m.scaleFactor,
    y: rect.position.y / m.scaleFactor,
    width: rect.size.width / m.scaleFactor,
    height: rect.size.height / m.scaleFactor,
  });
  const savedMatches = savedPhysical
    ? monitors.filter(m => {
      if (!(m.scaleFactor > 0)) return false;
      if (savedPhysical.scaleFactor && Math.abs(m.scaleFactor - savedPhysical.scaleFactor) > 0.001) return false;
      const r = logicalRect(m);
      const x = savedPhysical.x / m.scaleFactor;
      const y = savedPhysical.y / m.scaleFactor;
      return x < r.x + r.width && x + width > r.x && y < r.y + r.height && y + height > r.y;
    })
    : undefined;
  let target = savedMatches?.[0];
  // If a saved point no longer has a display, or is wholly off-screen, use
  // the active main window's display first. This also handles old positions
  // from unplugged monitors. Fall back to the runtime's first monitor only if
  // the current main window has no monitor association.
  // Legacy records lack a scale factor. If their physical point is ambiguous
  // across overlapping per-display pixel coordinate spaces, prefer the main
  // window's current display when it is one of the plausible matches.
  if (savedPhysical && !savedPhysical.scaleFactor && (savedMatches?.length ?? 0) > 1) {
    const activeMatch = activeMonitor && savedMatches?.find(m => m.position.x === activeMonitor.position.x && m.position.y === activeMonitor.position.y && m.scaleFactor === activeMonitor.scaleFactor);
    if (activeMatch) target = activeMatch;
  }
  target ??= activeMonitor
    ? monitors.find(m => m.position.x === activeMonitor.position.x && m.position.y === activeMonitor.position.y && m.scaleFactor === activeMonitor.scaleFactor)
    : undefined;
  target ??= monitors[0];
  const work = logicalRect(target, target.workArea);
  const savedFits = !!savedPhysical && (savedMatches?.length ?? 0) > 0;
  const wanted = savedPhysical && savedFits
    ? { x: savedPhysical.x / (savedPhysical.scaleFactor ?? target.scaleFactor), y: savedPhysical.y / (savedPhysical.scaleFactor ?? target.scaleFactor) }
    : initialLogical ?? { x: work.x + work.width - width - 32, y: work.y + work.height - height - 32 };
  const clamp = (requested: number, origin: number, areaSize: number, windowSize: number) =>
    areaSize <= windowSize ? origin : Math.min(Math.max(requested, origin), origin + areaSize - windowSize);
  return {
    monitor: target,
    x: Math.round(clamp(wanted.x, work.x, work.width, width)),
    y: Math.round(clamp(wanted.y, work.y, work.height, height)),
  };
}
export function loadFloatPos(): FloatPos | null {
  try {
    const p = JSON.parse(localStorage.getItem(FLOAT_POS_KEY) ?? 'null') as FloatPos | null;
    return p && Number.isFinite(p.x) && Number.isFinite(p.y)
      ? { x: p.x, y: p.y, ...(typeof p.scaleFactor === 'number' && Number.isFinite(p.scaleFactor) && p.scaleFactor > 0 ? { scaleFactor: p.scaleFactor } : {}) }
      : null;
  } catch { return null; }
}
export function saveFloatPos(p: FloatPos, scaleFactor?: number): void {
  try {
    localStorage.setItem(FLOAT_POS_KEY, JSON.stringify({
      x: Math.round(p.x), y: Math.round(p.y),
      ...(Number.isFinite(scaleFactor) && scaleFactor! > 0 ? { scaleFactor } : {}),
    }));
  } catch { /* ignore */ }
}

/** Keep async position samples ordered with move/scale events and suppress post-unmount writes. */
export function createFloatPositionTracker(ops: {
  read: () => Promise<{ position: FloatPos; scaleFactor: number }>;
  save: (position: FloatPos, scaleFactor?: number) => void;
}) {
  let latest = 0;
  let disposed = false;
  return {
    async record() {
      const sequence = ++latest;
      if (disposed) return;
      let sample: { position: FloatPos; scaleFactor: number };
      try { sample = await ops.read(); } catch { /* don't persist an incoherent physical sample */ return; }
      if (disposed || sequence !== latest) return;
      if (!Number.isFinite(sample.position.x) || !Number.isFinite(sample.position.y) || !(sample.scaleFactor > 0)) return;
      ops.save(sample.position, sample.scaleFactor);
    },
    dispose() { disposed = true; latest++; },
  };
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

/**
 * What the voice button shows. A fault stays visible while voice is live (the
 * button then still ENDS voice): idle shows a stored fault, a live session
 * shows it only while the engine itself is in 'error'.
 */
export function floatVoiceView(
  voiceActive: boolean,
  state: string | null,
  voiceError: string | null,
): { ring: ReturnType<typeof floatRing> | 'error'; title: string | undefined; label: string } {
  const fault = voiceError && (!voiceActive || state === 'error') ? voiceError : null;
  const ring = fault ? 'error' : floatRing(state);
  const label = voiceActive
    ? fault ? `End voice (${fault})` : `End voice. Henry is ${ring}`
    : fault ? `Start voice with Henry (${fault})` : 'Start voice with Henry';
  return { ring, title: fault ?? undefined, label };
}
