/**
 * nativeMeeting — the pure parts of the meeting recorder's webview side: transcript
 * lines from the recorder's segments, the warning list and the one hint it yields,
 * level steps, the vocabulary a meeting hands the transcriber, and the mapping from
 * the recorder's reasons to the app's failure codes. No React, no Tauri: all of it
 * is tested directly. The hook (`useMeetingDictation`) owns the lifecycle.
 */
import type { LiveHintValue } from '../components/voice/LiveHint';
import type { MeetingFailureCode } from './useMeetingDictation';
import type { MeetingTrack, MeetingVocabulary, MeetingWarningEvent, MeetingStopReceipt } from '../lib/meetingRecorder';

// ── Transcript ───────────────────────────────────────────────────────────────

/** One transcript line on meeting time (`startMs` is on the meeting clock, pauses included). */
export interface NativeSegment { track: MeetingTrack; startMs: number; endMs: number; text: string }

/** Add or replace a segment. The two tracks arrive independently, so order is by `startMs`;
 *  the daemon replaces by (track, startMs), so a repeat of the same key replaces. Pure; tested. */
export function insertSegment(list: NativeSegment[], seg: NativeSegment): NativeSegment[] {
  const text = seg.text.trim();
  const same = list.findIndex(s => s.track === seg.track && s.startMs === seg.startMs);
  const next = same === -1 ? [...list] : list.filter((_, i) => i !== same);
  if (!text) return same === -1 ? list : next;
  next.push({ ...seg, text });
  return next.sort((a, b) => a.startMs - b.startMs || (a.track === b.track ? 0 : a.track === 'them' ? -1 : 1));
}

/** The words of one speaker's consecutive lines read as one paragraph. */
interface Run { who: 'You' | 'Them'; text: string; startMs: number }

function runs(list: NativeSegment[]): Run[] {
  const out: Run[] = [];
  for (const s of list) {
    const who = s.track === 'me' ? 'You' : 'Them';
    const last = out[out.length - 1];
    if (last && last.who === who) last.text = `${last.text} ${s.text}`;
    else out.push({ who, text: s.text, startMs: s.startMs });
  }
  return out;
}

/** The note's transcript, in the same markdown the old pipeline wrote (`**You:**` / `**Others:**`).
 *  Two-speaker form only when the other side produced words; otherwise the plain words of the
 *  microphone, exactly as `composeTranscriptBody` does. Pure; tested. */
export function composeNativeTranscript(list: NativeSegment[]): string {
  const anyThem = list.some(s => s.track === 'them');
  if (!anyThem) return list.map(s => s.text).join(' ').trim();
  return runs(list).map(r => `**${r.who === 'Them' ? 'Others' : 'You'}:** ${r.text}`).join('\n\n').trim();
}

export interface NativeLine { who: 'You' | 'Them'; text: string; /** "12:04" on the meeting clock. */ at: string }

function clock(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const sec = String(s % 60).padStart(2, '0');
  return h > 0 ? `${h}:${String(m).padStart(2, '0')}:${sec}` : `${m}:${sec}`;
}

/** The live transcript's lines (spec B7): who, when, what. Only the sides being listened to. Pure; tested. */
export function nativeLines(list: NativeSegment[], sides: 'mic' | 'system' | 'both' | null | undefined): NativeLine[] {
  const kept = list.filter(s => (s.track === 'me' ? sides !== 'system' : sides !== 'mic'));
  return runs(kept).map(r => ({ who: r.who, text: r.text, at: clock(r.startMs) }));
}

/** The same lines in the preview markdown the container has always parsed (stand-ins and old tests). */
export function nativePreview(list: NativeSegment[], sides: 'mic' | 'system' | 'both' | null | undefined): string {
  return nativeLines(list, sides).map(l => `**${l.who === 'Them' ? 'Others (system audio)' : 'You (microphone)'}:** ${l.text}`).join('\n\n');
}

/** `sides` for the save, from what the recorder reports it actually heard: what was REQUESTED
 *  does not count (`captured.me` is any microphone noise, `captured.them` is the meaningful one). */
