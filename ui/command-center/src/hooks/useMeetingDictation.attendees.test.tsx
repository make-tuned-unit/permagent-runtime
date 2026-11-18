/**
 * @vitest-environment jsdom
 *
 * Meeting title and attendees through the hook (U2): what the save body, the
 * recovery draft and the unsaved-transcript export carry. Same mocked audio
 * and IPC boundary as the lifecycle suite (harness copied from it); the
 * original header follows.
 *
 * useMeetingDictation — the real recording lifecycle, mocked only at the audio
 * and IPC boundary: getUserMedia/AudioContext (the mic), the Tauri
 * `invoke`/`listen` pair (the ScreenCaptureKit helper), and the two daemon
 * calls (local transcription, project-note save). Everything between — chunk
 * cutting, ordering, provenance, drafts, guards — is the code under test.
 *
 * The regressions pinned here all lose or misfile a meeting quietly: a helper
 * left recording after the mic was refused, a tail chunk missing from the
 * note, a second note from a double click, one call's far side in the next
 * call's note, and notes thrown away because the machine heard nothing.
 */

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';

const { transcribeAudio, createProjectNote, getMeetingTriage, retryMeetingTriage, invoke, listen } = vi.hoisted(() => ({
  transcribeAudio: vi.fn(),
  createProjectNote: vi.fn(),
  getMeetingTriage: vi.fn(),
  retryMeetingTriage: vi.fn(),
  invoke: vi.fn(),
  listen: vi.fn(),
}));

vi.mock('../lib/api', () => ({
  api: { transcribeAudio, createProjectNote, getMeetingTriage, retryMeetingTriage },
}));
const { readiness } = vi.hoisted(() => ({ readiness: {
  status: 'ready', message: 'Local model found; inference is not yet verified', retry: vi.fn(async () => {}),
} }));
vi.mock('../lib/dictationReadiness', () => ({
  useDictationReadiness: () => readiness,
  getDictationReadiness: () => readiness,
}));
vi.mock('../lib/emitActivity', () => ({ emitActivity: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen }));

import {
  NOTES_STASH_DEBOUNCE_MS,
  draftKey,
  readDrafts,
  useMeetingDictation,
  addAttendeeTo,
  attendeeKey,
  buildMeetingMeta,
  meetingSidesOf,
  recoveryMeetingMeta,
  sameAttendee,
  sidesCaptured,
  recoveryAttendeeNames,
  MEETING_TITLE_MAX,
  GAP_MARKER,
} from './useMeetingDictation';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const RATE = 16000;
const PROJECT_A = { projectId: 'proj-a', projectName: 'Synthetic A' };
const PROJECT_B = { projectId: 'proj-b', projectName: 'Synthetic B' };

// ── Mic boundary ────────────────────────────────────────────────────────────

class FakeTrack { stopped = false; stop() { this.stopped = true; } }

let tracks: FakeTrack[] = [];
type FakeProcessor = { onaudioprocess: ((e: unknown) => void) | null; connect: () => void; disconnect: () => void };
let proc: FakeProcessor | null = null;
let processors: FakeProcessor[] = [];
let contexts: FakeAudioContext[] = [];
let failAudioContext = false;
let contextInitiallySuspended = false;
let resumeAudioContext = vi.fn(async () => {});
let failGetUserMediaCount = 0;

class FakeAudioContext {
  sampleRate = RATE;
  state = contextInitiallySuspended ? 'suspended' : 'running';
  destination = {};
  constructor() {
    if (failAudioContext) throw new Error('audio device busy');
    contexts.push(this);
  }
  createMediaStreamSource() { return { connect: () => {} }; }
  createScriptProcessor() {
    proc = { onaudioprocess: null, connect: () => {}, disconnect: () => {} };
    processors.push(proc);
    return proc;
  }
  async resume() { await resumeAudioContext(); this.state = 'running'; }
  close() { this.state = 'closed'; return Promise.resolve(); }
}

/** Feed `seconds` of mic audio through the live ScriptProcessor. */
function speak(seconds: number) {
  const total = Math.round(seconds * RATE);
  act(() => {
    for (let fed = 0; fed < total; fed += 4096) {
      const n = Math.min(4096, total - fed);
      proc!.onaudioprocess!({ inputBuffer: { getChannelData: () => new Float32Array(n) } });
    }
  });
}

// ── Helper (Tauri) boundary ─────────────────────────────────────────────────

