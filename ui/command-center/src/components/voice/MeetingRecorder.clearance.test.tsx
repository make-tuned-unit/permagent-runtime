/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
const { getMeeting } = vi.hoisted(() => ({ getMeeting: vi.fn() }));
vi.mock('../../lib/api', () => ({ api: { getMeeting }, apiFetch: async () => [] }));
const { mockDictation } = vi.hoisted(() => ({
  mockDictation: {
    state: 'recording' as string, error: null as string | null, elapsedSeconds: 12, failedChunks: 0,
    target: { projectId: 'fixture', projectName: 'Synthetic review' } as { projectId: string; projectName: string } | null, hasUnsavedTranscript: false, stopRequested: false,
    dictationReadiness: { status: 'ready', retry: vi.fn() }, start: vi.fn(), pause: vi.fn(), resume: vi.fn(), stop: vi.fn(), retrySave: vi.fn(async () => null), discard: vi.fn(),
    systemAudio: false, setSystemAudio: vi.fn(), setRecordMic: vi.fn(), setSystemAudioApp: vi.fn(), systemAudioApp: null, listSystemAudioApps: async () => [],
    systemAudioError: null as string | null, errorCode: null as string | null, systemAudioErrorCode: null as string | null, recordMic: true, systemAudioAvailable: async () => false,
    recoveredDrafts: [] as Array<Record<string, unknown>>,
    triage: null as unknown, userNotes: 'Synthetic notes', setUserNotes: vi.fn(),
    meetingTitle: '', setMeetingTitle: vi.fn(), attendees: [] as never[], addAttendee: vi.fn(), removeAttendee: vi.fn(), clearMeetingFields: vi.fn(),
    activeSources: { mic: true, system: false, app: null }, nearChunksHeard: 1, farChunksHeard: 0,
    liveTranscript: '', draftPersistenceError: null as string | null, captureRecoveryWriteFailed: false,
    retryTriage: vi.fn(), refreshTriage: vi.fn(), dismissTriage: vi.fn(), recoverDraft: vi.fn(), dismissDraft: vi.fn(), unsavedRecovery: null as unknown,
  },
}));
vi.mock('../../hooks/useMeetingDictation', async original => ({
  ...await original<typeof import('../../hooks/useMeetingDictation')>(),
  useMeetingDictation: () => mockDictation,
}));
import { MeetingRecorder } from './MeetingRecorder';
import { useCommandCenter } from '../../lib/store';
import { setTheme } from '../../styles/tokens';
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let root: Root; let host: HTMLDivElement;
beforeEach(() => {
  vi.clearAllMocks();
  Object.assign(mockDictation, { meetingTitle: 'Acme renewal sync', state: 'recording', error: null, errorCode: null, systemAudioErrorCode: null, stopRequested: false, systemAudioError: null, liveTranscript: '', recoveredDrafts: [], triage: null, hasUnsavedTranscript: false, unsavedRecovery: null, target: { projectId: 'fixture', projectName: 'Synthetic review' } });
  localStorage.clear(); localStorage.setItem('permagent-reduce-motion', 'true');
  act(() => useCommandCenter.setState({ chatDockOpen: false }));
  host = document.createElement('div'); document.body.append(host); root = createRoot(host);
});
afterEach(() => { act(() => root.unmount()); host.remove(); act(() => setTheme('dark')); });

const render = () => act(async () => root.render(<MeetingRecorder open />));
const body = () => document.body.textContent ?? '';
const btn = (t: string) => Array.from(document.querySelectorAll('button')).find(b => b.textContent?.trim() === t)!;
const BANNED = /\b(triage|orchestrator|provenance|receipt|daemon|sovereign|chunk|segment|capture[ds]?)\b/i;

for (const [width, height] of [[1280, 800], [1024, 640]]) for (const theme of ['dark', 'silver'] as const) for (const docked of [false, true]) {
  it(`DOM recorder ${width}x${height} ${theme} dock-${docked ? 'open' : 'closed'}`, async () => {
    Object.defineProperties(window, { innerWidth: { configurable: true, value: width }, innerHeight: { configurable: true, value: height } });
    host.style.width = `${width}px`; host.style.height = `${height}px`;
    act(() => { setTheme(theme); useCommandCenter.setState({ chatDockOpen: docked }); });
    await act(async () => root.render(<>{docked && <div id="meeting-dock-slot" />}<MeetingRecorder open /></>));
    const panel = document.querySelector<HTMLElement>('[aria-label="Meeting in progress"]')!;
    expect(panel.hasAttribute('data-pa-launcher-footer')).toBe(!docked);
    expect(panel.getAttribute('data-docked')).toBe(String(docked));
    expect(panel).toMatchSnapshot();
  });
}

