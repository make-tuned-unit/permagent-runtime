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


const lib = () => host.querySelector<HTMLButtonElement>('[data-testid="meetings-library-rail"]');
const startLink = () => popover()?.querySelector<HTMLButtonElement>('[data-testid="meeting-open-library"]') ?? null;
const panelEl = () => document.querySelector<HTMLElement>('[role="group"][aria-label="Meeting in progress"]');
const moreBtn = () => panelEl()!.querySelector<HTMLButtonElement>('button[aria-label^="More"]')!;
const menuItem = (name: string) => Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).find(e => e.textContent?.trim() === name);
const STATES = ['idle', 'recording', 'paused', 'finishing'] as const;
const setLive = (state: string) => { m.state = state; m.elapsedSeconds = 724; };

describe('no chip; the collapsed rail is only the mic cell', () => {
  it('collapsed renders no library control and no hidden reveal', async () => {
    await render(false);
    expect(host.querySelector('[data-testid="meetings-library-rail"]')).toBeNull();
    expect(host.querySelectorAll('button')).toHaveLength(1);
    expect(host.querySelector('.pa-meetings-rail__list')).toBeNull();
    expect(host.querySelector('[data-testid="meetings-rail"]')!.hasAttribute('data-collapsed')).toBe(false);
  });
  it('expanded keeps the visible list button beside the row', async () => {
    await render(true);
    expect(host.querySelectorAll('button')).toHaveLength(2);
    expect(lib()!.getAttribute('aria-label')).toBe('All meetings');
  });
});

describe('the library is reachable by keyboard: 4 states x 2 rails', () => {
  for (const state of STATES) {
    it(`expanded rail, ${state}: the list button is a real, enabled, tabbable button that opens the list`, async () => {
      setLive(state); useCommandCenter.setState({ activePanel: 'chat' } as never);
      await render(true);
      expect(lib()!.tagName).toBe('BUTTON');
      expect(lib()!.disabled).toBe(false);
      expect(lib()!.tabIndex).not.toBe(-1);
      act(() => lib()!.click());
      expect(useCommandCenter.getState().activePanel).toBe('meetings');
    });
    it(`collapsed rail, ${state}: ${state === 'idle' ? 'Start has an All meetings link' : state === 'finishing' ? 'right-click opens the list (saving lasts seconds)' : 'the panel menu has All meetings'}`, async () => {
      setLive(state); useCommandCenter.setState({ activePanel: 'chat' } as never);
      await render(false);
      expect(record().disabled).toBe(false);
      expect(record().tabIndex).not.toBe(-1);
      if (state === 'idle') {
        act(() => record().click()); await settle();
        expect(startLink()!.textContent).toBe('All meetings');
        expect(startLink()!.tabIndex).not.toBe(-1);
        act(() => startLink()!.click());
        expect(useCommandCenter.getState().activePanel).toBe('meetings');
      } else if (state === 'finishing') {
        act(() => { record().dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true })); });
        expect(useCommandCenter.getState().activePanel).toBe('meetings');
      } else {
        await settle();
        act(() => moreBtn().click()); await settle();
        const item = menuItem('All meetings');
        expect(item).toBeTruthy();
        act(() => item!.click());
        expect(useCommandCenter.getState().activePanel).toBe('meetings');
      }
    });
  }
  it('right-click on the mic cell stays a shortcut in both rails', async () => {
    for (const open of [true, false]) {
      useCommandCenter.setState({ activePanel: 'chat' } as never);
      await render(open);
      act(() => { record().dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true })); });
      expect(useCommandCenter.getState().activePanel).toBe('meetings');
    }
  });
});

describe('Start from each rail', () => {
  it('expanded rail: Start rests at exactly three controls and has no library link', async () => {
    await render(true);
    act(() => record().click()); await settle();
    expect(popover()!.querySelectorAll('button, input, select, textarea')).toHaveLength(3);
    expect(startLink()).toBeNull();
  });
  it('collapsed rail: four controls, the fourth a quiet text link on the title row', async () => {
    await render(false);
    act(() => record().click()); await settle();
    expect(popover()!.querySelectorAll('button, input, select, textarea')).toHaveLength(4);
    expect(startLink()).not.toBeNull();
  });
  it('Start opened from elsewhere (the library\'s New meeting) has no link', async () => {
    await render(false);
    const anchor = document.createElement('button'); document.body.append(anchor);
    const { requestNewMeeting } = await import('../meetings/newMeeting');
    act(() => requestNewMeeting(anchor)); await settle();
    expect(popover()).not.toBeNull();
    expect(startLink()).toBeNull();
    anchor.remove();
  });
});

