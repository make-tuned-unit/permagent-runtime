/**
 * meetingRecorder — the webview's side of the native meeting recorder (shell
 * node C2a: `ui/desktop/src-tauri/src/meeting_recorder.rs`, whose header is the
 * contract). The webview captures no audio: it sends commands and listens.
 *
 * Everything here is a no-op outside the desktop app, and the capability probe
 * FAILS CLOSED: any rejection, any odd answer, means "no recorder", which is the
 * signal for the old pipeline to run exactly as it did before this module existed.
 *
 * The safe order (the contract): subscribe to the events (all five, awaited),
 * then `meeting_status`, then act.
 */

export type MeetingTrack = 'me' | 'them';
export type RecorderState = 'idle' | 'starting' | 'recording' | 'paused' | 'stopping' | 'stopped' | 'failed';

export interface MeetingCapabilities { recorder: boolean; systemAudio: boolean; reason?: string }
/** A command rejection: show by `code`, log `message`. */
export interface MeetingCommandError { code: string; message: string }

export interface MeetingVocabulary { title?: string; names?: string[]; companies?: string[]; jargon?: string[] }
export interface MeetingStartArgs {
  meetingId: string;
  sides: 'mic' | 'system' | 'both';
  micDevice?: string;
  includeBundleId?: string;
  language?: string;
  vocabulary?: MeetingVocabulary;
}
export interface MeetingStartResult { meetingId: string; state: RecorderState; sides: string; audioDir: string }

export interface MeetingStateEvent { meetingId: string; state: RecorderState; reason?: string; part: number }
export interface MeetingLevelEvent { meetingId: string; me: number; them: number }
export interface MeetingSegmentEvent { meetingId: string; track: MeetingTrack; startMs: number; endMs: number; text: string; engine?: string }
export interface MeetingWarningEvent {
  meetingId: string; code: string; detail?: string; track?: MeetingTrack;
  cleared?: boolean; info?: boolean; ms?: number; durationMs?: number;
}
export interface MeetingStatus {
  state: RecorderState; meetingId?: string; reason?: string; sides?: 'mic' | 'system' | 'both';
  part: number; farSideConfirmed: boolean; backfill: number; recording: boolean;
}
export interface MeetingStopReceipt {
  meetingId: string; state: 'stopped' | 'failed'; reason?: string; durationMs: number;
  captured: { me: boolean; them: boolean };
  warnings: Array<{ code: string; detail?: string; track?: MeetingTrack; count: number; firstMs?: number }>;
  backfill: number; malformedLines?: number; audioDir?: string;
}
export interface MeetingDiscardResult { meetingId: string; existed: boolean; removedFiles: number; left: number; segmentsMayRemain: boolean }

export const MEETING_EVENTS = {
  state: 'meeting_state', level: 'meeting_level', segment: 'meeting_segment',
  warning: 'meeting_warning', systemAudioReady: 'system_audio_ready',
} as const;

export function inDesktopApp(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

let corePromise: Promise<typeof import('@tauri-apps/api/core')> | null = null;
let eventPromise: Promise<typeof import('@tauri-apps/api/event')> | null = null;

async function invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  corePromise ??= import('@tauri-apps/api/core');
  const core = await corePromise;
  return core.invoke<T>(cmd, args);
}

/** A rejection as `{ code, message }`; anything else becomes `internal`. */
export function asMeetingError(e: unknown): MeetingCommandError {
  const o = e as { code?: unknown; message?: unknown } | null;
  if (o && typeof o === 'object' && typeof o.code === 'string') {
    return { code: o.code, message: typeof o.message === 'string' ? o.message : '' };
  }
  return { code: 'internal', message: e instanceof Error ? e.message : typeof e === 'string' ? e : '' };
}

// ── Capabilities (cached, fail closed) ───────────────────────────────────────

let capabilities: Promise<MeetingCapabilities> | null = null;
const NO_RECORDER: MeetingCapabilities = { recorder: false, systemAudio: false };

/** Whether the v2 recorder is here. Resolves, never rejects; false outside the desktop app. */
export function meetingCapabilities(): Promise<MeetingCapabilities> {
  if (!inDesktopApp()) return Promise.resolve(NO_RECORDER);
  capabilities ??= invoke<unknown>('meeting_capabilities').then(raw => {
    const c = raw as Partial<MeetingCapabilities> | null;
    if (!c || typeof c !== 'object' || c.recorder !== true) {
      return { recorder: false, systemAudio: false, ...(typeof c?.reason === 'string' ? { reason: c.reason } : {}) };
    }
    return { recorder: true, systemAudio: c.systemAudio === true };
  }, () => NO_RECORDER);
  return capabilities;
}

/** For tests. */
export function resetMeetingCapabilities(): void { capabilities = null; }

// ── Commands ─────────────────────────────────────────────────────────────────

