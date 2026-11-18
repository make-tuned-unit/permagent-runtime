/**
 * @vitest-environment jsdom
 *
 * Every failure code, rendered through the REAL container: the card or hint is
 * one sentence in the spec's vocabulary, no banned word reaches the DOM, and the
 * recorder's own prose (here a sentinel full of banned words) never does.
 */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
vi.mock('../../lib/api', () => ({ api: { getMeeting: async () => null }, apiFetch: async () => [] }));
const RAW = 'RAW-SENTINEL system audio capture segment daemon triage chunk';
const { mock } = vi.hoisted(() => ({
  mock: {
    state: 'error' as string, error: null as string | null, errorCode: null as string | null, systemAudioErrorCode: null as string | null, draftKept: false,
    elapsedSeconds: 0, failedChunks: 0, target: null as unknown, hasUnsavedTranscript: false, stopRequested: false, unsavedRecovery: null,
    dictationReadiness: { status: 'ready', retry: vi.fn() }, start: vi.fn(), pause: vi.fn(), resume: vi.fn(), stop: vi.fn(), retrySave: vi.fn(), discard: vi.fn(),
    systemAudio: false, setSystemAudio: vi.fn(), setRecordMic: vi.fn(), setSystemAudioApp: vi.fn(), systemAudioApp: null, listSystemAudioApps: async () => [],
    recordMic: true, systemAudioAvailable: async () => false,
    recoveredDrafts: [] as unknown[], triage: null, userNotes: '', setUserNotes: vi.fn(), meetingTitle: '', setMeetingTitle: vi.fn(),
    attendees: [] as never[], addAttendee: vi.fn(), removeAttendee: vi.fn(), clearMeetingFields: vi.fn(),
    activeSources: { mic: true, system: true, app: null }, nearChunksHeard: 1, farChunksHeard: 1, liveTranscript: '',
    draftPersistenceError: null as string | null, captureRecoveryWriteFailed: false,
    retryTriage: vi.fn(), refreshTriage: vi.fn(), dismissTriage: vi.fn(), recoverDraft: vi.fn(), dismissDraft: vi.fn(),
  },
}));
vi.mock('../../hooks/useMeetingDictation', async original => ({
  ...await original<typeof import('../../hooks/useMeetingDictation')>(),
  useMeetingDictation: () => mock,
}));
import { MeetingRecorder } from './MeetingRecorder';
import { CouldNotStartBody } from './LivePanel';
import { allFailureSentences, recoveredNotice, startFailureCopy } from './meetingFailureCopy';
import type { MeetingFailureCode } from '../../hooks/useMeetingDictation';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
const BANNED = /\b(triage|orchestrator|provenance|receipt|daemon|sovereign|chunk|segment|capture[ds]?|pipeline|payload|entity|system audio(?! recording))\b|RAW-SENTINEL/i;
let root: Root; let host: HTMLDivElement;
beforeEach(() => {
  vi.clearAllMocks();
  localStorage.setItem('permagent-reduce-motion', 'true');
  Object.assign(mock, { state: 'error', error: RAW, errorCode: null, systemAudioErrorCode: null, draftKept: false, elapsedSeconds: 0, hasUnsavedTranscript: false, recoveredDrafts: [], draftPersistenceError: null, triage: null });
  host = document.createElement('div'); document.body.append(host); root = createRoot(host);
});
afterEach(() => { act(() => root.unmount()); host.remove(); });
const render = () => act(async () => root.render(<MeetingRecorder open />));
const dom = () => document.body.textContent ?? '';

const START_CODES: MeetingFailureCode[] = ['mic-refused', 'no-mic', 'mic-busy', 'other-side-refused', 'other-side-failed', 'single-app-unavailable', 'no-side-chosen', 'pause-resume-failed', 'transcription-not-ready', 'draft-unwritable', 'previous-meeting-closing', 'unknown'];