export function nativeSidesCaptured(
  asked: 'mic' | 'system' | 'both', receipt: Pick<MeetingStopReceipt, 'captured'> | null, list: NativeSegment[],
): 'mic' | 'system' | 'both' | undefined {
  const me = asked !== 'system' && ((receipt?.captured.me ?? false) || list.some(s => s.track === 'me'));
  const them = asked !== 'mic' && ((receipt?.captured.them ?? false) || list.some(s => s.track === 'them'));
  return me && them ? 'both' : them ? 'system' : me ? 'mic' : undefined;
}

// ── Vocabulary ───────────────────────────────────────────────────────────────

/** What the transcriber is told about this meeting: the title the owner typed (the automatic
 *  one says nothing) and the names of the people listed. Bounded; undefined when empty. Pure; tested. */
export function buildVocabulary(userTitle: string | null | undefined, attendeeNames: string[]): MeetingVocabulary | undefined {
  const title = userTitle?.trim().slice(0, 200);
  const seen = new Set<string>();
  const names: string[] = [];
  for (const raw of attendeeNames) {
    const n = raw.trim().slice(0, 80);
    const k = n.toLowerCase();
    if (!n || seen.has(k)) continue;
    seen.add(k);
    names.push(n);
    if (names.length >= 40) break;
  }
  if (!title && names.length === 0) return undefined;
  return { ...(title ? { title } : {}), ...(names.length ? { names } : {}) };
}

// ── Levels ───────────────────────────────────────────────────────────────────

/** Bars kept per side (the indicator draws twelve: 3 seconds at one per 250 ms). */
export const LEVEL_BARS = 12;
/** One bar per this many ms: the readings (up to ten a second) are averaged into it. */
export const LEVEL_STEP_MS = 250;
/** A reading above this counts as sound heard on that side. */
export const HEARD_LEVEL = 0.02;

/** Lift quiet speech into view: levels are RMS-like, so the bars use the square root. Pure; tested. */
export function levelBar(raw: number): number {
  if (!Number.isFinite(raw)) return 0;
  return Math.min(1, Math.sqrt(Math.max(0, raw)));
}

/** Append one step, keeping the newest `LEVEL_BARS`. Pure; tested. */
export function pushLevel(bars: number[], v: number): number[] {
  const next = [...bars, v];
  return next.length > LEVEL_BARS ? next.slice(next.length - LEVEL_BARS) : next;
}

// ── Warnings ─────────────────────────────────────────────────────────────────

export interface ActiveWarning {
  code: string; detail?: string; track?: MeetingTrack;
  /** When the webview first saw it (ms, wall clock). */
  since: number;
  /** One-off warnings leave by themselves (spec: after 6 s). */
  until?: number;
}

/** Warnings the recorder takes back by itself, with `cleared: true`. */
export const CLEARABLE = ['far-side-quiet', 'no-system-audio', 'no-mic', 'recorder-restarting', 'transcription-unavailable'];
/** What a helper restart takes back by itself (contract rule 1). */
const TAKEN_BACK_BY_RESTART = ['far-side-quiet', 'no-system-audio', 'no-mic'];
/** How long a one-off line stays (spec §4b hints 4 and 6). */
export const ONE_OFF_MS = 6000;
/** Not shown during the call: the audio is kept and the count comes after (spec §4b). */
const SILENT_DURING_CALL = ['transcription-failed'];

/** Fold one `meeting_warning` into the list. `info: true` is for the log, never shown; the test is the flag,
 *  not the code. Pure; tested. */
export function applyWarning(list: ActiveWarning[], e: MeetingWarningEvent, now: number): ActiveWarning[] {
  if (e.info === true) return list;
  if (e.cleared === true) {
    const rest = list.filter(w => w.code !== e.code);
    // A restart that finished leaves the reconnecting line for its six seconds (spec hint 6).
    return e.code === 'recorder-restarting' && rest.length !== list.length
      ? [...rest, { code: 'gap', since: now, until: now + ONE_OFF_MS }]
      : rest;
  }
  if (SILENT_DURING_CALL.includes(e.code)) return list;
  let base = list;
  if (e.code === 'recorder-restarting') base = list.filter(w => !TAKEN_BACK_BY_RESTART.includes(w.code));
  const one: ActiveWarning = {
    code: e.code, ...(e.detail ? { detail: e.detail } : {}), ...(e.track ? { track: e.track } : {}), since: now,
    ...(['gap', 'mic-gone'].includes(e.code) ? { until: now + ONE_OFF_MS } : e.code === 'falling-behind' ? { until: now + 2 * ONE_OFF_MS } : {}),
  };
  // One entry per code (and track): a repeat refreshes it.
  return [...base.filter(w => !(w.code === one.code && w.track === one.track)), one];
}

