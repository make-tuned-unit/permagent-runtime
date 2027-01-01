/**
 * @vitest-environment jsdom
 *
 * NotesPanel dictation: a failed transcription offers the recording again or
 * lets it go. The hook is the real one; microphone and upload are fakes.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';

const { listProjectNotes, transcribeAudio } = vi.hoisted(() => ({
  listProjectNotes: vi.fn(),
  transcribeAudio: vi.fn(),
}));

vi.mock('../../lib/api', () => ({
  api: { listProjectNotes, transcribeAudio },
  apiFetch: vi.fn(),
  getApiBaseUrl: vi.fn(() => 'http://localhost:1234'),
}));
vi.mock('../../lib/emitActivity', () => ({ emitActivity: vi.fn() }));

import { NotesPanel } from './NotesPanel';
import { useCommandCenter } from '../../lib/store';
import type { Project } from './types';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const project = { id: 'p1', name: 'Proj' } as Project;

type FakeProcessor = { onaudioprocess: ((e: unknown) => void) | null; connect: () => void; disconnect: () => void };
let proc: FakeProcessor | null = null;

class FakeAudioContext {
  sampleRate = 16000;
  state = 'running';
  destination = {};
  createMediaStreamSource() { return { connect: () => {} }; }
  createScriptProcessor() {
    proc = { onaudioprocess: null, connect: () => {}, disconnect: () => {} };
    return proc;
  }
  close() { this.state = 'closed'; return Promise.resolve(); }
}

let container: HTMLDivElement;
let root: Root;

async function settle(action: () => unknown) {
  await act(async () => {
    action();
    for (let turn = 0; turn < 5; turn += 1) await new Promise(r => setTimeout(r, 0));
  });
}

beforeEach(async () => {
  listProjectNotes.mockReset().mockResolvedValue([]);
  transcribeAudio.mockReset().mockRejectedValueOnce(new Error('Load failed')).mockResolvedValue({ text: 'spoken words' });
  Object.defineProperty(navigator, 'mediaDevices', {
    value: { getUserMedia: async () => ({ getTracks: () => [{ stop: () => {} }] }) },
    configurable: true,
  });
  vi.stubGlobal('AudioContext', FakeAudioContext);
  useCommandCenter.setState({ projectsRev: 0 });
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  await settle(() => root.render(<NotesPanel project={project} />));
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

const mic = () => container.querySelector<HTMLButtonElement>('button[aria-label="Dictate a note"]')!;
const noteBody = () => container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Note content"]')!.value;
const button = (label: string) => Array.from(container.querySelectorAll('button')).find(b => b.textContent?.trim() === label);

async function dictateAndFail() {
  await settle(() => mic().click());
  act(() => proc!.onaudioprocess!({ inputBuffer: { getChannelData: () => new Float32Array(100) } }));
  await settle(() => mic().click());
}

describe('NotesPanel after a failed dictation', () => {
  it('shows the error, where the recording is, and both ways on', async () => {
    expect(button('Try again')).toBeUndefined();
    await dictateAndFail();
    expect(container.textContent).toContain('Load failed');
    expect(container.textContent).toContain('Your recording is kept while Notes stays open.');
    expect(button('Try again')).toBeTruthy();
    expect(button('Discard')).toBeTruthy();
    expect(mic().disabled).toBe(true);
  });

  it('Try again puts the words in the note', async () => {
    await dictateAndFail();
    await settle(() => button('Try again')!.click());
    expect(noteBody()).toBe('spoken words');
    expect(button('Try again')).toBeUndefined();
    expect(container.textContent).not.toContain('Load failed');
    expect(mic().disabled).toBe(false);
  });

  it('Discard clears the recording and frees the microphone button', async () => {
    await dictateAndFail();
    await settle(() => button('Discard')!.click());
    expect(button('Discard')).toBeUndefined();
    expect(transcribeAudio).toHaveBeenCalledTimes(1);
    expect(noteBody()).toBe('');
    expect(mic().disabled).toBe(false);
  });
});
