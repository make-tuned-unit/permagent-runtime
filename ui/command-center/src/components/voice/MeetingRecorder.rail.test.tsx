/**
 * @vitest-environment jsdom
 *
 * The rail's one Meetings control (amendment 2026-11-23): the library is reachable by keyboard in every state of
 * both rails, the accessible name says what the mic row does and carries its visible text, only the library
 * control is the current page, and All meetings always opens the list.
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
import { resetCallOfferStore } from '../../lib/callOfferStore';
import { useCommandCenter } from '../../lib/store';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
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
const record = () => host.querySelector<HTMLButtonElement>('[data-testid="meetings-rail-button"]')!;


const lib = () => host.querySelector<HTMLButtonElement>('[data-testid="meetings-library-rail"]')!;
const STATES: Array<[string, boolean]> = [['idle', false], ['recording', true], ['paused', true], ['finishing', false]];

describe('the library from the rail control', () => {
  for (const open of [true, false]) {
    for (const [state] of STATES) {
      it(`${open ? 'expanded' : 'collapsed'} rail, ${state}: a real, focusable All meetings button that opens the list`, async () => {
        m.state = state; m.elapsedSeconds = 724;
        useCommandCenter.setState({ activePanel: 'chat' } as never);
        await render(open);
        expect(lib().tagName).toBe('BUTTON');
        expect(lib().disabled).toBe(false);
        expect(lib().tabIndex).not.toBe(-1);
        expect(lib().getAttribute('aria-label')).toBe('All meetings');
        act(() => lib().click());
        expect(useCommandCenter.getState().activePanel).toBe('meetings');
      });
    }
  }
  it('All meetings from the library or a meeting page stays on the list, never chat', async () => {
    const closeMeeting = vi.fn();
    useCommandCenter.setState({ activePanel: 'meetings', closeMeeting } as never);
    await render(true);
    act(() => lib().click());
    expect(useCommandCenter.getState().activePanel).toBe('meetings');
    expect(closeMeeting).toHaveBeenCalled();
    act(() => { record().dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true })); });
    expect(useCommandCenter.getState().activePanel).toBe('meetings');
  });
  it('the collapsed chip is marked for the stylesheet to fade in on hover and focus', async () => {
    await render(false);
    expect(host.querySelector('[data-testid="meetings-rail"]')!.getAttribute('data-collapsed')).toBe('true');
    expect(lib().className).toContain('pa-meetings-rail__list');
  });
});

describe('accessible names', () => {
  it('idle: says what pressing does; expanded it leads with the visible word', async () => {
    await render(false);
    expect(record().getAttribute('aria-label')).toBe('Start a meeting');
    await render(true);
    expect(record().getAttribute('aria-label')).toBe('Meetings. Start a meeting');
    expect(record().textContent).toContain('Meetings');
  });
  it('live: includes the visible state text (Recording 12:04) and the action', async () => {
    m.state = 'recording'; m.elapsedSeconds = 724;
    await render(true);
    expect(record().textContent).toContain('Recording 12:04');
    expect(record().getAttribute('aria-label')).toBe('Recording 12:04. Show the meeting');
  });
  it('paused: includes Paused and the time', async () => {
    m.state = 'paused'; m.elapsedSeconds = 65;
    await render(true);
    expect(record().getAttribute('aria-label')).toContain(record().textContent!.replace(/\s+/g, ' ').trim().split(' ').slice(0, 2).join(' '));
    expect(record().getAttribute('aria-label')).toMatch(/^Paused/);
  });
  it('saving: names the state', async () => {
    m.state = 'finishing';
    await render(true);
    expect(record().getAttribute('aria-label')).toMatch(/^Saving…/);
  });
});

describe('the current page and the fill', () => {
  it('library open: only the list control is aria-current, and the mic row is not filled', async () => {
    m.state = 'recording'; m.elapsedSeconds = 10;
    useCommandCenter.setState({ activePanel: 'meetings' } as never);
    await render(true);
    expect(lib().getAttribute('aria-current')).toBe('page');
    expect(record().getAttribute('aria-current')).toBeNull();
    expect(host.querySelectorAll('[aria-current="page"]')).toHaveLength(1);
    expect(record().style.getPropertyValue('--pa-btn-bg')).toBe('transparent');
  });
  it('Start open fills the mic row, and the library is not current', async () => {
    useCommandCenter.setState({ activePanel: 'chat' } as never);
    await render(true);
    act(() => record().click()); await settle();
    expect(record().style.getPropertyValue('--pa-btn-bg')).not.toBe('transparent');
    expect(host.querySelectorAll('[aria-current="page"]')).toHaveLength(0);
  });
  it('Start rests at three controls: the library is not repeated inside it', async () => {
    await render(true);
    act(() => record().click()); await settle();
    expect(popover()!.querySelectorAll('button, input, select, textarea')).toHaveLength(3);
  });
});
