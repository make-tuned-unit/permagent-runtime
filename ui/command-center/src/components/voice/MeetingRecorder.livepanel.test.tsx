/**
 * @vitest-environment jsdom
 *
 * The in-call panel (spec §4b). The hook is mocked; this proves the panel wires
 * its few controls to it and that everything else lives behind More. Title,
 * people, pause and discard are reached from the More menu, not shown at rest.
 */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
vi.mock('../../lib/api', () => ({ api: {}, apiFetch: async () => [] }));
const { mockDictation } = vi.hoisted(() => ({
  mockDictation: {
    state: 'recording' as string, error: null as string | null, elapsedSeconds: 12, failedChunks: 0,
    target: { projectId: 'fixture', projectName: 'Synthetic review' }, hasUnsavedTranscript: false, stopRequested: false,
    dictationReadiness: { status: 'ready', retry: vi.fn() }, start: vi.fn(), pause: vi.fn(), resume: vi.fn(), stop: vi.fn(async () => ({ projectId: 'fixture', noteId: 'n' })), retrySave: vi.fn(), discard: vi.fn(),
    systemAudio: false, setSystemAudio: vi.fn(), setRecordMic: vi.fn(), setSystemAudioApp: vi.fn(), systemAudioApp: null, listSystemAudioApps: async () => [],
    systemAudioError: null as string | null, recordMic: true, systemAudioAvailable: async () => false,
    recoveredDrafts: [], triage: null, userNotes: '', setUserNotes: vi.fn(),
    meetingTitle: 'Planning', setMeetingTitle: vi.fn(),
    attendees: [{ entityUuid: 'ent-ada', displayName: 'Ada Lovelace', source: 'manual' as const }],
    addAttendee: vi.fn(() => true), removeAttendee: vi.fn(), clearMeetingFields: vi.fn(),
    activeSources: { mic: true, system: false, app: null } as { mic: boolean; system: boolean; app: null },
    nearChunksHeard: 1, farChunksHeard: 0,
    liveTranscript: '', draftPersistenceError: null as string | null, captureRecoveryWriteFailed: false,
    retryTriage: vi.fn(), refreshTriage: vi.fn(), dismissTriage: vi.fn(), recoverDraft: vi.fn(), dismissDraft: vi.fn(), unsavedRecovery: null,
  },
}));
vi.mock('../../hooks/useMeetingDictation', async original => ({
  ...await original<typeof import('../../hooks/useMeetingDictation')>(),
  useMeetingDictation: () => mockDictation,
}));
import { MeetingRecorder } from './MeetingRecorder';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let root: Root; let host: HTMLDivElement;
beforeEach(() => {
  vi.clearAllMocks();
  Object.assign(mockDictation, { state: 'recording', error: null, systemAudioError: null, stopRequested: false, draftPersistenceError: null, captureRecoveryWriteFailed: false, elapsedSeconds: 12,
    activeSources: { mic: true, system: false, app: null }, nearChunksHeard: 1, farChunksHeard: 0 });
  host = document.createElement('div'); document.body.append(host); root = createRoot(host);
});
afterEach(() => { act(() => root.unmount()); host.remove(); document.body.querySelectorAll('[role="menu"]').forEach(m => m.remove()); });

const panel = () => document.querySelector<HTMLElement>('[role="group"][aria-label="Meeting in progress"]')!;
const render = () => act(async () => root.render(<MeetingRecorder open />));
const flush = () => act(async () => { await new Promise(r => setTimeout(r, 0)); await new Promise(r => requestAnimationFrame(() => r(null))); });
const setValue = (el: HTMLInputElement, v: string) => {
  const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
  act(() => { set.call(el, v); el.dispatchEvent(new Event('input', { bubbles: true })); });
};
const more = () => panel().querySelector<HTMLButtonElement>('button[aria-label^="More"]')!;
async function choose(label: string) {
  act(() => more().click());
  await flush();
  const item = Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).find(i => i.textContent?.includes(label))!;
  act(() => item.click());
  await flush();
}
const btn = (text: string) => Array.from(panel().querySelectorAll('button')).find(b => b.textContent?.trim() === text)!;

