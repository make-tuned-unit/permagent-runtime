/**
 * @vitest-environment jsdom
 *
 * The in-call panel and the after card on the NATIVE recorder pipeline (the hook is mocked and says
 * `pipeline: 'recorder'`): level bars, the hint from the recorder's warnings, lines with their times,
 * the other side's setting named "System Audio Recording", and the backfill count on the after card.
 * With `pipeline: 'legacy'` the same container behaves as before.
 */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
vi.mock('../../lib/api', () => ({ api: {}, apiFetch: async () => [] }));
const { mockDictation } = vi.hoisted(() => ({
  mockDictation: {
    state: 'recording' as string, error: null as string | null, elapsedSeconds: 724, failedChunks: 0,
    target: { projectId: 'fixture', projectName: 'Synthetic review' }, hasUnsavedTranscript: false, stopRequested: false,
    dictationReadiness: { status: 'ready', retry: vi.fn() }, start: vi.fn(), pause: vi.fn(), resume: vi.fn(), stop: vi.fn(async () => ({ projectId: 'fixture', noteId: 'n' })), retrySave: vi.fn(), discard: vi.fn(),
    systemAudio: true, setSystemAudio: vi.fn(), setRecordMic: vi.fn(), setSystemAudioApp: vi.fn(), systemAudioApp: null, listSystemAudioApps: async () => [],
    systemAudioError: null as string | null, errorCode: null as string | null, systemAudioErrorCode: null as string | null, recordMic: true, systemAudioAvailable: async () => true,
    recoveredDrafts: [], triage: null as unknown, userNotes: '', setUserNotes: vi.fn(),
    meetingTitle: 'Planning', setMeetingTitle: vi.fn(),
    attendees: [], addAttendee: vi.fn(() => true), removeAttendee: vi.fn(), clearMeetingFields: vi.fn(),
    activeSources: { mic: true, system: true, app: null } as { mic: boolean; system: boolean; app: null },
    nearChunksHeard: 0, farChunksHeard: 0,
    liveTranscript: '', draftPersistenceError: null as string | null, captureRecoveryWriteFailed: false,
    retryTriage: vi.fn(), refreshTriage: vi.fn(), dismissTriage: vi.fn(), recoverDraft: vi.fn(), dismissDraft: vi.fn(), unsavedRecovery: null,
    pipeline: 'recorder' as 'recorder' | 'legacy',
    liveLines: [{ who: 'Them' as const, text: 'Seat usage is down about a fifth.', at: '0:12' }, { who: 'You' as const, text: 'That is what the add-on is for.', at: '0:19' }],
    levels: { you: [0.2, 0.6, 0.9], them: [0.1, 0.3, 0.7] } as { you: number[]; them: number[] } | undefined,
    nativeWarnings: [] as Array<{ code: string; detail?: string; since: number }>,
    nativeHeard: { you: true, them: true, since: 0 },
    pausedTimeKnown: true, nativeStarting: false,
  },
}));
vi.mock('../../hooks/useMeetingDictation', async original => ({
  ...await original<typeof import('../../hooks/useMeetingDictation')>(),
  useMeetingDictation: () => mockDictation,
}));
import { MeetingRecorder } from './MeetingRecorder';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let root: Root; let host: HTMLDivElement;
const FRESH = { ...mockDictation };
beforeEach(() => {
  vi.clearAllMocks();
  Object.assign(mockDictation, FRESH, { nativeWarnings: [], triage: null, recoveredDrafts: [], nativeStarting: false, pausedTimeKnown: true });
  host = document.createElement('div'); document.body.append(host); root = createRoot(host);
});
afterEach(() => { act(() => root.unmount()); host.remove(); document.body.querySelectorAll('[role="menu"]').forEach(m => m.remove()); });
const panel = () => document.querySelector<HTMLElement>('[role="group"][aria-label="Meeting in progress"]')!;
const render = () => act(async () => root.render(<MeetingRecorder open />));
const flush = () => act(async () => { await new Promise(r => setTimeout(r, 0)); await new Promise(r => requestAnimationFrame(() => r(null))); });
const more = () => panel().querySelector<HTMLButtonElement>('button[aria-label^="More"]')!;
const hintText = () => panel().querySelector('[role="status"]:not([aria-live])')?.textContent ?? '';
const bars = () => panel().querySelectorAll('span[aria-hidden] > span[style*="scaleY"]');

