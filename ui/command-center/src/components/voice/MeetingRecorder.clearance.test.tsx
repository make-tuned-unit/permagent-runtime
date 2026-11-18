/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
vi.mock('../../lib/api', () => ({ api: {}, apiFetch: async () => [] }));
const { mockDictation } = vi.hoisted(() => ({
  mockDictation: {
    state: 'recording' as string, error: null, elapsedSeconds: 12, failedChunks: 0,
    target: { projectId: 'fixture', projectName: 'Synthetic review' }, hasUnsavedTranscript: true, stopRequested: false,
    dictationReadiness: { status: 'ready' }, start: vi.fn(), pause: vi.fn(), resume: vi.fn(), stop: vi.fn(), retrySave: vi.fn(), discard: vi.fn(),
    systemAudio: false, systemAudioError: null as string | null, recordMic: true, systemAudioAvailable: async () => false,
    recoveredDrafts: [] as Array<{ projectId: string; projectName: string; startedAt: string; parts: string[]; farParts: string[]; captureInFlightSources?: { mic: boolean; system: boolean } }>,
    triage: null, userNotes: 'Synthetic notes', setUserNotes: vi.fn(),
    meetingTitle: '', setMeetingTitle: vi.fn(), attendees: [] as never[], addAttendee: vi.fn(), removeAttendee: vi.fn(), clearMeetingFields: vi.fn(),
    activeSources: { mic: true, system: false, app: null }, nearChunksHeard: 1, farChunksHeard: 0,
    liveTranscript: '', pendingTranscriptions: 0,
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
beforeEach(() => { mockDictation.state = 'recording'; mockDictation.stopRequested = false; mockDictation.systemAudioError = null; mockDictation.liveTranscript = ''; mockDictation.pendingTranscriptions = 0; mockDictation.recoveredDrafts = []; localStorage.clear(); localStorage.setItem('permagent-reduce-motion', 'true'); act(() => useCommandCenter.setState({ chatDockOpen: false })); host = document.createElement('div'); document.body.append(host); root = createRoot(host); });
afterEach(() => { act(() => root.unmount()); host.remove(); act(() => setTheme('dark')); });
for (const [width, height] of [[1280, 800], [1024, 640]]) for (const theme of ['dark', 'silver'] as const) for (const docked of [false, true]) {
  it(`DOM recorder ${width}x${height} ${theme} dock-${docked ? 'open' : 'closed'}`, async () => {
    Object.defineProperties(window, { innerWidth: { configurable: true, value: width }, innerHeight: { configurable: true, value: height } });
    host.style.width = `${width}px`; host.style.height = `${height}px`;
    act(() => { setTheme(theme); useCommandCenter.setState({ chatDockOpen: docked }); });
    await act(async () => root.render(<>{docked && <div id="meeting-dock-slot" />}<MeetingRecorder open /></>));
    const panel = document.querySelector('[aria-label="Meeting notepad"]')!.parentElement!;
    expect(panel.hasAttribute('data-pa-launcher-footer')).toBe(!docked);
    expect(panel).toMatchSnapshot();
  });
}

it('shows a paused transcript with honest channel labels and a processing status', async () => {
  mockDictation.state = 'paused';
  mockDictation.liveTranscript = '**Others (system audio):** We will send the agenda.\n\n**You (microphone):** I will share it.';
  mockDictation.pendingTranscriptions = 1;
  await act(async () => root.render(<MeetingRecorder open />));
  expect(document.body.textContent).toContain('Paused at 0:12');
  expect(document.body.textContent).toContain('Resume recording');
  expect(document.body.textContent).toContain('Stop & save');
  expect(document.body.textContent).toContain('Completed transcript chunks');
  expect(document.body.textContent).toContain('Others (system audio): We will send the agenda.');
  expect(document.body.textContent).toContain('You (microphone): I will share it.');
  expect(document.body.textContent).toContain('Transcribing captured audio locally…');
  expect(document.body.textContent).not.toContain('Speaker 1');
});

it.each([
  ['pausing', 'Pausing · finishing captured audio…'],
  ['paused', 'Paused at 0:12'],
  ['resuming', 'Resuming · 0:12'],
  ['stop-unconfirmed', 'Capture stop unconfirmed · 0:12'],
] as const)('renders the %s meeting lifecycle status honestly', async (state, status) => {
  mockDictation.state = state;
  await act(async () => root.render(<MeetingRecorder open />));
  expect(document.body.textContent).toContain(status);
});

it('does not claim capture stopped after a failed native shutdown', async () => {
  mockDictation.state = 'stop-unconfirmed';
  mockDictation.systemAudioError = 'System audio capture is still unconfirmed: shutdown failed';
  mockDictation.stopRequested = true;
  await act(async () => root.render(<MeetingRecorder open />));
  expect(document.body.textContent).toContain('Capture stop unconfirmed');
  expect(document.body.textContent).toContain('System audio may still be capturing.');
  expect(document.body.textContent).toContain('Retry stop & save');
  expect(document.body.textContent).not.toContain('Confirm shutdown & resume');
  expect(document.body.textContent).not.toContain('Paused at');
});

it('warns that recovered audio may be incomplete when capture was still active', async () => {
  mockDictation.state = 'idle';
  mockDictation.recoveredDrafts = [{
    projectId: 'fixture', projectName: 'Synthetic review', startedAt: '2026-11-15T03:00:00.000Z',
    parts: ['typed and transcribed content'], farParts: [], captureInFlightSources: { mic: true, system: false },
  }];
  await act(async () => root.render(<MeetingRecorder open />));
  expect(document.body.textContent).toContain('Capture was still active for microphone when the recording ended.');
  expect(document.body.textContent).toContain('Audio or transcript segments may be missing.');
  expect(document.body.textContent).toContain('Save recovered note');
});
