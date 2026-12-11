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
    systemAudioError: null as string | null, errorCode: null as string | null, systemAudioErrorCode: null as string | null, recordMic: true, systemAudioAvailable: async () => false,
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
import { hasNewMeetingListener } from '../meetings/newMeeting';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let root: Root; let host: HTMLDivElement;
beforeEach(() => {
  vi.clearAllMocks();
  Object.assign(mockDictation, { state: 'recording', error: null, errorCode: null, systemAudioErrorCode: null, systemAudioError: null, stopRequested: false, draftPersistenceError: null, captureRecoveryWriteFailed: false, elapsedSeconds: 12,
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
    // The line clears with the same 200ms fade it arrived with.
    await act(async () => { await new Promise(r => setTimeout(r, 260)); });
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

describe('Sound, discard wording, hearing after Resume, the rail row', () => {
  it('Sound holds no promise about pausing: nothing in it is editable, so it says nothing of the kind', async () => {
    await render();
    await choose('Sound…');
    expect(panel().textContent).toContain('You');
    expect(panel().textContent).not.toMatch(/pause first|To change what is recorded/);
  });

  it('while paused the discard confirm says Keep meeting, not Keep recording', async () => {
    mockDictation.state = 'paused';
    await render();
    await choose('Discard meeting…');
    expect(btn('Keep meeting')).toBeDefined();
    expect(btn('Keep recording')).toBeUndefined();
  });

  it('"Hearing both sides" counts from the last Resume: after resuming, nothing is claimed until each side is heard again', async () => {
    Object.assign(mockDictation, { activeSources: { mic: true, system: true, app: null }, nearChunksHeard: 1, farChunksHeard: 1 });
    await render();
    // Counts since Start are 1 and 1, but the baseline is taken when recording began: still 0, so both are heard.
    mockDictation.state = 'paused';
    await render();
    mockDictation.state = 'recording';
    await render();
    expect(panel().textContent).toContain('Listening…');
    expect(panel().textContent).not.toContain('Hearing both sides');
    Object.assign(mockDictation, { nearChunksHeard: 2 });
    await render();
    expect(panel().textContent).toContain('Hearing you');
    Object.assign(mockDictation, { farChunksHeard: 2 });
    await render();
    expect(panel().textContent).toContain('Hearing both sides');
  });

  const rail = () => host.querySelector<HTMLButtonElement>('[data-testid="meetings-rail-button"]')!;
  const railVar = (name: string) => rail().style.getPropertyValue(name);

  it('the rail row is neutral while recording: no red text, fill or border; only an 8px dot on the icon', async () => {
    await render();
    expect(rail().textContent).toContain('Recording 0:12');
    for (const v of ['--pa-btn-bg', '--pa-btn-fg', '--pa-btn-border', '--pa-btn-bg-hover', '--pa-btn-fg-hover']) {
      expect(railVar(v), v).not.toMatch(/239|EF4444|ef4444|red/i);
    }
    expect(railVar('--pa-btn-bg')).toBe('transparent');
    expect(railVar('--pa-btn-border')).toBe('transparent');
    const dot = rail().querySelector<HTMLElement>('[data-rec-dot]')!;
    expect(dot.style.width).toBe('8px');
    expect(dot.style.height).toBe('8px');
  });

  it('while paused the row reads "Paused 0:12", with a grey dot, never "Record"', async () => {
    mockDictation.state = 'paused';
    await render();
    expect(rail().textContent).toContain('Paused 0:12');
    expect(rail().textContent).not.toContain('Record ');
    expect(rail().querySelector('[data-rec-dot]')).not.toBeNull();
  });

  it('the dot shows in the collapsed rail too', async () => {
    await act(async () => root.render(<MeetingRecorder open={false} />));
    expect(rail().querySelector('[data-rec-dot]')).not.toBeNull();
  });
});

describe('failure codes in the live panel', () => {
  it('the other side refused: the exact spec line, naming Screen Recording, with no raw recorder text', async () => {
    Object.assign(mockDictation, { activeSources: { mic: true, system: true, app: null }, systemAudioError: 'Screen Recording permission is off, so the other participants are not being recorded. Grant it…', systemAudioErrorCode: 'other-side-refused' });
    await render();
    expect(panel().textContent).toContain('Cannot hear the other side. Turn on Screen Recording for Permagent in System Settings. Your side is still being recorded.');
    expect(panel().textContent).not.toContain('other participants');
  });

  it('the other side failed while your side is live: one plain line, never the helper\'s words', async () => {
    Object.assign(mockDictation, { activeSources: { mic: true, system: true, app: null }, systemAudioError: 'System audio capture failed (code 7). Your microphone is still recording.', systemAudioErrorCode: 'other-side-failed' });
    await render();
    expect(panel().textContent).toContain('Cannot hear the other side right now. Your side is still being recorded.');
    expect(panel().textContent).not.toMatch(/System audio|capture|code 7/i);
  });

  it('a single piece that could not be transcribed is not mentioned during the call', async () => {
    Object.assign(mockDictation, { error: "Couldn't transcribe a system audio segment: boom. Stop and resolve…", errorCode: 'piece-failed', failedChunks: 1 });
    await render();
    expect(panel().textContent).not.toMatch(/transcribe|segment|boom/i);
  });

  it('a failed pause or resume keeps what was recorded and says so in plain words', async () => {
    Object.assign(mockDictation, { error: "Couldn't resume system audio capture: x", errorCode: 'pause-resume-failed' });
    await render();
    expect(panel().textContent).toContain('Could not pause or resume the recording. What was recorded so far and your notes are kept.');
    expect(panel().textContent).not.toMatch(/system audio capture/i);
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
    act(() => host.querySelector<HTMLButtonElement>('[data-testid="meetings-rail-button"]')!.click());
    expect(document.querySelector('[role="dialog"]')).toBeNull();
    act(() => { document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
    expect(mockDictation.clearMeetingFields).not.toHaveBeenCalled();
  });

  it.each(['idle', 'error'])('closing Start while "%s" clears what was chosen in it', async state => {
    mockDictation.state = state;
    await render();
    act(() => host.querySelector<HTMLButtonElement>('[data-testid="meetings-rail-button"]')!.click());
    await flush();
    expect(document.querySelector('[role="dialog"][aria-label="New meeting"]')).not.toBeNull();
    act(() => { document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
    expect(mockDictation.clearMeetingFields).toHaveBeenCalledTimes(1);
  });
});

describe('"New meeting" from the library (permagent:new-meeting)', () => {
  const fire = (anchor: unknown) => act(() => { window.dispatchEvent(new CustomEvent('permagent:new-meeting', { detail: { anchor } })); });
  const popover = () => document.querySelector('[role="dialog"][aria-label="New meeting"]');

  it('with no meeting in hand it opens Start anchored to the named element, and says a recorder is listening', async () => {
    mockDictation.state = 'idle';
    await render();
    expect(hasNewMeetingListener()).toBe(true);
    const button = document.createElement('button');
    button.getBoundingClientRect = () => ({ top: 20, bottom: 52, left: 900, right: 1000, width: 100, height: 32, x: 900, y: 20, toJSON() {} }) as DOMRect;
    document.body.append(button);
    fire(button);
    await flush();
    expect(popover()).not.toBeNull();
    button.remove();
  });

  it('a bare rectangle works as an anchor too, and no anchor falls back to the Record row', async () => {
    mockDictation.state = 'idle';
    await render();
    fire(new DOMRect(900, 20, 100, 32));
    await flush();
    expect(popover()).not.toBeNull();
    act(() => { document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
    await act(async () => { await new Promise(r => setTimeout(r, 250)); });
    expect(popover()).toBeNull();
    fire(null);
    await flush();
    expect(popover()).not.toBeNull();
  });

  it('with a meeting in hand it surfaces the panel and never opens a second Start', async () => {
    await render(); // recording
    fire(null);
    await flush();
    expect(popover()).toBeNull();
  });

  it('stops listening when the recorder goes away', async () => {
    await render();
    act(() => root.unmount());
    expect(hasNewMeetingListener()).toBe(false);
    root = createRoot(host);
  });
});

describe('leaving', () => {
  it('a panel that goes away fades out (class pa-mtg-out, inert) before it is removed, and never vanishes in one frame', async () => {
    await render();
    expect(panel().className).toContain('pa-mtg-in');
    mockDictation.state = 'idle';
    await render();
    const leaving = document.querySelector<HTMLElement>('[aria-label="Meeting in progress"]')!;
    expect(leaving).not.toBeNull();
    expect(leaving.className).toContain('pa-mtg-out');
    expect(leaving.getAttribute('aria-hidden')).toBe('true');
    expect(leaving.style.pointerEvents).toBe('none');
    await act(async () => { await new Promise(r => setTimeout(r, 260)); });
    expect(document.querySelector('[aria-label="Meeting in progress"]')).toBeNull();
  });
});

describe('paused hints (container)', () => {
  it.each([
    ['the other side refused', { systemAudioErrorCode: 'other-side-refused' }, 'Cannot hear the other side. Turn on Screen Recording for Permagent in System Settings.'],
    ['the other side failed', { systemAudioErrorCode: 'other-side-failed' }, 'Cannot hear the other side right now.'],
    ['a pause failed', { systemAudioErrorCode: 'pause-resume-failed' }, 'Could not pause or resume the recording.'],
    ['a resume failed', { systemAudioErrorCode: 'other-side-failed', errorCode: 'pause-resume-failed' }, 'Could not pause or resume the recording.'],
  ])('while paused after %s, nothing claims a side is being recorded', async (_n, over, line) => {
    Object.assign(mockDictation, { state: 'paused', activeSources: { mic: true, system: true, app: null } }, over);
    await render();
    expect(panel().textContent).toContain(line);
    expect(panel().textContent).not.toMatch(/still being recorded/);
  });
});

describe('Start follows its anchor', () => {
  const fire = (anchor: unknown) => act(() => { window.dispatchEvent(new CustomEvent('permagent:new-meeting', { detail: { anchor } })); });
  const pop = () => document.querySelector<HTMLElement>('[data-popover="popover"]')!;

  it('opens beside the rail row from Record, and under the library\'s button from the event', async () => {
    mockDictation.state = 'idle';
    await render();
    const record = host.querySelector<HTMLButtonElement>('[data-testid="meetings-rail-button"]')!;
    record.getBoundingClientRect = () => ({ top: 570, bottom: 610, left: 12, right: 200, width: 188, height: 40, x: 12, y: 570, toJSON() {} }) as DOMRect;
    act(() => record.click());
    await flush();
    // Beside the row: 16px right of its edge, bottom-aligned to it (never under it).
    expect(parseFloat(pop().style.left)).toBe(200 + 16);
    expect(parseFloat(pop().style.top)).not.toBe(52 + 6);
    act(() => { document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
    await act(async () => { await new Promise(r => setTimeout(r, 250)); });
    const button = document.createElement('button');
    button.getBoundingClientRect = () => ({ top: 20, bottom: 52, left: 900, right: 1000, width: 100, height: 32, x: 900, y: 20, toJSON() {} }) as DOMRect;
    document.body.append(button);
    fire(button);
    await flush();
    // Under the button: just below its bottom edge, not beside it.
    expect(parseFloat(pop().style.top)).toBe(52 + 6);
    button.remove();
  });
});

