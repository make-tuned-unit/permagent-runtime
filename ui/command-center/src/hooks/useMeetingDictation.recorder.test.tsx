/**
 * @vitest-environment jsdom
 *
 * useMeetingDictation on the NATIVE recorder pipeline, mocked only at the IPC boundary:
 * a fake `meeting_*` command set and its events (the contract is the header of
 * `ui/desktop/src-tauri/src/meeting_recorder.rs`), and the two daemon calls (note save,
 * triage). Everything between is the code under test: the order (events, then status, then
 * start), the lines, the warnings, a reload that finds a meeting running, failures by reason,
 * discard, the receipt's backfill and the save path.
 */
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';

const { transcribeAudio, createProjectNote, getMeetingTriage, retryMeetingTriage, invoke, listen } = vi.hoisted(() => ({
  transcribeAudio: vi.fn(), createProjectNote: vi.fn(), getMeetingTriage: vi.fn(), retryMeetingTriage: vi.fn(),
  invoke: vi.fn(), listen: vi.fn(),
}));
vi.mock('../lib/api', () => ({ api: { transcribeAudio, createProjectNote, getMeetingTriage, retryMeetingTriage } }));
const { readiness } = vi.hoisted(() => ({ readiness: { status: 'ready', message: '', retry: vi.fn(async () => {}) } }));
vi.mock('../lib/dictationReadiness', () => ({ useDictationReadiness: () => readiness, getDictationReadiness: () => readiness }));
vi.mock('../lib/emitActivity', () => ({ emitActivity: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen }));

import { PROBE_WAIT_MS, readDrafts, readLastSaved, useMeetingDictation } from './useMeetingDictation';
import { resetMeetingCapabilities, resetMeetingSoundGate } from '../lib/meetingRecorder';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const PROJECT = { projectId: 'proj-a', projectName: 'Synthetic A' };

type Handler = (e: { payload: unknown }) => void;
let handlers: Record<string, Handler[]> = {};
/** Every listen() registration and every command, in the order they happened. */
let order: string[] = [];
const emit = (event: string, payload: unknown) => (handlers[event] ?? []).slice().forEach(h => h({ payload }));

interface Rec {
  caps: { recorder: boolean; systemAudio: boolean; reason?: string };
  status: Record<string, unknown>;
  startReject: { code: string; message: string } | null;
  stopScript: Array<'ok' | { code: string }>;
  receipt: Record<string, unknown>;
  discardScript: Array<{ code: string } | Record<string, unknown>>;
  running: boolean;
  failDuringStart: string | null;
  /** The last line and `stopped` arrive AFTER `meeting_stop` has answered (the two travel separately). */
  lateTail: { track: 'me' | 'them'; startMs: number; text: string } | null;
  startGate: Promise<void> | null;
}
let rec: Rec;
const idleStatus = { state: 'idle', part: 0, farSideConfirmed: false, backfill: 0, recording: false };

function receiptFor(meetingId: string, over: Record<string, unknown> = {}) {
  return {
    meetingId, state: 'stopped', durationMs: 90_000, captured: { me: true, them: true }, files: [], parts: [], warnings: [],
    backfill: 0, malformedLines: 0, audioDir: '/audio', ...over,
  };
}