let handlers: Record<string, Array<(e: { payload: unknown }) => void>> = {};
let invokeLog: string[] = [];
let discardedSystemAudioPaths: string[][] = [];
/** Paths the helper flushes as its final chunk when told to stop. */
let flushOnStop: string[] = [];
let failStartSystemAudio = false;
let startSystemAudioGate: (() => void) | null = null;
let startSystemAudioEntered: (() => void) | null = null;
/** What `stop_system_audio` RETURNS: the newer native lists unread chunk
 *  paths; `undefined` models an older native that returns nothing. Consumed
 *  by the next stop. */
let stopReturns: Array<string[] | undefined | {unreadPaths: string[]; error: string | null; shutdownConfirmed?: boolean; tailComplete?: boolean}> = [];
let failStopSystemAudioCount = 0;
let stopSystemAudioGate: Promise<void> | null = null;
let onStopSystemAudioStarted: (() => void) | null = null;
/** `system_audio_available`. */
let helperAvailable = true;
/** `list_system_audio_apps`; 'missing' models a native without the command. */
let runningApps: Array<{ bundleId: string; name: string }> | 'missing' = [];

function emit(event: string, payload: unknown) {
  (handlers[event] ?? []).slice().forEach(h => h({ payload }));
}

/** Transcription keyed by what was sent: far-side chunks carry their path in
 *  the bytes we return from `read_audio_chunk`; mic chunks are queued. */
let micTexts: Array<string | Error> = [];
const farTexts = new Map<string, string>();
let farTranscriptionGate: Promise<void> | null = null;
let onFarTranscriptionStarted: (() => void) | null = null;
let inspectDraftBeforeSystemChunkRead: (() => void) | null = null;
let inspectDraftBeforeMicTranscription: (() => void) | null = null;
let micTranscriptionGate: Promise<void> | null = null;
let onMicTranscriptionStarted: (() => void) | null = null;

/** jsdom's Blob has no `.text()`. */
function blobText(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result));
    reader.onerror = () => reject(reader.error);
    reader.readAsText(blob);
  });
}

beforeEach(() => {
  vi.clearAllMocks();
  readiness.status = 'ready'; readiness.message = 'Local model found';
  localStorage.clear();
  tracks = []; proc = null; processors = []; contexts = []; failAudioContext = false;
  contextInitiallySuspended = false; resumeAudioContext = vi.fn(async () => {});
  failGetUserMediaCount = 0; failStopSystemAudioCount = 0; stopSystemAudioGate = null; onStopSystemAudioStarted = null;
  handlers = {}; invokeLog = []; flushOnStop = []; failStartSystemAudio = false; startSystemAudioGate = null; startSystemAudioEntered = null; stopReturns = []; helperAvailable = true;
  discardedSystemAudioPaths = [];
  runningApps = [{ bundleId: 'ai.permagent.record-practice-20261007', name: 'Record Practice' }];
  micTexts = []; farTexts.clear();
  farTranscriptionGate = null; onFarTranscriptionStarted = null;
  inspectDraftBeforeSystemChunkRead = null;
  inspectDraftBeforeMicTranscription = null;
  micTranscriptionGate = null; onMicTranscriptionStarted = null;

  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
  (globalThis as Record<string, unknown>).AudioContext = FakeAudioContext;
  Object.defineProperty(navigator, 'mediaDevices', {
    configurable: true,
    value: {
      getUserMedia: vi.fn(async () => {
        if (failGetUserMediaCount > 0) { failGetUserMediaCount -= 1; throw new Error('microphone unavailable'); }
        const t = new FakeTrack();
        tracks.push(t);
        return { getTracks: () => [t] };
      }),
      enumerateDevices: vi.fn(async () => [{ kind: 'audioinput' }]),
    },
  });

  listen.mockImplementation(async (event: string, h: (e: { payload: unknown }) => void) => {
    (handlers[event] ??= []).push(h);
    return () => { handlers[event] = (handlers[event] ?? []).filter(x => x !== h); };
  });
  invoke.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
    invokeLog.push(cmd);
    if (cmd === 'system_audio_available') return helperAvailable;
    if (cmd === 'list_system_audio_apps') {
      if (runningApps === 'missing') throw new Error('command list_system_audio_apps not found');
      return runningApps;
    }
    if (cmd === 'start_system_audio' && startSystemAudioGate) {
      startSystemAudioEntered?.();
      await new Promise<void>(resolve => { startSystemAudioGate = resolve; });
    }
    if (cmd === 'start_system_audio' && failStartSystemAudio) throw new Error('helper missing');
    if (cmd === 'stop_system_audio') {
      onStopSystemAudioStarted?.();
      if (stopSystemAudioGate) await stopSystemAudioGate;
      if (failStopSystemAudioCount > 0) { failStopSystemAudioCount -= 1; throw new Error('capture shutdown failed'); }
      flushOnStop.splice(0).forEach(p => emit('system_audio_chunk', p));
      return stopReturns.shift();
    }
    if (cmd === 'read_audio_chunk') {
      inspectDraftBeforeSystemChunkRead?.();
      return Array.from(new TextEncoder().encode(`far:${args!.path as string}`));
    }
    if (cmd === 'discard_system_audio_chunks') {
      discardedSystemAudioPaths.push(args!.paths as string[]);
      return undefined;
    }
    return undefined;
  });
  transcribeAudio.mockImplementation(async (blob: Blob) => {
    const text = await blobText(blob);
    if (text.startsWith('far:')) {
      onFarTranscriptionStarted?.();
      if (farTranscriptionGate) await farTranscriptionGate;
      return { text: farTexts.get(text.slice(4)) ?? '' };
    }
    // Bind a fixture response to this request before awaiting a gate. Queued
    // older requests must not consume text intended for a newer recording.
    inspectDraftBeforeMicTranscription?.();
    const next = micTexts.shift();
    onMicTranscriptionStarted?.();
    if (micTranscriptionGate) await micTranscriptionGate;
    if (next instanceof Error) throw next;
    return { text: next ?? '' };
  });
  createProjectNote.mockImplementation(async () => ({ id: `note-${createProjectNote.mock.calls.length}` }));
});

