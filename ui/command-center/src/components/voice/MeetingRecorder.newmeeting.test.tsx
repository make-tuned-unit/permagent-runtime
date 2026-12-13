/**
 * @vitest-environment jsdom
 *
 * Merged tree: the library's New meeting button and the recorder together. The
 * button is there because a recorder is listening, and clicking it opens Start
 * under the button (the U3 merge note). The hook is mocked.
 */
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
vi.mock('../../lib/api', () => ({ api: { listMeetings: async () => ({ meetings: [] }) }, apiFetch: async () => [], getApiBaseUrl: () => 'http://localhost:1234' }));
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
import { MeetingsLibrary } from '../meetings/MeetingsLibrary';
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

it('the library New meeting button opens the recorder Start under the button', async () => {
  mockDictation.state = 'idle';
  const host = document.createElement('div'); document.body.append(host);
  const root = createRoot(host);
  await act(async () => root.render(<><MeetingsLibrary onOpen={() => {}} /><MeetingRecorder open /></>));
  await act(async () => { await new Promise(r => setTimeout(r, 20)); });
  const nb = Array.from(document.querySelectorAll('button')).find(b => b.textContent?.trim() === 'New meeting') as HTMLButtonElement;
  expect(nb).toBeTruthy();
  nb.getBoundingClientRect = () => ({ top: 20, bottom: 52, left: 700, right: 800, width: 100, height: 32, x: 700, y: 20, toJSON() {} }) as DOMRect;
  await act(async () => { nb.click(); });
  await act(async () => { await new Promise(r => setTimeout(r, 20)); await new Promise(r => requestAnimationFrame(() => r(null))); });
  const dlg = document.querySelector<HTMLElement>('[role="dialog"][aria-label="New meeting"]');
  expect(dlg).not.toBeNull();
  expect(dlg!.style.getPropertyValue('--pa-pop-origin')).toBe('top right');
  expect(parseFloat(dlg!.style.top)).toBeGreaterThanOrEqual(52);
  act(() => root.unmount());
  host.remove();
});