const view = (receipt: Record<string, unknown> | null, over: Record<string, unknown> = {}) => ({
  meeting: { projectId: 'p', projectName: 'P', recordingId: 'r', noteId: 'n', savedAt: '2026-11-18T10:00:00.000Z', title: 'Acme renewal sync', durationSeconds: 1920 },
  receipt: receipt && { id: 't', projectId: 'p', recordingId: 'r', noteId: 'n', status: 'pending', attemptCount: 0, cardIds: [], truncated: false, created: true, ...receipt },
  unavailable: false, stalled: false, error: null, ...over,
});

describe('Just after', () => {
  beforeEach(() => { mockDictation.state = 'idle'; });

  it('while the last audio is transcribed: one status sentence and no buttons, no spinner words', async () => {
    mockDictation.state = 'finishing';
    await render();
    expect(body()).toContain('Finishing the transcript…');
    expect(document.querySelectorAll('[aria-label="Saving the meeting"] button')).toHaveLength(0);
  });

  it('writing: the status line, a skeleton, what is saved, and one Open meeting button', async () => {
    mockDictation.triage = view({ status: 'running' });
    await render();
    const card = document.querySelector<HTMLElement>('[aria-label="Your notes"]')!;
    expect(card.textContent).toContain('Acme renewal sync');
    expect(card.textContent).toContain('32 min');
    expect(card.textContent).toContain('Writing your notes…');
    expect(card.textContent).toContain('The recording and your notes are saved.');
    expect(card.querySelectorAll('button')).toHaveLength(1);
    expect(card.querySelector('.pa-skeleton')).not.toBeNull();
    expect(card.querySelectorAll('.pa-btn--primary')).toHaveLength(0);
  });

  it('ready: the first words are what the notes say, one filled Open notes, nothing about triage or a toast', async () => {
    getMeeting.mockResolvedValue({ summaryMarkdown: '## Decided\n- **Renew** for 12 months at the current price.\n- Pilot the reporting add-on in January.\n- A third line that is not shown.' });
    mockDictation.triage = view({ status: 'completed', cardIds: ['a', 'b', 'c'] });
    await render(); await act(async () => { await Promise.resolve(); });
    const card = document.querySelector<HTMLElement>('[aria-label="Notes are ready"]')!;
    expect(card.getAttribute('role')).toBe('status');
    expect(card.textContent).toContain('Renew for 12 months at the current price.');
    expect(card.textContent).toContain('Pilot the reporting add-on in January.');
    expect(card.textContent).not.toContain('A third line');
    expect(card.textContent).toContain('3 to-dos came out of this.');
    expect(card.querySelectorAll('button')).toHaveLength(2);
    expect(card.querySelectorAll('.pa-btn--primary')).toHaveLength(1);
    expect(btn('Open notes')).toBeDefined();
    expect(card.textContent).not.toMatch(BANNED);
  });

  it('Open notes goes to the existing note and puts the card away', async () => {
    getMeeting.mockResolvedValue({ summaryMarkdown: 'Something was decided.' });
    mockDictation.triage = view({ status: 'completed' });
    const focus = vi.fn<[string, string], void>();
    useCommandCenter.setState({ focusProjectNote: focus as unknown as (p: string, n: string) => void });
    await render(); await act(async () => { await Promise.resolve(); });
    act(() => btn('Open notes').click());
    expect(focus).toHaveBeenCalledWith('p', 'n');
    expect(mockDictation.dismissTriage).toHaveBeenCalled();
  });

  it('completed with nothing to say: "Nothing was said that could be written up." and the recording is saved', async () => {
    getMeeting.mockResolvedValue({ summaryMarkdown: '' });
    mockDictation.triage = view({ status: 'completed' });
    await render(); await act(async () => { await Promise.resolve(); });
    expect(body()).toContain('Nothing was said that could be written up.');
    expect(body()).toContain('The recording is saved.');
  });

  it.each([
    ['failed', { status: 'failed', lastError: 'boom: 500 at https://x' }, 'The notes could not be written.', 'Your recording, transcript and typed notes are saved.', 'Try again'],
    ['no model', { status: 'skipped' }, 'The notes were not written, because no model is set up for this.', 'Your recording and transcript are saved.', 'Choose a model'],
    ['local model silent', { status: 'skipped', privacyRoute: 'local_unreachable' }, 'The notes were not written. The model on this Mac did not answer.', 'Nothing was sent anywhere. Your recording and transcript are saved.', 'Try again'],
  ])('%s: says what is saved, never the raw error', async (_n, receipt, line, saved, action) => {
    mockDictation.triage = view(receipt);
    await render();
    expect(body()).toContain(line);
    expect(body()).toContain(saved);
    expect(body()).not.toContain('boom');
    expect(btn(action).className).toContain('pa-btn--primary');
    expect(body()).not.toMatch(BANNED);
  });

  it('slow: says it is still writing, offers Check again, and that the owner can leave', async () => {
    mockDictation.triage = view({ status: 'running' }, { stalled: true });
    await render();
    expect(body()).toContain('Still writing. This one is taking longer than usual.');
    expect(body()).toContain('You can leave this.');
    act(() => btn('Check again').click());
    expect(mockDictation.refreshTriage).toHaveBeenCalled();
  });

  it('an older service that reports nothing: "Saved." and Open the meeting', async () => {
    mockDictation.triage = view(null, { unavailable: true });
    await render();
    expect(body()).toContain('Saved.');
    expect(body()).toContain('Open the meeting to see the notes.');
  });

  it('yields to a recovered meeting (C10 takes precedence over C3)', async () => {
    mockDictation.triage = view({ status: 'completed' });
    mockDictation.recoveredDrafts = [{ projectId: 'p', projectName: 'P', startedAt: '2026-11-16T09:00:00.000Z', parts: ['x'], farParts: [] }];
    await render();
    expect(body()).toContain('This meeting ended before it was saved.');
    expect(body()).not.toContain('Open notes');
  });
});

