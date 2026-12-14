/**
 * callDetect — the adapter between the shell's call-detection contract
 * (docs/design/MEETINGS_CALL_DETECTION_CONTRACT_2026-11-19.md) and the Decider
 * (`callDecider.ts`). This file is the only one that knows event names, command names
 * and wire shapes; a contract change touches it and nothing else.
 *
 * Fail closed: outside the desktop app (a browser tab, a test) nothing is listened to,
 * nothing is invoked, and every read answers "nothing detected". A payload that is not
 * exactly the documented shape is dropped, never guessed at.
 *
 * Nothing here starts, stops or pauses a recording. Detection produces facts.
 */
import { inDesktopApp } from './meetingRecorder';
import type { CalEvent, CaptureState, NeverEntry } from './callDecider';

export const CALL_EVENTS = { signal: 'call_signal', cleared: 'call_signal_cleared' } as const;

let corePromise: Promise<typeof import('@tauri-apps/api/core')> | null = null;
let eventPromise: Promise<typeof import('@tauri-apps/api/event')> | null = null;
async function invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  corePromise ??= import('@tauri-apps/api/core');
  return (await corePromise).invoke<T>(cmd, args);
}

// ── Tab ids ──────────────────────────────────────────────────────────────────

/** The contract's `tabId` n is the webview label `browser-<n>`, the id the Browser holds for the tab. */
export const webviewIdOf = (tabId: number): string => `browser-${tabId}`;
export function tabIdOf(webviewId: string): number | null {
  const m = /^browser-(\d+)$/.exec(webviewId);
  return m ? Number(m[1]) : null;
}

// ── Wire shapes, parsed (pure; tested) ───────────────────────────────────────

export interface WireSignal { webviewId: string; mic: CaptureState; cam: CaptureState; sinceMs: number }
export interface WireCleared { webviewId: string; reason: 'ended' | 'closed' | 'gone' }
export interface WireSnapshot { captureApi: 'unknown' | 'available' | 'unsupported'; tabs: Array<WireSignal & { dismissed: boolean }> }

const capture = (v: unknown): CaptureState | null => (v === 'off' ? 'none' : v === 'active' || v === 'muted' ? v : null);
const isNum = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v);
const isRec = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null;

export function parseSignal(raw: unknown): WireSignal | null {
  if (!isRec(raw) || !isNum(raw.tabId) || !isNum(raw.sinceMs)) return null;
  const mic = capture(raw.mic); const cam = capture(raw.camera);
  if (!mic || !cam || !Number.isInteger(raw.tabId) || raw.tabId < 0) return null;
  return { webviewId: webviewIdOf(raw.tabId), mic, cam, sinceMs: raw.sinceMs };
}

export function parseCleared(raw: unknown): WireCleared | null {
  if (!isRec(raw) || !isNum(raw.tabId) || !Number.isInteger(raw.tabId) || raw.tabId < 0) return null;
  if (raw.reason !== 'ended' && raw.reason !== 'closed' && raw.reason !== 'gone') return null;
  return { webviewId: webviewIdOf(raw.tabId), reason: raw.reason };
}

export function parseSnapshot(raw: unknown): WireSnapshot | null {
  if (!isRec(raw) || !Array.isArray(raw.tabs)) return null;
  const captureApi = raw.captureApi === 'available' || raw.captureApi === 'unsupported' ? raw.captureApi : 'unknown';
  const tabs = raw.tabs.flatMap(t => {
    const s = parseSignal(t);
    return s ? [{ ...s, dismissed: isRec(t) && t.dismissed === true }] : [];
  });
  return { captureApi, tabs };
}

/** Bundle ids the owner may meet in Settings; anything else is shown as it is. */
const APP_NAMES: Record<string, string> = {
  'us.zoom.xos': 'Zoom', 'com.microsoft.teams2': 'Teams', 'com.microsoft.teams': 'Teams', 'com.apple.FaceTime': 'FaceTime',
  'com.tinyspeck.slackmacgap': 'Slack', 'net.whatsapp.WhatsApp': 'WhatsApp', 'com.hnc.Discord': 'Discord', 'com.cisco.webexmeetingsapp': 'Webex',
};

export function parseNeverList(raw: unknown): NeverEntry[] | null {
  if (!Array.isArray(raw)) return null;
  return raw.flatMap((e): NeverEntry[] => {
    if (!isRec(e) || typeof e.id !== 'string' || !e.id) return [];
    if (e.kind === 'host') return [{ kind: 'host', id: e.id, label: e.id }];
    if (e.kind === 'app') return [{ kind: 'app', id: e.id, label: APP_NAMES[e.id] ?? e.id }];
    return [];
  });
}

/** `calendar_now` -> the Decider's event. Notes are never part of it; only the extracted link's host. */
export function parseCalendarNow(raw: unknown): CalEvent | null {
  if (!isRec(raw) || typeof raw.eventId !== 'string' || typeof raw.title !== 'string' || !isNum(raw.startsAtMs) || !isNum(raw.endsAtMs)) return null;
  const people = Array.isArray(raw.attendees)
    ? raw.attendees.flatMap(a => (isRec(a) && typeof a.name === 'string' && a.name.trim() ? [{ name: a.name.trim(), email: typeof a.email === 'string' && a.email ? a.email : null }] : []))
    : [];
  return {
    id: raw.eventId, title: raw.title.trim() || 'Meeting', startMs: raw.startsAtMs, endMs: raw.endsAtMs,
    hasCallLink: typeof raw.callLink === 'string' && raw.callLink.length > 0,
    callHost: typeof raw.callHost === 'string' && raw.callHost ? raw.callHost.toLowerCase() : null,
    people,
  };
}