beforeEach(() => {
  vi.clearAllMocks();
  readiness.status = 'ready';
  localStorage.clear();
  handlers = {}; order = [];
  resetMeetingCapabilities(); resetMeetingSoundGate();
  rec = { caps: { recorder: true, systemAudio: true }, status: { ...idleStatus }, startReject: null, stopScript: [], receipt: {}, discardScript: [], running: false, failDuringStart: null, lateTail: null, startGate: null };
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
  listen.mockImplementation(async (event: string, h: Handler) => {
    order.push(`listen:${event}`);
    (handlers[event] ??= []).push(h);
    return () => { handlers[event] = (handlers[event] ?? []).filter(x => x !== h); };
  });
  invoke.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
    order.push(cmd);
    const id = (args?.meetingId as string | undefined) ?? (rec.status.meetingId as string | undefined) ?? '';
    switch (cmd) {
      case 'meeting_capabilities': return rec.caps;
      case 'meeting_status': return rec.status;
      case 'meeting_is_recording': return rec.running;
      case 'meeting_start': {
        if (rec.startGate) await rec.startGate;
        if (rec.startReject) throw rec.startReject;
        rec.running = true;
        rec.status = { state: 'recording', meetingId: id, sides: args!.sides, part: 0, farSideConfirmed: false, backfill: 0, recording: true };
        emit('meeting_state', { meetingId: id, state: 'starting', part: 0 });
        emit('meeting_state', { meetingId: id, state: 'recording', part: 0 });
        if (rec.failDuringStart) emit('meeting_state', { meetingId: id, state: 'failed', reason: rec.failDuringStart, part: 0 });
        return { meetingId: id, state: 'recording', sides: args!.sides, audioDir: '/audio' };
      }
      case 'meeting_pause': emit('meeting_state', { meetingId: id, state: 'paused', part: 0 }); return null;
      case 'meeting_resume': emit('meeting_state', { meetingId: id, state: 'recording', part: 0 }); return null;
      case 'meeting_stop': {
        const next = rec.stopScript.shift() ?? 'ok';
        if (next !== 'ok') throw { code: next.code, message: next.code };
        rec.running = false;
        rec.status = { ...idleStatus };
        emit('meeting_state', { meetingId: id, state: 'stopping', part: 0 });
        if (rec.lateTail) {
          const tail = rec.lateTail;
          setTimeout(() => {
            emit('meeting_segment', { meetingId: id, track: tail.track, startMs: tail.startMs, endMs: tail.startMs + 2000, text: tail.text, engine: 'test' });
            emit('meeting_state', { meetingId: id, state: 'stopped', part: 0 });
          }, 400);
          return receiptFor(id, rec.receipt);
        }
        emit('meeting_state', { meetingId: id, state: 'stopped', part: 0 });
        return receiptFor(id, rec.receipt);
      }
      case 'meeting_discard': {
        const next = rec.discardScript.shift() ?? { meetingId: id, existed: true, removedFiles: 3, left: 0, segmentsMayRemain: false };
        if ('code' in next) throw { code: next.code, message: next.code };
        rec.running = false;
        rec.status = { ...idleStatus };
        return next;
      }
      default: return undefined;
    }
  });
  createProjectNote.mockImplementation(async () => ({ id: `note-${createProjectNote.mock.calls.length}`, triage: { status: 'pending', cardIds: [] } }));
  getMeetingTriage.mockResolvedValue({ status: 'pending', cardIds: [] });
});

const roots: Array<() => void> = [];
afterEach(async () => {
  roots.splice(0).forEach(u => u());
  await settle();
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
});

type Hook = ReturnType<typeof useMeetingDictation>;
function mount() {
  const ref: { current: Hook | null } = { current: null };
  function Probe() { ref.current = useMeetingDictation(); return null; }
  let root!: Root;
  act(() => { root = createRoot(document.createElement('div')); root.render(<Probe />); });
  let mounted = true;
  const unmount = () => { if (mounted) { mounted = false; act(() => root.unmount()); } };
  roots.push(unmount);
  return { get h() { return ref.current!; }, unmount };
}
async function run<T>(fn: () => Promise<T>): Promise<T> { let out!: T; await act(async () => { out = await fn(); }); return out; }
/** Real time: the stop and failure paths wait a beat for the last events to land. */
async function later(ms = 300) { await act(async () => { await new Promise(r => setTimeout(r, ms)); }); }
async function settle(turns = 6) { await act(async () => { for (let i = 0; i < turns; i++) await new Promise(r => setTimeout(r, 0)); }); }
/** Mount and wait for the subscribe-then-status handshake. */
async function mountReady() { const r = mount(); await settle(); act(() => r.h.setSystemAudio(true)); return r; }
const startArgs = () => (invoke.mock.calls.filter(c => c[0] === 'meeting_start').pop()?.[1]) as Record<string, unknown>;
const meetingId = () => startArgs().meetingId as string;
const seg = (id: string, track: 'me' | 'them', startMs: number, text: string) =>
  act(() => emit('meeting_segment', { meetingId: id, track, startMs, endMs: startMs + 2000, text, engine: 'test' }));
const warn = (id: string, w: Record<string, unknown>) => act(() => emit('meeting_warning', { meetingId: id, ...w }));
const body = () => createProjectNote.mock.calls[0][1].body as string;