export const meetingStart = (a: MeetingStartArgs) => invoke<MeetingStartResult>('meeting_start', { ...a });
export const meetingPause = (meetingId: string) => invoke<null>('meeting_pause', { meetingId });
export const meetingResume = (meetingId: string) => invoke<null>('meeting_resume', { meetingId });
export const meetingStop = (meetingId?: string) => invoke<MeetingStopReceipt>('meeting_stop', meetingId ? { meetingId } : {});
export const meetingDiscard = (meetingId: string) => invoke<MeetingDiscardResult>('meeting_discard', { meetingId });
export const meetingStatus = () => invoke<MeetingStatus>('meeting_status');

// ── Events ───────────────────────────────────────────────────────────────────

export interface MeetingEventHandlers {
  state(e: MeetingStateEvent): void;
  level(e: MeetingLevelEvent): void;
  segment(e: MeetingSegmentEvent): void;
  warning(e: MeetingWarningEvent): void;
  systemAudioReady(): void;
}

/** Subscribe to all five events and resolve only when EVERY registration has landed
 *  (the contract: events first, then `meeting_status`). Resolves to one unsubscribe.
 *  If any registration fails, the ones that landed are undone and this rejects. */
export async function listenMeetingEvents(h: MeetingEventHandlers): Promise<() => void> {
  eventPromise ??= import('@tauri-apps/api/event');
  const { listen } = await eventPromise;
  const settled = await Promise.allSettled([
    listen<MeetingStateEvent>(MEETING_EVENTS.state, e => h.state(e.payload)),
    listen<MeetingLevelEvent>(MEETING_EVENTS.level, e => h.level(e.payload)),
    listen<MeetingSegmentEvent>(MEETING_EVENTS.segment, e => h.segment(e.payload)),
    listen<MeetingWarningEvent>(MEETING_EVENTS.warning, e => h.warning(e.payload)),
    listen<unknown>(MEETING_EVENTS.systemAudioReady, () => h.systemAudioReady()),
  ]);
  const offs = settled.flatMap(r => (r.status === 'fulfilled' ? [r.value] : []));
  const undo = () => offs.forEach(off => { try { off(); } catch { /* already gone */ } });
  const failed = settled.find((r): r is PromiseRejectedResult => r.status === 'rejected');
  if (failed) { undo(); throw failed.reason; }
  return undo;
}

// ── The own-sound rule ───────────────────────────────────────────────────────
// While a meeting is recording the webview must play no sound (WebKit renders it in a
// process the helper cannot tell from another app's, so it would be recorded and
// transcribed as the other side). The command is the authority and works from any
// window; the flag is a synchronous mirror for players that cannot await, kept by
// following `meeting_state` (events reach every window).

let blocked = false;
let watching: Promise<void> | null = null;
const blockedListeners = new Set<() => void>();

const soundListeners = new Set<() => void>();
/** Be told when the own-sound gate opens or closes (for `useSyncExternalStore`). */
export function subscribeMeetingSound(cb: () => void): () => void {
  soundListeners.add(cb);
  return () => { soundListeners.delete(cb); };
}

function setBlocked(next: boolean): void {
  if (blocked === next) return;
  blocked = next;
  soundListeners.forEach(cb => cb());
}

function applyState(s: RecorderState): void {
  const was = blocked;
  setBlocked(s === 'starting' || s === 'recording' || s === 'paused' || s === 'stopping');
  if (blocked && !was) blockedListeners.forEach(f => { try { f(); } catch { /* a listener must not break the mirror */ } });
}

/** Be told when the recorder turns on (a meeting starts), to stop sound that is already playing. Returns the unsubscribe. */
export function onMeetingSoundBlocked(f: () => void): () => void {
  blockedListeners.add(f);
  return () => { blockedListeners.delete(f); };
}

/** Start mirroring the recorder's state into `meetingSoundBlocked()` (once per window). */
export function watchMeetingSound(): void {
  if (!inDesktopApp() || watching) return;
  watching = (async () => {
    let off: (() => void) | null = null;
    try {
      eventPromise ??= import('@tauri-apps/api/event');
      const { listen } = await eventPromise;
      off = await listen<MeetingStateEvent>(MEETING_EVENTS.state, e => applyState(e.payload.state));
      applyState((await invoke<unknown>('meeting_is_recording')) === true ? 'recording' : 'idle');
    } catch {
      // One listener at most: undo the one that landed before trying again on the next call.
      try { off?.(); } catch { /* already gone */ }
      watching = null;
    }
  })();
}

/** Synchronous: is a meeting recording right now, as far as this window has been told. */
export function meetingSoundBlocked(): boolean {
  watchMeetingSound();
  return blocked;
}

/** Ask the shell. True when a meeting is recording (paused included); false outside the app
 *  or when the answer is unavailable (a build without the recorder has nothing to protect). */
export async function meetingIsRecording(): Promise<boolean> {
  if (blocked) return true;
  if (!inDesktopApp()) return false;
  try { return (await invoke<unknown>('meeting_is_recording')) === true; } catch { return false; }
}

/** Keep the mirror in step from inside the recorder hook (it already hears every state). */
export function noteRecorderState(s: RecorderState): void { applyState(s); }

/** For tests. */
export function resetMeetingSoundGate(): void { blocked = false; watching = null; soundListeners.clear(); }
