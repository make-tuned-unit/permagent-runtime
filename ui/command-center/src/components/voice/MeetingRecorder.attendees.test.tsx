/**
 * @vitest-environment jsdom
 *
 * The picker carries an optional title and attendee list. Neither blocks Start,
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

import { ATTENDEES_HELPER, MeetingRecorder } from './MeetingRecorder';
import { PEOPLE_SEARCH_DEBOUNCE_MS } from './MeetingAttendeesField';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let root: Root; let host: HTMLDivElement;
beforeEach(() => {
  localStorage.clear();
  apiFetch.mockImplementation(async (url: string) => {
    if (url.startsWith('/api/people')) throw new Error('directory unavailable');
    return [{ id: 'p1', name: 'Synthetic One', status: 'active' }];
  });
  host = document.createElement('div'); document.body.append(host);
  act(() => { root = createRoot(host); root.render(<MeetingRecorder open />); });
});
afterEach(() => { act(() => root.unmount()); host.remove(); });

const dialog = () => document.querySelector<HTMLElement>('[role="dialog"]')!;
async function openPicker() {
  act(() => host.querySelector<HTMLButtonElement>('button[aria-label="Record meeting"]')!.click());
  await act(async () => { await new Promise(r => setTimeout(r, 0)); await new Promise(r => requestAnimationFrame(() => r(null))); });
}

describe('Record picker: title and attendees', () => {
  it('offers an optional title (placeholder is the automatic one), the people field and the helper line', async () => {
    await openPicker();
    const title = dialog().querySelector<HTMLInputElement>('input[placeholder^="Meeting dictation"]');
    expect(title).not.toBeNull();
    expect(dialog().textContent).toContain('Meeting title (optional)');
    expect(dialog().textContent).toContain('Who is in this meeting?');
    expect(dialog().textContent).toContain(ATTENDEES_HELPER);
    expect(ATTENDEES_HELPER).toMatch(/Nothing is sent to anyone/);
    expect(ATTENDEES_HELPER).toMatch(/typed-in name is linked only if their email matches exactly one contact/);
  });

  it('Start is enabled with no attendees and no title, even when the people search fails', async () => {
    await openPicker();
    const search = dialog().querySelector<HTMLInputElement>('input[aria-label="Search people to add to this meeting"]')!;
    const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
    act(() => { set.call(search, 'ada'); search.dispatchEvent(new Event('input', { bubbles: true })); });
    await act(async () => { await new Promise(r => setTimeout(r, PEOPLE_SEARCH_DEBOUNCE_MS + 60)); });
    expect(dialog().textContent).toContain("Couldn't search people");
    act(() => Array.from(dialog().querySelectorAll('button')).find(b => b.textContent === 'Synthetic One')!.click());
    const start = Array.from(dialog().querySelectorAll('button')).find(b => b.textContent?.includes('Start recording'))!;
    expect(start.hasAttribute('disabled')).toBe(false);
  });
});

describe('an abandoned picker session does not carry into the next one (review B1)', () => {
  const chips = () => dialog().querySelector('ul[aria-label="People in this meeting"]');
  const titleInput = () => dialog().querySelector<HTMLInputElement>('input[placeholder^="Meeting dictation"]')!;
  const setValue = (el: HTMLInputElement, v: string) => {
    const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
    act(() => { set.call(el, v); el.dispatchEvent(new Event('input', { bubbles: true })); });
  };
  const btn = (text: string) => Array.from(dialog().querySelectorAll('button')).find(b => b.textContent?.trim() === text)!;
  async function fill() {
    await openPicker();
    setValue(titleInput(), 'Stale title');
    act(() => btn('Add someone not in the list').click());
    setValue(dialog().querySelector<HTMLInputElement>('input[aria-label="Name"]')!, 'Alice');
    act(() => btn('Add').click());
    expect(chips()?.textContent).toContain('Alice');
  }
  async function reopenAndExpectEmpty() {
    expect(document.querySelector('[role="dialog"]')).toBeNull();
    await openPicker();
    expect(chips()).toBeNull();
    expect(titleInput().value).toBe('');
  }

  it('Cancel', async () => {
    await fill();
    act(() => btn('Cancel').click());
    await reopenAndExpectEmpty();
  });

  it('Esc', async () => {
    await fill();
    act(() => { window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
    await reopenAndExpectEmpty();
  });

  it('a click outside the dialog', async () => {
    await fill();
    act(() => {
      for (const type of ['mousedown', 'mouseup', 'click']) document.body.dispatchEvent(new MouseEvent(type, { bubbles: true }));
    });
    await reopenAndExpectEmpty();
  });

  it('chips show the email and whether the person is linked or typed in', async () => {
    await openPicker();
    act(() => btn('Add someone not in the list').click());
    setValue(dialog().querySelector<HTMLInputElement>('input[aria-label="Name"]')!, 'Alice');
    setValue(dialog().querySelector<HTMLInputElement>('input[aria-label="Email"]')!, 'alice@acme.com');
    act(() => btn('Add').click());
    expect(chips()?.textContent).toContain('alice@acme.com');
    expect(chips()?.textContent).toContain('Typed in');
  });
});

describe('recovery card names who the draft will be filed under (review)', () => {
  it('lists the attendees before saving', async () => {
    act(() => root.unmount());
    localStorage.setItem('permagent-meeting-draft:2026-11-17T10:00:00.000Z', JSON.stringify({
      projectId: 'p1', projectName: 'Synthetic One', startedAt: '2026-11-17T10:00:00.000Z',
      parts: ['we talked'], farParts: [], userNotes: '', recordingId: 'rec-x',
      attendees: [{ entityUuid: 'ent-ada', displayName: 'Ada Lovelace', source: 'manual' }, { displayName: 'Cy', source: 'manual' }],
    }));
    act(() => { root = createRoot(host); root.render(<MeetingRecorder open />); });
    await act(async () => { await new Promise(r => setTimeout(r, 0)); });
    expect(document.body.textContent).toContain('Filed with: Ada Lovelace, Cy.');
  });
});