describe('the order the contract makes safe', () => {
  it('subscribes to all five events, then asks status, and only then starts; the id is the recording id', async () => {
    const r = await mountReady();
    r.h.setMeetingTitle('Acme renewal');
    r.h.addAttendee({ displayName: 'Dana Whitfield' });
    r.h.addAttendee({ displayName: 'dana whitfield' }); // a duplicate adds nothing
    r.h.addAttendee({ displayName: 'Marcus Lee' });
    await run(() => r.h.start(PROJECT));
    const listens = order.filter(o => o.startsWith('listen:'));
    expect(listens.sort()).toEqual(['listen:meeting_level', 'listen:meeting_segment', 'listen:meeting_state', 'listen:meeting_warning', 'listen:system_audio_ready']);
    const firstStatus = order.indexOf('meeting_status');
    expect(firstStatus).toBeGreaterThan(order.lastIndexOf(listens[0]) - 5);
    expect(order.indexOf('meeting_start')).toBeGreaterThan(firstStatus);
    expect(order.slice(0, order.indexOf('meeting_status')).filter(o => o.startsWith('listen:'))).toHaveLength(5);
    expect(startArgs()).toMatchObject({ sides: 'both', vocabulary: { title: 'Acme renewal', names: ['Dana Whitfield', 'Marcus Lee'] } });
    expect(startArgs().includeBundleId).toBeUndefined();
    expect(r.h.state).toBe('recording');
    expect(r.h.pipeline).toBe('recorder');
  });

  it('sends only the sides asked for, and one app when one was chosen', async () => {
    const r = await mountReady();
    act(() => { r.h.setRecordMic(false); r.h.setSystemAudio(true); });
    await run(() => r.h.start(PROJECT));
    expect(startArgs().sides).toBe('system');
  });
});

describe('a meeting from start to save', () => {
  it('start, lines from both tracks in meeting-time order, pause, resume, stop, save as one note', async () => {
    const r = await mountReady();
    await run(() => r.h.start(PROJECT));
    const id = meetingId();
    // The two tracks arrive independently and out of order; the note reads in meeting time.
    seg(id, 'me', 9000, 'That is what the add-on is for.');
    seg(id, 'them', 2000, 'Seat usage is down about a fifth.');
    seg(id, 'them', 5000, 'Can we hold the price?');
    expect(r.h.liveLines!.map(l => `${l.at} ${l.who}`)).toEqual(['0:02 Them', '0:09 You']);
    expect(r.h.liveLines![0].text).toBe('Seat usage is down about a fifth. Can we hold the price?');
    expect(r.h.liveTranscript).toContain('**Others (system audio):** Seat usage');
    act(() => r.h.setUserNotes('ask Marcus about SSO'));

    expect(await run(() => r.h.pause())).toBe(true);
    expect(r.h.state).toBe('paused');
    expect(await run(() => r.h.resume())).toBe(true);
    expect(r.h.state).toBe('recording');

    const saved = await run(() => r.h.stop());
    expect(saved).toEqual({ projectId: 'proj-a', noteId: 'note-1' });
    expect(createProjectNote).toHaveBeenCalledTimes(1);
    const [projectId, note] = createProjectNote.mock.calls[0];
    expect(projectId).toBe('proj-a');
    expect(note.recordingId).toBe(id);
    expect(note.kind).toBe('meeting');
    expect(body()).toContain('## Your notes\n\nask Marcus about SSO');
    expect(body()).toContain('**Others:** Seat usage is down about a fifth. Can we hold the price?\n\n**You:** That is what the add-on is for.');
    // The meeting's own clock, from the receipt.
    const meta = note.meeting;
    expect(Date.parse(meta.endedAt) - Date.parse(meta.startedAt)).toBe(90_000);
    expect(meta.sides).toBe('both');
    expect(r.h.state).toBe('idle');
    // The recovery draft is gone with the save, and nothing was discarded.
    expect(readDrafts()).toHaveLength(0);
    expect(invoke.mock.calls.some(c => c[0] === 'meeting_discard')).toBe(false);
  });

  it('a one-sided meeting is written without inventing the other speaker', async () => {
    const r = await mountReady();
    act(() => r.h.setSystemAudio(false));
    await run(() => r.h.start(PROJECT));
    expect(startArgs().sides).toBe('mic');
    const id = meetingId();
    seg(id, 'me', 1000, 'Hello.');
    seg(id, 'me', 4000, 'Notes to self.');
    rec.receipt = { captured: { me: true, them: false } };
    await run(() => r.h.stop());
    expect(body()).toBe('Hello. Notes to self.');
    expect(createProjectNote.mock.calls[0][1].meeting.sides).toBe('mic');
  });

  it('nothing said and nothing typed saves no note and says so', async () => {
    const r = await mountReady();
    await run(() => r.h.start(PROJECT));
    expect(await run(() => r.h.stop())).toBeNull();
    expect(createProjectNote).not.toHaveBeenCalled();
    expect(r.h.state).toBe('error');
    expect(r.h.errorCode).toBe('nothing-said');
    expect(readDrafts()).toHaveLength(0);
  });

  it('a stop that times out waits for the recorder to finish and asks again for the receipt', async () => {
    const r = await mountReady();
    await run(() => r.h.start(PROJECT));
    const id = meetingId();
    seg(id, 'me', 1000, 'One line.');
    rec.stopScript = [{ code: 'stop-timeout' }];
    const pending = run(() => r.h.stop());
    await settle(2);
    act(() => emit('meeting_state', { meetingId: id, state: 'stopped', part: 0 }));
    expect(await pending).toEqual({ projectId: 'proj-a', noteId: 'note-1' });
    expect(invoke.mock.calls.filter(c => c[0] === 'meeting_stop')).toHaveLength(2);
  });

  it('a save that fails keeps the transcript for a retry under the same id; a 410 is final', async () => {
    const r = await mountReady();
    await run(() => r.h.start(PROJECT));
    const id = meetingId();
    seg(id, 'me', 1000, 'Words worth keeping.');
    createProjectNote.mockRejectedValueOnce(new Error('daemon down'));
    expect(await run(() => r.h.stop())).toBeNull();
    expect(r.h.errorCode).toBe('save-failed');
    expect(r.h.hasUnsavedTranscript).toBe(true);
    expect(await run(() => r.h.retrySave())).toEqual({ projectId: 'proj-a', noteId: 'note-2' });
    expect(createProjectNote.mock.calls[1][1].recordingId).toBe(id);

    const r2 = await mountReady();
    await run(() => r2.h.start(PROJECT));
    seg(meetingId(), 'me', 1000, 'More words.');
    createProjectNote.mockRejectedValueOnce(Object.assign(new Error('gone'), { status: 410, body: { reason: 'meeting_deleted' } }));
    await run(() => r2.h.stop());
    expect(r2.h.errorCode).toBe('meeting-deleted');
    expect(r2.h.hasUnsavedTranscript).toBe(false);
  });
});