const mountedHookRoots: Array<() => void> = [];
afterEach(async () => {
  mountedHookRoots.splice(0).forEach(unmount => unmount());
  await settle();
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
});

// ── Hook harness ────────────────────────────────────────────────────────────

type Hook = ReturnType<typeof useMeetingDictation>;

function mount() {
  const ref: { current: Hook | null } = { current: null };
  function Probe() { ref.current = useMeetingDictation(); return null; }
  const container = document.createElement('div');
  let root: Root;
  act(() => { root = createRoot(container); root.render(<Probe />); });
  let mounted = true;
  const unmount = () => {
    if (!mounted) return;
    mounted = false;
    act(() => root.unmount());
  };
  mountedHookRoots.push(unmount);
  return {
    get h() { return ref.current!; },
    unmount,
  };
}

/** Run an async hook action inside act and settle every queued microtask. */
async function run<T>(fn: () => Promise<T>): Promise<T> {
  let out!: T;
  await act(async () => { out = await fn(); });
  return out;
}

async function settle() {
  await act(async () => {
    // FileReader-backed mock transcription can complete after the first timer
    // turn. Keep all resulting hook updates inside act, then let queued
    // transcription/draft work drain before assertions.
    for (let turn = 0; turn < 8; turn += 1) await new Promise(r => setTimeout(r, 0));
  });
}


// ── Tests ───────────────────────────────────────────────────────────────────

/** The helper reports it is capturing (the shell's `system_audio_ready`). */
const helperReady = () => act(() => { emit('system_audio_ready', undefined); });
const sentMeeting = (call = 0) => createProjectNote.mock.calls[call][1].meeting as import('../lib/api').MeetingSaveMeta | undefined;
const ADA = { entityUuid: 'ent-ada', displayName: 'Ada Lovelace', email: 'ada@example.com' };

async function recordAndStop(r: ReturnType<typeof mount>, text = 'we agreed the plan') {
  micTexts = [text];
  speak(3);
  return run(() => r.h.stop());
}

