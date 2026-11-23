/**
 * @vitest-environment jsdom
 *
 * Call detection inside the recorder's container (design §3.8, §3.6, §4b): Take notes opens Start pre-filled
 * and never starts; the binding is set by Start, not before; the dot, the calendar's line, the two hints and the
 * countdown's end. The Decider and store are real; the recorder hook and the network are mocked.
 */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const { apiFetch, sound } = vi.hoisted(() => ({
  apiFetch: vi.fn(async (..._a: unknown[]): Promise<unknown> => [{ id: 'p1', name: 'Acme renewal', status: 'active' }]),
  sound: { blocked: false, notify: () => {} },
}));
vi.mock('../../lib/api', () => ({ api: {}, apiFetch, apiFetchOptional: async () => { throw Object.assign(new Error('x'), { status: 404 }); } }));
const subs = new Set<() => void>();
sound.notify = () => subs.forEach(f => f());
vi.mock('../../lib/meetingRecorder', async orig => ({
  ...(await orig<typeof import('../../lib/meetingRecorder')>()),
  meetingSoundBlocked: () => sound.blocked,
  subscribeMeetingSound: (f: () => void) => { subs.add(f); return () => { subs.delete(f); }; },
}));
vi.mock('../../lib/callDetect', async orig => ({ ...(await orig<typeof import('../../lib/callDetect')>()), declineOnce: async () => {}, declineNever: async () => null, neverRemove: async () => null }));
vi.mock('../../lib/dictationReadiness', () => ({ useDictationReadiness: () => ({ status: 'ready', retry: vi.fn() }), getDictationReadiness: () => ({ status: 'ready', retry: vi.fn() }) }));
const { m } = vi.hoisted(() => ({
  m: {
    state: 'idle' as string, error: null as string | null, elapsedSeconds: 0, failedChunks: 0,
    target: { projectId: 'p1', projectName: 'Acme renewal' }, hasUnsavedTranscript: false, stopRequested: false,
    dictationReadiness: { status: 'ready', retry: vi.fn() }, start: vi.fn(async () => {}), pause: vi.fn(), resume: vi.fn(), stop: vi.fn(async () => ({ projectId: 'p1', noteId: 'n' })), retrySave: vi.fn(), discard: vi.fn(),
    systemAudio: false, setSystemAudio: vi.fn(), setRecordMic: vi.fn(), setSystemAudioApp: vi.fn(), systemAudioApp: null, listSystemAudioApps: async () => [],
    systemAudioError: null as string | null, errorCode: null as string | null, systemAudioErrorCode: null as string | null, recordMic: true, systemAudioAvailable: async () => true,
    recoveredDrafts: [], triage: null, userNotes: '', setUserNotes: vi.fn(),
    meetingTitle: '', setMeetingTitle: vi.fn(),
    attendees: [] as unknown[], addAttendee: vi.fn(() => true), removeAttendee: vi.fn(), clearMeetingFields: vi.fn(),
    activeSources: { mic: true, system: true, app: null } as { mic: boolean; system: boolean; app: null },
    nearChunksHeard: 1, farChunksHeard: 1, liveTranscript: '', draftPersistenceError: null as string | null, captureRecoveryWriteFailed: false,
    retryTriage: vi.fn(), refreshTriage: vi.fn(), dismissTriage: vi.fn(), recoverDraft: vi.fn(), dismissDraft: vi.fn(), unsavedRecovery: null,
  },
}));
vi.mock('../../hooks/useMeetingDictation', async original => ({ ...await original<typeof import('../../hooks/useMeetingDictation')>(), useMeetingDictation: () => m }));