/** Drop one-off warnings whose time has run out. Returns the same array when nothing left. Pure; tested. */
export function pruneWarnings(list: ActiveWarning[], now: number): ActiveWarning[] {
  return list.some(w => w.until !== undefined && w.until <= now) ? list.filter(w => w.until === undefined || w.until > now) : list;
}

/** The hint's order: the first present wins (spec §4b; the ones the spec has no row for sit after the rows
 *  that need the owner to act). */
const ORDER = ['no-system-audio', 'no-mic', 'audio-not-saved', 'file-failed', 'transcription-unavailable', 'mic-gone', 'recorder-restarting', 'gap', 'falling-behind', 'far-side-quiet'];

/** Seconds of silence from a side before the hint is offered (spec hints 7 and 8) and before its button joins. */
export const QUIET_HINT_SECONDS = 20;
export const QUIET_BUTTON_SECONDS = 60;

/** The one hint the active warnings (and the level readings) justify, or null. `paused` drops "Your side is still
 *  being recorded". Pure; tested. */
export function nativeHint(o: {
  warnings: ActiveWarning[]; sides: 'mic' | 'system' | 'both'; paused: boolean; now: number;
  /** Has a level been seen from each side since Start or Resume. */
  heard: { you: boolean; them: boolean; since: number };
  /** The name of the macOS setting that needs turning on for the other side. */
  settingName: string;
}): LiveHintValue | null {
  const { warnings, sides, paused, now, heard } = o;
  const first = ORDER.map(code => warnings.find(w => w.code === code)).find(Boolean);
  const pausedFlag = paused ? { paused: true } : null;
  const openSound = (s: number) => (s >= QUIET_BUTTON_SECONDS ? { action: { label: 'Check sound', opens: 'sound' as const } } : null);
  if (first) {
    switch (first.code) {
      case 'no-system-audio':
        // Only a tap that could not be made reads as the permission; any other cause is not the owner's setting.
        return first.detail === 'tap-create'
          ? { code: 'no-system-audio', detail: o.settingName, ...pausedFlag }
          : { code: 'other-side-lost', ...pausedFlag };
      case 'no-mic': return { code: 'no-mic' };
      case 'audio-not-saved': case 'file-failed': return { code: 'audio-not-saved' };
      case 'transcription-unavailable': return { code: 'transcription-unavailable', ...(first.detail ? { detail: first.detail } : {}) };
      case 'mic-gone': return { code: 'mic-switched' };
      case 'recorder-restarting': case 'gap': return { code: 'gap' };
      case 'falling-behind': return { code: 'falling-behind' };
      case 'far-side-quiet':
        if (sides !== 'mic') return { code: 'far-silent', ...openSound((now - first.since) / 1000 + QUIET_HINT_SECONDS) };
    }
  }
  if (!paused && sides !== 'system' && !heard.you) {
    const quietFor = (now - heard.since) / 1000;
    if (quietFor >= QUIET_HINT_SECONDS) return { code: 'near-silent', ...(quietFor >= QUIET_BUTTON_SECONDS ? { action: { label: 'Choose microphone', opens: 'sound' as const } } : null) };
  }
  return null;
}

// ── Failure mapping ──────────────────────────────────────────────────────────


/** The app's failure code for a recorder reason or a `meeting_start` rejection code. Pure; tested. */
export function recorderFailureCode(reason: string | undefined): MeetingFailureCode {
  switch (reason) {
    case 'mic-permission': return 'mic-refused';
    case 'unsupported-os': case 'os-too-old': case 'os-version-unknown': case 'unsupported-platform':
    case 'system-audio-unavailable': case 'system-audio-needs-macos-14.4': return 'recorder-unsupported';
    case 'already-recording': return 'previous-meeting-closing';
    case 'audio-folder': return 'draft-unwritable';
    case 'invalid-app': return 'single-app-unavailable';
    case 'helper-arguments': case 'helper-refused': case 'spawn-failed': case 'helper-crashed':
    case 'helper-missing': case 'helper-unreadable': case 'helper-outdated': return 'recorder-failed';
    default: return 'unknown';
  }
}