describe('attendee helpers', () => {
  it('dedupes by entityUuid, by lower-cased email, and by name only when neither side has an id or email', () => {
    let l = addAttendeeTo([], ADA).list;
    expect(addAttendeeTo(l, { entityUuid: 'ent-ada', displayName: 'A. Lovelace' }).added).toBe(false);
    expect(addAttendeeTo(l, { displayName: 'Someone', email: 'ADA@Example.com' }).added).toBe(false);
    // Same name, but the existing entry has an id/email: not the same entry.
    expect(addAttendeeTo(l, { displayName: 'ada lovelace' }).added).toBe(true);
    l = addAttendeeTo([], { displayName: 'Bob Stone' }).list;
    expect(addAttendeeTo(l, { displayName: '  bob stone ' }).added).toBe(false);
    expect(addAttendeeTo(l, { displayName: 'Bob Stone', email: 'bob@example.com' }).added).toBe(true);
    expect(addAttendeeTo(l, { displayName: '   ' }).added).toBe(false);
  });

  it('never invents an entityUuid or an empty email', () => {
    const { list } = addAttendeeTo([], { displayName: ' Cy ', email: '  ' });
    expect(list).toEqual([{ displayName: 'Cy', source: 'manual' }]);
    expect(attendeeKey(list[0])).toBe('name:cy');
  });

  it('maps sources to sides', () => {
    expect(meetingSidesOf({ mic: true, system: false, app: null })).toBe('mic');
    expect(meetingSidesOf({ mic: false, system: true, app: null })).toBe('system');
    expect(meetingSidesOf({ mic: true, system: true, app: null })).toBe('both');
    expect(meetingSidesOf(null)).toBeUndefined();
  });

  it('a typed title is "user", a blank one falls back to the automatic title as "auto"', () => {
    expect(buildMeetingMeta({ userTitle: '  Q4 plan ', autoTitle: 'auto', attendees: [] })).toMatchObject({ title: 'Q4 plan', titleSource: 'user' });
    expect(buildMeetingMeta({ userTitle: '   ', autoTitle: 'auto', attendees: [] })).toMatchObject({ title: 'auto', titleSource: 'auto' });
  });
});

describe('save body: meeting object', () => {
  it('sends a picked person with their entityUuid, a manual one with email and one without', async () => {
    const r = mount();
    act(() => { r.h.addAttendee(ADA); });
    act(() => { r.h.addAttendee({ displayName: 'Bob Stone', email: 'bob@example.com' }); });
    act(() => { r.h.addAttendee({ displayName: 'Cy Young' }); });
    await run(() => r.h.start(PROJECT_A));
    await recordAndStop(r);
    expect(createProjectNote).toHaveBeenCalledTimes(1);
    const m = sentMeeting()!;
    expect(m.attendees).toEqual([
      { entityUuid: 'ent-ada', displayName: 'Ada Lovelace', email: 'ada@example.com', source: 'manual' },
      { displayName: 'Bob Stone', email: 'bob@example.com', source: 'manual' },
      { displayName: 'Cy Young', source: 'manual' },
    ]);
    expect(m.attendees[1]).not.toHaveProperty('entityUuid');
    expect(m.attendees[2]).not.toHaveProperty('email');
    // Everything else in the body is as before.
    const body = createProjectNote.mock.calls[0][1];
    expect(body).toMatchObject({ kind: 'meeting', body: 'we agreed the plan' });
    expect(typeof body.recordingId).toBe('string');
  });

  it('zero attendees is valid: Start and Save both work and the list is empty', async () => {
    const r = mount();
    await run(() => r.h.start(PROJECT_A));
    expect(r.h.state).toBe('recording');
    await recordAndStop(r);
    expect(sentMeeting()!.attendees).toEqual([]);
    expect(r.h.state).toBe('idle');
  });

  it('sends the automatic title as "auto" when none was typed, and the typed one as "user"', async () => {
    const r = mount();
    await run(() => r.h.start(PROJECT_A));
    await recordAndStop(r);
    expect(sentMeeting()!.titleSource).toBe('auto');
    expect(sentMeeting()!.title).toMatch(/^Meeting, /);
    expect(createProjectNote.mock.calls[0][1].title).toBe(sentMeeting()!.title);

    createProjectNote.mockClear();
    act(() => r.h.setMeetingTitle('Budget review'));
    await run(() => r.h.start(PROJECT_A));
    act(() => r.h.setMeetingTitle('  Budget review with finance '));
    await recordAndStop(r);
    expect(sentMeeting()!.titleSource).toBe('user');
    expect(sentMeeting()!.title).toBe('Budget review with finance');
    expect(createProjectNote.mock.calls[0][1].title).toBe('Budget review with finance');
  });

  it('carries ISO start and stop times from the recording itself', async () => {
    const r = mount();
    const before = Date.now();
    await run(() => r.h.start(PROJECT_A));
    await recordAndStop(r);
    const m = sentMeeting()!;
    expect(new Date(m.startedAt!).toISOString()).toBe(m.startedAt);
    expect(new Date(m.endedAt!).toISOString()).toBe(m.endedAt);
    expect(Date.parse(m.startedAt!)).toBeGreaterThanOrEqual(before);
    expect(Date.parse(m.endedAt!)).toBeGreaterThanOrEqual(Date.parse(m.startedAt!));
  });

  it('sides reflect the sources actually recorded', async () => {
    const mic = mount();
    await run(() => mic.h.start(PROJECT_A));
    await recordAndStop(mic);
    expect(sentMeeting(0)!.sides).toBe('mic');
    mic.unmount();

    const both = mount();
    act(() => both.h.setSystemAudio(true));
    await run(() => both.h.start(PROJECT_A));
    helperReady();
    await recordAndStop(both);
    expect(sentMeeting(1)!.sides).toBe('both');
    both.unmount();

    const sys = mount();
    act(() => { sys.h.setSystemAudio(true); sys.h.setRecordMic(false); });
    await run(() => sys.h.start(PROJECT_A));
    helperReady();
    act(() => sys.h.setUserNotes('typed while only the call was captured'));
    await run(() => sys.h.stop());
    expect(sentMeeting(2)!.sides).toBe('system');
  });

  it('attendees can be added and removed while recording, and the save reflects the final list', async () => {
    const r = mount();
    act(() => { r.h.addAttendee({ displayName: 'Early Bird' }); });
    await run(() => r.h.start(PROJECT_A));
    act(() => { r.h.addAttendee(ADA); });
    act(() => { r.h.addAttendee({ displayName: 'Dup', email: 'ADA@example.COM' }); });
    expect(r.h.attendees.map(a => a.displayName)).toEqual(['Early Bird', 'Ada Lovelace']);
    act(() => r.h.removeAttendee(attendeeKey({ displayName: 'Early Bird', source: 'manual' })));
    await recordAndStop(r);
    expect(sentMeeting()!.attendees.map(a => a.displayName)).toEqual(['Ada Lovelace']);
  });

  it('a retry after a failed save re-sends the same frozen meeting object, and fields reset after success', async () => {
    createProjectNote.mockRejectedValueOnce(new Error('offline'));
    const r = mount();
    act(() => { r.h.addAttendee(ADA); r.h.setMeetingTitle('Kickoff'); });
    await run(() => r.h.start(PROJECT_A));
    await recordAndStop(r);
    expect(r.h.state).toBe('error');
    expect(r.h.unsavedRecovery?.meeting?.title).toBe('Kickoff');
    // Editing after the failure must not change the retried bytes.
    act(() => { r.h.setMeetingTitle('Changed'); r.h.removeAttendee(attendeeKey({ ...ADA, source: 'manual' })); });
    await run(() => r.h.retrySave());
    expect(createProjectNote).toHaveBeenCalledTimes(2);
    expect(sentMeeting(1)).toEqual(sentMeeting(0));
    expect(r.h.state).toBe('idle');
    expect(r.h.attendees).toEqual([]);
    expect(r.h.meetingTitle).toBe('');
  });
});

