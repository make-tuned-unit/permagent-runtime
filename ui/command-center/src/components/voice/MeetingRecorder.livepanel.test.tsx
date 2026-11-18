/**
 * @vitest-environment jsdom
 *
 * While recording, the title and attendee list stay editable (people join
 * late). The hook is mocked; this proves the panel wires the controls to it.
 */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
vi.mock('../../lib/api', () => ({ api: {}, apiFetch: async () => [] }));
const { mockDictation } = vi.hoisted(() => ({
  mockDictation: {
    state: 'recording' as string, error: null, elapsedSeconds: 12, failedChunks: 0,
    target: { projectId: 'fixture', projectName: 'Synthetic review' }, hasUnsavedTranscript: false, stopRequested: false,
    dictationReadiness: { status: 'ready' }, start: vi.fn(), pause: vi.fn(), resume: vi.fn(), stop: vi.fn(), retrySave: vi.fn(), discard: vi.fn(),
    systemAudio: false, systemAudioError: null, recordMic: true, systemAudioAvailable: async () => false,
    recoveredDrafts: [], triage: null, userNotes: '', setUserNotes: vi.fn(),
    meetingTitle: 'Planning', setMeetingTitle: vi.fn(),
    attendees: [{ entityUuid: 'ent-ada', displayName: 'Ada Lovelace', source: 'manual' as const }],
    addAttendee: vi.fn(() => true), removeAttendee: vi.fn(), clearMeetingFields: vi.fn(),
    activeSources: { mic: true, system: false, app: null }, nearChunksHeard: 1, farChunksHeard: 0,
    liveTranscript: '', pendingTranscriptions: 0,
  },
}));
vi.mock('../../hooks/useMeetingDictation', async original => ({
  ...await original<typeof import('../../hooks/useMeetingDictation')>(),
  useMeetingDictation: () => mockDictation,
}));
import { MeetingRecorder } from './MeetingRecorder';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let root: Root; let host: HTMLDivElement;
beforeEach(() => { vi.clearAllMocks(); host = document.createElement('div'); document.body.append(host); root = createRoot(host); });
afterEach(() => { act(() => root.unmount()); host.remove(); });

it('edits the title and the attendees from the live panel', async () => {
  await act(async () => root.render(<MeetingRecorder open />));
  const title = document.querySelector<HTMLInputElement>('input[aria-label="Meeting title"]')!;
  expect(title.value).toBe('Planning');
  const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
  act(() => { set.call(title, 'Planning v2'); title.dispatchEvent(new Event('input', { bubbles: true })); });
  expect(mockDictation.setMeetingTitle).toHaveBeenCalledWith('Planning v2');
  expect(document.body.textContent).toContain('Ada Lovelace');
  act(() => document.querySelector<HTMLButtonElement>('button[aria-label="Remove Ada Lovelace"]')!.click());
  expect(mockDictation.removeAttendee).toHaveBeenCalledWith('id:ent-ada');
  act(() => Array.from(document.querySelectorAll('button')).find(b => b.textContent === 'Add someone not in the list')!.click());
  const name = document.querySelector<HTMLInputElement>('input[aria-label="Name"]')!;
  act(() => { set.call(name, 'Late Joiner'); name.dispatchEvent(new Event('input', { bubbles: true })); });
  act(() => Array.from(document.querySelectorAll('button')).find(b => b.textContent === 'Add')!.click());
  expect(mockDictation.addAttendee).toHaveBeenCalledWith({ displayName: 'Late Joiner', email: null });
});

it.each(['paused', 'pausing', 'resuming', 'stop-unconfirmed'])(
  'the rail Record button in "%s" shows the meeting panel, never the picker, and leaves the meeting\'s fields alone',
  async state => {
    mockDictation.state = state;
    try {
      await act(async () => root.render(<MeetingRecorder open />));
      act(() => document.querySelector<HTMLButtonElement>('button[aria-label="Record meeting"]')!.click());
      expect(document.querySelector('[role="dialog"]')).toBeNull();
      act(() => { window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
      expect(mockDictation.clearMeetingFields).not.toHaveBeenCalled();
    } finally { mockDictation.state = 'recording'; }
  },
);

it('closing the picker while idle clears what was chosen in it', async () => {
  mockDictation.state = 'idle';
  try {
    await act(async () => root.render(<MeetingRecorder open />));
    act(() => document.querySelector<HTMLButtonElement>('button[aria-label="Record meeting"]')!.click());
    await act(async () => { await new Promise(r => setTimeout(r, 0)); });
    expect(document.querySelector('[role="dialog"]')).not.toBeNull();
    act(() => { window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
    expect(mockDictation.clearMeetingFields).toHaveBeenCalledTimes(1);
  } finally { mockDictation.state = 'recording'; }
});

it('closing the picker after a failed Start (state "error") also clears what was chosen in it', async () => {
  mockDictation.state = 'error';
  try {
    await act(async () => root.render(<MeetingRecorder open />));
    act(() => document.querySelector<HTMLButtonElement>('button[aria-label="Record meeting"]')!.click());
    await act(async () => { await new Promise(r => setTimeout(r, 0)); });
    expect(document.querySelector('[role="dialog"]')).not.toBeNull();
    act(() => { window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
    expect(mockDictation.clearMeetingFields).toHaveBeenCalledTimes(1);
  } finally { mockDictation.state = 'recording'; }
});
