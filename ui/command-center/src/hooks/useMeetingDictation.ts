/**
 * useMeetingDictation — chunked meeting recording → LOCAL transcription →
 * project note (call-notes MVP 1A).
 *
 * The chunked variant of useDictation: instead of one short clip, it records
 * continuously from the selected microphone and/or system-audio sources,
 * slices each capture into fixed-length chunks, and feeds them to
 * `POST /api/dictation/transcribe` — the existing batch endpoint
 * backed by the on-device Whisper model. LOCAL ONLY by construction: the only
 * transcription call in this hook is the local endpoint (sovereignty ruling —
 * no cloud STT is wired, deliberately).
 *
 * Chunk uploads are serialized client-side (a promise chain) — the daemon's
 * transcriber is a serialized global anyway, and ordering keeps the transcript
 * in speech order. A failed chunk is NEVER silently dropped: it leaves an
 * explicit gap marker in the transcript and bumps `failedChunks`.
 *
 * On stop, the remaining audio is flushed, all pending transcriptions awaited,
 * and the joined transcript is saved as a note on the chosen project via the
 * existing notes path (`api.createProjectNote` → Brain-indexed, Librarian-
 * enriched). If the save fails the transcript is retained and `retrySave`
 * re-attempts — dictated words are never thrown away silently.
 *
 * Audio capture asks for a 16 kHz AudioContext (Whisper's native rate; ~3x
 * smaller uploads than 48 kHz) and falls back to the device default when the
 * webview refuses; the WAV header always carries the REAL context rate.
 */
import { useCallback, useEffect, useRef, useState } from 'react';
import { api, type MeetingAttendeeInput, type MeetingSaveMeta, type MeetingTriageReceipt, type MeetingTriageStatus } from '../lib/api';
export type { MeetingAttendeeInput, MeetingSaveMeta };
import { emitActivity } from '../lib/emitActivity';
import {
  listSystemAudioApps,
  listenSystemAudio,
  type SystemAudioApp,
  discardSystemAudioChunks,
  readSystemAudioChunk,
  startSystemAudioCapture,
  stopSystemAudioCapture,
  systemAudioAvailable as probeSystemAudio,
} from '../lib/systemAudio';
import { getDictationReadiness, useDictationReadiness } from '../lib/dictationReadiness';
import { encodeWav } from './useDictation';
import {
  asMeetingError, listenMeetingEvents, meetingCapabilities, meetingDiscard, meetingPause, meetingResume,
  meetingStart, meetingStatus, meetingStop, noteRecorderState,
  type MeetingEventHandlers, type MeetingStatus, type MeetingStopReceipt,
} from '../lib/meetingRecorder';
import {
  HEARD_LEVEL, LEVEL_STEP_MS, applyWarning, buildVocabulary, composeNativeTranscript, insertSegment,
  levelBar, nativeLines, nativePreview, nativeSidesCaptured, pruneWarnings, pushLevel, recorderFailureCode,
  type ActiveWarning, type NativeSegment,
} from './nativeMeeting';

/** What failed, as a code the UI maps to its own sentence — never parse the
 *  prose in `error` / `systemAudioError`. Additive: those strings are unchanged. */
export type MeetingFailureCode =
  | 'mic-refused' | 'no-mic' | 'mic-busy'
  | 'other-side-refused' | 'other-side-failed'
  | 'nothing-said' | 'recovery-slots-full' | 'recovered-save-failed'
  | 'single-app-unavailable' | 'no-side-chosen' | 'pause-resume-failed'
  | 'piece-failed' | 'transcription-not-ready' | 'draft-unwritable' | 'save-failed' | 'previous-meeting-closing'
  | 'meeting-deleted'
  | 'recorder-failed' | 'recorder-unsupported' | 'end-failed' | 'meeting-lost' | 'recorder-not-ready'
  | 'unknown';

export type MeetingDictationState =
  | 'idle'
  | 'recording'
  | 'pausing'
  | 'paused'
  | 'stop-unconfirmed'
  | 'resuming'
  | 'finishing' // stopped; flushing + transcribing the tail, then saving
  | 'error';

/** Identity of a just-saved meeting note, for deep-linking from the
 *  "note saved" notification straight to the note in Projects. */
export interface SavedNoteRef {
  projectId: string;
  noteId: string;
}

/** Seconds of audio per transcription chunk. Long enough for Whisper context,
 *  short enough that a meeting never nears the 25 MB upload cap (at 16 kHz,
 *  45 s ≈ 1.4 MB) while allowing transcript updates during long calls. */
export const MEETING_CHUNK_SECONDS = 45;

/** How long Start waits for the recorder probe before saying Permagent is still getting ready. */
export const PROBE_WAIT_MS = 3000;

/** Marker left in the transcript where a chunk's transcription failed. */
export const GAP_MARKER = '[… a segment could not be transcribed …]';

/** True when enough samples are buffered to cut a chunk. Pure; tested. */
export function shouldFlushChunk(
  bufferedSamples: number,
  sampleRate: number,
  chunkSeconds: number = MEETING_CHUNK_SECONDS,
): boolean {
  return sampleRate > 0 && bufferedSamples >= sampleRate * chunkSeconds;
}

/** Join per-chunk transcripts into one note body: non-empty parts separated by
 *  a space, gap markers kept verbatim. Pure; tested. */
export function joinTranscript(parts: string[]): string {
  return parts
    .map(p => p.trim())
    .filter(p => p.length > 0)
    .join(' ')
    .trim();
}

/**
 * Compose the two-sided meeting transcript as markdown.
 *
 * The microphone track is the user; the ScreenCaptureKit track is everyone
 * else on the call. Both are cut on the SAME chunk cadence, so index `i` of
 * each covers the same wall-clock window — that is what lets the two be
 * interleaved into something that reads chronologically instead of two
 * monologues stapled together.
 *
 * Speaker attribution is per-SIDE, not per-person: system audio is one mixed
 * stream, so "Others" is the honest label. Claiming individual names here
 * would be diarisation we have not done, and a transcript that invents who
 * said what is worse than one that says "Others".
 */
export function composeMeetingTranscript(mine: string[], theirs: string[]): string {
  const rounds = Math.max(mine.length, theirs.length);
  const out: string[] = [];
  for (let i = 0; i < rounds; i++) {
    const me = (mine[i] ?? '').trim();
    const them = (theirs[i] ?? '').trim();
    if (them) out.push(`**Others:** ${them}`);
    if (me) out.push(`**You:** ${me}`);
  }
  return out.join('\n\n').trim();
}

/** Live preview labels each enabled capture side even before both sides have
 *  produced words. These labels describe audio channels, never people. */
export function composeLiveMeetingPreview(
  mine: string[],
  theirs: string[],
  sources: RecordingSources | null,
): string {
  if (!sources) return '';
  const out: string[] = [];
  const me = sources.mic ? joinTranscript(mine) : '';
  const them = sources.system ? joinTranscript(theirs) : '';
  if (them) out.push(`**Others (system audio):** ${them}`);
  if (me) out.push(`**You (microphone):** ${me}`);
  return out.join('\n\n').trim();
}

/** Automatic title for a meeting, e.g. "Meeting, Wed 18 Nov 2:04 PM" (spec
 *  §4a: the Start field's placeholder, the live panel's title and the saved
 *  note's title are the same words; "meeting dictation" is machinery). Pure;
 *  tested via injection of a fixed date. */
export function meetingNoteTitle(startedAt: Date): string {
  const weekday = startedAt.toLocaleDateString(undefined, { weekday: 'short' });
  const day = startedAt.toLocaleDateString(undefined, { day: 'numeric' });
  const month = startedAt.toLocaleDateString(undefined, { month: 'short' });
  const time = startedAt.toLocaleTimeString(undefined, { hour: 'numeric', minute: '2-digit' });
  return `Meeting, ${weekday} ${day} ${month} ${time}`;
}

/** mm:ss (or h:mm:ss) for the recording indicator. Pure; tested. */
export function formatElapsed(totalSeconds: number): string {
  const s = Math.max(0, Math.floor(totalSeconds));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const sec = s % 60;
  const mm = h > 0 ? String(m).padStart(2, '0') : String(m);
  return `${h > 0 ? `${h}:` : ''}${mm}:${String(sec).padStart(2, '0')}`;
}

/** The sources one recording captures. */
export interface RecordingSources {
  mic: boolean;
  system: boolean;
  /** The single app captured, or null for all system audio. */
  app: SystemAudioApp | null;
}

/** Human label for what is being captured — the actual sources, so a
 *  system-only recording never says "your voice". Pure; tested. */
export function describeSources(s: RecordingSources): string {
  const far = s.app ? `${s.app.name} audio` : 'all system audio';
  if (s.mic && s.system) return `Your microphone + ${far}`;
  if (s.system) return s.app ? `${s.app.name} audio only` : 'All system audio only';
  return 'Your microphone';
}

/** Whether a chosen app can be captured right now, given the latest app list
 *  (`undefined` = still asking, `null` = this native cannot target apps).
 *  Pure; tested. */
export function appAvailability(
  app: SystemAudioApp,
  running: SystemAudioApp[] | null | undefined,
): 'available' | 'checking' | 'unavailable' {
  if (running === undefined) return 'checking';
  return running?.some(a => a.bundleId === app.bundleId) ? 'available' : 'unavailable';
}

/** Why a chosen app cannot be recorded. Pure; tested. */
export function unavailableAppMessage(app: SystemAudioApp, running: SystemAudioApp[] | null | undefined): string {
  return running === null
    ? `This build can't capture a single app, so “${app.name}” can't be recorded on its own. Choose “All system audio” or turn system audio off.`
    : `“${app.name}” isn't running, so it can't be recorded. Open it, or choose another source.`;
}

export interface MeetingTarget {
  projectId: string;
  projectName: string;
}

// ── Who is in the meeting, and what it is called ────────────────────────────

/** Identity of an attendee for dedupe and removal: the CRM id when picked, else
 *  the lower-cased email, else the lower-cased name. */
export function attendeeKey(a: MeetingAttendeeInput): string {
  if (a.entityUuid) return `id:${a.entityUuid}`;
  if (a.email) return `email:${a.email.trim().toLowerCase()}`;
  return `name:${a.displayName.trim().toLowerCase()}`;
}

/** Whether two attendee entries are the same person. When BOTH carry a CRM id,
 *  the ids decide and nothing else does (two different people can share a team
 *  address). Otherwise the same email (case-insensitive) is the same person, and
 *  — only when NEITHER has an id or an email — so is the same name. Pure; tested. */
export function sameAttendee(a: MeetingAttendeeInput, b: MeetingAttendeeInput): boolean {
  if (a.entityUuid && b.entityUuid) return a.entityUuid === b.entityUuid;
  const ae = a.email?.trim().toLowerCase();
  const be = b.email?.trim().toLowerCase();
  if (ae && be && ae === be) return true;
  if (!a.entityUuid && !ae && !b.entityUuid && !be) {
    return a.displayName.trim().toLowerCase() === b.displayName.trim().toLowerCase();
  }
  return false;
}

/** Add `next` unless it duplicates someone already listed. Entries are
 *  normalised (trimmed; an empty email or id is dropped, never invented). A
 *  nameless entry is refused. A directory pick whose email AND name match a
 *  typed-in entry REPLACES that entry (it gains the CRM id); with a different
 *  name both are kept.
 *  Pure; tested. */
export function addAttendeeTo(
  list: MeetingAttendeeInput[],
  next: { entityUuid?: string; displayName: string; email?: string | null },
): { list: MeetingAttendeeInput[]; added: boolean } {
  const displayName = next.displayName.trim();
  if (!displayName) return { list, added: false };
  const email = next.email?.trim();
  const entry: MeetingAttendeeInput = {
    ...(next.entityUuid ? { entityUuid: next.entityUuid } : {}),
    displayName,
    ...(email ? { email } : {}),
    source: 'manual',
  };
  // The same CRM id is the same person wherever it sits in the list.
  const byId = entry.entityUuid ? list.findIndex(x => x.entityUuid === entry.entityUuid) : -1;
  if (byId !== -1) return { list, added: false };
  const at = list.findIndex(x => sameAttendee(x, entry));
  if (at === -1) return { list: [...list, entry], added: true };
  if (entry.entityUuid && !list[at].entityUuid) {
    // The same email is only the same PERSON when the names agree too.
    if (list[at].displayName.trim().toLowerCase() === displayName.toLowerCase()) {
      const copy = list.slice();
      copy[at] = entry;
      return { list: copy, added: true };
    }
    return { list: [...list, entry], added: true };
  }
  return { list, added: false };
}

/** `sides` for the save body, from the sources a recording actually had. */
export function meetingSidesOf(s: RecordingSources | null | undefined): 'mic' | 'system' | 'both' | undefined {
  if (!s) return undefined;
  if (s.mic && s.system) return 'both';
  if (s.system) return 'system';
  if (s.mic) return 'mic';
  return undefined;
}

/** `sides` from what a recording actually captured, with the same honesty rule
 *  `composeTranscriptBody` uses: the far side counts only if far-side words
 *  exist or system capture was confirmed running; the mic only if it was opened
 *  and did not produce nothing but gap markers. What was REQUESTED does not
 *  count. Pure; tested. */
export function sidesCaptured(o: {
  micOpened: boolean;
  micParts: string[];
  /** Far-side capture was CONFIRMED (the helper's ready event or a real chunk),
   *  not merely spawned: a spawned helper can still fail on permission. */
  systemReady: boolean;
  farParts: string[];
}): 'mic' | 'system' | 'both' | undefined {
  const mic = o.micOpened && !(o.micParts.length > 0 && o.micParts.every(p => p === GAP_MARKER));
  // A gap marker records a failure, not far-side words.
  const system = o.systemReady || o.farParts.some(p => p.trim().length > 0 && p !== GAP_MARKER);
  return meetingSidesOf({ mic, system, app: null });
}

/** Longest meeting title a save will carry (the service bounds it too). */
export const MEETING_TITLE_MAX = 200;

/** Names a recovered draft will be filed under, from the frozen `meeting` object
 *  when the stop got that far, else from what was stashed. */
export function recoveryAttendeeNames(d: MeetingDraft): string[] {
  return recoveryMeetingMeta(d).attendees.map(a => a.displayName);
}

/** The `meeting` object a save carries. A typed title wins and is marked
 *  `user`; otherwise the automatic title goes out as `auto`. Pure; tested. */
export function buildMeetingMeta(o: {
  userTitle?: string | null;
  autoTitle: string;
  startedAt?: string;
  endedAt?: string;
  sides?: 'mic' | 'system' | 'both';
  attendees: MeetingAttendeeInput[];
}): MeetingSaveMeta {
  const typed = o.userTitle?.trim();
  return {
    title: typed || o.autoTitle,
    titleSource: typed ? 'user' : 'auto',
    ...(o.startedAt ? { startedAt: o.startedAt } : {}),
    ...(o.endedAt ? { endedAt: o.endedAt } : {}),
    ...(o.sides ? { sides: o.sides } : {}),
    attendees: o.attendees,
  };
}

/** Where in-flight transcripts are stashed so an app quit/crash mid-meeting
 *  cannot destroy them (2026-08-06: an install mid-call ate half a meeting —
 *  the module's own contract says words are never dropped). Updated after
 *  every transcribed chunk; cleared on save or discard.
 *
 *  One slot PER RECORDING, keyed by start time. A single shared slot meant the
 *  next recording silently overwrote a draft the user had not recovered yet —
 *  destroying the transcript this stash exists to protect, in the one case
 *  where it mattered. */
const DRAFT_PREFIX = 'permagent-meeting-draft:';
/** The pre-2026-08-07 single slot, migrated on first read. */
const LEGACY_DRAFT_KEY = 'permagent-meeting-draft';
/** Maximum number of unrecovered recordings. At capacity, starting is blocked
 *  until the user saves or discards a draft; older recordings are never
 *  deleted automatically. */
export const MAX_DRAFTS = 5;
/** Quiet time after a keystroke before the notepad is stashed. Exported for tests. */
export const NOTES_STASH_DEBOUNCE_MS = 400;

/** The id of the native recorder's meeting that is running, kept so a reloaded webview does not
 *  flash it as a "recovered" meeting before `meeting_status` has answered. */
const NATIVE_ACTIVE_KEY = 'permagent-meeting-native-active';
function nativeActiveMarker(): string | null {
  try { return localStorage.getItem(NATIVE_ACTIVE_KEY); } catch { return null; }
}
function setNativeActiveMarker(id: string | null): void {
  try { if (id) localStorage.setItem(NATIVE_ACTIVE_KEY, id); else localStorage.removeItem(NATIVE_ACTIVE_KEY); } catch { /* storage unavailable */ }
}

export function draftKey(startedAtISO: string): string {
  return `${DRAFT_PREFIX}${startedAtISO}`;
}