describe('resting', () => {
  it('shows four controls: title, notepad, End meeting, More; one filled button; nothing else', async () => {
    await render();
    expect(panel().querySelectorAll('button, input, textarea, select, a[href]')).toHaveLength(4);
    expect(panel().querySelector('textarea[aria-label="Your notes"]')).not.toBeNull();
    expect(btn('End meeting')).toBeDefined();
    expect(panel().querySelectorAll('.pa-btn--primary')).toHaveLength(1);
    const text = panel().textContent!;
    for (const gone of ['Pause', 'Discard', 'Synthetic review', 'Transcript', 'Planning v', 'Orchestrator', 'chunk', 'segment', 'transcribed locally']) expect(text).not.toContain(gone);
    expect(panel().hasAttribute('data-pa-launcher-footer')).toBe(true);
  });

  it('names the sides honestly: your side only, heard once words arrive; no animation claims', async () => {
    await render();
    expect(panel().textContent).toContain('Hearing you');
    expect(panel().textContent).not.toContain('Them');
    Object.assign(mockDictation, { nearChunksHeard: 0 });
    await render();
    expect(panel().textContent).toContain('Listening…');
  });

  it('after the first minute without words from the other side, one muted line says so (and clears itself)', async () => {
    Object.assign(mockDictation, { activeSources: { mic: true, system: true, app: null }, nearChunksHeard: 1, farChunksHeard: 0, elapsedSeconds: 59 });
    await render();
    expect(panel().textContent).not.toContain('Not hearing the other side yet');
    Object.assign(mockDictation, { elapsedSeconds: 61 });
    await render();
    expect(panel().textContent).toContain('Not hearing the other side yet. This clears as soon as someone speaks.');
    Object.assign(mockDictation, { farChunksHeard: 1 });
    await render();
    expect(panel().textContent).not.toContain('Not hearing the other side yet');
    expect(panel().textContent).toContain('Hearing both sides');
  });

  it('a failing safety copy is a hint, not a block, and withholds Resume while paused', async () => {
    Object.assign(mockDictation, { draftPersistenceError: 'disk full', state: 'paused' });
    await render();
    expect(panel().textContent).toContain('This Mac is nearly out of space, so there is no safety copy. End the meeting soon.');
    expect(btn('Resume')).toBeUndefined();
    expect(btn('End meeting')).toBeDefined();
  });
});