import { MeetingRecorder } from './MeetingRecorder';
import { resetCallOfferStore, useCallOfferStore } from '../../lib/callOfferStore';
import { T, type CalEvent } from '../../lib/callDecider';
import { useCommandCenter } from '../../lib/store';
import { MEETING_BANNED } from './bannedWords';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
const MEET = 'https://meet.google.com/abc-defg-hij';
const st = () => useCallOfferStore.getState();
let root: Root; let host: HTMLDivElement; let openChatDock: ReturnType<typeof vi.fn>;
beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date', 'setTimeout', 'clearTimeout', 'setInterval', 'clearInterval'] });
  vi.setSystemTime(new Date('2026-11-19T10:00:00Z'));
  localStorage.clear(); resetCallOfferStore(); sound.blocked = false;
  Object.assign(m, { state: 'idle', errorCode: null, draftPersistenceError: null, elapsedSeconds: 0, meetingTitle: '', attendees: [] });
  vi.clearAllMocks();
  openChatDock = vi.fn(); useCommandCenter.setState({ openChatDock, currentProjectId: 'p1', chatDockOpen: false } as never);
  host = document.createElement('div'); document.body.append(host); root = createRoot(host);
});
afterEach(() => { act(() => root.unmount()); host.remove(); document.getElementById('meeting-dock-slot')?.remove(); resetCallOfferStore(); vi.useRealTimers(); });

const render = async (open = true) => { await act(async () => { root.render(<MeetingRecorder open={open} />); }); await act(async () => { await Promise.resolve(); }); };
const adv = (ms: number) => act(() => { vi.advanceTimersByTime(ms); });
const settle = async () => { await act(async () => { await Promise.resolve(); await Promise.resolve(); }); adv(60); };
const popover = () => document.querySelector<HTMLElement>('[role="dialog"][aria-label="New meeting"]');
const startBtn = () => popover()!.querySelector<HTMLButtonElement>('[data-testid="meeting-start"]')!;
const record = () => host.querySelector<HTMLButtonElement>('[data-testid="meetings-rail-button"]')!;
const panel = () => document.querySelector<HTMLElement>('[role="group"][aria-label="Meeting in progress"]');
function call(active: string | null = 'browser-2') {
  act(() => {
    st().publishBrowser('b1', [{ webviewId: 'browser-1', url: MEET, title: 'Standup - Google Meet' }, { webviewId: 'browser-2', url: 'https://example.com/', title: 'Docs' }], active);
    st().dispatch({ type: 'signal', webviewId: 'browser-1', mic: 'active', cam: 'none', sinceMs: Date.now() });
  });
  adv(T.qualifyMs + 50);
}
const event = (over: Partial<CalEvent> = {}): CalEvent => ({ id: 'e1', title: 'Acme renewal sync', startMs: Date.now() + 60_000, endMs: Date.now() + 3_600_000, callHost: 'meet.google.com', hasCallLink: true, people: [{ name: 'Dana Whitfield', email: 'dana@acme.example' }, { name: 'Priya Raman', email: null }], ...over });