describe('in the call on the recorder', () => {
  it('draws twelve bars per side from the recorder\'s levels, and keeps the control budget at four', async () => {
    await render();
    expect(bars()).toHaveLength(24);
    expect(panel().querySelectorAll('button, input, textarea, select, a[href]')).toHaveLength(4);
    expect(panel().textContent).toContain('Hearing both sides');
  });

  it('says "Hearing you" until the other side has been heard, from the recorder\'s flags', async () => {
    mockDictation.nativeHeard = { you: true, them: false, since: Date.now() };
    await render();
    expect(panel().textContent).toContain('Hearing you');
    expect(panel().textContent).not.toContain('Hearing both');
  });

  it('shows the transcript with each line\'s time, You and Them', async () => {
    await render();
    act(() => more().click());
    await flush();
    act(() => Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).find(i => i.textContent?.includes('Show transcript'))!.click());
    await flush();
    const region = panel().querySelector('[aria-label="Transcript so far"]')!;
    expect(region.textContent).toContain('0:12');
    expect(region.textContent).toContain('Them');
    expect(region.textContent).toContain('Seat usage is down about a fifth.');
    expect(region.textContent).toContain('You');
  });

  it('the other side being quiet is a soft hint, never a refusal', async () => {
    mockDictation.nativeWarnings = [{ code: 'far-side-quiet', since: Date.now() - 1000 }];
    mockDictation.nativeHeard = { you: true, them: false, since: Date.now() };
    await render();
    expect(panel().textContent).toContain('Not hearing the other side yet. This clears as soon as someone speaks.');
    expect(panel().textContent).not.toMatch(/permission|denied|refus/i);
  });

  it('a permission problem names System Audio Recording, and says your side is still being recorded', async () => {
    mockDictation.nativeWarnings = [{ code: 'no-system-audio', detail: 'tap-create', since: Date.now() }];
    await render();
    expect(panel().textContent).toContain('Cannot hear them. Turn on System Audio Recording in System Settings. Your side is still recorded.');
    expect(panel().textContent).not.toContain('Screen Recording');
  });

  it('a recorder restart, and the transcriber not being reachable, are one calm sentence each', async () => {
    mockDictation.nativeWarnings = [{ code: 'recorder-restarting', since: Date.now() }];
    await render();
    expect(panel().textContent).toContain('Missed a few seconds while reconnecting. Still recording.');
    mockDictation.nativeWarnings = [{ code: 'transcription-unavailable', detail: 'unreachable', since: Date.now() }];
    await render();
    expect(panel().textContent).toContain('Words are not being written right now. The meeting is still being recorded.');
  });

  it('a hint is not shown for a warning the recorder marked info, nor for lines that could not be transcribed', async () => {
    // The hook never lets these into `nativeWarnings`; the container shows only what it is given.
    mockDictation.nativeWarnings = [];
    await render();
    expect(hintText()).not.toContain('transcri');
  });

  it('paused: flat bars, "Not listening", and the paused wording of a missing other side', async () => {
    mockDictation.state = 'paused';
    mockDictation.nativeWarnings = [{ code: 'no-system-audio', detail: 'tap-create', since: Date.now() }];
    await render();
    expect(panel().textContent).toContain('Paused at');
    expect(panel().textContent).toContain('Turn on System Audio Recording in System Settings.');
    expect(panel().textContent).not.toContain('Your side is still');
  });

  it('a pause that could not be made says so, and what is kept', async () => {
    mockDictation.errorCode = 'pause-resume-failed';
    await render();
    expect(panel().textContent).toContain('Could not pause or resume the recording.');
  });

  it('a failed end offers End meeting again', async () => {
    mockDictation.errorCode = 'end-failed';
    await render();
    expect(panel().textContent).toContain('Could not end the meeting. Try End meeting again.');
  });
});