describe('drafts', () => {
  it('stashes the title and attendees with the transcript, and recovery saves them', async () => {
    const r = mount();
    act(() => { r.h.addAttendee(ADA); r.h.setMeetingTitle('Roadmap sync'); });
    await run(() => r.h.start(PROJECT_A));
    act(() => { r.h.addAttendee({ displayName: 'Late Joiner' }); });
    await act(async () => { await new Promise(res => setTimeout(res, NOTES_STASH_DEBOUNCE_MS + 50)); });
    const [draft] = readDrafts();
    expect(draft.meetingTitle).toBe('Roadmap sync');
    expect(draft.attendees?.map(a => a.displayName)).toEqual(['Ada Lovelace', 'Late Joiner']);
    expect(draft.sides).toBe('mic');
    r.unmount();

    const again = mount();
    expect(again.h.recoveredDrafts).toHaveLength(1);
    await run(() => again.h.recoverDraft(again.h.recoveredDrafts[0]));
    const m = sentMeeting()!;
    expect(m.title).toBe('Roadmap sync');
    expect(m.titleSource).toBe('user');
    expect(m.sides).toBe('mic');
    expect(m.endedAt).toBeUndefined();
    expect(m.attendees).toEqual([
      { entityUuid: 'ent-ada', displayName: 'Ada Lovelace', email: 'ada@example.com', source: 'manual' },
      { displayName: 'Late Joiner', source: 'manual' },
    ]);
    expect(createProjectNote.mock.calls[0][1].title).toBe('Roadmap sync');
  });

  it('a failed save freezes the meeting object into the draft; the download carries it', async () => {
    createProjectNote.mockRejectedValue(new Error('offline'));
    const r = mount();
    act(() => { r.h.addAttendee(ADA); });
    await run(() => r.h.start(PROJECT_A));
    await recordAndStop(r);
    const [draft] = readDrafts();
    expect(draft.meeting?.attendees).toHaveLength(1);
    expect(draft.meeting?.titleSource).toBe('auto');
    expect(draft.attendees).toHaveLength(1);
    expect(recoveryMeetingMeta(draft)).toEqual(draft.meeting);
    const { unsavedMeetingExportJson } = await import('../components/voice/MeetingRecorder');
    expect(JSON.parse(unsavedMeetingExportJson(r.h.unsavedRecovery!)).meeting.attendees[0].entityUuid).toBe('ent-ada');
  });

  it('a legacy draft with no title or attendees recovers exactly as before, with an empty list', async () => {
    const startedAt = '2026-11-15T02:05:00.000Z';
    localStorage.setItem(draftKey(startedAt), JSON.stringify({
      projectId: PROJECT_B.projectId, projectName: PROJECT_B.projectName, startedAt, parts: ['hello'], farParts: [], recordingId: 'old',
    }));
    const r = mount();
    await run(() => r.h.recoverDraft(r.h.recoveredDrafts[0]));
    expect(sentMeeting()).toMatchObject({ titleSource: 'auto', attendees: [] });
    expect(createProjectNote.mock.calls[0][1].title).toMatch(/\(recovered\)$/);
  });

  it('discard clears the title and attendees', async () => {
    const r = mount();
    act(() => { r.h.addAttendee(ADA); r.h.setMeetingTitle('x'); });
    await run(() => r.h.start(PROJECT_A));
    act(() => r.h.discard());
    expect(r.h.attendees).toEqual([]);
    expect(r.h.meetingTitle).toBe('');
  });
});