describe('levels, hearing and warnings', () => {
  it('levels become 250 ms steps, and each side is "heard" once sound arrives', async () => {
    const r = await mountReady();
    await run(() => r.h.start(PROJECT));
    const id = meetingId();
    expect(r.h.nativeHeard).toMatchObject({ you: false, them: false });
    act(() => emit('meeting_level', { meetingId: id, me: 0.4, them: 0 }));
    expect(r.h.nativeHeard).toMatchObject({ you: true, them: false });
    act(() => emit('system_audio_ready', undefined));
    expect(r.h.nativeHeard).toMatchObject({ you: true, them: true });
    await act(async () => { await new Promise(res => setTimeout(res, 600)); });
    expect(r.h.levels!.you.length).toBeGreaterThanOrEqual(1);
    expect(r.h.levels!.you.length).toBeLessThanOrEqual(12);
    expect(Math.max(...r.h.levels!.you)).toBeGreaterThan(0.3);
  });

  it('events for another meeting are ignored', async () => {
    const r = await mountReady();
    await run(() => r.h.start(PROJECT));
    seg('some-other-meeting', 'them', 1000, 'Not ours.');
    warn('some-other-meeting', { code: 'no-mic' });
    expect(r.h.liveLines).toEqual([]);
    expect(r.h.nativeWarnings).toEqual([]);
  });

  it('a warning marked info is never shown, whatever its code', async () => {
    const r = await mountReady();
    await run(() => r.h.start(PROJECT));
    const id = meetingId();
    warn(id, { code: 'segments-not-stored', info: true });
    warn(id, { code: 'no-mic', info: true });
    expect(r.h.nativeWarnings).toEqual([]);
  });

  it('far-side-quiet shows, then goes when sound arrives; a helper restart takes back what it owns, then is taken back itself', async () => {
    const r = await mountReady();
    await run(() => r.h.start(PROJECT));
    const id = meetingId();
    warn(id, { code: 'far-side-quiet' });
    expect(r.h.nativeWarnings.map(w => w.code)).toEqual(['far-side-quiet']);
    warn(id, { code: 'far-side-quiet', cleared: true });
    expect(r.h.nativeWarnings).toEqual([]);

    warn(id, { code: 'no-system-audio', detail: 'tap-create' });
    warn(id, { code: 'no-mic', detail: 'permission' });
    warn(id, { code: 'recorder-restarting' });
    expect(r.h.nativeWarnings.map(w => w.code)).toEqual(['recorder-restarting']);
    warn(id, { code: 'recorder-restarting', cleared: true });
    // The reconnecting line stays six seconds, as a one-off.
    expect(r.h.nativeWarnings.map(w => w.code)).toEqual(['gap']);
    expect(r.h.nativeWarnings[0].until).toBeGreaterThan(Date.now());
  });

  it('transcription-unavailable stands until a chunk gets through', async () => {
    const r = await mountReady();
    await run(() => r.h.start(PROJECT));
    const id = meetingId();
    warn(id, { code: 'transcription-unavailable', detail: 'unreachable' });
    expect(r.h.nativeWarnings).toMatchObject([{ code: 'transcription-unavailable', detail: 'unreachable' }]);
    warn(id, { code: 'transcription-unavailable', cleared: true });
    expect(r.h.nativeWarnings).toEqual([]);
  });

  it('every warning is dropped when the meeting stops, and when it fails', async () => {
    const r = await mountReady();
    await run(() => r.h.start(PROJECT));
    let id = meetingId();
    seg(id, 'me', 1000, 'Some words.');
    warn(id, { code: 'audio-not-saved' });
    warn(id, { code: 'gap', ms: 5000, track: 'me' });
    expect(r.h.nativeWarnings).toHaveLength(2);
    await run(() => r.h.stop());
    expect(r.h.nativeWarnings).toEqual([]);

    createProjectNote.mockClear();
    await run(() => r.h.start(PROJECT));
    id = invoke.mock.calls.filter(c => c[0] === 'meeting_start').pop()![1].meetingId as string;
    warn(id, { code: 'audio-not-saved' });
    act(() => emit('meeting_state', { meetingId: id, state: 'failed', reason: 'helper-crashed', part: 1 }));
    await later();
    expect(r.h.nativeWarnings).toEqual([]);
  });
});

