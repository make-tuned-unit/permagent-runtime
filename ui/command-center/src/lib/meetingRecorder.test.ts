// @vitest-environment jsdom
//
// The webview's client of the native recorder: the capability probe fails closed, the five events are
// all subscribed before anything else happens, and the own-sound rule holds for every sound the app plays.

import { beforeEach, afterEach, describe, expect, it, vi } from 'vitest';

const { invoke, listen, synthesizeVoice } = vi.hoisted(() => ({ invoke: vi.fn(), listen: vi.fn(), synthesizeVoice: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen }));
vi.mock('./api', () => ({ synthesizeVoice }));

import {
  asMeetingError, listenMeetingEvents, onMeetingSoundBlocked, meetingCapabilities, meetingIsRecording, meetingSoundBlocked, noteRecorderState,
  resetMeetingCapabilities, resetMeetingSoundGate,
} from './meetingRecorder';
import { maybeSpeakReply, setSpeakReplies } from './speakReplies';

const inApp = () => { (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {}; };
beforeEach(() => {
  vi.clearAllMocks();
  resetMeetingCapabilities(); resetMeetingSoundGate();
  localStorage.clear();
  listen.mockImplementation(async () => () => {});
  synthesizeVoice.mockResolvedValue(new Blob(['x'], { type: 'audio/wav' }));
});
afterEach(() => { delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__; setSpeakReplies(false); });

describe('capabilities', () => {
  it('outside the desktop app: no recorder, and nothing is asked', async () => {
    expect(await meetingCapabilities()).toEqual({ recorder: false, systemAudio: false });
    expect(invoke).not.toHaveBeenCalled();
  });
  it('a rejection, a missing command and an odd answer all mean no recorder', async () => {
    inApp();
    invoke.mockRejectedValueOnce(new Error('command meeting_capabilities not found'));
    expect(await meetingCapabilities()).toMatchObject({ recorder: false });
    resetMeetingCapabilities(); invoke.mockResolvedValueOnce(undefined);
    expect(await meetingCapabilities()).toMatchObject({ recorder: false });
    resetMeetingCapabilities(); invoke.mockResolvedValueOnce({ recorder: 'yes' });
    expect(await meetingCapabilities()).toMatchObject({ recorder: false });
  });
  it('carries the reason when the helper is missing, and asks only once', async () => {
    inApp();
    invoke.mockResolvedValue({ recorder: false, systemAudio: false, reason: 'helper-missing' });
    expect(await meetingCapabilities()).toEqual({ recorder: false, systemAudio: false, reason: 'helper-missing' });
    await meetingCapabilities();
    expect(invoke).toHaveBeenCalledTimes(1);
  });
  it('the other side is only as available as the recorder says', async () => {
    inApp();
    invoke.mockResolvedValue({ recorder: true, systemAudio: false, reason: 'system-audio-needs-macos-14.4' });
    expect(await meetingCapabilities()).toEqual({ recorder: true, systemAudio: false });
  });
});

describe('events', () => {
  it('resolves only when all five registrations have landed, and the one handle undoes them all', async () => {
    inApp();
    const offs: Array<ReturnType<typeof vi.fn>> = [];
    listen.mockImplementation(async () => { const off = vi.fn(); offs.push(off); return off; });
    const unlisten = await listenMeetingEvents({ state: vi.fn(), level: vi.fn(), segment: vi.fn(), warning: vi.fn(), systemAudioReady: vi.fn() });
    expect(listen.mock.calls.map(c => c[0]).sort()).toEqual(['meeting_level', 'meeting_segment', 'meeting_state', 'meeting_warning', 'system_audio_ready']);
    unlisten();
    expect(offs).toHaveLength(5);
    offs.forEach(o => expect(o).toHaveBeenCalledTimes(1));
  });
  it('if one registration fails, the ones that landed are undone and the call rejects', async () => {
    inApp();
    const offs: Array<ReturnType<typeof vi.fn>> = [];
    let n = 0;
    listen.mockImplementation(async () => { if (++n === 3) throw new Error('no'); const off = vi.fn(); offs.push(off); return off; });
    await expect(listenMeetingEvents({ state: vi.fn(), level: vi.fn(), segment: vi.fn(), warning: vi.fn(), systemAudioReady: vi.fn() })).rejects.toThrow('no');
    offs.forEach(o => expect(o).toHaveBeenCalledTimes(1));
  });
  it('a command rejection is { code, message }; anything else is "internal"', () => {
    expect(asMeetingError({ code: 'not-active', message: 'no meeting' })).toEqual({ code: 'not-active', message: 'no meeting' });
    expect(asMeetingError(new Error('boom'))).toEqual({ code: 'internal', message: 'boom' });
    expect(asMeetingError('text')).toEqual({ code: 'internal', message: 'text' });
  });
});

describe('the own-sound rule', () => {
  it('asks the shell, from any window, and fails open only where there is no recorder to protect', async () => {
    expect(await meetingIsRecording()).toBe(false);
    inApp();
    invoke.mockResolvedValue(true);
    expect(await meetingIsRecording()).toBe(true);
    invoke.mockResolvedValue(false);
    expect(await meetingIsRecording()).toBe(false);
    invoke.mockRejectedValue(new Error('command not found'));
    expect(await meetingIsRecording()).toBe(false);
  });
  it('the synchronous mirror follows the recorder\'s state, paused included, and stops at stopped or failed', () => {
    for (const s of ['starting', 'recording', 'paused', 'stopping'] as const) { noteRecorderState(s); expect(meetingSoundBlocked()).toBe(true); }
    for (const s of ['stopped', 'failed', 'idle'] as const) { noteRecorderState(s); expect(meetingSoundBlocked()).toBe(false); }
  });
  it('a spoken reply is not synthesized or played while a meeting records, and speaks as before otherwise', async () => {
    inApp();
    setSpeakReplies(true);
    const play = vi.fn(async () => {});
    class FakeAudio { src = ''; onended: (() => void) | null = null; play = play; pause = vi.fn(); constructor(src: string) { this.src = src; } }
    (globalThis as Record<string, unknown>).Audio = FakeAudio;
    URL.createObjectURL = vi.fn(() => 'blob:x');
    URL.revokeObjectURL = vi.fn();
    invoke.mockResolvedValue(true);
    await maybeSpeakReply('A reply that is long enough to be spoken aloud.', null, 'k-1');
    expect(synthesizeVoice).not.toHaveBeenCalled();
    expect(play).not.toHaveBeenCalled();
    invoke.mockResolvedValue(false);
    await maybeSpeakReply('Another reply that is long enough to be spoken aloud.', null, 'k-2');
    expect(synthesizeVoice).toHaveBeenCalledTimes(1);
    expect(play).toHaveBeenCalledTimes(1);
  });
});

describe('the sound mirror, review fixes', () => {
  it('a failed start of the watch undoes its listener, so repeated calls never stack them', async () => {
    inApp();
    let registered = 0; let undone = 0;
    listen.mockImplementation(async () => { registered += 1; return () => { undone += 1; }; });
    invoke.mockRejectedValue(new Error('command not found'));
    for (let i = 0; i < 3; i++) { meetingSoundBlocked(); await new Promise(r => setTimeout(r, 0)); await new Promise(r => setTimeout(r, 0)); }
    expect(registered).toBe(3);
    expect(undone).toBe(3);
  });
  it('listeners are told when a meeting turns the recorder on, once, and can unsubscribe', () => {
    const f = vi.fn();
    const off = onMeetingSoundBlocked(f);
    noteRecorderState('starting'); noteRecorderState('recording');
    expect(f).toHaveBeenCalledTimes(1);
    noteRecorderState('stopped'); noteRecorderState('starting');
    expect(f).toHaveBeenCalledTimes(2);
    off(); noteRecorderState('stopped'); noteRecorderState('starting');
    expect(f).toHaveBeenCalledTimes(2);
  });
  it('a reply is not played if the meeting started while it was being synthesised; one already playing is stopped', async () => {
    inApp();
    setSpeakReplies(true);
    invoke.mockResolvedValue(false);
    const play = vi.fn(async () => {});
    const pause = vi.fn();
    class FakeAudio { src = ''; onended: (() => void) | null = null; play = play; pause = pause; constructor(src: string) { this.src = src; } }
    (globalThis as Record<string, unknown>).Audio = FakeAudio;
    URL.createObjectURL = vi.fn(() => 'blob:x'); URL.revokeObjectURL = vi.fn();
    synthesizeVoice.mockImplementationOnce(async () => { noteRecorderState('recording'); return new Blob(['x']); });
    await maybeSpeakReply('A reply that is long enough to be spoken aloud, first.', null, 'r-1');
    expect(play).not.toHaveBeenCalled();
    noteRecorderState('stopped');
    await maybeSpeakReply('A second reply that is long enough to be spoken aloud.', null, 'r-2');
    expect(play).toHaveBeenCalledTimes(1);
    noteRecorderState('starting');
    expect(pause).toHaveBeenCalled();
  });
});