// ─── Review fixes (U2 re-review) ────────────────────────────────────────────

describe('attendee dedupe (review B2)', () => {
  const ALICE = { entityUuid: 'id-alice', displayName: 'Alice', email: 'team@acme.com' };
  const BOBBY = { entityUuid: 'id-bob', displayName: 'Bob', email: 'team@acme.com' };

  it('two different CRM people sharing a team address are both allowed; the same id twice is not', () => {
    const l1 = addAttendeeTo([], ALICE).list;
    const r = addAttendeeTo(l1, BOBBY);
    expect(r.added).toBe(true);
    expect(r.list.map(a => a.entityUuid)).toEqual(['id-alice', 'id-bob']);
    expect(addAttendeeTo(r.list, { ...ALICE, displayName: 'Alice L.' }).added).toBe(false);
    expect(sameAttendee({ ...ALICE, source: 'manual' }, { ...BOBBY, source: 'manual' })).toBe(false);
  });

  it('a directory pick with the same email AND name as a typed-in entry REPLACES it and gains the id', () => {
    const typed = addAttendeeTo(addAttendeeTo([], { displayName: 'Early' }).list, { displayName: ' ada lovelace ', email: 'Ada@X.com' }).list;
    const r = addAttendeeTo(typed, { entityUuid: 'id-ada', displayName: 'Ada Lovelace', email: 'ada@x.com' });
    expect(r.added).toBe(true);
    expect(r.list).toEqual([
      { displayName: 'Early', source: 'manual' },
      { entityUuid: 'id-ada', displayName: 'Ada Lovelace', email: 'ada@x.com', source: 'manual' },
    ]);
  });

  it('a typed-in entry whose email matches a picked person is refused (already listed)', () => {
    const l = addAttendeeTo([], { entityUuid: 'id-ada', displayName: 'Ada', email: 'ada@x.com' }).list;
    expect(addAttendeeTo(l, { displayName: 'Someone', email: 'ADA@x.com' }).added).toBe(false);
  });

  it('typed-in entries with the same name and no email collapse to one', () => {
    const l = addAttendeeTo([], { displayName: 'Sam' }).list;
    expect(addAttendeeTo(l, { displayName: ' sam ' }).added).toBe(false);
    expect(addAttendeeTo(l, { displayName: 'Sam', email: 's@x.com' }).added).toBe(true);
  });
});

