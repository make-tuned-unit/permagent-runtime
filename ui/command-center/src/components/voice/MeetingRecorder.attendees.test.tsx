/**
 * @vitest-environment jsdom
 *
 * Title and people live in the Start popover's Options. Neither blocks Start,
 * and a failing people search does not either. Rendered for real; only the
 * network is mocked.
 */
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';

const { apiFetch } = vi.hoisted(() => ({ apiFetch: vi.fn() }));
vi.mock('../../lib/api', () => ({ api: {}, apiFetch }));
const { readiness } = vi.hoisted(() => ({ readiness: { status: 'ready', message: 'ok', retry: vi.fn(async () => {}) } }));
vi.mock('../../lib/systemAudio', async orig => ({
  ...(await orig<typeof import('../../lib/systemAudio')>()),
  systemAudioAvailable: async () => false,
  listSystemAudioApps: async () => [],
}));
vi.mock('../../lib/dictationReadiness', () => ({ useDictationReadiness: () => readiness, getDictationReadiness: () => readiness }));

import { MeetingRecorder } from './MeetingRecorder';
import { PEOPLE_SEARCH_DEBOUNCE_MS } from './MeetingAttendeesField';
import { useCommandCenter } from '../../lib/store';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let root: Root; let host: HTMLDivElement;
beforeEach(() => {
  localStorage.clear();
  act(() => useCommandCenter.setState({ currentProjectId: 'p1' }));
  apiFetch.mockImplementation(async (url: string) => {
    if (url.startsWith('/api/people')) throw new Error('directory unavailable');
    return [{ id: 'p1', name: 'Synthetic One', status: 'active' }];
  });
  host = document.createElement('div'); document.body.append(host);
  act(() => { root = createRoot(host); root.render(<MeetingRecorder open />); });
});
afterEach(() => { act(() => root.unmount()); host.remove(); });

const popover = () => document.querySelector<HTMLElement>('[role="dialog"][aria-label="New meeting"]');
const flush = () => act(async () => { await new Promise(r => setTimeout(r, 0)); await new Promise(r => requestAnimationFrame(() => r(null))); });
async function openStart(options = true) {
  act(() => host.querySelector<HTMLButtonElement>('[data-testid="meetings-rail-button"]')!.click());
  await flush();
  if (options) { act(() => btn('Options').click()); await flush(); }
}
const btn = (text: string) => Array.from(popover()!.querySelectorAll('button')).find(b => b.textContent?.trim() === text)!;
const titleInput = () => popover()!.querySelector<HTMLInputElement>('input[placeholder^="Meeting, "]')!;
const searchInput = () => popover()!.querySelector<HTMLInputElement>('input[aria-label="Search people to add to this meeting"]')!;
const setValue = (el: HTMLInputElement, v: string) => {
  const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
  act(() => { set.call(el, v); el.dispatchEvent(new Event('input', { bubbles: true })); });
};
const wait = (ms: number) => act(async () => { await new Promise(r => setTimeout(r, ms)); });

describe('Start popover: title and people (in Options)', () => {
  it('offers an optional title (placeholder is the automatic one) and the people field, with no helper essay', async () => {
    await openStart();
    expect(titleInput()).not.toBeNull();
    expect(popover()!.textContent).toContain('Who is in it');
    expect(popover()!.textContent).not.toContain('Optional');
    expect(popover()!.textContent).not.toContain('Nothing is sent to anyone');
    expect(popover()!.textContent).not.toContain('Meeting dictation');
  });

  it('Start is enabled with no people and no title, even when the people search fails', async () => {
    await openStart();
    setValue(searchInput(), 'ada');
    await wait(PEOPLE_SEARCH_DEBOUNCE_MS + 60);
    expect(popover()!.textContent).toContain('Could not search your contacts. You can still add a name.');
    expect(popover()!.querySelector<HTMLButtonElement>('[data-testid="meeting-start"]')!.disabled).toBe(false);
  });
});

describe('an abandoned Start session does not carry into the next one (review B1)', () => {
  const chips = () => popover()!.querySelector('ul[aria-label="People listed"]');
  async function fill() {
    await openStart();
    setValue(titleInput(), 'Stale title');
    setValue(searchInput(), 'Alice');
    await wait(PEOPLE_SEARCH_DEBOUNCE_MS + 60);
    act(() => btn('Add “Alice” as a new name').click());
    expect(chips()?.textContent).toContain('Alice');
  }
  async function reopenAndExpectEmpty() {
    await wait(250);
    expect(popover()).toBeNull();
    await openStart();
    expect(chips()).toBeNull();
    expect(titleInput().value).toBe('');
  }

  it('Esc', async () => {
    await fill();
    act(() => { document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
    await reopenAndExpectEmpty();
  });

  it('a click outside the popover', async () => {
    await fill();
    act(() => { for (const type of ['pointerdown', 'mousedown', 'pointerup', 'mouseup', 'click']) document.body.dispatchEvent(new MouseEvent(type, { bubbles: true })); });
    await reopenAndExpectEmpty();
  });

  it('chips tell a typed-in name from a contact without reading a word of help', async () => {
    await fill();
    expect(popover()!.querySelector('[aria-label="Alice, typed in, not in your contacts"]')).not.toBeNull();
  });
});

describe('recovery card names who the meeting was with (review)', () => {
  it('lists the people and the day before saving, and says the end may be missing', async () => {
    act(() => root.unmount());
    localStorage.setItem('permagent-meeting-draft:2026-11-17T10:00:00.000Z', JSON.stringify({
      projectId: 'p1', projectName: 'Synthetic One', startedAt: '2026-11-17T10:00:00.000Z',
      parts: ['we talked'], farParts: [], userNotes: '', recordingId: 'rec-x',
      attendees: [{ entityUuid: 'ent-ada', displayName: 'Ada Lovelace', source: 'manual' }, { displayName: 'Cy', source: 'manual' }],
    }));
    act(() => { root = createRoot(host); root.render(<MeetingRecorder open />); });
    await act(async () => { await new Promise(r => setTimeout(r, 0)); });
    const text = document.body.textContent!;
    expect(text).toContain('This meeting ended before it was saved.');
    expect(text).toContain('with Ada Lovelace, Cy');
    expect(text).toContain('Some of the end may be missing.');
    expect(text).toContain('Save it');
  });
});