describe('could not start / recording stopped', () => {
  it.each(START_CODES)('%s: one plain sentence, no banned word, none of the recorder\'s prose', async code => {
    mock.errorCode = code;
    await render();
    expect(dom()).not.toMatch(BANNED);
    const failure = startFailureCopy(code, 0);
    expect(dom()).toContain(failure.title);
    expect(dom()).toContain(failure.body);
    expect(document.querySelector('[role="alert"]')).not.toBeNull();
  });

  it('only the microphone-refused sentence names the Microphone setting; the other side names Screen Recording', async () => {
    mock.errorCode = 'no-mic'; await render();
    expect(dom()).toContain('Permagent cannot find a microphone.');
    expect(dom()).not.toMatch(/System Settings/);
    act(() => root.unmount()); root = createRoot(host);
    mock.errorCode = 'other-side-refused'; await render();
    expect(dom()).toContain('Turn on Screen Recording for Permagent in System Settings › Privacy & Security');
    expect(dom()).not.toMatch(/Microphone\./);
  });

  it('a meeting that stopped by itself is "Recording stopped", not "Could not start the meeting"', async () => {
    Object.assign(mock, { errorCode: 'other-side-failed', elapsedSeconds: 1900 });
    await render();
    expect(dom()).toContain('Recording stopped');
    expect(dom()).not.toContain('Could not start the meeting');
  });

  it('shakes once per failure event and does not replay when the same card remounts', async () => {
    mock.errorCode = 'mic-refused';
    await render();
    expect(document.querySelector('.pa-mtg-shake')).not.toBeNull();
    // The same failure remounting (the chat dock opening moves the card) stays still.
    const props = { body: 'b', shakeKey: 'failure-test-key', onDismiss: () => {} };
    for (const expected of [true, false]) {
      const h = document.createElement('div'); document.body.append(h);
      const r = createRoot(h);
      await act(async () => r.render(<CouldNotStartBody {...props} />));
      expect(h.querySelector('.pa-mtg-shake') !== null).toBe(expected);
      act(() => r.unmount()); h.remove();
    }
  });

  it('a meeting that stopped by itself keeps its words: no Try again (it would discard them), and it says what is kept', async () => {
    Object.assign(mock, { errorCode: 'other-side-failed', elapsedSeconds: 1900, draftKept: true });
    await render();
    expect(dom()).toContain('Recording stopped');
    expect(dom()).toContain('What was recorded is kept.');
    const buttons = Array.from(document.querySelectorAll('[aria-label="Recording stopped"] button')).map(b => b.textContent);
    expect(buttons).toEqual(['Dismiss']);
  });

  it('"What was recorded is kept." is about THIS meeting: an older waiting draft does not make it true', async () => {
    Object.assign(mock, { errorCode: 'other-side-failed', elapsedSeconds: 1900, draftKept: false, recoveredDrafts: [{ projectId: 'p', projectName: 'P', startedAt: '2026-11-16T09:00:00.000Z', parts: ['x'], farParts: [] }] });
    await render();
    expect(dom()).toContain('Recording stopped');
    expect(dom()).not.toContain('What was recorded is kept.');
  });

  it('a stopped meeting has no Try again, so no sentence offers one', async () => {
    Object.assign(mock, { errorCode: 'other-side-refused', elapsedSeconds: 900, draftKept: true });
    await render();
    expect(dom()).toContain('then start a new meeting.');
    expect(dom()).not.toMatch(/try again/i);
  });

  it('a pause or resume that failed offers only Dismiss', async () => {
    Object.assign(mock, { errorCode: 'pause-resume-failed', elapsedSeconds: 900 });
    await render();
    expect(Array.from(document.querySelectorAll('[aria-label="Recording stopped"] button')).map(b => b.textContent)).toEqual(['Dismiss']);
  });

  it('there is no Open Settings button: it would be dead, so the path is written out', async () => {
    mock.errorCode = 'mic-refused'; await render();
    expect(Array.from(document.querySelectorAll('button')).some(b => /Open Settings/.test(b.textContent ?? ''))).toBe(false);
  });
});

describe('nothing said', () => {
  it('is an after-card outcome, never "Could not start the meeting"', async () => {
    Object.assign(mock, { errorCode: 'nothing-said', elapsedSeconds: 600 });
    await render();
    expect(dom()).toContain('Nothing was said, so no notes were saved.');
    expect(dom()).not.toContain('Could not start');
    expect(dom()).not.toMatch(BANNED);
    expect(Array.from(document.querySelectorAll('[aria-label="Nothing was said"] button')).map(b => b.textContent)).toEqual(['Dismiss']);
  });
});

describe('meeting deleted elsewhere', () => {
  it('is final: the words are kept, there is no Try again, and no raw text shows', async () => {
    Object.assign(mock, { errorCode: 'meeting-deleted', elapsedSeconds: 600 });
    await render();
    expect(dom()).toContain('This meeting was deleted on another device, so it was not saved.');
    expect(dom()).toContain('Your words are kept as a draft on this Mac.');
    expect(dom()).not.toContain('Try again');
    expect(dom()).not.toMatch(BANNED);
    expect(Array.from(document.querySelectorAll('[aria-label="The meeting was deleted"] button')).map(b => b.textContent)).toEqual(['Dismiss']);
  });

  it('a recovered draft that gets the same answer says so in the same words', () => {
    expect(recoveredNotice('meeting-deleted')).toBe('This meeting was deleted on another device, so it was not saved. Your words are kept as a draft on this Mac.');
  });
});

describe('recovered meeting', () => {
  const draft = { projectId: 'p', projectName: 'P', startedAt: '2026-11-16T09:00:00.000Z', parts: ['x'], farParts: [] };
  beforeEach(() => { Object.assign(mock, { state: 'idle', recoveredDrafts: [draft] }); });

  it('slots full says so, and does not claim a save failed', async () => {
    mock.errorCode = 'recovery-slots-full';
    await render();
    expect(dom()).toContain('Five recovered meetings are waiting. Save or delete one before starting another.');
    expect(dom()).not.toContain('Could not save it');
    expect(dom()).not.toMatch(BANNED);
  });

  it('a failed save of the recovered meeting says that, and only that', async () => {
    mock.errorCode = 'recovered-save-failed';
    await render();
    expect(dom()).toContain('Could not save it. Your words are still here.');
    expect(dom()).not.toContain('recovered meetings are waiting');
  });

  it('with no recovery error, neither sentence is shown', async () => {
    await render();
    expect(dom()).not.toContain('Could not save it');
    expect(dom()).not.toContain('are waiting');
  });
});

describe('every sentence the copy module can show', () => {
  it('has no banned word', () => {
    for (const sentence of allFailureSentences()) expect(sentence).not.toMatch(BANNED);
    expect(recoveredNotice(null)).toBeNull();
  });
});