export interface MeetingDraft {
  projectId: string;
  projectName: string;
  startedAt: string; // ISO
  parts: string[];
  farParts: string[];
  /** What the user typed in the notepad while recording. */
  userNotes?: string;
  /** The recording's stable identity, minted at Start. The daemon's meeting
   *  save is idempotent on it, so it must survive failure, retry and
   *  recovery unchanged. Absent on drafts written before it existed. */
  recordingId?: string;
  /** The exact title/body the stop composed, frozen once the recording ended:
   *  recovering re-sends these bytes, so a save whose response was lost is
   *  recognised as the same note rather than a conflicting one. */
  title?: string;
  body?: string;
  /** Sources that were still accepting capture when this draft was last
   * durably written. A crash can interrupt audio before a transcription
   * result exists, so recovery must say that coverage is incomplete. */
  captureInFlightSources?: { mic: boolean; system: boolean };
  /** A title the user typed (picker or live panel). Absent = automatic. */
  meetingTitle?: string;
  /** Who the user said is in the meeting. Absent = nobody listed. */
  attendees?: MeetingAttendeeInput[];
  /** Sources the recording actually had. */
  sides?: 'mic' | 'system' | 'both';
  /** The exact `meeting` object the stop composed, frozen with `title`/`body`. */
  meeting?: MeetingSaveMeta;
  /** A meeting recorded by the native recorder: its transcript lines (the recorder does not send events
   *  again after a reload, so they live here), what it listened to, and the instant its clock started. */
  native?: NativeDraft;
}

/** What the native recorder's meeting keeps in its recovery draft. */
export interface NativeDraft {
  segments: NativeSegment[];
  sources: RecordingSources;
  /** Epoch ms of meeting time 0 (the recorder's clock; pauses count). */
  clockZero: number;
  /** Stretches recorded and not transcribed, from the stop receipt. */
  backfill?: number;
}

/** The `meeting` object a recovered draft is saved with: the frozen one when
 *  the stop got that far, otherwise rebuilt from what was stashed (the end
 *  time is unknown after a crash and is left out). Pure; tested. */
export function recoveryMeetingMeta(d: MeetingDraft): MeetingSaveMeta {
  if (d.meeting) return d.meeting;
  return buildMeetingMeta({
    userTitle: d.meetingTitle,
    autoTitle: d.title ?? `${meetingNoteTitle(new Date(d.startedAt))} (recovered)`,
    startedAt: d.startedAt,
    sides: d.sides,
    attendees: d.attendees ?? [],
  });
}

/** Whole seconds between a meeting's start and end, when both are known. */
export function durationOf(meeting?: MeetingSaveMeta): number | undefined {
  if (!meeting?.startedAt || !meeting.endedAt) return undefined;
  const ms = Date.parse(meeting.endedAt) - Date.parse(meeting.startedAt);
  return Number.isFinite(ms) && ms >= 0 ? Math.round(ms / 1000) : undefined;
}

/** A fresh recording identity. */
export function newRecordingId(): string {
  const c = (globalThis as { crypto?: { randomUUID?: () => string } }).crypto;
  if (c?.randomUUID) return c.randomUUID();
  return `rec-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
}

/** The identity a draft is saved under. A legacy draft derives one from its
 *  start time — deterministic, so two recovery attempts are still one save.
 *  Pure; tested. */
export function draftRecordingId(d: MeetingDraft): string {
  return d.recordingId ?? `legacy-${d.startedAt}`;
}

// ── Orchestrator triage of a saved meeting ──────────────────────────────────

/** Statuses after which polling stops. */
export function isTriageSettled(status: MeetingTriageStatus): boolean {
  return status === 'completed' || status === 'failed' || status === 'skipped';
}

/** Backoff between triage polls; the last value repeats. Exported for tests. */
export const TRIAGE_POLL_DELAYS_MS = [2000, 3000, 5000, 8000, 13000, 20000, 30000];
/** Polls before giving up and offering a manual check (~15 min). */
export const MAX_TRIAGE_POLLS = 40;
/** Consecutive failed polls before giving up. */
export const MAX_TRIAGE_POLL_ERRORS = 3;

export function triagePollDelay(attempt: number): number {
  return TRIAGE_POLL_DELAYS_MS[Math.min(attempt, TRIAGE_POLL_DELAYS_MS.length - 1)];
}

/** The meeting most recently saved, so its triage can be followed again
 *  after a reload. One slot: it is the "what happened to my last call" card. */
export interface LastSavedMeeting {
  projectId: string;
  projectName: string;
  recordingId: string;
  noteId: string;
  savedAt: string; // ISO
  /** Shown on the after card. Absent on entries stored before they existed. */
  title?: string;
  durationSeconds?: number;
  /** Stretches of this meeting that were recorded and not transcribed (native recorder), shown on the after card. */
  backfill?: number;
}

const LAST_SAVED_KEY = 'permagent-meeting-last-saved';
/** A receipt older than this is history, not something to follow up. */
export const LAST_SAVED_TTL_MS = 24 * 60 * 60 * 1000;

export function writeLastSaved(m: LastSavedMeeting): void {
  try { localStorage.setItem(LAST_SAVED_KEY, JSON.stringify(m)); } catch { /* storage unavailable */ }
}

export function clearLastSaved(): void {
  try { localStorage.removeItem(LAST_SAVED_KEY); } catch { /* storage unavailable */ }
}

/** The last saved meeting, if recent and well-formed. Exported for tests. */
export function readLastSaved(now: number = Date.now()): LastSavedMeeting | null {
  try {
    const raw = localStorage.getItem(LAST_SAVED_KEY);
    if (!raw) return null;
    const m = JSON.parse(raw) as LastSavedMeeting;
    if (!m.projectId || !m.recordingId || !m.noteId || !m.savedAt) return null;
    if (now - Date.parse(m.savedAt) > LAST_SAVED_TTL_MS) return null;
    return m;
  } catch { return null; }
}

/** What the recorder knows about the last saved meeting's triage. The note
 *  being saved and the triage being done are separate facts, kept apart. */
export interface MeetingTriageView {
  meeting: LastSavedMeeting;
  /** null until the daemon has answered — or when it predates triage. */
  receipt: MeetingTriageReceipt | null;
  /** The daemon returned no receipt (older daemon) or has no row (404). */
  unavailable: boolean;
  /** Polling stopped without a settled status; a manual check is offered. */
  stalled: boolean;
  error: string | null;
}

/** Assemble the saved body: the user's own notes (verbatim, in their own
 *  section) ahead of the transcript. The daemon's enhancement pass splits on
 *  these exact headings, and the structure IS the provenance — a reader can
 *  always tell the user's words from the machine's. */
export function composeMeetingBody(transcript: string, userNotes: string): string {
  const notes = userNotes.trim();
  if (!notes) return transcript;
  return `## Your notes\n\n${notes}\n\n## Transcript\n\n${transcript}`;
}

/** Stands in the transcript section when the user typed notes but no speech
 *  was transcribed — says so rather than leaving a heading over nothing. */
export const NO_SPEECH_MARKER = '[no speech was transcribed]';

/**
 * The note body for one recording, or '' when there is nothing to save.
 *
 * Notes typed during a silent (or dead-mic) recording are still the user's
 * words: refusing to save them because the machine heard nothing threw them
 * away. Shared by the live stop and the recovery path. Pure; tested.
 */
export function meetingNoteBody(transcript: string, userNotes: string): string {
  if (!transcript && !userNotes.trim()) return '';
  return composeMeetingBody(transcript || NO_SPEECH_MARKER, userNotes);
}

/** The user-facing reason a microphone could not be started. Only a refusal
 *  is "blocked" — calling a missing or busy device "blocked" sends the user to
 *  a permission setting that is already on. */
export function micStartError(e: unknown): string {
  const name = (e as { name?: string } | null)?.name;
  if (name === 'NotAllowedError' || name === 'SecurityError') return 'Microphone access was blocked';
  if (name === 'NotFoundError') return 'No microphone was found';
  const detail = (e as Error | null)?.message;
  return `Couldn't start the microphone${detail ? ` (${detail})` : ''}`;
}

/** Resolve WebKit's ambiguous Invalid constraint only when device enumeration
 *  independently confirms that no microphone input exists. */
export async function micStartErrorWithDeviceCheck(e: unknown): Promise<string> {
  const name = (e as { name?: string } | null)?.name;
  const detail = (e as Error | null)?.message ?? '';
  if (name === 'OverconstrainedError' || /invalid constraint/i.test(detail)) {
    try {
      const devices = await navigator.mediaDevices.enumerateDevices();
      if (Array.isArray(devices) && !devices.some(device => device.kind === 'audioinput')) {
        return NO_INPUT_DEVICE;
      }
    } catch {
      // Enumeration can be unavailable or denied; keep the original error.
    }
  }
  return micStartError(e);
}

const NO_INPUT_DEVICE = 'No microphone input device is available';

/** The same message `micStartErrorWithDeviceCheck` gives, with a typed code:
 *  a refusal is `mic-refused`, a missing device `no-mic`, anything else (a busy
 *  or unreadable device) `mic-busy`. */
export async function micStartFailure(e: unknown): Promise<{ message: string; code: MeetingFailureCode }> {
  const message = await micStartErrorWithDeviceCheck(e);
  const name = (e as { name?: string } | null)?.name;
  const code: MeetingFailureCode = name === 'NotAllowedError' || name === 'SecurityError' ? 'mic-refused'
    : name === 'NotFoundError' || message === NO_INPUT_DEVICE ? 'no-mic'
    : 'mic-busy';
  return { message, code };
}

/** A save answered 410 with `reason: "meeting_deleted"`: the meeting was deleted on another device. */
function isMeetingDeleted(e: unknown): boolean {
  const err = e as { status?: number; body?: { reason?: unknown } | null } | null;
  return err?.status === 410 && err.body?.reason === 'meeting_deleted';
}

/** Preserve the setup/provider reason while making the missing segment explicit. */
function transcriptionError(e: unknown, source: string): string {
  const detail = (e as Error | null)?.message || 'the transcription request failed';
  return `Couldn't transcribe a ${source} segment: ${detail}. Stop and resolve the local transcription error before recording more speech. This segment is marked as missing; already transcribed words and typed notes are kept.`;
}

/**
 * Far-side chunks, stamped with the recording they belong to.
 *
 * A bare array outlives its recording: record a call WITH system audio, stop,
 * then record one WITHOUT it, and the second note is composed two-sided from
 * the first call's words. Stamping makes that structurally impossible rather
 * than dependent on somebody remembering to clear a ref — [`farPartsFor`]
 * returns nothing whenever the stamp does not match the live recording.
 */
export interface FarSideStash {
  recordingId: number;
  parts: string[];
  /** Slots whose durable recovery marker is reserved but whose transcription
   *  is still pending. They stay hidden from the live preview. */
  pending?: Set<number>;
  /** Chunk paths already taken. A path arrives as an event AND, from newer
   *  natives, in the list `stop_system_audio` returns; each is used once. */
  seen?: Set<string>;
}

/** The far-side parts that belong to `recordingId`, or none. Pure; tested. */
export function farPartsFor(recordingId: number, stash: FarSideStash): string[] {
  return stash.recordingId === recordingId ? stash.parts : [];
}

/** A draft's full body, notes included — used by the recovery path. */
export function composeRecoveryDraftBody(d: MeetingDraft): string {
  if (d.body !== undefined) return d.body;
  const transcript = composeDraftBody(d);
  const active = [
    d.captureInFlightSources?.mic === true ? 'microphone' : '',
    d.captureInFlightSources?.system === true ? 'system audio' : '',
  ].filter(Boolean);
  const interruption = active.length > 0
    ? `[Recording ended unexpectedly while ${active.join(' and ')} capture was active; audio or transcript segments may be missing.]`
    : '';
  return meetingNoteBody([transcript, interruption].filter(Boolean).join('\n\n'), d.userNotes ?? '');
}

function draftBody(d: MeetingDraft): string {
  return composeRecoveryDraftBody(d);
}

function parseDraft(raw: string | null): MeetingDraft | null {
  if (!raw) return null;
  try {
    const d = JSON.parse(raw) as MeetingDraft;
    if (!d.projectId || !d.startedAt || !Array.isArray(d.parts)) return null;
    if (!Array.isArray(d.farParts)) d.farParts = [];
    return d;
  } catch { return null; }
}

/** Move the old single-slot draft into a keyed one. Runs once, at mount. */
export function migrateLegacyDraft(): void {
  try {
    const raw = localStorage.getItem(LEGACY_DRAFT_KEY);
    if (!raw) return;
    const d = parseDraft(raw);
    if (d) localStorage.setItem(draftKey(d.startedAt), raw);
    localStorage.removeItem(LEGACY_DRAFT_KEY);
  } catch { /* storage unavailable — nothing to migrate */ }
}

/** Every stashed draft, newest first. Exported for tests. */
export function readDrafts(): MeetingDraft[] {
  const found: MeetingDraft[] = [];
  try {
    for (let i = 0; i < localStorage.length; i++) {
      const key = localStorage.key(i);
      if (!key?.startsWith(DRAFT_PREFIX)) continue;
      const d = parseDraft(localStorage.getItem(key));
      if (d) found.push(d);
    }
  } catch { /* storage unavailable */ }
  return found.sort((a, b) => b.startedAt.localeCompare(a.startedAt));
}

/** Compose a draft's body with the same honesty rule as a live stop: the
 *  two-speaker form only when far-side audio actually exists. */
export function composeDraftBody(d: MeetingDraft): string {
  if (d.native) return composeNativeTranscript(d.native.segments);
  return composeTranscriptBody(d.parts, d.farParts);
}

/**
 * The transcript body for one recording.
 *
 * Two-speaker markdown ONLY when the far side actually produced words: writing
 * "**You:**" over every line of a mic-only recording implies the other half was
 * captured and happened to be silent, which is a lie about coverage. The live
 * stop path and the crash-recovery path share this so a recovered transcript
 * can never read differently from the one that was never interrupted.
 */
export function composeTranscriptBody(parts: string[], farParts: string[]): string {
  const anyFar = farParts.some(p => p.trim().length > 0);
  return anyFar ? composeMeetingTranscript(parts, farParts) : joinTranscript(parts);
}

/** One meeting on the native recorder, from Start (or from a reload that found it running) to its save. */
interface NativeSession {
  meetingId: string;
  asked: 'mic' | 'system' | 'both';
  segments: NativeSegment[];
  /** `meeting_start` has answered; before that a `failed` event waits (the start's own rejection reports it). */
  startResolved: boolean;
  failedWhileStarting?: string;
  /** A stop or a failure is already being handled. */
  ending: boolean;
  stopped: boolean;
  backfill: number;
  waiters: Array<() => void>;
}

interface NativeApi {
  start(target: MeetingTarget, o: { mic: boolean; system: boolean; app: SystemAudioApp | null }): Promise<void>;
  pause(): Promise<boolean>;
  resume(): Promise<boolean>;
  stop(): Promise<SavedNoteRef | null>;
  discard(): void;
}