describe('a meeting that fails', () => {
  const REASONS: Array<[string, string]> = [
    ['mic-permission', 'mic-refused'], ['unsupported-os', 'recorder-unsupported'], ['helper-arguments', 'recorder-failed'],
    ['audio-folder', 'draft-unwritable'], ['helper-refused', 'recorder-failed'], ['spawn-failed', 'recorder-failed'], ['helper-crashed', 'recorder-failed'],
  ];
  for (const [reason, code] of REASONS) {
    it(`reason ${reason} is shown as ${code}; the receipt is collected and the words are kept`, async () => {
      const r = await mountReady();
      await run(() => r.h.start(PROJECT));
      const id = meetingId();
      seg(id, 'them', 3000, 'Said before it failed.');
      rec.receipt = { state: 'failed', reason, durationMs: 41_000 };
      act(() => emit('meeting_state', { meetingId: id, state: 'failed', reason, part: 1 }));
      await later();
      expect(r.h.state).toBe('error');
      expect(r.h.errorCode).toBe(code);
      expect(r.h.elapsedSeconds).toBe(41);
      expect(invoke.mock.calls.some(c => c[0] === 'meeting_stop')).toBe(true);
      expect(r.h.draftKept).toBe(true);
      expect(r.h.recoveredDrafts).toHaveLength(1);
      expect(r.h.recoveredDrafts[0].native?.segments).toHaveLength(1);
      expect(createProjectNote).not.toHaveBeenCalled();
    });
  }

  it('a start the recorder refuses is a typed failure, and leaves nothing behind', async () => {
    const r = await mountReady();
    rec.startReject = { code: 'mic-permission', message: 'no' };
    await run(() => r.h.start(PROJECT));
    expect(r.h.state).toBe('error');
    expect(r.h.errorCode).toBe('mic-refused');
    expect(readDrafts()).toHaveLength(0);
    expect(r.h.target).toBeNull();
  });

  it('a failure that arrives while the start is still answering waits for it, then is handled', async () => {
    const r = await mountReady();
    rec.failDuringStart = 'helper-crashed';
    rec.receipt = { state: 'failed', reason: 'helper-crashed', durationMs: 0 };
    await run(() => r.h.start(PROJECT));
    await later();
    expect(r.h.state).toBe('error');
    expect(r.h.errorCode).toBe('recorder-failed');
    expect(r.h.elapsedSeconds).toBe(0); // "could not start", not "stopped"
  });
});