describe('same email, different name (review)', () => {
  it('keeps the typed-in person and adds the picked one', () => {
    const typed = addAttendeeTo([], { displayName: 'Bob', email: 'team@acme.com' }).list;
    const r = addAttendeeTo(typed, { entityUuid: 'id-alice', displayName: 'Alice', email: 'team@acme.com' });
    expect(r.added).toBe(true);
    expect(r.list.map(a => a.displayName)).toEqual(['Bob', 'Alice']);
    expect(r.list[0]).not.toHaveProperty('entityUuid');
  });
});

describe('sidesCaptured (review B3)', () => {
  it('counts what was captured, not what was requested', () => {
    expect(sidesCaptured({ micOpened: true, micParts: ['hi'], systemReady: false, farParts: [] })).toBe('mic');
    expect(sidesCaptured({ micOpened: true, micParts: ['hi'], systemReady: true, farParts: [] })).toBe('both');
    expect(sidesCaptured({ micOpened: true, micParts: [], systemReady: false, farParts: ['they said'] })).toBe('both');
    expect(sidesCaptured({ micOpened: false, micParts: [], systemReady: true, farParts: [] })).toBe('system');
    expect(sidesCaptured({ micOpened: true, micParts: [GAP_MARKER], systemReady: true, farParts: [] })).toBe('system');
    expect(sidesCaptured({ micOpened: false, micParts: [], systemReady: false, farParts: [' '] })).toBeUndefined();
    // Helper spawned, then failed before it was ever ready: the gap marker is a failure, not far-side words.
    expect(sidesCaptured({ micOpened: true, micParts: ['hi'], systemReady: false, farParts: [GAP_MARKER] })).toBe('mic');
    // A system-only recording whose helper failed captured nothing: no sides at all.
    expect(sidesCaptured({ micOpened: false, micParts: [], systemReady: false, farParts: [GAP_MARKER] })).toBeUndefined();
  });
});

describe('abandoned picker session (review B1)', () => {
  it('start() refusing (all recovery slots in use) clears the fields so they cannot ride into a later session', async () => {
    for (let i = 0; i < 5; i++) {
      localStorage.setItem(draftKey(`2026-11-0${i + 1}T10:00:00.000Z`), JSON.stringify({
        projectId: 'p', projectName: 'P', startedAt: `2026-11-0${i + 1}T10:00:00.000Z`, parts: ['x'], farParts: [],
      }));
    }
    const r = mount();
    act(() => { r.h.addAttendee(ADA); r.h.setMeetingTitle('Stale'); });
    await run(() => r.h.start(PROJECT_A));
    expect(r.h.state).toBe('idle');
    expect(r.h.error).toMatch(/recovery slots/);
    expect(r.h.errorCode).toBe('recovery-slots-full');
    expect(r.h.attendees).toEqual([]);
    expect(r.h.meetingTitle).toBe('');
  });

  it('clearMeetingFields drops the title and attendees, so the next meeting saves with none and an auto title', async () => {
    const r = mount();
    act(() => { r.h.addAttendee(ADA); r.h.setMeetingTitle('Stale title'); });
    expect(r.h.attendees).toHaveLength(1);
    act(() => r.h.clearMeetingFields());
    expect(r.h.attendees).toEqual([]);
    expect(r.h.meetingTitle).toBe('');
    await run(() => r.h.start(PROJECT_A));
    await recordAndStop(r);
    expect(sentMeeting()!.attendees).toEqual([]);
    expect(sentMeeting()!.titleSource).toBe('auto');
  });

  it('a failed Start (microphone refused) leaves no title or people behind', async () => {
    failGetUserMediaCount = 1;
    const r = mount();
    act(() => { r.h.addAttendee(ADA); r.h.setMeetingTitle('Stale'); });
    await run(() => r.h.start(PROJECT_A));
    expect(r.h.state).toBe('error');
    expect(r.h.attendees).toEqual([]);
    expect(r.h.meetingTitle).toBe('');
  });

  it('a pick already listed by id is never added twice, wherever it sits in the list', () => {
    const bob = { displayName: 'Bob', email: 'team@acme.com' };
    const alice = { entityUuid: 'id-alice', displayName: 'Alice', email: 'team@acme.com' };
    const l = addAttendeeTo(addAttendeeTo([], bob).list, alice).list; // Bob (typed) first, then Alice
    expect(l.map(a => a.displayName)).toEqual(['Bob', 'Alice']);
    const again = addAttendeeTo(l, alice);
    expect(again.added).toBe(false);
    expect(again.list).toHaveLength(2);
  });

  it('bounds the title to 200 characters', () => {
    const r = mount();
    act(() => r.h.setMeetingTitle('x'.repeat(500)));
    expect(r.h.meetingTitle).toHaveLength(MEETING_TITLE_MAX);
  });
});