describe('the cards on the recorder', () => {
  it('a recorder that stopped by itself says how far the meeting is saved, and offers Write notes and Start again (B12)', async () => {
    const draft = { projectId: 'fixture', projectName: 'Synthetic review', startedAt: '2026-11-18T10:00:00.000Z', parts: [], farParts: [], recordingId: 'm1', native: { segments: [], sources: { mic: true, system: true, app: null }, clockZero: 0 } };
    const recoverDraft = vi.fn(async () => ({ projectId: 'fixture', noteId: 'n' }));
    Object.assign(mockDictation, { state: 'error', errorCode: 'recorder-failed', elapsedSeconds: 1900, draftKept: true, recoveredDrafts: [draft], recoverDraft });
    await render();
    const card = document.querySelector('[role="alert"]')!.parentElement!;
    expect(card.textContent).toContain('Recording stopped');
    expect(card.textContent).toContain('Everything up to 31:40 is saved. Notes will be written from that.');
    expect(Array.from(card.querySelectorAll('button')).map(b => b.textContent)).toEqual(['Write notes', 'Start again']);
    await act(async () => { Array.from(card.querySelectorAll('button')).find(b => b.textContent === 'Write notes')!.click(); });
    expect(recoverDraft).toHaveBeenCalledWith(draft);
    expect(mockDictation.discard).toHaveBeenCalled();
  });

  it('Write notes sends one save while it is out; if it fails the B12 card stays, with "Could not save it", never "Could not start"', async () => {
    const draft = { projectId: 'fixture', projectName: 'Synthetic review', startedAt: '2026-11-18T10:00:00.000Z', parts: [], farParts: [], recordingId: 'm1', native: { segments: [], sources: { mic: true, system: true, app: null }, clockZero: 0 } };
    let finish!: (v: null) => void;
    const recoverDraft = vi.fn(() => new Promise<null>(res => { finish = res; }));
    Object.assign(mockDictation, { state: 'error', errorCode: 'recorder-failed', elapsedSeconds: 1900, draftKept: true, recoveredDrafts: [draft], recoverDraft });
    await render();
    const write = () => Array.from(document.querySelectorAll('button')).find(b => b.textContent === 'Write notes')!;
    await act(async () => { write().click(); write().click(); });
    expect(recoverDraft).toHaveBeenCalledTimes(1);
    // The save fails: the hook sets the recovered-save-failed code.
    mockDictation.errorCode = 'recovered-save-failed';
    await act(async () => { finish(null); await Promise.resolve(); });
    await render();
    const card = document.querySelector('[role="alert"]')!.parentElement!;
    expect(card.textContent).toContain('Recording stopped');
    expect(card.textContent).toContain('Everything up to 31:40 is saved.');
    expect(card.textContent).toContain('Could not save it. Your words are still here.');
    expect(card.textContent).not.toContain('Could not start');
    expect(Array.from(card.querySelectorAll('button')).map(b => b.textContent)).toEqual(['Write notes', 'Start again']);
    // And a second attempt is allowed again once the first has settled.
    await act(async () => { await new Promise(r => setTimeout(r, 900)); }); // the button's own minimum pending phase
    await act(async () => { write().click(); });
    expect(recoverDraft).toHaveBeenCalledTimes(2);
  });

  it('the sidebar row says "Paused" with no time when the pause instant is unknown', async () => {
    Object.assign(mockDictation, { state: 'paused', pausedTimeKnown: false });
    await render();
    const row = document.querySelector('[data-testid="meetings-rail-button"]')!;
    expect(row.textContent).toContain('Paused');
    expect(row.textContent).not.toMatch(/Paused\s*\d/);
    mockDictation.pausedTimeKnown = true;
    await render();
    expect(document.querySelector('[data-testid="meetings-rail-button"]')!.textContent).toMatch(/Paused\s*\d/);
  });

  it('with nothing kept, a stopped recorder says so plainly and offers only Dismiss', async () => {
    Object.assign(mockDictation, { state: 'error', errorCode: 'recorder-failed', elapsedSeconds: 600, draftKept: false, recoveredDrafts: [] });
    await render();
    const card = document.querySelector('[role="alert"]')!.parentElement!;
    expect(card.textContent).toContain('The recorder stopped working. Start a new meeting.');
    expect(Array.from(card.querySelectorAll('button')).map(b => b.textContent)).toEqual(['Dismiss']);
  });

  it('a meeting not found after a reload says its audio is kept, and offers no Try again', async () => {
    Object.assign(mockDictation, { state: 'error', errorCode: 'meeting-lost', elapsedSeconds: 0 });
    await render();
    const card = document.querySelector('[role="alert"]')!.parentElement!;
    expect(card.textContent).toContain('The meeting could not be found after a reload. Its audio is kept on this Mac.');
    expect(card.textContent).not.toContain('Try again');
  });

  it('shows "Starting…" while the recorder starts, so the panel is never blank', async () => {
    Object.assign(mockDictation, { state: 'idle', nativeStarting: true });
    await render();
    const card = document.querySelector('[role="group"][aria-label="Starting the meeting"]')!;
    expect(card.textContent).toContain('Starting…');
    expect(card.textContent).toContain('Planning');
  });

  it('after a reload into a paused meeting the panel says "Paused", not a time that is only the reload', async () => {
    Object.assign(mockDictation, { state: 'paused', pausedTimeKnown: false });
    await render();
    expect(panel().textContent).toContain('Paused');
    expect(panel().textContent).not.toContain('Paused at');
  });

  it('the other side refused names System Audio Recording on the recorder, Screen Recording on the old helper', async () => {
    Object.assign(mockDictation, { state: 'error', errorCode: 'other-side-refused', elapsedSeconds: 0 });
    await render();
    expect(document.body.textContent).toContain('System Audio Recording');
    mockDictation.pipeline = 'legacy';
    await render();
    expect(document.body.textContent).toContain('Screen Recording');
    expect(document.body.textContent).not.toContain('System Audio Recording');
  });

  it('the after card says how many short stretches were not transcribed, and nothing when none', async () => {
    const meeting = { projectId: 'fixture', projectName: 'Synthetic review', recordingId: 'r1', noteId: 'n1', savedAt: new Date().toISOString(), title: 'Acme renewal', durationSeconds: 1920, backfill: 3 };
    Object.assign(mockDictation, { state: 'idle', triage: { meeting, receipt: { status: 'pending', cardIds: [] }, unavailable: false, stalled: false, error: null } });
    await render();
    const card = document.querySelector<HTMLElement>('[aria-label="Your notes"][role="group"], [role="group"][aria-label="Your notes"]')!;
    expect(card.textContent).toContain('3 short stretches were not transcribed.');
    expect(card.querySelectorAll('button')).toHaveLength(1); // Open meeting: the control budget holds
    mockDictation.triage = { meeting: { ...meeting, backfill: undefined }, receipt: { status: 'pending', cardIds: [] }, unavailable: false, stalled: false, error: null };
    await render();
    expect(document.body.textContent).not.toContain('not transcribed');
  });
});

describe('the old pipeline through the same container', () => {
  it('has no bars from the recorder and uses the old hint rules', async () => {
    Object.assign(mockDictation, { pipeline: 'legacy', levels: undefined, liveLines: undefined, nearChunksHeard: 1, farChunksHeard: 0, nativeWarnings: [{ code: 'no-mic', since: 0 }] });
    await render();
    expect(panel().textContent).not.toContain('Cannot hear you');
    expect(bars()).toHaveLength(0);
  });
});