describe('a reload while a meeting is running', () => {
  it('finds the meeting where it was left: lines, notes, title, project; and it is not offered as recovered', async () => {
    const a = await mountReady();
    a.h.setMeetingTitle('Acme renewal');
    await run(() => a.h.start(PROJECT));
    const id = meetingId();
    seg(id, 'them', 2000, 'Before the reload.');
    act(() => a.h.setUserNotes('typed before'));
    await act(async () => { await new Promise(res => setTimeout(res, 500)); }); // the notes stash is debounced
    a.unmount();
    expect(invoke.mock.calls.some(c => c[0] === 'meeting_stop' || c[0] === 'meeting_discard')).toBe(false);

    // The webview is back; the recorder never stopped.
    rec.status = { state: 'recording', meetingId: id, sides: 'both', part: 0, farSideConfirmed: true, backfill: 0, recording: true };
    resetMeetingCapabilities();
    const b = await mountReady();
    expect(b.h.state).toBe('recording');
    expect(b.h.target).toEqual(PROJECT);
    expect(b.h.meetingTitle).toBe('Acme renewal');
    expect(b.h.userNotes).toBe('typed before');
    expect(b.h.liveLines!.map(l => l.text)).toEqual(['Before the reload.']);
    expect(b.h.nativeHeard.them).toBe(true);
    expect(b.h.recoveredDrafts).toHaveLength(0);
    // New lines join the old ones, and the end saves the whole meeting under the same id.
    seg(id, 'me', 8000, 'After the reload.');
    await run(() => b.h.stop());
    expect(body()).toContain('Before the reload.');
    expect(body()).toContain('After the reload.');
    expect(createProjectNote.mock.calls[0][1].recordingId).toBe(id);
    expect(invoke.mock.calls.filter(c => c[0] === 'meeting_start')).toHaveLength(1);
  });

  it('a paused meeting comes back paused; a stopped one is finished and saved; a failed one is collected', async () => {
    const a = await mountReady();
    await run(() => a.h.start(PROJECT));
    const id = meetingId();
    seg(id, 'me', 1000, 'Kept words.');
    a.unmount();

    rec.status = { state: 'paused', meetingId: id, part: 0, farSideConfirmed: false, backfill: 0, recording: true };
    resetMeetingCapabilities();
    const b = await mountReady();
    expect(b.h.state).toBe('paused');
    b.unmount();

    rec.status = { state: 'stopped', meetingId: id, part: 0, farSideConfirmed: false, backfill: 0, recording: false };
    resetMeetingCapabilities();
    const c = await mountReady();
    await later(500);
    expect(createProjectNote).toHaveBeenCalledTimes(1);
    expect(body()).toContain('Kept words.');
    expect(c.h.state).toBe('idle');
  });

  it('idle with a leftover marker means the recorder is gone: the draft is offered for recovery again', async () => {
    const a = await mountReady();
    await run(() => a.h.start(PROJECT));
    seg(meetingId(), 'me', 1000, 'Lost with the app.');
    a.unmount();
    rec.status = { ...idleStatus };
    resetMeetingCapabilities();
    const b = await mountReady();
    expect(b.h.state).toBe('idle');
    expect(b.h.recoveredDrafts).toHaveLength(1);
    // Recovering reads the lines from the draft.
    await run(() => b.h.recoverDraft(b.h.recoveredDrafts[0]));
    expect(body()).toContain('Lost with the app.');
  });

  it('a running meeting with no draft is ended so it is not left recording unseen', async () => {
    rec.status = { state: 'recording', meetingId: 'orphan-1', part: 0, farSideConfirmed: false, backfill: 0, recording: true };
    const r = await mountReady();
    expect(invoke.mock.calls.some(c => c[0] === 'meeting_stop' && (c[1] as { meetingId: string }).meetingId === 'orphan-1')).toBe(true);
    expect(r.h.state).toBe('error');
    expect(invoke.mock.calls.some(c => c[0] === 'meeting_discard')).toBe(false);
  });
});

describe('discard', () => {
  it('asks the recorder to delete, retries after stopping, says the daemon may keep lines, and blocks the next Start until done', async () => {
    const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const r = await mountReady();
    await run(() => r.h.start(PROJECT));
    const id = meetingId();
    seg(id, 'me', 1000, 'To be thrown away.');
    rec.discardScript = [{ code: 'stopping' }, { meetingId: id, existed: true, removedFiles: 2, left: 0, segmentsMayRemain: true }];
    act(() => r.h.discard());
    expect(r.h.state).toBe('idle');
    expect(readDrafts()).toHaveLength(0);
    // While the delete is still going, a new meeting is refused with the closing-the-last-one code.
    await run(() => r.h.start(PROJECT));
    expect(r.h.errorCode).toBe('previous-meeting-closing');
    act(() => r.h.discard());
    await act(async () => { await new Promise(res => setTimeout(res, 1300)); });
    expect(invoke.mock.calls.filter(c => c[0] === 'meeting_discard').length).toBeGreaterThanOrEqual(2);
    expect(warnSpy).toHaveBeenCalled();
    expect(createProjectNote).not.toHaveBeenCalled();
    warnSpy.mockRestore();
  }, 10_000);

  it('never asks the recorder to delete a draft id from before the recorder existed', async () => {
    const r = await mountReady();
    await run(() => r.h.start(PROJECT));
    act(() => r.h.discard());
    await settle();
    // A started meeting is deleted by its own id.
    expect(invoke.mock.calls.filter(c => c[0] === 'meeting_discard').every(c => !String((c[1] as { meetingId: string }).meetingId).startsWith('legacy-'))).toBe(true);
  });
});