export function useMeetingDictation() {
  const dictationReadiness = useDictationReadiness();
  const [state, setState] = useState<MeetingDictationState>('idle');
  const stateRef = useRef<MeetingDictationState>('idle');
  stateRef.current = state;
  const captureAcceptingRef = useRef(false);
  const micCaptureGenerationRef = useRef(0);
  const lifecycleGenerationRef = useRef(0);
  const [error, setErrorText] = useState<string | null>(null);
  const [errorCode, setErrorCode] = useState<MeetingFailureCode | null>(null);
  /** Sets `error` with the code of what failed; `null` clears both. */
  const setError = useCallback((message: string | null, code: MeetingFailureCode = 'unknown') => {
    setErrorText(message);
    setErrorCode(message === null ? null : code);
  }, []);
  const [elapsedSeconds, setElapsedSeconds] = useState(0);
  const [pendingTranscriptions, setPendingTranscriptions] = useState(0);
  const [transcriptRevision, setTranscriptRevision] = useState(0);
  const [failedChunks, setFailedChunks] = useState(0);
  const [target, setTarget] = useState<MeetingTarget | null>(null);
  // Far-side capture (ScreenCaptureKit) — the OTHER participants, which the
  // microphone cannot hear. Separate slot list from the mic so the two can be
  // interleaved and labelled; `farQueueRef` serialises its transcription for
  // the same reason the mic queue does (one local Whisper, ordering matters).
  const [systemAudio, setSystemAudio] = useState(false);
  const [systemAudioError, setSystemAudioErrorText] = useState<string | null>(null);
  const [systemAudioErrorCode, setSystemAudioErrorCode] = useState<MeetingFailureCode | null>(null);
  const setSystemAudioError = useCallback((message: string | null, code: MeetingFailureCode = 'other-side-failed') => {
    setSystemAudioErrorText(message);
    setSystemAudioErrorCode(message === null ? null : code);
  }, []);
  /** Record this machine's microphone. On by default — the original
   *  behaviour; off makes a system-audio-only recording (no mic is opened). */
  const [recordMic, setRecordMic] = useState(true);
  /** The one app whose audio to capture, or null for all system audio (the
   *  original behaviour). Only meaningful with `systemAudio` on. */
  const [systemAudioApp, setSystemAudioApp] = useState<SystemAudioApp | null>(null);
  /** What the recording in hand is actually capturing, fixed at Start — the
   *  panel labels come from this, never from the (editable) picker toggles. */
  const [activeSources, setActiveSourcesState] = useState<RecordingSources | null>(null);
  // The ref is written together with the state (never from a render), so a new
  // recording can clear it before its first draft is stashed.
  const activeSourcesRef = useRef<RecordingSources | null>(null);
  const setActiveSources = useCallback((v: RecordingSources | null) => {
    activeSourcesRef.current = v;
    setActiveSourcesState(v);
  }, []);
  /** System capture was confirmed started for the recording in hand. */
  const systemReadyRef = useRef(false);
  /** The instant of the first stop attempt, kept across a retry after an unconfirmed stop. */
  const stopInstantRef = useRef<string | null>(null);
  // Count only far-side chunks transcribed to words. An arriving silent WAV
  // or failed transcription must not light the panel's "hearing" indicator.
  const [farChunksHeard, setFarChunksHeard] = useState(0);
  const farStashRef = useRef<FarSideStash>({ recordingId: 0, parts: [] });
  const farQueueRef = useRef<Promise<void>>(Promise.resolve());
  const unlistenRef = useRef<Array<() => void>>([]);
  /** Identity of the current recording. Bumped by `start`, and the stamp that
   *  keeps one meeting's far-side audio out of the next one's note. */
  const recordingIdRef = useRef(0);
  const mountedRef = useRef(true);
  // Near-side proof-of-capture: mic chunks that transcribed to actual words.
  // Without it a dead microphone looks exactly like a quiet one for the whole
  // meeting and only announces itself as "No speech was transcribed" at stop —
  // the one moment it is too late to do anything about it.
  const [nearChunksHeard, setNearChunksHeard] = useState(0);

  /** The far-side parts of the recording currently in hand. */
  const liveFarParts = useCallback(
    () => farPartsFor(recordingIdRef.current, farStashRef.current),
    [],
  );

  // Transcripts stranded by a crash/quit, found at mount, newest first. Each
  // stays until the user saves or discards it.
  // A notes-only draft counts: the notepad is the user's words too.
  const [recoveredDrafts, setRecoveredDrafts] = useState<MeetingDraft[]>(() => {
    migrateLegacyDraft();
    const live = nativeActiveMarker();
    return live ? readDrafts().filter(d => d.recordingId !== live) : readDrafts();
  });
  const [draftPersistenceError, setDraftPersistenceError] = useState<string | null>(null);

  /** The notepad: what the user types while the meeting runs. Sparse by
   *  design — these fragments steer what the summary argues, they are not
   *  bookmarks. Stashed with every chunk so a crash cannot lose them. */
  const [userNotes, setUserNotes] = useState('');
  const userNotesRef = useRef('');
  userNotesRef.current = userNotes;
  // The meeting's title (only when the user typed one) and who is in it. Both
  // are editable in the picker and while recording, stashed with the notes.
  const [meetingTitle, setMeetingTitleState] = useState('');
  const meetingTitleRef = useRef('');
  const [attendees, setAttendees] = useState<MeetingAttendeeInput[]>([]);
  const attendeesRef = useRef<MeetingAttendeeInput[]>([]);
  const setMeetingTitle = useCallback((v: string) => {
    const bounded = v.slice(0, MEETING_TITLE_MAX);
    meetingTitleRef.current = bounded;
    setMeetingTitleState(bounded);
  }, []);
  /** Returns false for a duplicate (or nameless) entry. */
  const addAttendee = useCallback((a: { entityUuid?: string; displayName: string; email?: string | null }): boolean => {
    const r = addAttendeeTo(attendeesRef.current, a);
    if (r.added) { attendeesRef.current = r.list; setAttendees(r.list); }
    return r.added;
  }, []);
  const removeAttendee = useCallback((key: string) => {
    const next = attendeesRef.current.filter(x => attendeeKey(x) !== key);
    attendeesRef.current = next;
    setAttendees(next);
  }, []);
  const resetMeetingFields = useCallback(() => {
    meetingTitleRef.current = ''; setMeetingTitleState('');
    attendeesRef.current = []; setAttendees([]);
  }, []);
  useEffect(() => { if (state === 'recording') stopInstantRef.current = null; }, [state]);

  // ── The native recorder's state (see the block after `retrySave`) ───────────
  // When `meeting_capabilities` says `recorder: true`, the webview records nothing: the shell does,
  // and this hook sends commands and listens. None of this is read on the old pipeline.
  const nativeRef = useRef<NativeSession | null>(null);
  const nativeCapsRef = useRef<{ recorder: boolean; systemAudio: boolean } | undefined>(undefined);
  const nativeReadyRef = useRef<Promise<void>>(Promise.resolve());
  const nativeHandlersRef = useRef<MeetingEventHandlers | null>(null);
  const nativeApiRef = useRef<NativeApi | null>(null);
  const discardInFlightRef = useRef<Promise<void> | null>(null);
  /** The pipeline the meeting in hand was started on (Discard follows it, not the probe). */
  const pipelineUsedRef = useRef<'native' | 'legacy' | null>(null);
  const [nativeStarting, setNativeStarting] = useState(false);
  /** After a reload into `paused` the pause instant is unknown: the panel says "Paused" without a time. */
  const [pausedTimeKnown, setPausedTimeKnown] = useState(true);
  const clockZeroRef = useRef(0);
  const levelTimerRef = useRef<ReturnType<typeof setInterval>>();
  const [nativeMode, setNativeMode] = useState(false);
  const [nativeRevision, setNativeRevision] = useState(0);
  const [nativeWarnings, setNativeWarnings] = useState<ActiveWarning[]>([]);
  const [levels, setLevels] = useState<{ you: number[]; them: number[] }>({ you: [], them: [] });
  const [nativeHeard, setNativeHeard] = useState({ you: false, them: false, since: 0 });
  /** `sides` of the recording in hand, from what it has actually captured. */
  const currentSides = () => nativeRef.current
    ? nativeSidesCaptured(nativeRef.current.asked, null, nativeRef.current.segments)
    : sidesCaptured({
    micOpened: !!activeSourcesRef.current?.mic,
    micParts: partsRef.current,
    systemReady: systemReadyRef.current,
    farParts: liveFarParts(),
  });
  /** The title/attendee/sides fields a draft carries. */
  const meetingDraftFields = (): Pick<MeetingDraft, 'meetingTitle' | 'attendees' | 'sides'> => {
    const sides = currentSides();
    return {
      ...(meetingTitleRef.current.trim() ? { meetingTitle: meetingTitleRef.current.trim() } : {}),
      ...(attendeesRef.current.length ? { attendees: attendeesRef.current } : {}),
      ...(sides ? { sides } : {}),
    };
  };

  const ctxRef = useRef<AudioContext | null>(null);
  const streamRef = useRef<MediaStream | null>(null);
  const procRef = useRef<ScriptProcessorNode | null>(null);
  const bufferRef = useRef<Float32Array[]>([]);
  const bufferedRef = useRef(0);
  const rateRef = useRef(16000);
  const partsRef = useRef<string[]>([]);
  const pendingMicSlotsRef = useRef<Set<number>>(new Set());
  const queueRef = useRef<Promise<void>>(Promise.resolve());
  const startedAtRef = useRef<Date>(new Date());
  const timerRef = useRef<ReturnType<typeof setInterval>>();
  const pausedAtRef = useRef<number | null>(null);
  const pausedMillisecondsRef = useRef(0);
  const pausePromiseRef = useRef<Promise<boolean> | null>(null);
  // Retained transcript when the note save failed (retrySave re-attempts).
  const unsavedRef = useRef<{ title: string; body: string; recordingId: string; meeting?: MeetingSaveMeta; backfill?: number } | null>(null);
  // In-flight guards. `state` is a render-time snapshot, so two clicks inside
  // one frame both saw 'recording' (or 'error') and each saved a note — two
  // copies of the meeting, and the kanban pass ran twice.
  const startingRef = useRef(false);
  const stoppingRef = useRef(false);
  const savingRef = useRef(false);
  const resumingRef = useRef(false);
  const nativeStopPromiseRef = useRef<Promise<{ receipt: Awaited<ReturnType<typeof stopSystemAudioCapture>> | null; error: string | null }> | null>(null);
  const nativeStopUnresolvedRef = useRef(false);
  const stopRequestedRef = useRef(false);
  const stopFailureGapRecordedRef = useRef(false);
  const draftWriteFailureRef = useRef<() => void>(() => {});
  const draftWriteFailedRef = useRef(false);

  const teardownAudio = useCallback(() => {
    captureAcceptingRef.current = false;
    micCaptureGenerationRef.current += 1;
    try { procRef.current?.disconnect(); } catch { /* already gone */ }
    streamRef.current?.getTracks().forEach(t => t.stop());
    const ctx = ctxRef.current;
    if (ctx && ctx.state !== 'closed') void ctx.close();
    procRef.current = null;
    ctxRef.current = null;
    streamRef.current = null;
    clearInterval(timerRef.current);
  }, []);

  /** Persist the in-flight transcript. Called after every chunk lands so the
   *  stash is never more than one chunk behind reality. */
  const targetRef = useRef<MeetingTarget | null>(null);
  /** The live recording's stable identity (see `MeetingDraft.recordingId`). */
  const meetingIdRef = useRef('');
  const captureInFlightRef = useRef({ mic: false, system: false });
  const stashDraft = useCallback((final?: { title: string; body: string; meeting?: MeetingSaveMeta }): boolean => {
    const t = targetRef.current;
    if (!t) return false;
    const startedAt = startedAtRef.current.toISOString();
    try {
      localStorage.setItem(draftKey(startedAt), JSON.stringify({
        projectId: t.projectId,
        projectName: t.projectName,
        startedAt,
        parts: partsRef.current.map((part, index) => pendingMicSlotsRef.current.has(index) ? GAP_MARKER : part),
        farParts: liveFarParts().map((part, index) => {
          const stash = farStashRef.current;
          return stash.recordingId === recordingIdRef.current && stash.pending?.has(index) ? GAP_MARKER : part;
        }),
        userNotes: userNotesRef.current,
        recordingId: meetingIdRef.current,
        captureInFlightSources: { ...captureInFlightRef.current },
        ...meetingDraftFields(),
        ...(nativeRef.current && activeSourcesRef.current ? {
          native: {
            segments: nativeRef.current.segments, sources: activeSourcesRef.current, clockZero: clockZeroRef.current,
            ...(nativeRef.current.backfill ? { backfill: nativeRef.current.backfill } : {}),
          } satisfies NativeDraft,
        } : {}),
        ...final,
      } satisfies MeetingDraft));
      setDraftPersistenceError(null);
      return true;
    } catch {
      const message = 'This recording is still in memory, but its latest transcript and notes could not be saved on this device. Stop and save it now, or keep this window open while you free storage.';
      setDraftPersistenceError(message);
      return false;
    }
  }, []);
  const clearDraft = useCallback((startedAt: string) => {
    try { localStorage.removeItem(draftKey(startedAt)); } catch { /* nothing to clear */ }
  }, []);

  // The panel promises the notepad is "saved as you type". Chunks only land
  // every 45 s, so without this a crash lost up to 45 s of typing.
  useEffect(() => {
    if (state !== 'recording' && state !== 'paused' && state !== 'stop-unconfirmed') return;
    const t = setTimeout(() => stashDraft(), NOTES_STASH_DEBOUNCE_MS);
    return () => clearTimeout(t);
  }, [userNotes, meetingTitle, attendees, state, stashDraft]);


  /** Is the ScreenCaptureKit sidecar present in this build? */
  const systemAudioAvailable = useCallback(async () => {
    // The new recorder answers for itself (macOS 14.4 or newer); the old helper is asked as it always was.
    const caps = await meetingCapabilities();
    return caps.recorder ? caps.systemAudio : probeSystemAudio();
  }, []);

  /** The current recording's far-side chunk intake. Events and the paths
   *  `stop_system_audio` returns both go through it, so a path is only ever
   *  transcribed once. Null between recordings. */
  const farIntakeRef = useRef<((path: string) => void) | null>(null);
  /** Each capture segment has a generation even though pause/resume share one
   *  durable recording id. Late helper events from a stopped segment are ignored. */
  const farCaptureGenerationRef = useRef(0);
  const stopNativeCapture = useCallback(() => {
    if (nativeStopPromiseRef.current) return nativeStopPromiseRef.current;
    const operation = (async () => {
      try {
        const receipt = await stopSystemAudioCapture();
        nativeStopUnresolvedRef.current = !receipt.shutdownConfirmed;
        return { receipt, error: null };
      } catch (e) {
        nativeStopUnresolvedRef.current = true;
        return { receipt: null, error: (e as Error)?.message || String(e) };
      }
    })();
    nativeStopPromiseRef.current = operation;
    void operation.finally(() => {
      if (nativeStopPromiseRef.current === operation) nativeStopPromiseRef.current = null;
    });
    return operation;
  }, []);
  /** Ends a system-audio-only recording whose helper failed after Start.
   *  Assigned below, once the stop machinery it needs exists. */
  const systemOnlyFailRef = useRef<((recordingId: number, message: string, code?: MeetingFailureCode) => Promise<void>) | null>(null);
  /** Set when a failed recording's draft was handed to the recovery card, so
   *  dismissing the error panel does not delete it. Cleared by Start. */
  const draftKeptRef = useRef(false);

  /** Start far-side capture and stream its chunks into the transcript.
   *  Resolves to null on success or the failure message. With the mic live a
   *  failure is NON-FATAL — it is shown on the panel and the meeting is
   *  captured one-sided rather than not at all; without the mic the caller
   *  treats it as the start failing, because nothing would be recording. */
  const startSystemAudio = useCallback(async (
    recordingId: number,
    opts: { micLive: boolean; appBundleId: string | null; resume?: boolean },
  ): Promise<string | null> => {
    const stillRecording = opts.micLive ? ' Your microphone is still being recorded.' : '';
    if (!('__TAURI_INTERNALS__' in window)) {
      return 'System audio capture is only available in the desktop app.';
    }
    const stash = opts.resume && farStashRef.current.recordingId === recordingId
      ? farStashRef.current
      : { recordingId, parts: [], pending: new Set<number>(), seen: new Set<string>() };
    farStashRef.current = stash;
    const generation = ++farCaptureGenerationRef.current;
    if (!opts.resume) farQueueRef.current = Promise.resolve();
    // One intake per recording, closed over ITS stash: a stale callback from
    // an earlier recording can only ever write to that recording's stash, and
    // the live-id check stops even that.
    const intake = (path: string) => {
      // A chunk arriving after this recording ended belongs to nothing. The
      // live id is checked too: a mic-only recording never re-stamps the
      // stash, so the stamp alone still matched the previous call.
      if (farStashRef.current !== stash || recordingIdRef.current !== recordingId
        || farCaptureGenerationRef.current !== generation) return;
      if (stash.seen!.has(path)) return;
      stash.seen!.add(path);
      // A real far-side chunk is proof the capture is running.
      systemReadyRef.current = true;
      const slot = stash.parts.length;
      stash.parts.push('');
      stash.pending!.add(slot);
      setTranscriptRevision(n => n + 1);
      // Persist a gap before read_audio_chunk deletes the only WAV. If the
      // write fails, leave this path unread and stop capture fail-closed.
      if (!stashDraft()) {
        // This segment is now known to be unavailable in the live recording,
        // even though the older durable draft can only retain active-source
        // recovery truth. Preserve the explicit gap if the user saves memory.
        stash.parts[slot] = GAP_MARKER;
        stash.pending!.delete(slot);
        setTranscriptRevision(n => n + 1);
        draftWriteFailureRef.current();
        return;
      }
      // Generation fences late events entering after this capture segment
      // stopped. Once a chunk was accepted into this recording's queue, let
      // its transcription finish across pause/resume generation changes.
      const isCurrent = () => farStashRef.current === stash && recordingIdRef.current === recordingId;
      if (recordingIdRef.current === recordingId) setPendingTranscriptions(n => n + 1);
      farQueueRef.current = farQueueRef.current.then(async () => {
        try {
          if (!isCurrent()) return;
          const bytes = await readSystemAudioChunk(path);
          const blob = new Blob([bytes], { type: 'audio/wav' });
          const { text } = await api.transcribeAudio(blob);
          if (!isCurrent()) return;
          stash.parts[slot] = text;
          stash.pending!.delete(slot);
          setTranscriptRevision(n => n + 1);
          if (text.trim().length > 0) setFarChunksHeard(n => n + 1);
        } catch (e) {
          if (!isCurrent()) return;
          stash.parts[slot] = GAP_MARKER;
          stash.pending!.delete(slot);
          setTranscriptRevision(n => n + 1);
          setFailedChunks(n => n + 1);
          setError(transcriptionError(e, 'system audio'), 'piece-failed');
        } finally {
          if (recordingIdRef.current === recordingId) {
            setPendingTranscriptions(n => Math.max(0, n - 1));
          }
        }
        if (!stashDraft()) draftWriteFailureRef.current();
      });
    };
    try {
      // The helper is owned by the app process, not this webview: a reload
      // mid-call leaves it running, and `start_system_audio` then returns OK
      // without starting anything — this recording would inherit a capture
      // whose chunks were cut on someone else's clock. Stop it first. Its
      // returned paths belong to that orphaned capture and are not taken.
      const priorStop = await stopNativeCapture();
      if (priorStop.error || nativeStopUnresolvedRef.current) {
        return `System audio could not be confirmed stopped: ${priorStop.error || priorStop.receipt?.error}.`;
      }
      if (priorStop.receipt?.error) setSystemAudioError(priorStop.receipt.error);

      captureInFlightRef.current = { ...captureInFlightRef.current, system: true };
      if (!stashDraft()) {
        draftWriteFailureRef.current();
        return 'The system-audio capture could not start because its recovery state could not be saved.';
      }
      const priorUnreadPaths = priorStop.receipt?.unreadPaths ?? [];
      if (opts.resume) {
        // Pause may have stopped the helper while its last registered tail is
        // still queued for this same meeting. Feed it through the existing
        // deduplicating intake instead of deleting another in-flight read.
        priorUnreadPaths.forEach(intake);
      } else if (priorUnreadPaths.length > 0) {
        // A fresh recording cannot inherit audio from a previous WebView.
        await discardSystemAudioChunks(priorUnreadPaths);
      }

      const off = await listenSystemAudio(intake, payload => {
        // "permission" is the user's to resolve and must say so plainly;
        // anything else is ours. Conflating them is what makes this
        // undebuggable from a screenshot.
        if (recordingIdRef.current !== recordingId || farCaptureGenerationRef.current !== generation) return;
        if (!opts.micLive) {
          // System audio was the ONLY source: carrying on would be a
          // "Recording" indicator over nothing. End the recording instead.
          void systemOnlyFailRef.current?.(recordingId, payload.kind === 'permission'
            ? 'Screen Recording permission is off, and system audio was the only source, so recording stopped. Grant it to Permagent in System Settings → Privacy & Security → Screen Recording, then start again.'
            : `System audio capture failed (${payload.detail}), and it was the only source, so recording stopped.`,
          payload.kind === 'permission' ? 'other-side-refused' : 'other-side-failed');
          return;
        }
        // A helper write/stream failure may never produce a WAV. Preserve
        // that missing segment in the durable note, not just a transient alert.
        stash.parts.push(GAP_MARKER);
        setFailedChunks(n => n + 1);
        if (!stashDraft()) draftWriteFailureRef.current();
        setSystemAudioError(
          payload.kind === 'permission'
            ? 'Screen Recording permission is off, so the other participants are not being recorded. Grant it to Permagent in System Settings → Privacy & Security → Screen Recording, then restart the recording.'
            : `System audio capture failed (${payload.detail}).${stillRecording}`,
          payload.kind === 'permission' ? 'other-side-refused' : 'other-side-failed',
        );
      }, () => {
        // The helper reported it is capturing (not merely spawned).
        if (recordingIdRef.current !== recordingId || farCaptureGenerationRef.current !== generation) return;
        systemReadyRef.current = true;
      });
      unlistenRef.current = [off];
      farIntakeRef.current = intake;

      const outDir = `/tmp/permagent-audiocap-${Date.now()}`;
      nativeStopUnresolvedRef.current = true;
      await startSystemAudioCapture(outDir, MEETING_CHUNK_SECONDS, opts.appBundleId);
      return null;
    } catch (e) {
      farIntakeRef.current = null;
      captureInFlightRef.current = { ...captureInFlightRef.current, system: false };
      if (!stashDraft()) draftWriteFailureRef.current();
      // Listeners registered before the start failed would otherwise outlive
      // it and keep accepting chunks into a capture that never began.
      unlistenRef.current.forEach(fn => { try { fn(); } catch { /* already gone */ } });
      unlistenRef.current = [];
      const message = `Couldn't start system audio capture: ${(e as Error).message ?? e}.${stillRecording}`;
      if (opts.micLive) setSystemAudioError(message);
      return message;
    }
  }, [stashDraft, stopNativeCapture]);

  /** Stop far-side capture, keeping the listeners alive across the stop.
   *
   *  Order matters: the sidecar FLUSHES its partial buffer as a final chunk
   *  when told to stop, and that chunk arrives as an event. Unregistering the
   *  listener first — as this did — threw away the last stretch of the call,
   *  which is the part where meetings decide things.
   *
   *  Newer natives also RETURN every chunk still unread once the helper's
   *  output has been fully drained — the tail no longer depends on an event
   *  winning a race with the unsubscribe. Those paths go through the same
   *  intake as the events, after them, so each is taken once and in order
   *  (the helper names chunks `sysaudio_%04d`, and the list is sorted). An
   *  older native returns nothing and the event path alone carries the tail.
   *
   *  `takeTail: false` (discard, unmount) stops without taking anything. */
  const stopSystemAudio = useCallback(async (takeTail: boolean = true) => {
    const intake = farIntakeRef.current;
    const unlisteners = unlistenRef.current;
    const recordingId = recordingIdRef.current;
    const hadCapture = intake !== null || unlisteners.length > 0 || nativeStopUnresolvedRef.current;
    let shutdownConfirmed = true;
    let failure: string | null = null;
    farIntakeRef.current = null;
    // Retire only this stop's listeners. A newer start may register its own
    // while native shutdown awaits; this continuation must not remove them.
    unlistenRef.current = [];
    if ('__TAURI_INTERNALS__' in window) {
      try {
        const { receipt, error } = await stopNativeCapture();
        if (error) { failure = error; shutdownConfirmed = false; }
        if (!takeTail && receipt?.shutdownConfirmed && receipt.unreadPaths?.length) {
          await discardSystemAudioChunks(receipt.unreadPaths);
        }
        // Let the flushed chunk's event dispatch before the listeners go.
        await new Promise(resolve => setTimeout(resolve, 0));
        if (takeTail && intake && receipt?.unreadPaths) receipt.unreadPaths.forEach(intake);
        if (takeTail && hadCapture && receipt?.error) {
          failure = receipt.error;
          shutdownConfirmed = receipt.shutdownConfirmed;
        }
      } catch (e) {
        if (takeTail && hadCapture) { failure ||= (e as Error)?.message || String(e); shutdownConfirmed = false; }
        // Legacy rejecting natives may still have queued a final chunk event.
        await new Promise(resolve => setTimeout(resolve, 0));
      }
    }
    if (!shutdownConfirmed && takeTail && recordingIdRef.current === recordingId) {
      // Keep intake alive while shutdown is uncertain so late native chunks
      // remain recoverable and a retry can collect the final tail.
      farIntakeRef.current = intake;
      unlistenRef.current = unlisteners;
    } else {
      unlisteners.forEach(fn => { try { fn(); } catch { /* already gone */ } });
    }
    return failure;
  }, [stopNativeCapture]);

  // The latest durable draft still records active sources, so recovery remains
  // honest even when storage stops accepting larger updates mid-meeting.
  // Stop capture now; in particular, do not read/delete a WAV whose gap could
  // not be persisted first.
  draftWriteFailureRef.current = () => {
    draftWriteFailedRef.current = true;
    captureAcceptingRef.current = false;
    teardownAudio();
    clearInterval(timerRef.current);
    farIntakeRef.current = null;
    void stopSystemAudio(false);
    const message = 'Recording stopped because its recovery draft could not be updated on this device. The last saved draft is kept; free storage before recording again.';
    setDraftPersistenceError(message);
    setError(message, 'draft-unwritable');
    // Capture has stopped, but keep Stop & save available so the user can
    // explicitly preserve transcript text already held in memory. Resume is
    // separately blocked while draft writes are failing.
    stateRef.current = 'paused';
    setState('paused');
    startingRef.current = false;
  };

  /**
   * The helper failed mid-recording and it was the only source. Stop
   * everything — helper, listeners, timer — keep whatever it had already
   * captured (plus the notepad) as a recoverable draft, and leave 'recording'
   * with a clear error. Nothing is auto-saved: a meeting cut off by a
   * permission prompt is the user's to save or let go, not ours to file.
   */
  systemOnlyFailRef.current = async (recordingId: number, message: string, code: MeetingFailureCode = 'other-side-failed') => {
    // Already ended (or ending) — the stop path owns it.
    if (recordingIdRef.current !== recordingId || stoppingRef.current) return;
    lifecycleGenerationRef.current += 1;
    stoppingRef.current = true;
    try {
      setState('finishing');
      clearInterval(timerRef.current);
      const stopError = await stopSystemAudio(); // takes any flushed tail, then unsubscribes
      await farQueueRef.current;
      if (recordingIdRef.current !== recordingId) return;
      if (stopError) {
        farStashRef.current.parts.push(GAP_MARKER);
        setFailedChunks(n => n + 1);
      }
      captureInFlightRef.current = {
        mic: false,
        system: Boolean(captureInFlightRef.current.system && nativeStopUnresolvedRef.current),
      };
      if (!stashDraft()) {
        draftWriteFailureRef.current();
        return;
      }
      const startedAt = startedAtRef.current.toISOString();
      const kept = readDrafts().find(d => d.startedAt === startedAt);
      const recoverable = kept !== undefined && draftBody(kept).length > 0;
      if (recoverable) {
        draftKeptRef.current = true;
        setRecoveredDrafts(readDrafts().filter(d => draftBody(d).length > 0));
      } else {
        clearDraft(startedAt);
      }
      targetRef.current = null;
      recordingIdRef.current += 1;
      setTarget(null);
      setActiveSources(null);
      const shutdownMessage = stopError && nativeStopUnresolvedRef.current
        ? `System audio shutdown is unconfirmed (${stopError}); a new meeting is blocked until shutdown is confirmed. `
        : '';
      setError(`${shutdownMessage}${message} ${recoverable
        ? 'The recording draft is kept — save it from the recovered-recording card. It may contain transcript segments, your notes, or capture-gap details.'
        : 'Nothing had been captured yet, so there is nothing to save.'}`, code);
      setState('error');
    } finally {
      stoppingRef.current = false;
    }
  };

  // Unmounting mid-recording releases the mic AND the far-side helper — it is
  // a separate process and would otherwise record the call with nobody
  // listening. The draft stays, so the words are offered back next mount.
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      teardownAudio();
      // Retired unconditionally: a start still awaiting the helper sees the
      // change and stops it rather than leaving it running.
      recordingIdRef.current += 1;
      lifecycleGenerationRef.current += 1;
      if (unlistenRef.current.length > 0 || nativeStopUnresolvedRef.current) void stopSystemAudio(false);
    };
  }, [teardownAudio, stopSystemAudio]);

  /** Cut the buffered PCM into a WAV and queue it for serialized local
   *  transcription, appending its text (or a gap marker) in speech order. */
  const flushChunk = useCallback(() => {
    const chunks = bufferRef.current;
    const total = bufferedRef.current;
    bufferRef.current = [];
    bufferedRef.current = 0;
    if (total === 0) return;

    const merged = new Float32Array(total);
    let off = 0;
    for (const c of chunks) { merged.set(c, off); off += c.length; }
    const rate = rateRef.current;
    const recordingId = recordingIdRef.current;
    const parts = partsRef.current;
    const isCurrent = () => recordingIdRef.current === recordingId && partsRef.current === parts;
    const slot = parts.length;
    parts.push(''); // hidden from preview while the durable draft carries a gap
    pendingMicSlotsRef.current.add(slot);
    if (!stashDraft()) {
      draftWriteFailureRef.current();
    }

    if (recordingIdRef.current === recordingId) setPendingTranscriptions(n => n + 1);
    queueRef.current = queueRef.current.then(async () => {
      try {
        if (!isCurrent()) return;
        const wav = encodeWav(merged, rate);
        const { text } = await api.transcribeAudio(new Blob([wav], { type: 'audio/wav' }));
        if (!isCurrent()) return;
        parts[slot] = text;
        pendingMicSlotsRef.current.delete(slot);
        setTranscriptRevision(n => n + 1);
        if (text.trim().length > 0) setNearChunksHeard(n => n + 1);
      } catch (e) {
        if (!isCurrent()) return;
        parts[slot] = GAP_MARKER;
        pendingMicSlotsRef.current.delete(slot);
        setTranscriptRevision(n => n + 1);
        setFailedChunks(n => n + 1);
        setError(transcriptionError(e, 'microphone'), 'piece-failed');
      } finally {
        if (recordingIdRef.current === recordingId) {
          setPendingTranscriptions(n => Math.max(0, n - 1));
        }
      }
      if (!stashDraft()) draftWriteFailureRef.current();
    });
  }, [stashDraft]);

  const start = useCallback(async (nextTarget: MeetingTarget) => {
    if (state === 'recording' || state === 'pausing' || state === 'paused' || state === 'stop-unconfirmed' || state === 'resuming' || state === 'finishing'
      || startingRef.current || savingRef.current || stoppingRef.current || resumingRef.current) return;
    if (unsavedRef.current) {
      setError('This meeting still has an unsaved transcript. Retry the save, download its transcript, or explicitly discard it before starting another recording.');
      resetMeetingFields(); // a failed start: nothing chosen in the picker may ride into a later session
      setState('error');
      return;
    }
    const existingDrafts = readDrafts();
    setRecoveredDrafts(existingDrafts);
    if (existingDrafts.length >= MAX_DRAFTS) {
      setError(`All ${MAX_DRAFTS} recovery slots are in use. Save or discard a recovered recording before starting another.`, 'recovery-slots-full');
      // The picker already closed on Start: what was chosen in it must not
      // ride into some later session.
      resetMeetingFields();
      setState('idle');
      return;
    }
    const readiness = getDictationReadiness();
    if (readiness.status !== 'ready') {
      setError(readiness.message || 'Local transcription is not ready. Check recording setup and retry.', 'transcription-not-ready');
      resetMeetingFields(); // a failed start: nothing chosen in the picker may ride into a later session
      setState('error');
      return;
    }
    const micWanted = recordMic;
    const app = systemAudio ? systemAudioApp : null;
    if (!micWanted && !systemAudio) {
      // Nothing to record. The picker disables Start for this; the hook
      // refuses too rather than "recording" silence into an empty note.
      setError('Choose at least one source to record.', 'no-side-chosen');
      resetMeetingFields(); // a failed start: nothing chosen in the picker may ride into a later session
      setState('error');
      return;
    }
    // The native recorder owns capture when it is here; everything below is the old pipeline, untouched.
    // Which pipeline runs is decided only once the probe has settled (instant outside the desktop app).
    // The probe normally answers in milliseconds. If it has not within PROBE_WAIT_MS it is hung: do not start on the old
    // pipeline (this build retired its far-side capture, so it would record the microphone alone without saying so).
    let timer: ReturnType<typeof setTimeout> | undefined;
    const settled = await Promise.race([
      nativeReadyRef.current.then(() => true),
      new Promise<boolean>(resolve => { timer = setTimeout(() => resolve(false), PROBE_WAIT_MS); }),
    ]);
    clearTimeout(timer);
    if (!settled && nativeCapsRef.current === undefined) {
      setError('Permagent is still getting ready.', 'recorder-not-ready');
      resetMeetingFields();
      moveTo('error');
      return;
    }
    // A second click that passed the guards above while this awaited must not start a second meeting.
    if (startingRef.current || stoppingRef.current || resumingRef.current || savingRef.current) return;
    if (nativeCapsRef.current?.recorder) {
      pipelineUsedRef.current = 'native';
      await nativeApiRef.current?.start(nextTarget, { mic: micWanted, system: systemAudio, app });
      return;
    }
    pipelineUsedRef.current = 'legacy';
    const startLifecycleGeneration = lifecycleGenerationRef.current;
    const startRecordingIdentity = recordingIdRef.current;
    startingRef.current = true;
    if (nativeStopUnresolvedRef.current) {
      const stopError = await stopSystemAudio();
      if (!mountedRef.current || lifecycleGenerationRef.current !== startLifecycleGeneration
        || recordingIdRef.current !== startRecordingIdentity) {
        startingRef.current = false;
        return;
      }
      if (nativeStopUnresolvedRef.current) {
        const reason = stopError || 'the native helper still has not confirmed shutdown';
        setError(`A new meeting cannot start until system audio shutdown is confirmed: ${reason}.`, 'previous-meeting-closing');
        stateRef.current = 'error';
        resetMeetingFields(); // a failed start: nothing chosen in the picker may ride into a later session
        setState('error');
        startingRef.current = false;
        return;
      }
      if (stopError) setSystemAudioError(stopError);
    }
    draftKeptRef.current = false;
    draftWriteFailedRef.current = false;
    setError(null);
    setFailedChunks(0);
    setElapsedSeconds(0);
    pausedAtRef.current = null;
    pausedMillisecondsRef.current = 0;
    stopRequestedRef.current = false;
    stopFailureGapRecordedRef.current = false;
    setPendingTranscriptions(0);
    setTranscriptRevision(0);
    partsRef.current = [];
    // Nothing of the previous recording describes this one: its sources, its
    // system-capture state and its stop time must not reach the seed draft.
    activeSourcesRef.current = null;
    systemReadyRef.current = false;
    stopInstantRef.current = null;
    pendingMicSlotsRef.current = new Set<number>();
    queueRef.current = Promise.resolve();
    setNearChunksHeard(0);
    setFarChunksHeard(0);
    setSystemAudioError(null);
    setUserNotes('');
    userNotesRef.current = '';
    captureInFlightRef.current = { mic: false, system: false };
    setDraftPersistenceError(null);
    // A new identity for this recording. Any far-side parts still stamped with
    // the previous one stop being visible the instant this line runs, so a
    // mic-only meeting can never inherit the last call's other side.
    const recordingId = ++recordingIdRef.current;
    unsavedRef.current = null;
    // Reserve a durable recovery slot before opening either capture source.
    // This makes a full or unwritable local store a start-time error instead
    // of a recording that silently has nowhere to recover from.
    const startedAt = new Date();
    startedAtRef.current = startedAt;
    meetingIdRef.current = newRecordingId();
    targetRef.current = nextTarget;
    try {
      while (localStorage.getItem(draftKey(startedAt.toISOString())) !== null) {
        startedAt.setTime(startedAt.getTime() + 1);
      }
      startedAtRef.current = startedAt;
      localStorage.setItem(draftKey(startedAt.toISOString()), JSON.stringify({
        projectId: nextTarget.projectId,
        projectName: nextTarget.projectName,
        startedAt: startedAt.toISOString(),
        parts: [],
        farParts: [],
        userNotes: '',
        recordingId: meetingIdRef.current,
        captureInFlightSources: { mic: false, system: false },
        ...meetingDraftFields(),
      } satisfies MeetingDraft));
    } catch {
      targetRef.current = null;
      const message = 'A recovery draft could not be saved on this device, so recording did not start. Save or discard an existing recovered draft, or free device storage, then try again.';
      setDraftPersistenceError(message);
      setError(message, 'draft-unwritable');
      resetMeetingFields();
      setState(existingDrafts.length > 0 ? 'idle' : 'error');
      startingRef.current = false;
      return;
    }
    const settleCanceledStart = () => {
      const key = draftKey(startedAt.toISOString());
      const capturedFar = farStashRef.current.recordingId === recordingId ? farStashRef.current.parts : [];
      try {
        const persisted = parseDraft(localStorage.getItem(key));
        const nearParts = partsRef.current.some(part => part.length > 0) ? partsRef.current : persisted?.parts ?? partsRef.current;
        const farParts = capturedFar.some(part => part.length > 0) ? capturedFar : persisted?.farParts ?? capturedFar;
        const notes = userNotesRef.current || persisted?.userNotes || '';
        const capturedSomething = nearParts.some(part => part.length > 0)
          || farParts.some(part => part.length > 0)
          || notes.trim().length > 0
          || Boolean(persisted?.body?.length)
          || persisted?.captureInFlightSources?.mic === true
          || persisted?.captureInFlightSources?.system === true
          || captureInFlightRef.current.mic
          || captureInFlightRef.current.system;
        if (capturedSomething) {
          localStorage.setItem(key, JSON.stringify({
            projectId: nextTarget.projectId,
            projectName: nextTarget.projectName,
            startedAt: startedAt.toISOString(),
            parts: nearParts,
            farParts,
            userNotes: notes,
            recordingId: persisted?.recordingId ?? meetingIdRef.current,
            captureInFlightSources: { ...captureInFlightRef.current },
            ...(persisted?.title ? { title: persisted.title } : {}),
            ...(persisted?.body ? { body: persisted.body } : {}),
            ...(persisted?.meeting ? { meeting: persisted.meeting } : {}),
            ...(persisted?.sides ? { sides: persisted.sides } : {}),
            ...meetingDraftFields(),
          } satisfies MeetingDraft));
          draftKeptRef.current = true;
          if (mountedRef.current) setRecoveredDrafts(readDrafts());
        } else {
          clearDraft(startedAt.toISOString());
        }
      } catch {
        if (mountedRef.current) {
          setDraftPersistenceError('Captured content from the interrupted start could not be saved on this device. Keep this window open and save what is still available.');
        }
      }
      targetRef.current = null;
    };
    // The microphone comes FIRST. Starting the far-side helper before it meant
    // a refused mic left the helper recording the call with no recording to
    // belong to — and every chunk it delivered stashed a draft under the
    // PREVIOUS recording's start time, overwriting a stranded transcript.
    // `targetRef` is set only once the mic is live, so nothing can stash until
    // there is something to stash for.
    //
    // System audio only: no microphone is opened at all — never asked for,
    // never prompted. The helper then IS the recording, so its absence is an
    // error up front rather than a recording that silently captures nothing.
    // A chosen app is a promise of isolation. If it is not running now — or
    // this native cannot target an app — refuse rather than record something
    // else under its name, and never quietly widen to all system audio.
    if (app) {
      const running = await listSystemAudioApps();
      if (recordingIdRef.current !== recordingId) { settleCanceledStart(); startingRef.current = false; return; }
      if (appAvailability(app, running) !== 'available') {
        settleCanceledStart();
        recordingIdRef.current += 1;
        setTarget(null);
        setError(unavailableAppMessage(app, running), 'single-app-unavailable');
        resetMeetingFields(); // a failed start: nothing chosen in the picker may ride into a later session
        setState('error');
        startingRef.current = false;
        return;
      }
    }
    const helperAvailable = micWanted || await probeSystemAudio();
    if (recordingIdRef.current !== recordingId) { settleCanceledStart(); startingRef.current = false; return; }
    if (!helperAvailable) {
      settleCanceledStart();
      recordingIdRef.current += 1;
      setTarget(null);
      setError("System audio capture isn't available in this build, so there is nothing to record. Turn on “Record my microphone”, or use a build that includes the capture helper.", 'other-side-failed');
      resetMeetingFields(); // a failed start: nothing chosen in the picker may ride into a later session
      setState('error');
      startingRef.current = false;
      return;
    }
    if (micWanted) try {
      const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
      // Permission may resolve after unmount/discard. Stop this returned
      // stream before assigning refs or creating any AudioContext/timer/draft.
      if (recordingIdRef.current !== recordingId) {
        stream.getTracks().forEach(track => track.stop());
        settleCanceledStart();
        startingRef.current = false;
        return;
      }
      streamRef.current = stream;
      // 16 kHz keeps meeting-length uploads small; fall back to the device
      // default if the webview refuses the rate. The WAV header always carries
      // the real rate, so either way decodes correctly.
      let ctx: AudioContext;
      try { ctx = new AudioContext({ sampleRate: 16000 }); } catch { ctx = new AudioContext(); }
      ctxRef.current = ctx;
      // A granted microphone can still have a suspended Web Audio context.
      // Do not announce a recording whose processor will never receive PCM.
      if (ctx.state === 'suspended') await ctx.resume();
      if (recordingIdRef.current !== recordingId) {
        stream.getTracks().forEach(track => track.stop());
        if (ctx.state !== 'closed') void ctx.close();
        settleCanceledStart();
        startingRef.current = false;
        return;
      }
      if (ctx.state !== 'running') throw new Error('The microphone audio context is not running');
      rateRef.current = ctx.sampleRate;
      const source = ctx.createMediaStreamSource(stream);
      // ScriptProcessorNode: deprecated but universally available in the
      // desktop webview with no worklet loading — same trade-off useDictation
      // makes.
      const proc = ctx.createScriptProcessor(4096, 1, 1);
      procRef.current = proc;
      bufferRef.current = [];
      bufferedRef.current = 0;
      captureInFlightRef.current = { ...captureInFlightRef.current, mic: true };
      if (!stashDraft()) {
        draftWriteFailureRef.current();
        startingRef.current = false;
        return;
      }
      captureAcceptingRef.current = true;
      const micGeneration = ++micCaptureGenerationRef.current;
      proc.onaudioprocess = (e: AudioProcessingEvent) => {
        if (recordingIdRef.current !== recordingId || !captureAcceptingRef.current
          || micCaptureGenerationRef.current !== micGeneration) return;
        const data = new Float32Array(e.inputBuffer.getChannelData(0));
        bufferRef.current.push(data);
        bufferedRef.current += data.length;
        if (shouldFlushChunk(bufferedRef.current, rateRef.current)) flushChunk();
      };
      source.connect(proc);
      proc.connect(ctx.destination);
    } catch (e) {
      teardownAudio();
      settleCanceledStart();
      // Retire the identity so nothing late can file itself under it.
      recordingIdRef.current += 1;
      const failedStartIdentity = recordingIdRef.current;
      const failedStartGeneration = lifecycleGenerationRef.current;
      setTarget(null);
      const { message, code: micCode } = await micStartFailure(e);
      if (!mountedRef.current || recordingIdRef.current !== failedStartIdentity
        || lifecycleGenerationRef.current !== failedStartGeneration) {
        startingRef.current = false;
        return;
      }
      setError(message, micCode);
      resetMeetingFields(); // a failed start: nothing chosen in the picker may ride into a later session
      setState('error');
      startingRef.current = false;
      return;
    }
    setTarget(nextTarget);
    // Seed the stash immediately: even a crash before the first chunk
    // leaves a record of which project the recording was for.
    if (!stashDraft()) {
      draftWriteFailureRef.current();
      return;
    }
    timerRef.current = setInterval(() => {
      setElapsedSeconds(Math.floor((Date.now() - startedAtRef.current.getTime() - pausedMillisecondsRef.current) / 1000));
    }, 1000);
    setActiveSources({ mic: micWanted, system: systemAudio, app });
    // Far side last. With the mic live a failure is reported on the panel and
    // the mic keeps recording; without it, the start has failed.
    const farError = systemAudio
      ? await startSystemAudio(recordingId, { micLive: micWanted, appBundleId: app?.bundleId ?? null })
      : null;
    startingRef.current = false;
    if (draftWriteFailedRef.current) return;
    if (recordingIdRef.current !== recordingId) {
      // Unmounted while the helper was starting: neither source may outlive us.
      teardownAudio();
      settleCanceledStart();
      void stopSystemAudio(false);
      return;
    }
    // The helper already reported a failure and the system-only shutdown is
    // under way — it owns the state from here; do not flip back to recording.
    if (stoppingRef.current) return;
    if (farError && !micWanted) {
      // Nothing is capturing: undo the start completely — timer, seeded
      // draft, target, identity — and say why.
      clearInterval(timerRef.current);
      clearDraft(startedAtRef.current.toISOString());
      targetRef.current = null;
      recordingIdRef.current += 1;
      setTarget(null);
      setActiveSources(null);
      setError(farError, 'other-side-failed');
      resetMeetingFields(); // a failed start: nothing chosen in the picker may ride into a later session
      setState('error');
      return;
    }
    stateRef.current = 'recording';
    setState('recording');
  }, [
    stopSystemAudio, state, flushChunk, teardownAudio, startSystemAudio, systemAudio,
    systemAudioApp, recordMic, stashDraft, clearDraft, resetMeetingFields,
  ]);

  /** Stop capture immediately and preserve the same meeting. Its ordered
   *  transcription queues keep draining in the background after capture has
   *  stopped; intentional pauses are not gap markers. */
  const pause = useCallback((): Promise<boolean> => {
    if (nativeRef.current && nativeApiRef.current) return nativeApiRef.current.pause();
    if (pausePromiseRef.current) return pausePromiseRef.current;
    if (stateRef.current !== 'recording' || !targetRef.current || startingRef.current
      || stoppingRef.current || resumingRef.current) return Promise.resolve(false);
    const pauseStartedAt = Date.now();
    const recordingId = recordingIdRef.current;
    const lifecycleGeneration = ++lifecycleGenerationRef.current;
    pausedAtRef.current = pauseStartedAt;
    setElapsedSeconds(Math.floor((pauseStartedAt - startedAtRef.current.getTime() - pausedMillisecondsRef.current) / 1000));
    stateRef.current = 'pausing';
    setState('pausing');
    flushChunk();
    teardownAudio();
    // Start native shutdown immediately while both sources stop collecting.
    const stopFar = activeSources?.system ? stopSystemAudio() : Promise.resolve(null);
    const operation = (async () => {
      try {
        const farError = await stopFar;
        if (recordingIdRef.current !== recordingId || lifecycleGenerationRef.current !== lifecycleGeneration
          || stateRef.current !== 'pausing') return false;
        if (farError) {
          // A confirmed shutdown with an incomplete tail is a known missing
          // segment. If shutdown is unconfirmed, retain the active-source
          // flag and recovery warning without inventing a specific gap.
          if (activeSources?.system && !nativeStopUnresolvedRef.current
            && farStashRef.current.recordingId === recordingId) {
            farStashRef.current.parts.push(GAP_MARKER);
            setFailedChunks(n => n + 1);
          }
          setSystemAudioError(`Could not confirm system audio shutdown while pausing: ${farError}`, 'pause-resume-failed');
        }
        if (!nativeStopUnresolvedRef.current) farCaptureGenerationRef.current += 1;
        captureInFlightRef.current = {
          mic: false,
          system: Boolean(activeSources?.system && nativeStopUnresolvedRef.current),
        };
        if (!stashDraft()) {
          draftWriteFailureRef.current();
          return false;
        }
        setTranscriptRevision(n => n + 1);
        const nextState = nativeStopUnresolvedRef.current ? 'stop-unconfirmed' : 'paused';
        stateRef.current = nextState;
        setState(nextState);
        return !nativeStopUnresolvedRef.current;
      } catch (e) {
        if (recordingIdRef.current !== recordingId || lifecycleGenerationRef.current !== lifecycleGeneration
          || stateRef.current !== 'pausing') return false;
        if (!nativeStopUnresolvedRef.current) farCaptureGenerationRef.current += 1;
        captureInFlightRef.current = {
          mic: false,
          system: Boolean(activeSources?.system && nativeStopUnresolvedRef.current),
        };
        if (!stashDraft()) {
          draftWriteFailureRef.current();
          return false;
        }
        setError(`Couldn't finish pausing the recording: ${(e as Error).message || 'capture stop failed'}. Your current transcript and notes remain available.`, 'pause-resume-failed');
        const nextState = nativeStopUnresolvedRef.current ? 'stop-unconfirmed' : 'paused';
        stateRef.current = nextState;
        setState(nextState);
        return false;
      } finally {
        pausePromiseRef.current = null;
      }
    })();
    pausePromiseRef.current = operation;
    return operation;
  }, [activeSources, flushChunk, stopSystemAudio, stashDraft, teardownAudio]);

  /** Resume the selected channels as a new capture segment within the same
   *  durable recording identity and draft. */
  const resume = useCallback(async (): Promise<boolean> => {
    if (draftWriteFailedRef.current) return false;
    if (nativeRef.current && nativeApiRef.current) return nativeApiRef.current.resume();
    if ((stateRef.current !== 'paused' && stateRef.current !== 'stop-unconfirmed') || !targetRef.current || resumingRef.current
      || stoppingRef.current || savingRef.current || pausePromiseRef.current || stopRequestedRef.current) return false;
    const needsStopConfirmation = stateRef.current === 'stop-unconfirmed';
    resumingRef.current = true;
    startingRef.current = true;
    const lifecycleGeneration = ++lifecycleGenerationRef.current;
    let resumeCaptureStarted = false;
    const countResumedTime = () => {
      if (resumeCaptureStarted) return;
      resumeCaptureStarted = true;
      if (pausedAtRef.current !== null) {
        pausedMillisecondsRef.current += Date.now() - pausedAtRef.current;
        pausedAtRef.current = null;
      }
    };
    setError(null);
    stateRef.current = 'resuming';
    setState('resuming');
    const recordingId = recordingIdRef.current;
    const sources = activeSources;
    const micWanted = sources?.mic ?? recordMic;
    let farErrorOnResume: string | null = null;
    try {
      if (needsStopConfirmation) {
        const stopError = await stopSystemAudio();
        if (recordingIdRef.current !== recordingId || lifecycleGenerationRef.current !== lifecycleGeneration
          || !resumingRef.current) return false;
        if (nativeStopUnresolvedRef.current) {
          const message = stopError || 'The native capture helper has not confirmed shutdown.';
          setSystemAudioError(`System audio capture is still unconfirmed: ${message}`, 'pause-resume-failed');
          setError(`Couldn't resume while system audio shutdown is unconfirmed: ${message}`, 'pause-resume-failed');
          stateRef.current = 'stop-unconfirmed';
          setState('stop-unconfirmed');
          return false;
        }
        if (stopError) setSystemAudioError(stopError);
        stateRef.current = 'paused';
        setState('paused');
      }
      if (micWanted) {
        const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
        if (recordingIdRef.current !== recordingId || lifecycleGenerationRef.current !== lifecycleGeneration || !resumingRef.current) {
          stream.getTracks().forEach(track => track.stop());
          return false;
        }
        streamRef.current = stream;
        let ctx: AudioContext;
        try { ctx = new AudioContext({ sampleRate: 16000 }); } catch { ctx = new AudioContext(); }
        ctxRef.current = ctx;
        if (ctx.state === 'suspended') await ctx.resume();
        if (recordingIdRef.current !== recordingId || ctx.state !== 'running') {
          stream.getTracks().forEach(track => track.stop());
          if (ctx.state !== 'closed') void ctx.close();
          throw new Error('The microphone could not resume');
        }
        rateRef.current = ctx.sampleRate;
        bufferRef.current = [];
        bufferedRef.current = 0;
        const source = ctx.createMediaStreamSource(stream);
        const proc = ctx.createScriptProcessor(4096, 1, 1);
        procRef.current = proc;
        captureInFlightRef.current = { ...captureInFlightRef.current, mic: true };
        if (!stashDraft()) {
          draftWriteFailureRef.current();
          return false;
        }
        // Keep lifecycle actions gated as `resuming` until all selected
        // sources have either started or failed. The mic itself is already
        // accepting audio, and elapsed time begins at this exact point.
        captureAcceptingRef.current = true;
        const micGeneration = ++micCaptureGenerationRef.current;
        proc.onaudioprocess = (e: AudioProcessingEvent) => {
          if (recordingIdRef.current !== recordingId || !captureAcceptingRef.current
            || micCaptureGenerationRef.current !== micGeneration) return;
          const data = new Float32Array(e.inputBuffer.getChannelData(0));
          bufferRef.current.push(data);
          bufferedRef.current += data.length;
          if (shouldFlushChunk(bufferedRef.current, rateRef.current)) flushChunk();
        };
        source.connect(proc);
        proc.connect(ctx.destination);
        countResumedTime();
      }
      if (sources?.system) {
        const farError = await startSystemAudio(recordingId, {
          micLive: micWanted,
          appBundleId: sources.app?.bundleId ?? null,
          resume: true,
        });
        farErrorOnResume = farError;
        if (recordingIdRef.current !== recordingId || lifecycleGenerationRef.current !== lifecycleGeneration
          || !resumingRef.current) {
          await stopSystemAudio(false);
          return false;
        }
        if (farError) {
          if (recordingIdRef.current === recordingId && lifecycleGenerationRef.current === lifecycleGeneration) {
            flushChunk();
            teardownAudio();
            if (resumeCaptureStarted) pausedAtRef.current = Date.now();
            if (pausedAtRef.current !== null) {
              setElapsedSeconds(Math.floor((pausedAtRef.current - startedAtRef.current.getTime() - pausedMillisecondsRef.current) / 1000));
            }
          }
          if (recordingIdRef.current !== recordingId || lifecycleGenerationRef.current !== lifecycleGeneration
            || !resumingRef.current) return false;
          setSystemAudioError(farError);
          setError(`Couldn't resume system audio capture: ${farError}`, 'pause-resume-failed');
          const nextState = nativeStopUnresolvedRef.current ? 'stop-unconfirmed' : 'paused';
          stateRef.current = nextState;
          setState(nextState);
          return false;
        }
        if (!farError) countResumedTime();
      }
      if (recordingIdRef.current !== recordingId || lifecycleGenerationRef.current !== lifecycleGeneration
        || !resumingRef.current) return false;
      if (farErrorOnResume === null) setSystemAudioError(null);
      if (draftWriteFailedRef.current) return false;
      stateRef.current = 'recording';
      setState('recording');
      timerRef.current = setInterval(() => {
        setElapsedSeconds(Math.floor((Date.now() - startedAtRef.current.getTime() - pausedMillisecondsRef.current) / 1000));
      }, 1000);
      if (!stashDraft()) {
        draftWriteFailureRef.current();
        return false;
      }
      return true;
    } catch (e) {
      if (recordingIdRef.current === recordingId && lifecycleGenerationRef.current === lifecycleGeneration) {
        flushChunk();
        teardownAudio();
        if (resumeCaptureStarted) pausedAtRef.current = Date.now();
        if (pausedAtRef.current !== null) {
          setElapsedSeconds(Math.floor((pausedAtRef.current - startedAtRef.current.getTime() - pausedMillisecondsRef.current) / 1000));
        }
      } else teardownAudio();
      if (recordingIdRef.current !== recordingId || lifecycleGenerationRef.current !== lifecycleGeneration) return false;
      setError(`Couldn't resume recording: ${(e as Error).message || 'capture could not restart'}. Your earlier transcript and notes are still saved as a draft.`, 'pause-resume-failed');
      const nextState = nativeStopUnresolvedRef.current ? 'stop-unconfirmed' : 'paused';
      stateRef.current = nextState;
      setState(nextState);
      return false;
    } finally {
      startingRef.current = false;
      resumingRef.current = false;
    }
  }, [activeSources, recordMic, flushChunk, startSystemAudio, stashDraft, teardownAudio, stopSystemAudio]);

  // ── Triage of the last saved meeting ──────────────────────────────────────
  // Saving the note and the Orchestrator triaging it are separate events: the
  // save returns as soon as the note and its triage row are durable, and the
  // triage runs afterwards. This follows the receipt so the UI can say which
  // stage it is at instead of implying the work is done at save.
  const [triage, setTriage] = useState<MeetingTriageView | null>(null);
  /** Bumped to cancel whatever poll loop is running (new save, dismiss,
   *  unmount); every callback checks it before touching state. */
  const triageGenRef = useRef(0);
  const triageTimerRef = useRef<ReturnType<typeof setTimeout>>();

  const stopTriagePolling = useCallback(() => {
    triageGenRef.current += 1;
    clearTimeout(triageTimerRef.current);
  }, []);

  /** Show `meeting`'s triage and poll it, with backoff, until it settles.
   *  `fetchNow` asks the daemon immediately (a reload, a manual check);
   *  otherwise the first poll waits one delay. Bounded by MAX_TRIAGE_POLLS
   *  and MAX_TRIAGE_POLL_ERRORS — then it stops and offers a manual check. */
  const followTriage = useCallback((
    meeting: LastSavedMeeting,
    initial: MeetingTriageReceipt | null,
    fetchNow: boolean,
  ) => {
    stopTriagePolling();
    const gen = triageGenRef.current;
    const live = () => gen === triageGenRef.current;
    setTriage({ meeting, receipt: initial, unavailable: false, stalled: false, error: null });
    let polls = 0;
    let errors = 0;
    const tick = async () => {
      if (!live()) return;
      polls += 1;
      try {
        const receipt = await api.getMeetingTriage(meeting.projectId, meeting.recordingId);
        if (!live()) return;
        errors = 0;
        setTriage(v => v && { ...v, receipt, unavailable: false, stalled: false, error: null });
        if (isTriageSettled(receipt.status)) return;
      } catch (e) {
        if (!live()) return;
        if ((e as { status?: number }).status === 404) {
          setTriage(v => v && { ...v, unavailable: true });
          return;
        }
        errors += 1;
        if (errors >= MAX_TRIAGE_POLL_ERRORS) {
          setTriage(v => v && { ...v, stalled: true, error: (e as Error).message || 'request failed' });
          return;
        }
      }
      if (polls >= MAX_TRIAGE_POLLS) {
        setTriage(v => v && { ...v, stalled: true });
        return;
      }
      triageTimerRef.current = setTimeout(() => void tick(), triagePollDelay(polls));
    };
    if (initial && isTriageSettled(initial.status) && !fetchNow) return;
    if (fetchNow) void tick();
    else triageTimerRef.current = setTimeout(() => void tick(), triagePollDelay(0));
  }, [stopTriagePolling]);

  /** Record that a meeting note landed, and start following its triage. A
   *  daemon that returned no receipt predates triage: say so, don't poll. */
  const noteSaved = useCallback((meeting: LastSavedMeeting, receipt: MeetingTriageReceipt | undefined) => {
    if (!receipt) {
      stopTriagePolling();
      setTriage({ meeting, receipt: null, unavailable: true, stalled: false, error: null });
      return;
    }
    writeLastSaved(meeting);
    followTriage(meeting, receipt, false);
  }, [followTriage, stopTriagePolling]);

  // After a reload, pick the last saved meeting's triage back up. Unmount
  // cancels any poll in flight.
  useEffect(() => {
    const last = readLastSaved();
    if (last) followTriage(last, null, true);
    return () => stopTriagePolling();
  }, [followTriage, stopTriagePolling]);

  /** Ask the daemon to re-run a failed or skipped triage. */
  const retryTriage = useCallback(async (): Promise<boolean> => {
    const meeting = triage?.meeting;
    if (!meeting) return false;
    try {
      const receipt = await api.retryMeetingTriage(meeting.projectId, meeting.recordingId);
      followTriage(meeting, receipt, false);
      return true;
    } catch (e) {
      setTriage(v => v && { ...v, error: `Couldn't retry the triage: ${(e as Error).message || 'request failed'}` });
      return false;
    }
  }, [triage, followTriage]);

  /** Check the triage again now (after polling gave up). */
  const refreshTriage = useCallback(() => {
    if (triage) followTriage(triage.meeting, triage.receipt, true);
  }, [triage, followTriage]);

  /** Stop following the last meeting's triage. The triage itself carries on. */
  const dismissTriage = useCallback(() => {
    stopTriagePolling();
    setTriage(null);
    clearLastSaved();
  }, [stopTriagePolling]);

  const saveNote = useCallback(
    async (projectId: string, title: string, body: string, recordingId: string, meeting?: MeetingSaveMeta) => {
      // kind:'meeting' hands the note to the daemon's durable Orchestrator
      // triage. `recordingId` makes the save idempotent: a retry after a lost
      // response comes back as the same note, not a second one.
      const created = await api.createProjectNote(projectId, { title, body, kind: 'meeting', recordingId, ...(meeting ? { meeting } : {}) });
      unsavedRef.current = null;
      stopRequestedRef.current = false;
      setDraftPersistenceError(null);
      clearDraft(startedAtRef.current.toISOString());
      // Saved and cleared — a late chunk must not resurrect the draft.
      targetRef.current = null;
      return created;
    },
    [clearDraft]
  );

  /** One save attempt. Failure keeps the transcript for `retrySave`; a save
   *  already in flight makes a second attempt a no-op, not a second note. */
  const attemptSave = useCallback(
    async (t: MeetingTarget, title: string, body: string, recordingId: string, meeting?: MeetingSaveMeta, backfill?: number): Promise<SavedNoteRef | null> => {
      if (savingRef.current) return null;
      savingRef.current = true;
      const { projectId } = t;
      try {
        const created = await saveNote(projectId, title, body, recordingId, meeting);
        const noteId = created.id;
        // Usage-only signal (no transcript in the payload) — mirrors useDictation.
        emitActivity('dictation_completed', 'voice', { char_count: body.length });
        noteSaved({
          projectId, projectName: t.projectName, recordingId, noteId,
          savedAt: new Date().toISOString(),
          title: meeting?.title ?? title,
          ...(durationOf(meeting) !== undefined ? { durationSeconds: durationOf(meeting) } : {}),
          ...(backfill ? { backfill } : {}),
        }, created.triage);
        resetMeetingFields();
        setState('idle');
        setTarget(null);
        return { projectId, noteId };
      } catch (e) {
        if (isMeetingDeleted(e)) {
          // Final: the meeting was deleted elsewhere, so every retry would get the same 410. The words stay
          // as a draft on this Mac; there is nothing to retry (no unsaved transcript is offered).
          unsavedRef.current = null;
          stopRequestedRef.current = false;
          draftKeptRef.current = true;
          setError('This meeting was deleted, so it was not saved.', 'meeting-deleted');
          setState('error');
          return null;
        }
        setError(`Couldn't save the meeting note: ${(e as Error).message || 'request failed'}. Your transcript is kept — retry the save.`, 'save-failed');
        setState('error');
        return null;
      } finally {
        savingRef.current = false;
      }
    },
    [saveNote, noteSaved, resetMeetingFields]
  );

  /** Stop recording, transcribe the tail, and save the note. Resolves to the
   *  saved note's identity so callers can deep-link to it, or null. */
  const stop = useCallback(async (): Promise<SavedNoteRef | null> => {
    if (nativeRef.current && nativeApiRef.current) return nativeApiRef.current.stop();
    const currentState = stateRef.current;
    const targetForSave = targetRef.current;
    if ((currentState !== 'recording' && currentState !== 'paused' && currentState !== 'stop-unconfirmed') || !targetForSave || stoppingRef.current
      || resumingRef.current || pausePromiseRef.current) return null;
    const recordingId = recordingIdRef.current;
    const lifecycleGeneration = ++lifecycleGenerationRef.current;
    // The recording's real end: the pause instant when stopping from paused
    // (nothing was captured after it), otherwise now.
    // A retry after an unconfirmed stop keeps the ORIGINAL stop instant.
    if (currentState !== 'stop-unconfirmed' || !stopInstantRef.current) {
      stopInstantRef.current = new Date(currentState !== 'recording' && pausedAtRef.current ? pausedAtRef.current : Date.now()).toISOString();
    }
    const endedAt = stopInstantRef.current;
    stopRequestedRef.current = true;
    stoppingRef.current = true;
    try {
      setState('finishing');
      stateRef.current = 'finishing';
      if (currentState === 'recording') flushChunk(); // paused tail was already flushed
      teardownAudio();

      // A second idempotent stop is intentional when finishing from paused:
      // it proves the native helper is no longer capturing after a prior
      // pause-stop reported an error.
      // A failed pre-read draft write means returned WAVs must remain unread.
      const farStopError = await stopSystemAudio(!draftWriteFailedRef.current);
      if (recordingIdRef.current !== recordingId || lifecycleGenerationRef.current !== lifecycleGeneration) return null;
      await queueRef.current;      // mic chunks transcribed (or gap-marked)
      if (recordingIdRef.current !== recordingId || lifecycleGenerationRef.current !== lifecycleGeneration) return null;
      await farQueueRef.current;   // far-side chunks likewise
      if (recordingIdRef.current !== recordingId || lifecycleGenerationRef.current !== lifecycleGeneration) return null;
      if (farStopError) {
        if (!stopFailureGapRecordedRef.current) {
          farStashRef.current.parts.push(GAP_MARKER);
          setFailedChunks(n => n + 1);
          stopFailureGapRecordedRef.current = true;
        }
        setSystemAudioError(farStopError);
      }
      if (!nativeStopUnresolvedRef.current) farCaptureGenerationRef.current += 1;
      const transcript = composeTranscriptBody(partsRef.current, liveFarParts());
      const composed = meetingNoteBody(transcript, userNotesRef.current);
      if (!composed) {
        if (farStopError && nativeStopUnresolvedRef.current) {
          setError(`System audio shutdown is unconfirmed: ${farStopError}. No note was saved; retry Stop & save or discard the recording.`, 'other-side-failed');
          stateRef.current = 'stop-unconfirmed';
          setState('stop-unconfirmed');
          return null;
        }
        // Nothing heard and nothing typed — honest outcome, no empty note.
        clearDraft(startedAtRef.current.toISOString());
        targetRef.current = null;
        setError('No speech was transcribed — no note was saved.', 'nothing-said');
        setState('error');
        return null;
      }
      const autoTitle = meetingNoteTitle(startedAtRef.current);
      const meeting = buildMeetingMeta({
        userTitle: meetingTitleRef.current,
        autoTitle,
        startedAt: startedAtRef.current.toISOString(),
        endedAt,
        sides: currentSides(),
        attendees: attendeesRef.current,
      });
      // The note keeps the same name the meeting row gets.
      const title = meeting.title;
      const noteRecordingId = meetingIdRef.current;
      // Freeze the exact title and body (and the latest notes) into the draft
      // BEFORE the save can fail or its response be lost: a recovery then
      // re-sends the same bytes under the same id, which the daemon treats as
      // the same note.
      captureInFlightRef.current = {
        mic: false,
        system: Boolean(activeSources?.system && nativeStopUnresolvedRef.current),
      };
      if (nativeStopUnresolvedRef.current) {
        // Keep the draft composable with its interruption notice until native
        // shutdown is confirmed; a frozen body would hide uncertain coverage.
        if (!stashDraft()) draftWriteFailureRef.current();
      } else if (!stashDraft({ title, body: composed, meeting })) {
        draftWriteFailureRef.current();
      }
      unsavedRef.current = { title, body: composed, recordingId: noteRecordingId, meeting };
      if (farStopError && nativeStopUnresolvedRef.current) {
        setError(`System audio shutdown is unconfirmed (${farStopError}). Your captured transcript and notes are kept; retry Stop & save or discard the recording.`, 'other-side-failed');
        stateRef.current = 'stop-unconfirmed';
        setState('stop-unconfirmed');
        return null;
      }
      return await attemptSave(targetForSave, title, composed, noteRecordingId, meeting);
    } finally {
      stoppingRef.current = false;
    }
  }, [state, target, flushChunk, teardownAudio, stopSystemAudio, liveFarParts, attemptSave, stashDraft, clearDraft]);

  /** Re-attempt the note save after a failure (transcript was retained). */
  const retrySave = useCallback(async (): Promise<SavedNoteRef | null> => {
    const unsaved = unsavedRef.current;
    if (!unsaved || !target || savingRef.current || (stopRequestedRef.current && nativeStopUnresolvedRef.current)) return null;
    setError(null);
    setState('finishing');
    // The SAME recording id as the failed attempt — never a fresh one: if the
    // first save landed and only its response was lost, this returns it.
    return attemptSave(target, unsaved.title, unsaved.body, unsaved.recordingId, unsaved.meeting, unsaved.backfill);
  }, [target, attemptSave]);

  // ── The native recorder ────────────────────────────────────────────────────
  // The contract is the header of `ui/desktop/src-tauri/src/meeting_recorder.rs`. The order that is safe:
  // subscribe to the events (all five, awaited), THEN `meeting_status`, THEN act. A recording belongs to the
  // app, not to this window: a reload finds it running (and the events it missed are not sent again, so the
  // lines live in the recovery draft), and unmounting only unsubscribes.
  const levelAccRef = useRef({ meSum: 0, meN: 0, thSum: 0, thN: 0 });
  const levelBarsRef = useRef<{ you: number[]; them: number[] }>({ you: [], them: [] });
  const heardRef = useRef({ you: false, them: false, since: 0 });
  const moveTo = useCallback((next: MeetingDictationState) => { stateRef.current = next; setState(next); }, []);
  const stopNativeTimers = useCallback(() => { clearInterval(timerRef.current); clearInterval(levelTimerRef.current); }, []);
  const resetHeard = useCallback((them: boolean) => {
    heardRef.current = { you: false, them, since: Date.now() };
    setNativeHeard(heardRef.current);
  }, []);
  /** The clock and the level bars. The clock is the RECORDER's: it runs through pauses, so a line's time
   *  and the elapsed time agree; a pause freezes the display, not the clock. */
  const startNativeTimers = useCallback(() => {
    stopNativeTimers();
    const tick = () => {
      const at = pausedAtRef.current ?? Date.now();
      setElapsedSeconds(Math.max(0, Math.floor((at - clockZeroRef.current) / 1000)));
      setNativeWarnings(w => pruneWarnings(w, Date.now()));
    };
    tick();
    timerRef.current = setInterval(tick, 1000);
    levelTimerRef.current = setInterval(() => {
      if (stateRef.current === 'paused') return;
      const a = levelAccRef.current;
      const you = a.meN ? a.meSum / a.meN : 0;
      const them = a.thN ? a.thSum / a.thN : 0;
      levelAccRef.current = { meSum: 0, meN: 0, thSum: 0, thN: 0 };
      levelBarsRef.current = { you: pushLevel(levelBarsRef.current.you, you), them: pushLevel(levelBarsRef.current.them, them) };
      setLevels(levelBarsRef.current);
    }, LEVEL_STEP_MS);
  }, [stopNativeTimers]);
  const clearNativeView = useCallback(() => {
    stopNativeTimers();
    levelAccRef.current = { meSum: 0, meN: 0, thSum: 0, thN: 0 };
    levelBarsRef.current = { you: [], them: [] };
    setLevels(levelBarsRef.current);
    setNativeWarnings([]);
    resetHeard(false);
    setNativeRevision(n => n + 1);
  }, [stopNativeTimers, resetHeard]);

  /** Wait (bounded) until the recorder says this meeting has stopped; the event is the quick way, the status is the net. */
  const waitStopped = useCallback(async (s: NativeSession, timeoutMs: number) => {
    const end = Date.now() + timeoutMs;
    while (!s.stopped && Date.now() < end) {
      await new Promise<void>(resolve => {
        const t = setTimeout(resolve, 2000);
        s.waiters.push(() => { clearTimeout(t); resolve(); });
      });
      if (s.stopped) break;
      try {
        const st = await meetingStatus();
        if (st.meetingId !== s.meetingId || st.state === 'stopped' || st.state === 'failed' || st.state === 'idle') break;
      } catch { /* keep waiting */ }
    }
  }, []);

  /** Every line of a meeting arrives before its `stopped` (the contract), but the command's answer and the events travel
   *  separately: after the receipt, wait for `stopped` (up to 2 s; after a reload the event is already gone) so the
   *  last line is in the note. */
  const awaitStopped = useCallback(async (s: NativeSession) => {
    if (s.stopped) return;
    await new Promise<void>(resolve => {
      const t = setTimeout(resolve, 2000);
      s.waiters.push(() => { clearTimeout(t); resolve(); });
    });
  }, []);

  /** `meeting_stop`: the receipt. `stop-timeout` and `stopping` are not failures: the recorder finishes by itself and
   *  keeps the receipt, so wait for `stopped` and ask again. */
  const collectReceipt = useCallback(async (s: NativeSession): Promise<{ receipt: MeetingStopReceipt | null; error: string | null }> => {
    for (let attempt = 0; attempt < 3; attempt++) {
      try {
        return { receipt: await meetingStop(s.meetingId), error: null };
      } catch (e) {
        const err = asMeetingError(e);
        if (err.code === 'stop-timeout' || err.code === 'stopping') { await waitStopped(s, 40_000); continue; }
        return { receipt: null, error: err.code };
      }
    }
    return { receipt: null, error: 'stop-timeout' };
  }, [waitStopped]);

  /** The meeting has ended (the owner pressed End meeting, or a reload found it stopping): collect the receipt,
   *  compose the note from the lines, and save it by the same path the old pipeline uses. */
  const finishNative = useCallback(async (s: NativeSession): Promise<SavedNoteRef | null> => {
    const targetForSave = targetRef.current;
    const lifecycle = ++lifecycleGenerationRef.current;
    s.ending = true;
    stopRequestedRef.current = true;
    stoppingRef.current = true;
    try {
      moveTo('finishing');
      stopNativeTimers();
      const got = await collectReceipt(s);
      if (nativeRef.current !== s || lifecycleGenerationRef.current !== lifecycle) return null;
      if (!got.receipt && got.error !== 'not-active') {
        // The recorder did not confirm the end: stay where the meeting was, so End meeting can be pressed again.
        s.ending = false;
        stopRequestedRef.current = false;
        moveTo(pausedAtRef.current !== null ? 'paused' : 'recording');
        startNativeTimers();
        setError('Could not end the meeting.', 'end-failed');
        return null;
      }
      // Every line of the meeting is emitted before its `stopped`, but the answer and the events travel separately.
      await awaitStopped(s);
      if (nativeRef.current !== s || lifecycleGenerationRef.current !== lifecycle) return null;
      const receipt = got.receipt;
      setNativeWarnings([]); // rule 1: nothing is taken back at the end, so drop what was shown
      noteRecorderState('stopped');
      if (receipt) s.backfill = receipt.backfill ?? 0;
      const durationMs = receipt?.durationMs ?? Math.max(0, Date.now() - clockZeroRef.current);
      const startedIso = new Date(clockZeroRef.current).toISOString();
      const endedAt = new Date(clockZeroRef.current + durationMs).toISOString();
      setElapsedSeconds(Math.round(durationMs / 1000));
      const composed = meetingNoteBody(composeNativeTranscript(s.segments), userNotesRef.current);
      if (!composed || !targetForSave) {
        // Nothing heard and nothing typed — honest outcome, no empty note.
        clearDraft(startedAtRef.current.toISOString());
        targetRef.current = null;
        nativeRef.current = null;
        setNativeActiveMarker(null);
        setError('No speech was transcribed — no note was saved.', 'nothing-said');
        moveTo('error');
        return null;
      }
      const meeting = buildMeetingMeta({
        userTitle: meetingTitleRef.current,
        autoTitle: meetingNoteTitle(startedAtRef.current),
        startedAt: startedIso,
        endedAt,
        sides: nativeSidesCaptured(s.asked, receipt, s.segments),
        attendees: attendeesRef.current,
      });
      const title = meeting.title;
      captureInFlightRef.current = { mic: false, system: false };
      // Freeze the exact title and body before the save can fail or its answer be lost (same rule as the old stop).
      stashDraft({ title, body: composed, meeting });
      unsavedRef.current = { title, body: composed, recordingId: s.meetingId, meeting, ...(s.backfill ? { backfill: s.backfill } : {}) };
      nativeRef.current = null;
      setNativeActiveMarker(null);
      return await attemptSave(targetForSave, title, composed, s.meetingId, meeting, s.backfill);
    } finally {
      stoppingRef.current = false;
    }
  }, [collectReceipt, awaitStopped, moveTo, stopNativeTimers, startNativeTimers, clearDraft, stashDraft, attemptSave, setError]);

  /** The recorder ended the meeting on its own (`meeting_state: failed`). It stays the active meeting until its receipt
   *  is collected, so collect it; keep what was heard as a recovery draft; show the cause by its code. */
  const failNative = useCallback(async (s: NativeSession, reason: string | undefined) => {
    if (s.ending) return;
    s.ending = true;
    stoppingRef.current = true;
    lifecycleGenerationRef.current += 1;
    try {
      moveTo('finishing');
      stopNativeTimers();
      setNativeWarnings([]);
      const got = await collectReceipt(s);
      if (nativeRef.current !== s) return;
      await awaitStopped(s);
      if (nativeRef.current !== s) return;
      if (got.receipt) s.backfill = got.receipt.backfill ?? 0;
      const durationMs = got.receipt?.durationMs ?? Math.max(0, Date.now() - clockZeroRef.current);
      const words = s.segments.length > 0 || userNotesRef.current.trim().length > 0;
      captureInFlightRef.current = { mic: false, system: false };
      if (words && stashDraft()) {
        draftKeptRef.current = true;
        setRecoveredDrafts(readDrafts().filter(d => draftBody(d).length > 0));
      } else if (!words) clearDraft(startedAtRef.current.toISOString());
      nativeRef.current = null;
      setNativeActiveMarker(null);
      targetRef.current = null;
      setTarget(null);
      setActiveSources(null);
      setElapsedSeconds(Math.round(durationMs / 1000));
      setError('The recorder stopped.', recorderFailureCode(reason ?? got.receipt?.reason));
      moveTo('error');
    } finally {
      stoppingRef.current = false;
    }
  }, [collectReceipt, awaitStopped, moveTo, stopNativeTimers, stashDraft, clearDraft, setActiveSources, setError]);

  const nativeStart = useCallback(async (nextTarget: MeetingTarget, o: { mic: boolean; system: boolean; app: SystemAudioApp | null }) => {
    startingRef.current = true;
    setNativeStarting(true);
    const fail = (message: string, code: MeetingFailureCode) => {
      setError(message, code);
      resetMeetingFields(); // a failed start: nothing chosen in the picker may ride into a later session
      moveTo('error');
    };
    try {
      await nativeReadyRef.current;
      // A reload may have found a meeting already running: it is the one in hand, never start a second.
      if (nativeRef.current || !nativeCapsRef.current?.recorder) return;
      if (discardInFlightRef.current) { fail('The last meeting is still closing.', 'previous-meeting-closing'); return; }
      // A chosen app is a promise of isolation: if it is not running, refuse rather than record everything.
      if (o.app) {
        const running = await listSystemAudioApps();
        if (appAvailability(o.app, running) !== 'available') { fail(unavailableAppMessage(o.app, running), 'single-app-unavailable'); return; }
      }
      draftKeptRef.current = false;
      draftWriteFailedRef.current = false;
      setError(null);
      setFailedChunks(0);
      setElapsedSeconds(0);
      pausedAtRef.current = null;
      pausedMillisecondsRef.current = 0;
      stopRequestedRef.current = false;
      setPendingTranscriptions(0);
      setNearChunksHeard(0);
      setFarChunksHeard(0);
      setSystemAudioError(null);
      setUserNotes('');
      userNotesRef.current = '';
      partsRef.current = [];
      captureInFlightRef.current = { mic: o.mic, system: o.system };
      setDraftPersistenceError(null);
      unsavedRef.current = null;
      recordingIdRef.current += 1;
      clearNativeView();
      const meetingId = newRecordingId();
      meetingIdRef.current = meetingId;
      const sides: 'mic' | 'system' | 'both' = o.mic && o.system ? 'both' : o.system ? 'system' : 'mic';
      const sources: RecordingSources = { mic: o.mic, system: o.system, app: o.system ? o.app : null };
      // Reserve a durable recovery slot before the recorder starts: a full or unwritable store is a start-time error.
      const startedAt = new Date();
      try {
        while (localStorage.getItem(draftKey(startedAt.toISOString())) !== null) startedAt.setTime(startedAt.getTime() + 1);
        startedAtRef.current = startedAt;
        targetRef.current = nextTarget;
        const session: NativeSession = { meetingId, asked: sides, segments: [], startResolved: false, ending: false, stopped: false, backfill: 0, waiters: [] };
        nativeRef.current = session;
        activeSourcesRef.current = sources;
        clockZeroRef.current = Date.now();
        if (!stashDraft()) throw new Error('draft');
      } catch {
        nativeRef.current = null;
        targetRef.current = null;
        activeSourcesRef.current = null;
        setDraftPersistenceError('A recovery draft could not be saved on this device, so recording did not start.');
        fail('A recovery draft could not be saved on this device, so recording did not start.', 'draft-unwritable');
        return;
      }
      const session = nativeRef.current!;
      setNativeActiveMarker(meetingId);
      noteRecorderState('starting');
      try {
        const res = await meetingStart({
          meetingId, sides,
          ...(o.system && o.app ? { includeBundleId: o.app.bundleId } : {}),
          vocabulary: buildVocabulary(meetingTitleRef.current, attendeesRef.current.map(a => a.displayName)),
        });
        if (nativeRef.current !== session) return; // discarded while starting: the discard owns it now
        clockZeroRef.current = Date.now();
        session.startResolved = true;
        setActiveSources(sources);
        setTarget(nextTarget);
        void res;
        stashDraft();
        resetHeard(false);
        startNativeTimers();
        if (session.failedWhileStarting !== undefined) { void failNative(session, session.failedWhileStarting); return; }
        moveTo('recording');
      } catch (e) {
        noteRecorderState('idle');
        if (nativeRef.current === session) {
          clearDraft(startedAt.toISOString());
          nativeRef.current = null;
          targetRef.current = null;
          activeSourcesRef.current = null;
          setNativeActiveMarker(null);
          stopNativeTimers();
        }
        const err = asMeetingError(e);
        fail(err.message || err.code, recorderFailureCode(err.code));
      }
    } finally {
      startingRef.current = false;
      setNativeStarting(false);
    }
  }, [clearNativeView, failNative, moveTo, resetHeard, resetMeetingFields, clearDraft, setActiveSources, setError, setSystemAudioError, startNativeTimers, stashDraft, stopNativeTimers]);

  const nativePause = useCallback((): Promise<boolean> => {
    const s = nativeRef.current;
    if (!s || pausePromiseRef.current) return pausePromiseRef.current ?? Promise.resolve(false);
    if (stateRef.current !== 'recording' || s.ending || startingRef.current || stoppingRef.current || resumingRef.current) return Promise.resolve(false);
    const at = Date.now();
    pausedAtRef.current = at;
    setPausedTimeKnown(true);
    setElapsedSeconds(Math.max(0, Math.floor((at - clockZeroRef.current) / 1000)));
    moveTo('pausing');
    const op = (async () => {
      try {
        await meetingPause(s.meetingId);
        if (nativeRef.current === s && stateRef.current === 'pausing') moveTo('paused');
        setError(null);
        return true;
      } catch {
        pausedAtRef.current = null;
        if (nativeRef.current === s && stateRef.current === 'pausing') moveTo('recording');
        setError('Could not pause the meeting.', 'pause-resume-failed');
        return false;
      } finally {
        pausePromiseRef.current = null;
      }
    })();
    pausePromiseRef.current = op;
    return op;
  }, [moveTo, setError]);

  const nativeResume = useCallback(async (): Promise<boolean> => {
    const s = nativeRef.current;
    if (!s || stateRef.current !== 'paused' || resumingRef.current || stoppingRef.current || savingRef.current || pausePromiseRef.current || s.ending) return false;
    resumingRef.current = true;
    moveTo('resuming');
    try {
      await meetingResume(s.meetingId);
      if (nativeRef.current !== s) return false;
      pausedAtRef.current = null;
      setError(null);
      resetHeard(false);
      moveTo('recording');
      return true;
    } catch {
      if (nativeRef.current === s) { moveTo('paused'); setError('Could not resume the meeting.', 'pause-resume-failed'); }
      return false;
    } finally {
      resumingRef.current = false;
    }
  }, [moveTo, resetHeard, setError]);

  const nativeStop = useCallback(async (): Promise<SavedNoteRef | null> => {
    const s = nativeRef.current;
    if (!s || s.ending || stoppingRef.current || resumingRef.current || pausePromiseRef.current) return null;
    if (stateRef.current !== 'recording' && stateRef.current !== 'paused') return null;
    return finishNative(s);
  }, [finishNative]);

  const nativeDiscard = useCallback(() => {
    const s = nativeRef.current;
    // A save that failed leaves a stopped meeting whose audio is still on disk: deleting its words deletes it too.
    const toDelete = s?.meetingId ?? unsavedRef.current?.recordingId;
    lifecycleGenerationRef.current += 1;
    stopRequestedRef.current = false;
    stopNativeTimers();
    targetRef.current = null;
    unsavedRef.current = null;
    recordingIdRef.current += 1;
    nativeRef.current = null;
    setNativeActiveMarker(null);
    setNativeWarnings([]);
    setNearChunksHeard(0);
    setFarChunksHeard(0);
    setPendingTranscriptions(0);
    setUserNotes('');
    resetMeetingFields();
    // A draft already handed to the recovery card is the owner's to save or dismiss there.
    if (!draftKeptRef.current) clearDraft(startedAtRef.current.toISOString());
    setTarget(null);
    setError(null);
    stateRef.current = 'idle';
    setState('idle');
    // The recorder deletes the audio (it takes up to ~18 s; it must be asked again after not-active, stopping or
    // stop-timeout) and the next Start waits for it. A draft id from before the recorder has no folder.
    if (toDelete && !toDelete.startsWith('legacy-')) {
      const run = (async () => {
        for (let attempt = 0; attempt < 6; attempt++) {
          try {
            const r = await meetingDiscard(toDelete);
            // The daemon has no route to delete a meeting's stored lines yet; say so rather than pretend.
            if (r.segmentsMayRemain) console.warn('[meeting] discarded; the daemon may still hold transcript lines for this meeting (no delete route exists yet)');
            return;
          } catch (e) {
            const code = asMeetingError(e).code;
            if (code === 'not-active' || code === 'stopping' || code === 'stop-timeout') { await new Promise(resolve => setTimeout(resolve, 1000 * (attempt + 1))); continue; }
            return;
          }
        }
      })();
      discardInFlightRef.current = run;
      void run.finally(() => { if (discardInFlightRef.current === run) discardInFlightRef.current = null; });
    }
  }, [stopNativeTimers, resetMeetingFields, clearDraft, setError]);

  /** Take the recorder's answer to `meeting_status` as the truth about what is running: a reload (or a second window of
   *  the app) must find a meeting where it left it. */
  const adoptStatus = useCallback(async (st: MeetingStatus) => {
    noteRecorderState(st.state);
    if (st.state === 'idle' || !st.meetingId) {
      if (nativeActiveMarker()) { setNativeActiveMarker(null); setRecoveredDrafts(readDrafts()); }
      return;
    }
    if (nativeRef.current?.meetingId === st.meetingId) return;
    const id = st.meetingId;
    const d = readDrafts().find(x => x.recordingId === id && x.native);
    if (!d?.native) {
      // Nothing says which project this meeting belongs to: end it so it is not left recording unseen. Its sound stays on this Mac.
      try { await meetingStop(id); } catch { /* it ends by itself */ }
      setNativeActiveMarker(null);
      setError('The meeting could not be found after a reload.', 'meeting-lost');
      moveTo('error');
      return;
    }
    const session: NativeSession = {
      meetingId: id, asked: meetingSidesOf(d.native.sources) ?? 'mic', segments: d.native.segments, startResolved: true,
      ending: false, stopped: false, backfill: st.backfill ?? 0, waiters: [],
    };
    nativeRef.current = session;
    pipelineUsedRef.current = 'native'; // a Discard after a reload deletes this meeting's audio too
    meetingIdRef.current = id;
    startedAtRef.current = new Date(d.startedAt);
    targetRef.current = { projectId: d.projectId, projectName: d.projectName };
    clockZeroRef.current = d.native.clockZero;
    setTarget(targetRef.current);
    setActiveSources(d.native.sources);
    userNotesRef.current = d.userNotes ?? '';
    setUserNotes(d.userNotes ?? '');
    setMeetingTitle(d.meetingTitle ?? '');
    attendeesRef.current = d.attendees ?? [];
    setAttendees(attendeesRef.current);
    setRecoveredDrafts(list => list.filter(x => x.recordingId !== id));
    setNativeRevision(n => n + 1);
    resetHeard(st.farSideConfirmed === true);
    setNativeActiveMarker(id);
    if (st.state === 'failed') { void failNative(session, st.reason); return; }
    if (st.state === 'stopping' || st.state === 'stopped') { void finishNative(session); return; }
    if (st.state === 'paused') { pausedAtRef.current = Date.now(); setPausedTimeKnown(false); }
    startNativeTimers();
    moveTo(st.state === 'paused' ? 'paused' : 'recording');
  }, [failNative, finishNative, moveTo, resetHeard, setActiveSources, setError, setMeetingTitle, startNativeTimers]);

  // The events. Handlers are read through a ref so the one subscription always runs the current code.
  nativeHandlersRef.current = {
    state: e => {
      const s = nativeRef.current;
      if (!s || e.meetingId !== s.meetingId) return;
      noteRecorderState(e.state);
      if (e.state === 'failed') {
        setNativeWarnings([]);
        if (!s.startResolved) s.failedWhileStarting = e.reason ?? '';
        else void failNative(s, e.reason);
      } else if (e.state === 'stopped') {
        s.stopped = true;
        setNativeWarnings([]);
        s.waiters.splice(0).forEach(wake => wake());
        // A stop nobody here asked for (another window, the app's own end): move to the finish path, never stay "recording".
        if (!s.ending && s.startResolved) void finishNative(s);
      } else if (e.state === 'paused') {
        if (stateRef.current === 'recording' || stateRef.current === 'pausing') {
          if (pausedAtRef.current === null) pausedAtRef.current = Date.now();
          moveTo('paused');
        }
      } else if (e.state === 'recording') {
        if (stateRef.current === 'paused' || stateRef.current === 'resuming') { pausedAtRef.current = null; resetHeard(false); moveTo('recording'); }
      }
    },
    level: e => {
      const s = nativeRef.current;
      if (!s || e.meetingId !== s.meetingId) return;
      const a = levelAccRef.current;
      a.meSum += levelBar(e.me); a.meN += 1;
      a.thSum += levelBar(e.them); a.thN += 1;
      const h = heardRef.current;
      const you = h.you || e.me > HEARD_LEVEL;
      const them = h.them || e.them > HEARD_LEVEL;
      if (you !== h.you || them !== h.them) { heardRef.current = { ...h, you, them }; setNativeHeard(heardRef.current); }
    },
    segment: e => {
      const s = nativeRef.current;
      if (!s || e.meetingId !== s.meetingId) return;
      const before = s.segments;
      s.segments = insertSegment(s.segments, { track: e.track, startMs: e.startMs, endMs: e.endMs, text: e.text });
      if (s.segments === before) return;
      if (e.track === 'me') setNearChunksHeard(n => n + 1); else setFarChunksHeard(n => n + 1);
      setNativeRevision(n => n + 1);
      stashDraft(); // a failed write sets draftPersistenceError, which the panel shows
    },
    warning: e => {
      const s = nativeRef.current;
      if (!s || e.meetingId !== s.meetingId) return;
      const now = Date.now();
      setNativeWarnings(w => applyWarning(pruneWarnings(w, now), e, now));
    },
    systemAudioReady: () => {
      if (!nativeRef.current) return;
      if (!heardRef.current.them) { heardRef.current = { ...heardRef.current, them: true }; setNativeHeard(heardRef.current); }
    },
  };
  nativeApiRef.current = { start: nativeStart, pause: nativePause, resume: nativeResume, stop: nativeStop, discard: nativeDiscard };

  // Ask once whether the recorder is here (fail closed), subscribe, then read what is running. Unmounting only
  // unsubscribes: a recording must survive a reload, so it is never stopped from here.
  useEffect(() => {
    let alive = true;
    let off: (() => void) | null = null;
    nativeReadyRef.current = (async () => {
      const caps = await meetingCapabilities();
      if (!alive || !caps.recorder) return;
      try {
        off = await listenMeetingEvents({
          state: e => nativeHandlersRef.current?.state(e), level: e => nativeHandlersRef.current?.level(e),
          segment: e => nativeHandlersRef.current?.segment(e), warning: e => nativeHandlersRef.current?.warning(e),
          systemAudioReady: () => nativeHandlersRef.current?.systemAudioReady(),
        });
      } catch { return; } // cannot listen: the old pipeline carries on, as it did before the recorder existed
      if (!alive) { off(); off = null; return; }
      nativeCapsRef.current = { recorder: true, systemAudio: caps.systemAudio };
      setNativeMode(true);
      try { await adoptStatus(await meetingStatus()); } catch { /* no status: nothing is running that we know of */ }
    })();
    return () => { alive = false; off?.(); off = null; clearInterval(levelTimerRef.current); };
  }, []); // eslint-disable-line react-hooks/exhaustive-deps

  /** Discard the recording (and any unsaved transcript) without saving. */
  const discard = useCallback(() => {
    if ((pipelineUsedRef.current === 'native' || nativeRef.current) && nativeApiRef.current) { nativeApiRef.current.discard(); return; }
    lifecycleGenerationRef.current += 1;
    stopRequestedRef.current = false;
    teardownAudio();
    // The far-side helper is a SEPARATE process and does not stop with the
    // mic: without this it kept recording the call after the user discarded,
    // and each chunk it delivered re-created the draft they had just thrown
    // away. `targetRef` is nulled first so any continuation already queued on
    // `farQueueRef` finds nothing to stash.
    targetRef.current = null;
    void stopSystemAudio(false);
    bufferRef.current = [];
    bufferedRef.current = 0;
    partsRef.current = [];
    unsavedRef.current = null;
    // Retire this recording's identity: any far-side chunk still in flight is
    // now stamped to a recording that no longer exists and is ignored.
    recordingIdRef.current += 1;
    farCaptureGenerationRef.current += 1;
    stateRef.current = 'idle';
    setFarChunksHeard(0);
    setSystemAudioError(null);
    setNearChunksHeard(0);
    setPendingTranscriptions(0);
    setUserNotes('');
    resetMeetingFields();
    // A draft already handed to the recovery card is the user's to save or
    // dismiss there — closing the error panel must not delete it.
    if (!draftKeptRef.current) clearDraft(startedAtRef.current.toISOString());
    setTarget(null);
    setError(null);
    setState('idle');
  }, [teardownAudio, clearDraft, stopSystemAudio, resetMeetingFields]);

  /** Save a crash-recovered transcript as the meeting note it should have
   *  been. Same path as a live save, so the kanban extraction runs too. */
  const recoverDraft = useCallback(async (d: MeetingDraft): Promise<SavedNoteRef | null> => {
    const body = draftBody(d);
    const meeting = recoveryMeetingMeta(d);
    const title = d.title ?? meeting.title;
    // The id the recording was minted with (or, for an old draft, one derived
    // from its start time) — so a meeting whose live save actually landed is
    // matched to that note instead of filed twice.
    const recordingId = draftRecordingId(d);
    try {
      const created = await api.createProjectNote(d.projectId, { title, body, kind: 'meeting', recordingId, meeting });
      emitActivity('dictation_completed', 'voice', { char_count: body.length });
      clearDraft(d.startedAt);
      setRecoveredDrafts(list => list.filter(x => x.startedAt !== d.startedAt));
      noteSaved({
        projectId: d.projectId, projectName: d.projectName, recordingId, noteId: created.id,
        savedAt: new Date().toISOString(),
        title,
        ...(durationOf(meeting) !== undefined ? { durationSeconds: durationOf(meeting) } : {}),
        ...(d.native?.backfill ? { backfill: d.native.backfill } : {}),
      }, created.triage);
      return { projectId: d.projectId, noteId: created.id };
    } catch (e) {
      if (isMeetingDeleted(e)) {
        // Final, and the draft stays where it is for the owner to keep or dismiss.
        setError('This meeting was deleted, so it was not saved.', 'meeting-deleted');
        return null;
      }
      setError(`Couldn't save the recovered transcript: ${(e as Error).message || 'request failed'}.`, 'recovered-save-failed');
      return null;
    }
  }, [clearDraft, noteSaved]);

  /** Let one recovered transcript go. */
  const dismissDraft = useCallback((d: MeetingDraft) => {
    clearDraft(d.startedAt);
    setRecoveredDrafts(list => list.filter(x => x.startedAt !== d.startedAt));
  }, [clearDraft]);

  // `transcriptRevision` makes mutations of the ordered ref-backed chunk
  // arrays observable without copying or reordering their contents.
  void transcriptRevision;
  void nativeRevision;
  const native = nativeRef.current;
  const liveTranscript = native
    ? nativePreview(native.segments, meetingSidesOf(activeSources))
    : composeLiveMeetingPreview(partsRef.current, liveFarParts(), activeSources);

  return {
    dictationReadiness,
    state,
    error,
    /** What failed, for `error`; map this, not the prose. */
    errorCode,
    /** This meeting's own words were kept as a recoverable draft when it failed. */
    draftKept: draftKeptRef.current,
    systemAudioErrorCode,
    elapsedSeconds,
    failedChunks,
    target,
    /** True when a failed save left a transcript to retry. */
    hasUnsavedTranscript: unsavedRef.current !== null,
    stopRequested: stopRequestedRef.current,
    unsavedRecovery: unsavedRef.current,
    start,
    pause,
    resume,
    stop,
    retrySave,
    discard,
    /** Far-side (system audio) capture — the other participants. */
    systemAudio,
    setSystemAudio,
    systemAudioError,
    systemAudioAvailable,
    /** Record this machine's microphone (default on). */
    recordMic,
    setRecordMic,
    /** One app to capture instead of all system audio (null = all). */
    systemAudioApp,
    setSystemAudioApp,
    /** Running apps this native can capture alone; null = it can't. */
    listSystemAudioApps,
    /** What the current recording captures, fixed at Start. */
    activeSources,
    /** Far-side chunks transcribed to words during this recording. */
    farChunksHeard,
    /** Mic chunks that transcribed to words — proof the microphone is live. */
    nearChunksHeard,
    liveTranscript,
    /** Which pipeline records: 'recorder' (the native recorder; the webview records nothing) or 'legacy'. */
    pipeline: (nativeMode ? 'recorder' : 'legacy') as 'recorder' | 'legacy',
    /** Native recorder only: the lines with their times, newest last. */
    liveLines: native ? nativeLines(native.segments, meetingSidesOf(activeSources)) : undefined,
    /** Native recorder only: level bars (0..1, newest last, twelve per side), one step per 250 ms. */
    levels: nativeMode && native ? levels : undefined,
    /** Native recorder only: the recorder's warnings that are standing now (never `info`). */
    nativeWarnings,
    /** Native recorder only: sound seen from each side since Start or Resume, and when that began (ms). */
    nativeHeard,
    /** Native recorder only: a start is under way (up to 5 s): show "Starting…". */
    nativeStarting,
    /** False after a reload into a paused meeting: the pause instant is unknown. */
    pausedTimeKnown,
    pendingTranscriptions,
    /** The notepad the user types into while recording. */
    userNotes,
    setUserNotes,
    /** A title the user typed ('' = use the automatic one). */
    meetingTitle,
    setMeetingTitle,
    /** Who the user says is in the meeting; zero is valid. */
    attendees,
    addAttendee,
    removeAttendee,
    /** Forget the title and attendees (an abandoned picker must not leak them into the next meeting). */
    clearMeetingFields: resetMeetingFields,
    /** Transcripts stranded by a crash/quit, newest first, awaiting save or
     *  dismissal. One slot per recording — a later meeting never buries an
     *  earlier one that was not recovered. */
    recoveredDrafts,
    draftPersistenceError,
    /** This recording must not resume after a failed recovery write. */
    captureRecoveryWriteFailed: draftWriteFailedRef.current,
    recoverDraft,
    dismissDraft,
    /** The last saved meeting and where its Orchestrator triage stands —
     *  separate from the save, which is done by the time this appears. */
    triage,
    retryTriage,
    refreshTriage,
    dismissTriage,
  };
}