describe('All meetings never leaves Meetings', () => {
  it('from the library or a meeting page it stays on the list, never chat', async () => {
    const closeMeeting = vi.fn();
    useCommandCenter.setState({ activePanel: 'meetings', closeMeeting } as never);
    await render(true);
    act(() => lib()!.click());
    expect(useCommandCenter.getState().activePanel).toBe('meetings');
    expect(closeMeeting).toHaveBeenCalled();
    act(() => { record().dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true })); });
    expect(useCommandCenter.getState().activePanel).toBe('meetings');
  });
});

describe('accessible names', () => {
  it('idle: says what pressing does; expanded it leads with the visible word', async () => {
    useCommandCenter.setState({ activePanel: 'chat' } as never);
    await render(false);
    expect(record().getAttribute('aria-label')).toBe('Start a meeting');
    await render(true);
    expect(record().getAttribute('aria-label')).toBe('Meetings. Start a meeting');
  });
  it('live: includes the visible state text and the action', async () => {
    setLive('recording');
    await render(true);
    expect(record().textContent).toContain('Recording 12:04');
    expect(record().getAttribute('aria-label')).toBe('Recording 12:04. Show the meeting');
  });
  it('paused: exact', async () => {
    m.state = 'paused'; m.elapsedSeconds = 65;
    await render(true);
    expect(record().getAttribute('aria-label')).toBe('Paused 1:05. Show the meeting');
  });
  it('saving: names the state', async () => {
    m.state = 'finishing';
    await render(true);
    expect(record().getAttribute('aria-label')).toMatch(/^Saving…/);
  });
});

describe('the selected fill', () => {
  it('expanded, library open: only the list control is current and the mic row is not filled', async () => {
    setLive('recording');
    useCommandCenter.setState({ activePanel: 'meetings' } as never);
    await render(true);
    expect(lib()!.getAttribute('aria-current')).toBe('page');
    expect(record().getAttribute('aria-current')).toBeNull();
    expect(host.querySelectorAll('[aria-current="page"]')).toHaveLength(1);
    expect(record().style.getPropertyValue('--pa-btn-bg')).toBe('transparent');
  });
  it('collapsed, library open: the mic cell wears the selected fill', async () => {
    useCommandCenter.setState({ activePanel: 'meetings' } as never);
    await render(false);
    expect(record().style.getPropertyValue('--pa-btn-bg')).not.toBe('transparent');
    expect(record().getAttribute('aria-expanded')).toBe('false');
    expect(record().getAttribute('aria-current')).toBe('page');
    expect(record().getAttribute('aria-label')).toBe('Meetings. Start a meeting');
    useCommandCenter.setState({ activePanel: 'chat' } as never);
    await render(false);
    expect(record().style.getPropertyValue('--pa-btn-bg')).toBe('transparent');
  });
  it('collapsed: the All meetings link closes Start and opens the library', async () => {
    useCommandCenter.setState({ activePanel: 'chat' } as never);
    await render(false);
    act(() => record().click()); await settle();
    expect(record().getAttribute('aria-expanded')).toBe('true');
    expect(record().getAttribute('aria-current')).toBeNull();
    act(() => startLink()!.click()); await settle();
    adv(600); await settle();
    expect(popover()).toBeNull();
    expect(useCommandCenter.getState().activePanel).toBe('meetings');
    expect(record().getAttribute('aria-expanded')).toBe('false');
    expect(record().getAttribute('aria-current')).toBe('page');
    useCommandCenter.setState({ activePanel: 'chat' } as never);
  });
  it('Start open fills the mic row in both rails', async () => {
    for (const open of [true, false]) {
      useCommandCenter.setState({ activePanel: 'chat' } as never);
      await render(open);
      act(() => record().click()); await settle();
      expect(record().style.getPropertyValue('--pa-btn-bg')).not.toBe('transparent');
      expect(host.querySelectorAll('[aria-current="page"]')).toHaveLength(0);
      act(() => record().click()); await settle();
    }
  });
});