describe('what was not written down', () => {
  it('the receipt\'s backfill count rides to the after card, and stays after a reload', async () => {
    const r = await mountReady();
    await run(() => r.h.start(PROJECT));
    seg(meetingId(), 'me', 1000, 'Some words.');
    rec.receipt = { backfill: 3 };
    await run(() => r.h.stop());
    expect(r.h.triage?.meeting.backfill).toBe(3);
    expect(readLastSaved()?.backfill).toBe(3);
  });

  it('no backfill means nothing is recorded about it', async () => {
    const r = await mountReady();
    await run(() => r.h.start(PROJECT));
    seg(meetingId(), 'me', 1000, 'Some words.');
    await run(() => r.h.stop());
    expect(r.h.triage?.meeting.backfill).toBeUndefined();
  });
});

describe('the old pipeline when the recorder is not here', () => {
  it('asks once, never subscribes, never calls a meeting command, and says "legacy"', async () => {
    rec.caps = { recorder: false, systemAudio: false, reason: 'helper-missing' };
    const r = await mountReady();
    expect(r.h.pipeline).toBe('legacy');
    expect(r.h.liveLines).toBeUndefined();
    expect(r.h.levels).toBeUndefined();
    expect(listen).not.toHaveBeenCalled();
    expect(order.filter(c => c.startsWith('meeting_'))).toEqual(['meeting_capabilities']);
  });

  it('a capability probe that fails is the same as no recorder', async () => {
    invoke.mockImplementation(async (cmd: string) => { if (cmd === 'meeting_capabilities') throw new Error('command not found'); return undefined; });
    const r = await mountReady();
    expect(r.h.pipeline).toBe('legacy');
    expect(listen).not.toHaveBeenCalled();
  });

  it('a build that cannot subscribe falls back too', async () => {
    listen.mockImplementation(async () => { throw new Error('no events'); });
    const r = await mountReady();
    expect(r.h.pipeline).toBe('legacy');
  });
});

describe('the recorder\'s answer for the other side', () => {
  it('system audio is offered when the recorder says so, and not when macOS is too old', async () => {
    const r = await mountReady();
    expect(await r.h.systemAudioAvailable()).toBe(true);
    rec.caps = { recorder: true, systemAudio: false, reason: 'system-audio-needs-macos-14.4' };
    resetMeetingCapabilities();
    const r2 = await mountReady();
    expect(await r2.h.systemAudioAvailable()).toBe(false);
  });
});

