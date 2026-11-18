/**
 * @vitest-environment jsdom
 *
 * "Who is in this meeting?" — directory search, manual add, chips, dedupe, and
 * the rule that a failed or slow directory never blocks anything.
 */
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { act, useState } from 'react';
import { createRoot, type Root } from 'react-dom/client';

const { apiFetch } = vi.hoisted(() => ({ apiFetch: vi.fn() }));
vi.mock('../../lib/api', () => ({ api: {}, apiFetch }));
vi.mock('../../lib/systemAudio', async orig => ({ ...(await orig<typeof import('../../lib/systemAudio')>()) }));

import { MeetingAttendeesField, PEOPLE_SEARCH_DEBOUNCE_MS } from './MeetingAttendeesField';
import { addAttendeeTo, attendeeKey, type MeetingAttendeeInput } from '../../hooks/useMeetingDictation';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const ADA = { entity_uuid: 'ent-ada', canonical_id: 'c', display_name: 'Ada Lovelace', role: 'Engineer', company: 'Analytical Co', email: 'ada@example.com' };
const BOB = { entity_uuid: 'ent-bob', canonical_id: 'c2', display_name: 'Bob Stone', role: null, company: null, email: null };

let root: Root; let host: HTMLDivElement;
let latest: MeetingAttendeeInput[] = [];

function Harness({ initial = [] as MeetingAttendeeInput[] }) {
  const [list, setList] = useState(initial);
  latest = list;
  return (
    <MeetingAttendeesField
      attendees={list}
      onAdd={a => { const r = addAttendeeTo(list, a); if (r.added) setList(r.list); return r.added; }}
      onRemove={k => setList(l => l.filter(x => attendeeKey(x) !== k))}
      helper="helper line"
    />
  );
}

beforeEach(() => {
  apiFetch.mockReset();
  latest = [];
  host = document.createElement('div'); document.body.append(host);
});
afterEach(() => { act(() => root?.unmount()); host.remove(); });

const render = (initial: MeetingAttendeeInput[] = []) => { act(() => { root = createRoot(host); root.render(<Harness initial={initial} />); }); };
const byLabel = (l: string) => host.querySelector<HTMLInputElement>(`input[aria-label="${l}"]`)!;
const button = (text: string) => Array.from(host.querySelectorAll('button')).find(b => b.textContent?.includes(text) || b.getAttribute('aria-label')?.includes(text))!;
function type(el: HTMLInputElement, value: string) {
  const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
  act(() => { set.call(el, value); el.dispatchEvent(new Event('input', { bubbles: true })); });
}
const wait = (ms: number) => act(async () => { await new Promise(r => setTimeout(r, ms)); });

describe('MeetingAttendeesField', () => {
  it('debounces the directory search, shows name, role/company and email, and picking carries the entityUuid', async () => {
    apiFetch.mockResolvedValue([ADA, BOB]);
    render();
    const search = byLabel('Search people to add to this meeting');
    type(search, 'a'); type(search, 'ad'); type(search, 'ada');
    expect(apiFetch).not.toHaveBeenCalled();
    await wait(PEOPLE_SEARCH_DEBOUNCE_MS + 40);
    expect(apiFetch).toHaveBeenCalledTimes(1);
    expect(apiFetch).toHaveBeenCalledWith('/api/people?q=ada');
    const found = host.querySelector('ul[aria-label="People found"]')!;
    expect(found.textContent).toContain('Ada Lovelace');
    expect(found.textContent).toContain('Engineer · Analytical Co · ada@example.com');
    act(() => button('Ada Lovelace').click());
    expect(latest).toEqual([{ entityUuid: 'ent-ada', displayName: 'Ada Lovelace', email: 'ada@example.com', source: 'manual' }]);
    // Already-listed people are not offered again.
    type(byLabel('Search people to add to this meeting'), 'ada');
    await wait(PEOPLE_SEARCH_DEBOUNCE_MS + 40);
    expect(host.querySelector('ul[aria-label="People found"]')?.textContent ?? '').not.toContain('Ada Lovelace');
  });

  it('adds someone not in the list: name required, email optional, never an entityUuid', () => {
    render();
    act(() => button('Add someone not in the list').click());
    act(() => button('Add').click());
    expect(host.textContent).toContain('Enter a name.');
    expect(latest).toEqual([]);
    type(byLabel('Name'), 'Cy Young');
    act(() => button('Add').click());
    type(byLabel('Name'), 'Di Park');
    type(byLabel('Email'), 'di@example.com');
    act(() => button('Add').click());
    expect(latest).toEqual([
      { displayName: 'Cy Young', source: 'manual' },
      { displayName: 'Di Park', email: 'di@example.com', source: 'manual' },
    ]);
    expect(latest.every(a => !('entityUuid' in a))).toBe(true);
  });

  it('rejects a malformed email and a duplicate, and removes a chip', () => {
    render([{ displayName: 'Di Park', email: 'di@example.com', source: 'manual' }]);
    act(() => button('Add someone not in the list').click());
    type(byLabel('Name'), 'Eve');
    type(byLabel('Email'), 'not-an-email');
    act(() => button('Add').click());
    expect(host.querySelector('[role="alert"]')?.textContent).toMatch(/email does not look right/);
    type(byLabel('Email'), 'DI@example.com');
    act(() => button('Add').click());
    expect(host.querySelector('[role="alert"]')?.textContent).toMatch(/already listed/);
    expect(latest).toHaveLength(1);
    act(() => button('Remove Di Park').click());
    expect(latest).toEqual([]);
  });

  it('a failed directory search says so, and manual add still works', async () => {
    apiFetch.mockRejectedValue(new Error('daemon down'));
    render();
    type(byLabel('Search people to add to this meeting'), 'ada');
    await wait(PEOPLE_SEARCH_DEBOUNCE_MS + 40);
    expect(host.querySelector('[role="status"]')?.textContent).toMatch(/Couldn't search people/);
    act(() => button('Add someone not in the list').click());
    type(byLabel('Name'), 'Fay');
    act(() => button('Add').click());
    expect(latest.map(a => a.displayName)).toEqual(['Fay']);
  });

  it('shows the helper line', () => {
    render();
    expect(host.textContent).toContain('helper line');
  });
});