describe('Could not save and could not start', () => {
  beforeEach(() => { mockDictation.state = 'error'; });

  it('could not save: the words are safe, Try again retries, Delete… takes a second step with Keep focused', async () => {
    Object.assign(mockDictation, { hasUnsavedTranscript: true, error: 'Couldn\'t save: raw' });
    await render();
    expect(body()).toContain('The meeting could not be saved.');
    expect(body()).toContain('Your words are safe on this Mac until you close Permagent.');
    expect(body()).not.toContain('raw');
    act(() => btn('Try again').click());
    expect(mockDictation.retrySave).toHaveBeenCalled();
    act(() => btn('Delete…').click());
    expect(body()).toContain("Delete this meeting's words? This cannot be undone.");
    expect(mockDictation.discard).not.toHaveBeenCalled();
    expect(document.activeElement).toBe(btn('Keep'));
    act(() => btn('Delete').click());
    expect(mockDictation.discard).toHaveBeenCalledTimes(1);
  });

  it('could not start (microphone refused): the cause in plain words, and the buttons shake once', async () => {
    Object.assign(mockDictation, { error: 'Microphone access was blocked', errorCode: 'mic-refused' });
    await render();
    expect(body()).toContain('Could not start the meeting');
    expect(body()).toContain('Permagent cannot use the microphone. Allow it in System Settings › Privacy & Security › Microphone.');
    // No dead button: nothing in the webview can open the pane, so the path is in words.
    expect(btn('Open Settings')).toBeUndefined();
    expect(document.querySelector('.pa-mtg-shake')).not.toBeNull();
    expect(btn('Try again').className).toContain('pa-btn--primary');
  });
});

describe('recovered meeting', () => {
  it('names the day and the people, and says some of the end may be missing', async () => {
    mockDictation.state = 'idle';
    mockDictation.recoveredDrafts = [{
      projectId: 'fixture', projectName: 'Synthetic review', startedAt: '2026-11-15T03:00:00.000Z',
      parts: ['typed and transcribed content'], farParts: [], captureInFlightSources: { mic: true, system: false },
      attendees: [{ displayName: 'Ines Okafor', source: 'manual' }],
    }];
    await render();
    expect(body()).toContain('with Ines Okafor');
    expect(body()).toContain('Some of the end may be missing.');
    expect(body()).toContain('Save it');
    expect(body()).not.toMatch(/Capture was still active/);
  });
});