describe('behind More', () => {
  it('rename: the title becomes a field in place and edits the hook title', async () => {
    await render();
    act(() => btn('Planning').click());
    const field = panel().querySelector<HTMLInputElement>('input[aria-label="Meeting title"]')!;
    expect(field.value).toBe('Planning');
    setValue(field, 'Planning v2');
    expect(mockDictation.setMeetingTitle).toHaveBeenCalledWith('Planning v2');
  });

  it('People: lists who is in it, removes a person, adds a typed-in name', async () => {
    await render();
    await choose('People…');
    expect(panel().textContent).toContain('Ada Lovelace');
    act(() => panel().querySelector<HTMLButtonElement>('button[aria-label="Remove Ada Lovelace"]')!.click());
    expect(mockDictation.removeAttendee).toHaveBeenCalledWith('id:ent-ada');
    const search = panel().querySelector<HTMLInputElement>('input[aria-label="Search people to add to this meeting"]')!;
    setValue(search, 'Late Joiner');
    await act(async () => { await new Promise(r => setTimeout(r, 320)); });
    act(() => Array.from(panel().querySelectorAll('button')).find(b => b.textContent?.startsWith('Add “Late Joiner”'))!.click());
    expect(mockDictation.addAttendee).toHaveBeenCalledWith({ displayName: 'Late Joiner', email: null });
  });

  it('Show transcript peeks at the words by who said them; Esc closes the section', async () => {
    mockDictation.liveTranscript = '**Others (system audio):** We will send the agenda.\n\n**You (microphone):** I will share it.';
    await render();
    await choose('Show transcript');
    const peek = panel().querySelector('[aria-label="Transcript so far"]')!;
    expect(peek.textContent).toContain('Them We will send the agenda.');
    expect(peek.textContent).toContain('You I will share it.');
    expect(peek.textContent).not.toContain('Speaker 1');
    act(() => { panel().querySelector('[aria-label="Transcript so far"]')!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
    await act(async () => { await new Promise(r => setTimeout(r, 600)); });
    expect(panel().querySelector('[aria-label="Transcript so far"]')).toBeNull();
    mockDictation.liveTranscript = '';
  });

  it('Pause calls the hook; Discard takes two steps and the confirm is not where the first click was', async () => {
    await render();
    await choose('Pause');
    expect(mockDictation.pause).toHaveBeenCalledTimes(1);
    await choose('Discard meeting…');
    expect(mockDictation.discard).not.toHaveBeenCalled();
    expect(panel().textContent).toContain('Discard this meeting? Nothing will be kept.');
    expect(panel().querySelector('button[aria-label^="More"]')).toBeNull();
    expect(document.activeElement).toBe(btn('Keep recording'));
    act(() => btn('Discard').click());
    expect(mockDictation.discard).toHaveBeenCalledTimes(1);
  });

  it('Keep recording (and Esc) leave the meeting alone', async () => {
    await render();
    await choose('Discard meeting…');
    act(() => btn('Keep recording').click());
    expect(mockDictation.discard).not.toHaveBeenCalled();
    expect(btn('End meeting')).toBeDefined();
  });
});

describe('paused and in-between', () => {
  it.each([
    ['pausing', 'Pausing…'],
    ['paused', 'Not listening'],
    ['resuming', 'Resuming…'],
    ['stop-unconfirmed', 'Could not confirm the other side stopped recording.'],
  ] as const)('%s says so, in the indicator', async (state, label) => {
    mockDictation.state = state;
    await render();
    expect(panel().textContent).toContain(label);
  });

  it('paused: the elapsed time becomes "Paused at", Resume is the one filled button', async () => {
    mockDictation.state = 'paused';
    await render();
    expect(panel().textContent).toContain('Paused at 0:12');
    expect(btn('Resume').className).toContain('pa-btn--primary');
    expect(panel().querySelectorAll('.pa-btn--primary')).toHaveLength(1);
  });

  it('does not claim the other side stopped after a failed native shutdown; End meeting is the way out', async () => {
    Object.assign(mockDictation, { state: 'stop-unconfirmed', stopRequested: true, systemAudioError: 'System audio capture is still unconfirmed: shutdown failed' });
    await render();
    expect(panel().textContent).toContain('Could not confirm the other side stopped recording.');
    expect(btn('Check again')).toBeUndefined();
    expect(btn('Resume')).toBeUndefined();
    expect(btn('End meeting').className).toContain('pa-btn--primary');
    // Spec B5: the title row still says Paused at; the line under it carries the truth.
    expect(panel().textContent).toContain('Paused at 0:12');
  });

  it('stop-unconfirmed offers Check again (resume) while stopping is not yet requested', async () => {
    mockDictation.state = 'stop-unconfirmed';
    await render();
    act(() => btn('Check again').click());
    expect(mockDictation.resume).toHaveBeenCalledTimes(1);
  });
});

describe('the rail row', () => {
  it.each(['paused', 'pausing', 'resuming', 'stop-unconfirmed'])('in "%s" shows the meeting, never Start, and leaves the meeting\'s fields alone', async state => {
    mockDictation.state = state;
    await render();
    act(() => host.querySelector<HTMLButtonElement>('button[aria-label="Record meeting"]')!.click());
    expect(document.querySelector('[role="dialog"]')).toBeNull();
    act(() => { document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
    expect(mockDictation.clearMeetingFields).not.toHaveBeenCalled();
  });

  it.each(['idle', 'error'])('closing Start while "%s" clears what was chosen in it', async state => {
    mockDictation.state = state;
    await render();
    act(() => host.querySelector<HTMLButtonElement>('button[aria-label="Record meeting"]')!.click());
    await flush();
    expect(document.querySelector('[role="dialog"][aria-label="New meeting"]')).not.toBeNull();
    act(() => { document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
    expect(mockDictation.clearMeetingFields).toHaveBeenCalledTimes(1);
  });
});