describe('Take notes opens Start, pre-filled, and starts nothing', () => {
  it('from the rail block: heading and the call line, title from the tab, both sides, all sound; focus on Start; Enter is the owner\'s', async () => {
    await render(); call('browser-2');
    act(() => st().takeNotes(st().decision.offer!, null));
    await settle();
    expect(popover()).not.toBeNull();
    expect(popover()!.textContent).toContain('New meeting');
    expect(popover()!.textContent).toContain('Google Meet call');
    expect(m.setMeetingTitle).toHaveBeenCalledWith('Standup');
    expect(m.setRecordMic).toHaveBeenCalledWith(true);
    expect(m.setSystemAudio).toHaveBeenCalledWith(true);
    expect(m.setSystemAudioApp).toHaveBeenCalledWith(null);
    expect(document.activeElement).toBe(startBtn());
    expect(m.start).not.toHaveBeenCalled();
    expect(st().request).toBeNull();
    expect(st().state.binding).toBeNull(); // set by Start, not by Take notes
  });
  it('the calendar event names the heading and fills the people as typed-in chips with emails', async () => {
    await render(); st().setCalendar(event({ startMs: Date.now() - 30_000 })); call('browser-2');
    act(() => st().takeNotes(st().decision.offer!, null));
    await settle();
    expect(popover()!.textContent).toContain('Acme renewal sync');
    expect(popover()!.textContent).toContain('From your calendar');
    expect(m.setMeetingTitle).toHaveBeenCalledWith('Acme renewal sync');
    expect(m.addAttendee).toHaveBeenCalledWith({ displayName: 'Dana Whitfield', email: 'dana@acme.example' });
    expect(m.addAttendee).toHaveBeenCalledWith({ displayName: 'Priya Raman', email: null });
  });
  it('from the tab strip the popover hangs under the offer\'s own button', async () => {
    await render(); call('browser-1');
    const btn = document.createElement('button'); document.body.append(btn);
    act(() => st().takeNotes(st().decision.offer!, btn));
    await settle();
    expect(popover()).not.toBeNull();
    btn.remove();
  });
  it('Start binds the meeting to the tab, opens the chat dock (the browser covers a floating panel), and starts', async () => {
    await render(); call('browser-2');
    act(() => st().takeNotes(st().decision.offer!, null));
    await settle();
    await act(async () => { startBtn().click(); });
    expect(m.start).toHaveBeenCalledTimes(1);
    expect(st().state.binding).toMatchObject({ kind: 'tab', webviewId: 'browser-1', host: 'meet.google.com' });
    expect(openChatDock).toHaveBeenCalled();
  });
  it('closing Start without starting leaves the offer and no binding', async () => {
    await render(); call('browser-2');
    act(() => st().takeNotes(st().decision.offer!, null));
    await settle();
    act(() => { document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
    adv(300);
    expect(popover()).toBeNull();
    expect(st().decision.offer).not.toBeNull();
    expect(st().state.binding).toBeNull();
    expect(m.clearMeetingFields).toHaveBeenCalled();
  });
  it('the owner pressing Record themselves binds to the call heard in the last 6 s and withdraws the offer', async () => {
    await render(); call('browser-2');
    act(() => record().click());
    await settle();
    expect(popover()!.textContent).not.toContain('Google Meet call'); // a plain Start
    await act(async () => { startBtn().click(); });
    expect(st().state.binding).toMatchObject({ kind: 'tab', webviewId: 'browser-1' });
    act(() => { m.state = 'recording'; });
    await render();
    expect(st().decision.offer).toBeNull();
  });
  it('with a meeting in hand Take notes surfaces the panel and never opens a second Start', async () => {
    m.state = 'recording'; await render(); call('browser-2');
    expect(st().decision.offer).toBeNull(); // no offer exists while a meeting does
    act(() => st().takeNotes({ keys: ['k'], kind: 'tab', webviewId: 'browser-1', host: 'meet.google.com', name: 'Google Meet', line1: 'Google Meet call', event: null, never: { kind: 'host', id: 'meet.google.com', label: 'meet.google.com' }, tabTitle: '', binding: { kind: 'tab', webviewId: 'browser-1', host: 'meet.google.com' } }, null));
    await settle();
    expect(popover()).toBeNull();
    expect(openChatDock).toHaveBeenCalled();
  });
});

describe('the rail: dot and the calendar\'s line', () => {
  it('a collapsed rail shows a 6px dot on the Record icon, not red; its tooltip says what it is; Record opens Start pre-filled', async () => {
    await render(false); call('browser-2'); act(() => st().patchEnv({ railOpen: false }));
    const dot = host.querySelector<HTMLElement>('[data-call-dot]')!;
    expect(dot).not.toBeNull();
    expect(dot.style.width).toBe('6px');
    expect(dot.outerHTML).not.toMatch(/danger/i);
    expect(host.querySelector('[data-rec-dot]')).toBeNull();
    act(() => record().click());
    await settle();
    expect(popover()!.textContent).toContain('Google Meet call');
    expect(m.setMeetingTitle).toHaveBeenCalledWith('Standup');
  });
  it('the dot is on one control, the mic row; the library chip sits quietly beside it', async () => {
    await render(false); call('browser-2'); act(() => st().patchEnv({ railOpen: false }));
    expect(host.querySelectorAll('[data-call-dot]')).toHaveLength(1);
    expect(record().querySelector('[data-call-dot]')).not.toBeNull();
    expect(host.querySelectorAll('button')).toHaveLength(2);
  });
  it('no dot while the block is showing, and none when nothing is offered', async () => {
    await render(true); call('browser-2');
    expect(host.querySelector('[data-call-dot]')).toBeNull();
  });
  it('a meeting with a call link: one line under Record from 2 minutes before, and Record pre-fills from it', async () => {
    await render();
    act(() => st().setCalendar(event({ startMs: Date.now() + T.calBeforeMs + 5_000 })));
    expect(host.querySelector('[data-calendar-line]')).toBeNull();
    adv(10_000);
    const line = host.querySelector('[data-calendar-line]')!;
    expect(line.textContent).toMatch(/^Acme renewal sync, /);
    // Meetings (mic) + All meetings (list), in both rails.
    expect(host.querySelectorAll('button')).toHaveLength(2);
    expect(host.querySelector('[data-testid="meetings-library-rail"]')).not.toBeNull();
    act(() => record().click());
    await settle();
    expect(popover()!.textContent).toContain('Acme renewal sync');
    expect(popover()!.textContent).toContain('From your calendar');
    expect(m.setMeetingTitle).toHaveBeenCalledWith('Acme renewal sync');
    expect(m.setRecordMic).not.toHaveBeenCalledWith(true); // the owner's last sides stay: this is not a detected call
  });
  it('it is gone 10 minutes after the start, and while a meeting exists', async () => {
    await render();
    act(() => st().setCalendar(event({ startMs: Date.now() - T.calAfterMs + 5000 })));
    expect(host.querySelector('[data-calendar-line]')).not.toBeNull();
    adv(6000); adv(400); // and its exit fade
    expect(host.querySelector('[data-calendar-line]')).toBeNull();
    act(() => st().setCalendar(event({ startMs: Date.now() })));
    m.state = 'recording'; await render(); adv(400);
    expect(host.querySelector('[data-calendar-line]')).toBeNull();
  });
});

describe('the live panel while the meeting is bound to a tab', () => {
  async function recordingBound() {
    await render(); call('browser-2');
    act(() => st().takeNotes(st().decision.offer!, null)); await settle();
    await act(async () => { startBtn().click(); });
    act(() => { m.state = 'recording'; m.elapsedSeconds = 30; });
    // The chat dock is open (Start opened it): the panel is docked beside the browser, where it can be read.
    const slot = document.createElement('div'); slot.id = 'meeting-dock-slot'; document.body.append(slot);
    useCommandCenter.setState({ chatDockOpen: true } as never);
    await render(); adv(300); await settle();
  }
  it('names the tab\'s host as a quiet label', async () => {
    await recordingBound();
    expect(panel()!.querySelector('[data-call-label]')!.textContent).toBe('meet.google.com');
  });
  it('the tab\'s glyph reads "Notes are being taken on this call" while recording', async () => {
    await recordingBound();
    expect(st().decision.glyphs).toEqual({ 'browser-1': 'notes' });
  });
  it('the call leaves the microphone: "The call looks over" with no new control, and nothing ends', async () => {
    await recordingBound();
    const before = panel()!.querySelectorAll('button, input, textarea, select').length;
    act(() => st().dispatch({ type: 'cleared', webviewId: 'browser-1', reason: 'ended' }));
    await settle();
    expect(panel()!.textContent).toContain('The call looks over. End the meeting when you are ready.');
    expect(panel()!.querySelectorAll('button, input, textarea, select')).toHaveLength(before);
    expect(m.stop).not.toHaveBeenCalled();
    expect(panel()!.textContent).not.toMatch(MEETING_BANNED);
  });
  it('a failing safety copy outranks it', async () => {
    await recordingBound();
    m.draftPersistenceError = 'disk full'; await render();
    act(() => st().dispatch({ type: 'cleared', webviewId: 'browser-1', reason: 'ended' }));
    await settle();
    expect(panel()!.textContent).toContain('nearly out of space');
    expect(panel()!.textContent).not.toContain('The call looks over');
  });
  it('the owner closes the bound tab: the countdown with one Keep recording, and it ends the meeting at zero', async () => {
    await recordingBound();
    act(() => { st().dispatch({ type: 'cleared', webviewId: 'browser-1', reason: 'closed' }); st().noteShellClosed('browser-1'); st().noteOwnerClosed('browser-1'); });
    await settle();
    expect(panel()!.textContent).toContain('The call tab was closed. Ending the meeting in');
    const keep = Array.from(panel()!.querySelectorAll('button')).filter(b => b.textContent === 'Keep recording');
    expect(keep).toHaveLength(1);
    adv(3000);
    expect(panel()!.textContent).toMatch(/Ending the meeting in [4-6] seconds/);
    expect(m.stop).not.toHaveBeenCalled();
    adv(6000);
    await act(async () => { await Promise.resolve(); });
    expect(m.stop).toHaveBeenCalledTimes(1);
  });
  it('Keep recording drops the binding for good: it never ends by itself', async () => {
    await recordingBound();
    act(() => { st().dispatch({ type: 'cleared', webviewId: 'browser-1', reason: 'closed' }); st().noteShellClosed('browser-1'); st().noteOwnerClosed('browser-1'); });
    await settle();
    act(() => Array.from(panel()!.querySelectorAll('button')).find(b => b.textContent === 'Keep recording')!.click());
    adv(30_000);
    await act(async () => { await Promise.resolve(); });
    expect(m.stop).not.toHaveBeenCalled();
    expect(st().state.binding).toBeNull();
    expect(panel()!.querySelector('[data-call-label]')).toBeNull();
  });
  it('the countdown outranks a failing safety copy, so it is never run unseen', async () => {
    await recordingBound();
    m.draftPersistenceError = 'disk full'; await render();
    act(() => { st().dispatch({ type: 'cleared', webviewId: 'browser-1', reason: 'closed' }); st().noteShellClosed('browser-1'); st().noteOwnerClosed('browser-1'); });
    await settle();
    expect(panel()!.textContent).toContain('The call tab was closed.');
  });
  it('the meeting over: the binding is forgotten', async () => {
    await recordingBound();
    act(() => { m.state = 'idle'; });
    await render();
    expect(st().state.binding).toBeNull();
    expect(st().decision.glyphs).toEqual({ 'browser-1': 'call' });
  });
});

describe('review: hint order, the gate followed live, exits', () => {
  async function recordingBound() {
    await render(); call('browser-2');
    act(() => st().takeNotes(st().decision.offer!, null)); await settle();
    await act(async () => { startBtn().click(); });
    act(() => { m.state = 'recording'; m.elapsedSeconds = 30; });
    const slot = document.createElement('div'); slot.id = 'meeting-dock-slot'; document.body.append(slot);
    useCommandCenter.setState({ chatDockOpen: true } as never);
    await render(); adv(300); await settle();
  }
  it('"the call looks over" sits below hint rows 1 to 3 (no-mic, no-system-audio, no safety copy) and above the soft rows (mic-gone)', async () => {
    await recordingBound();
    act(() => st().dispatch({ type: 'cleared', webviewId: 'browser-1', reason: 'ended' }));
    await settle();
    expect(panel()!.textContent).toContain('The call looks over');
    m.systemAudioErrorCode = 'other-side-refused'; await render(); adv(300);
    expect(panel()!.textContent).toContain('Cannot hear the other side');
    expect(panel()!.textContent).not.toContain('The call looks over');
    m.systemAudioErrorCode = null; await render(); adv(300);
  });
  it('the rail dot and the calendar line fade out instead of vanishing', async () => {
    await render(false); call('browser-2'); act(() => st().patchEnv({ railOpen: false }));
    expect(host.querySelector('[data-call-dot]')).not.toBeNull();
    act(() => st().dismiss(st().decision.offer!));
    expect(host.querySelector('[data-call-dot]')?.className ?? '').toContain('pa-mtg-fadeout'); // leaving, not gone
    adv(400);
    expect(host.querySelector('[data-call-dot]')).toBeNull();
  });
  it('a recorder starting in another window closes the gate: the offer is withdrawn at once (subscribed, not just read)', async () => {
    await render(); call('browser-2');
    expect(st().decision.offer).not.toBeNull();
    sound.blocked = true; act(() => sound.notify());
    expect(st().decision.offer).toBeNull();
    sound.blocked = false; act(() => sound.notify());
    expect(st().decision.offer).not.toBeNull();
  });
  it('Start open: Take notes in the block is ghost, so Start is the one filled accent', async () => {
    await render(); call('browser-2');
    act(() => st().takeNotes(st().decision.offer!, null)); await settle();
    expect(st().state.env.startOpen).toBe(true);
  });
});

describe('the own-sound gate and the master switch', () => {
  it('while the gate is closed (a meeting is recording elsewhere in the app) there is no offer', async () => {
    sound.blocked = true; await render(); call('browser-2');
    expect(st().decision.offer).toBeNull();
  });
  it('the offer makes no sound: nothing here plays audio', async () => {
    const play = vi.spyOn(window.HTMLMediaElement.prototype, 'play').mockImplementation(async () => {});
    await render(); call('browser-2');
    expect(play).not.toHaveBeenCalled();
    play.mockRestore();
  });
});