describe('sides and times are what happened (review B3)', () => {
  it('system audio failing to start with the mic live saves sides "mic"', async () => {
    failStartSystemAudio = true;
    const r = mount();
    act(() => r.h.setSystemAudio(true));
    await run(() => r.h.start(PROJECT_A));
    expect(r.h.state).toBe('recording');
    expect(r.h.systemAudioError).toMatch(/Couldn't start system audio capture/);
    await recordAndStop(r);
    expect(sentMeeting()!.sides).toBe('mic');
  });

  it('a helper that was spawned but never reported ready (permission failure) is not counted as the far side', async () => {
    const r = mount();
    act(() => r.h.setSystemAudio(true));
    await run(() => r.h.start(PROJECT_A)); // start_system_audio returned OK; no ready event follows
    act(() => emit('system_audio_error', { kind: 'permission', detail: 'denied' }));
    await recordAndStop(r);
    expect(sentMeeting()!.sides).toBe('mic');
  });

  it('a real far-side chunk counts the far side even without a ready event', async () => {
    const r = mount();
    act(() => r.h.setSystemAudio(true));
    await run(() => r.h.start(PROJECT_A));
    farTexts.set('/tmp/c1.wav', 'they said hello');
    act(() => emit('system_audio_chunk', '/tmp/c1.wav'));
    await settle();
    await recordAndStop(r);
    expect(sentMeeting()!.sides).toBe('both');
  });

  it('a system-only recording whose helper failed saves no sides', async () => {
    const r = mount();
    act(() => { r.h.setSystemAudio(true); r.h.setRecordMic(false); });
    await run(() => r.h.start(PROJECT_A));
    act(() => emit('system_audio_error', { kind: 'permission', detail: 'denied' }));
    await settle();
    // The recording ends itself; whatever was saved or kept, no far side was captured.
    const call = createProjectNote.mock.calls[0]?.[1]?.meeting;
    if (call) expect(call.sides).toBeUndefined();
    expect(readDrafts().every(d => d.sides === undefined || d.sides === 'mic')).toBe(true);
  });

  it('the seed draft never carries the previous recording\'s sides', async () => {
    const first = mount();
    act(() => first.h.setSystemAudio(true));
    await run(() => first.h.start(PROJECT_A));
    helperReady();
    await recordAndStop(first);
    expect(sentMeeting(0)!.sides).toBe('both');
    first.unmount();
    const second = mount();
    await run(() => second.h.start(PROJECT_B));
    expect(readDrafts()[0].sides).not.toBe('both');
    act(() => second.h.discard());
  });

  it('a retry after an unconfirmed stop keeps the ORIGINAL stop instant as endedAt', async () => {
    const t0 = Date.now();
    const now = vi.spyOn(Date, 'now');
    try {
      const r = mount();
      act(() => r.h.setSystemAudio(true));
      await run(() => r.h.start(PROJECT_A));
      speak(1);
      stopReturns = [{ unreadPaths: [], error: 'capture helper exited unsuccessfully (exit status: 7)' }];
      now.mockReturnValue(t0 + 5_000);
      expect(await run(() => r.h.stop())).toBeNull();
      expect(r.h.state).toBe('stop-unconfirmed');
      now.mockReturnValue(t0 + 600_000);
      expect(await run(() => r.h.stop())).not.toBeNull();
      expect(sentMeeting()!.endedAt).toBe(new Date(t0 + 5_000).toISOString());
    } finally { now.mockRestore(); }
  });
});

describe('recovered drafts show who they file under (review)', () => {
  it('names come from the frozen meeting object, else from the stash', () => {
    const base = { projectId: 'p', projectName: 'P', startedAt: '2026-11-18T10:00:00.000Z', parts: [], farParts: [] };
    expect(recoveryAttendeeNames({ ...base, attendees: [{ displayName: 'Ada', source: 'manual' }] })).toEqual(['Ada']);
    expect(recoveryAttendeeNames({
      ...base,
      meeting: { title: 't', titleSource: 'auto', attendees: [{ displayName: 'Bob', source: 'manual' }] },
    })).toEqual(['Bob']);
    expect(recoveryAttendeeNames(base)).toEqual([]);
  });
});