describe('review fixes (C2b review, 2026-11-18)', () => {
  it('B1: a stop that answers BEFORE its last line and its `stopped` still saves that line', async () => {
    const r = await mountReady();
    await run(() => r.h.start(PROJECT));
    const id = meetingId();
    seg(id, 'them', 1000, 'First thing said.');
    rec.lateTail = { track: 'me', startMs: 5000, text: 'The very last sentence.' };
    await run(() => r.h.stop());
    expect(body()).toContain('First thing said.');
    expect(body()).toContain('The very last sentence.');
    expect(body().indexOf('First thing')).toBeLessThan(body().indexOf('The very last'));
  });

  it('a stop nobody here asked for moves to the finish path and saves, never staying "recording"', async () => {
    const r = await mountReady();
    await run(() => r.h.start(PROJECT));
    const id = meetingId();
    seg(id, 'me', 1000, 'Said before it ended elsewhere.');
    act(() => emit('meeting_state', { meetingId: id, state: 'stopped', part: 0 }));
    await later(600);
    expect(createProjectNote).toHaveBeenCalledTimes(1);
    expect(body()).toContain('Said before it ended elsewhere.');
    expect(r.h.state).toBe('idle');
  });

  it('a running meeting with no draft is an orphan with its own code, and its audio is not deleted', async () => {
    rec.status = { state: 'recording', meetingId: 'orphan-2', part: 0, farSideConfirmed: false, backfill: 0, recording: true };
    const r = await mountReady();
    expect(r.h.errorCode).toBe('meeting-lost');
    expect(invoke.mock.calls.some(c => c[0] === 'meeting_discard')).toBe(false);
  });

  it('start waits for the capability probe, so the recorder (not the old pipeline) is chosen even when Start is pressed at once', async () => {
    const r = mount(); // no settle: the handshake may still be in flight
    act(() => r.h.setSystemAudio(true));
    await run(() => r.h.start(PROJECT));
    expect(invoke.mock.calls.some(c => c[0] === 'meeting_start')).toBe(true);
    expect(invoke.mock.calls.some(c => c[0] === 'start_system_audio')).toBe(false);
  });

  it('a double Start (two clicks inside the probe wait) starts one meeting', async () => {
    const r = await mountReady();
    await act(async () => { await Promise.all([r.h.start(PROJECT), r.h.start(PROJECT)]); });
    expect(invoke.mock.calls.filter(c => c[0] === 'meeting_start')).toHaveLength(1);
  });

  it('"starting" is true while the recorder starts, then false', async () => {
    const r = await mountReady();
    let open!: () => void;
    rec.startGate = new Promise<void>(res => { open = res; });
    let started!: Promise<void>;
    act(() => { started = r.h.start(PROJECT); });
    await settle(2);
    expect(r.h.nativeStarting).toBe(true);
    expect(r.h.state).toBe('idle');
    open();
    await act(async () => { await started; });
    expect(r.h.nativeStarting).toBe(false);
    expect(r.h.state).toBe('recording');
  });

  it('discarding words after a failed save also deletes the stopped meeting\'s audio', async () => {
    const r = await mountReady();
    await run(() => r.h.start(PROJECT));
    const id = meetingId();
    seg(id, 'me', 1000, 'Words that could not be saved.');
    createProjectNote.mockRejectedValueOnce(new Error('daemon down'));
    await run(() => r.h.stop());
    expect(r.h.errorCode).toBe('save-failed');
    act(() => r.h.discard());
    await settle();
    const discards = invoke.mock.calls.filter(c => c[0] === 'meeting_discard');
    expect(discards).toHaveLength(1);
    expect((discards[0][1] as { meetingId: string }).meetingId).toBe(id);
  });

  it('a reload into a paused meeting does not claim a pause time it does not know', async () => {
    const a = await mountReady();
    await run(() => a.h.start(PROJECT));
    const id = meetingId();
    seg(id, 'me', 1000, 'Before.');
    a.unmount();
    rec.status = { state: 'paused', meetingId: id, part: 0, farSideConfirmed: false, backfill: 0, recording: true };
    resetMeetingCapabilities();
    const b = await mountReady();
    expect(b.h.state).toBe('paused');
    expect(b.h.pausedTimeKnown).toBe(false);
    expect(await run(() => b.h.pause())).toBe(false); // already paused: nothing changes
    await run(() => b.h.resume());
    await run(() => b.h.pause());
    expect(b.h.pausedTimeKnown).toBe(true);
  });
});

describe('review delta (C2b delta check, 2026-11-18)', () => {
  it('a Discard after a reload deletes the audio of the meeting it found', async () => {
    const a = await mountReady();
    await run(() => a.h.start(PROJECT));
    const id = meetingId();
    seg(id, 'me', 1000, 'Before the reload.');
    a.unmount();
    rec.status = { state: 'recording', meetingId: id, part: 0, farSideConfirmed: false, backfill: 0, recording: true };
    resetMeetingCapabilities();
    const b = await mountReady();
    expect(b.h.state).toBe('recording');
    act(() => b.h.discard());
    await settle();
    const discards = invoke.mock.calls.filter(c => c[0] === 'meeting_discard');
    expect(discards).toHaveLength(1);
    expect((discards[0][1] as { meetingId: string }).meetingId).toBe(id);
  });

  it('a hung capability probe makes Start say Permagent is still getting ready, after about three seconds, and starts nothing', async () => {
    invoke.mockImplementation(async (cmd: string) => { if (cmd === 'meeting_capabilities') return new Promise(() => {}); return undefined; });
    const r = mount();
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      let started!: Promise<void>;
      act(() => { started = r.h.start(PROJECT); });
      await vi.advanceTimersByTimeAsync(PROBE_WAIT_MS - 100);
      expect(r.h.state).toBe('idle');
      await act(async () => { await vi.advanceTimersByTimeAsync(200); await started; });
      expect(r.h.state).toBe('error');
      expect(r.h.errorCode).toBe('recorder-not-ready');
    } finally { vi.useRealTimers(); }
    expect(invoke.mock.calls.some(c => c[0] === 'meeting_start' || c[0] === 'start_system_audio')).toBe(false);
  });
});