// ── Events (shell -> UI) ─────────────────────────────────────────────────────

export interface CallEventHandlers {
  signal: (s: WireSignal) => void;
  cleared: (c: WireCleared) => void;
}

/** Subscribe to both events. Resolves to an unsubscribe; a no-op outside the desktop app. If one
 *  registration fails the other is undone and this rejects (the host then stays quiet). */
export async function listenCallEvents(h: CallEventHandlers): Promise<() => void> {
  if (!inDesktopApp()) return () => {};
  eventPromise ??= import('@tauri-apps/api/event');
  const { listen } = await eventPromise;
  const settled = await Promise.allSettled([
    listen<unknown>(CALL_EVENTS.signal, e => { const s = parseSignal(e.payload); if (s) h.signal(s); }),
    listen<unknown>(CALL_EVENTS.cleared, e => { const c = parseCleared(e.payload); if (c) h.cleared(c); }),
  ]);
  const offs = settled.flatMap(r => (r.status === 'fulfilled' ? [r.value] : []));
  const undo = () => offs.forEach(off => { try { off(); } catch { /* already gone */ } });
  const failed = settled.find((r): r is PromiseRejectedResult => r.status === 'rejected');
  if (failed) { undo(); throw failed.reason; }
  return undo;
}

// ── Commands (UI -> shell) ───────────────────────────────────────────────────

/** The snapshot after a reload or a late mount. Null outside the app, on a build without the
 *  command, or when the detection API is not there (macOS before 12). */
export async function callSnapshot(): Promise<WireSnapshot | null> {
  if (!inDesktopApp()) return null;
  try {
    const s = parseSnapshot(await invoke<unknown>('call_detect_state'));
    return s && s.captureApi !== 'unsupported' ? s : null;
  } catch { return null; }
}

/** "Not this one" for a tab's open session. Rust keeps it in memory for a reloaded window. */
export async function declineOnce(webviewId: string): Promise<void> {
  const tabId = tabIdOf(webviewId);
  if (!inDesktopApp() || tabId === null) return;
  try { await invoke<unknown>('call_detect_decline', { scope: 'once', tabId }); } catch { /* the UI's own memory still holds it */ }
}

/** "Never for ..." Returns the shell's stored list (the source of truth), or null when it could not be written. */
export async function declineNever(target: { host: string } | { bundleId: string }): Promise<NeverEntry[] | null> {
  if (!inDesktopApp()) return null;
  try { return parseNeverList(await invoke<unknown>('call_detect_decline', { scope: 'never', ...target })); } catch { return null; }
}

export async function neverList(): Promise<NeverEntry[] | null> {
  if (!inDesktopApp()) return null;
  try { return parseNeverList(await invoke<unknown>('call_detect_never_list')); } catch { return null; }
}

export async function neverRemove(entry: Pick<NeverEntry, 'kind' | 'id'>): Promise<NeverEntry[] | null> {
  if (!inDesktopApp()) return null;
  try { return parseNeverList(await invoke<unknown>('call_detect_never_remove', { kind: entry.kind, id: entry.id })); } catch { return null; }
}

/** The calendar event around now, from what the shell already holds. Never prompts; null when none. */
export async function calendarNow(): Promise<CalEvent | null> {
  if (!inDesktopApp()) return null;
  try { return parseCalendarNow(await invoke<unknown>('calendar_now')); } catch { return null; }
}

// ── Settings that stay in this window (the contract has no command for them) ─

const ENABLED_KEY = 'permagent.callOffer.enabled';
const SEEN_KEY = 'permagent.callOffer.seen';
const read = (k: string): string | null => { try { return localStorage.getItem(k); } catch { return null; } };
const write = (k: string, v: string) => { try { localStorage.setItem(k, v); } catch { /* storage unavailable */ } };

export const loadOfferEnabled = (): boolean => read(ENABLED_KEY) !== 'off';
export const saveOfferEnabled = (on: boolean): void => write(ENABLED_KEY, on ? 'on' : 'off');
export const loadOfferSeen = (): boolean => read(SEEN_KEY) === '1';
export const saveOfferSeen = (): void => write(SEEN_KEY, '1');

// ── Is Permagent the app in front? ───────────────────────────────────────────

/** Watches whether Permagent's window is focused. The window, not the document: the in-app
 *  browser's pages are child web views, and clicking into the call moves the document's focus
 *  away without leaving Permagent. Calls `cb` now and on every change; returns the stop function. */
export function watchAppFrontmost(cb: (frontmost: boolean) => void): () => void {
  let off: (() => void) | null = null; let stopped = false;
  if (!inDesktopApp()) {
    const fn = () => cb(typeof document === 'undefined' ? true : document.hasFocus());
    window.addEventListener('focus', fn); window.addEventListener('blur', fn); fn();
    return () => { window.removeEventListener('focus', fn); window.removeEventListener('blur', fn); };
  }
  void import('@tauri-apps/api/window').then(async ({ getCurrentWindow }) => {
    const w = getCurrentWindow();
    try { if (!stopped) cb(await w.isFocused()); } catch { /* keep the default: in front */ }
    const un = await w.onFocusChanged(e => { if (!stopped) cb(e.payload); });
    if (stopped) un(); else off = un;
  }).catch(() => { /* no window API: stay "in front", the rail is the safe surface */ });
  return () => { stopped = true; off?.(); };
}
