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
const button = (text: string) => {
  const all = Array.from(host.querySelectorAll('button'));
  // An exact label wins ("Add" is also the start of "Add someone not in the list").
  return all.find(b => b.textContent?.trim() === text || b.getAttribute('aria-label') === text)
    ?? all.find(b => b.textContent?.includes(text) || b.getAttribute('aria-label')?.includes(text))!;
};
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
    expect(apiFetch).toHaveBeenCalledWith('/api/people?q=ada&limit=12', { signal: expect.any(AbortSignal) });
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

describe('MeetingAttendeesField (review fixes)', () => {
  const person = (n: number, over: Record<string, unknown> = {}) => ({
    entity_uuid: `ent-${n}`, canonical_id: `c${n}`, display_name: `Person ${n}`, role: null, company: null, email: `p${n}@x.com`, ...over,
  });
  const search = async (q: string) => {
    type(byLabel('Search people to add to this meeting'), q);
    await wait(PEOPLE_SEARCH_DEBOUNCE_MS + 40);
  };

  it('never offers the owner\'s own record, and caps what it shows', async () => {
    apiFetch.mockResolvedValue([
      person(0, { is_self: true }), person(1, { kind: 'self' }),
      ...Array.from({ length: 10 }, (_, i) => person(i + 2)),
    ]);
    render();
    await search('p');
    const names = Array.from(host.querySelectorAll('ul[aria-label="People found"] li')).map(li => li.textContent);
    expect(names.some(t => t?.includes('Person 0') || t?.includes('Person 1'))).toBe(false);
    expect(names.length).toBe(6);
  });

  it('announces the result count in the polite live region', async () => {
    apiFetch.mockResolvedValue([person(2), person(3)]);
    render();
    await search('p');
    const live = host.querySelector('[role="status"]')!;
    expect(live.getAttribute('aria-live')).toBe('polite');
    expect(live.textContent).toContain('2 people found');
  });

  it('ignores and aborts a superseded search', async () => {
    const signals: AbortSignal[] = [];
    let resolveFirst!: (v: unknown) => void;
    apiFetch.mockImplementationOnce((_u: string, init: { signal: AbortSignal }) => { signals.push(init.signal); return new Promise(r => { resolveFirst = r; }); });
    apiFetch.mockImplementationOnce(async (_u: string, init: { signal: AbortSignal }) => { signals.push(init.signal); return [person(9)]; });
    render();
    await search('a');
    await search('ab');
    expect(signals[0].aborted).toBe(true);
    await act(async () => { resolveFirst([person(1)]); });
    const list = host.querySelector('ul[aria-label="People found"]')!.textContent;
    expect(list).toContain('Person 9');
    expect(list).not.toContain('Person 1');
  });

  it('shows two people with the same email as separate offers (ids decide)', async () => {
    apiFetch.mockResolvedValue([person(1, { email: 'team@x.com' }), person(2, { email: 'team@x.com' })]);
    render();
    await search('team');
    act(() => button('Person 1').click());
    await search('team');
    expect(host.querySelector('ul[aria-label="People found"]')?.textContent).toContain('Person 2');
    expect(host.querySelector('ul[aria-label="People found"]')?.textContent).not.toContain('Person 1');
  });

  it('offers a directory person whose email matches a typed-in entry, and picking links it', async () => {
    apiFetch.mockResolvedValue([person(1, { display_name: 'Ada Lovelace', email: 'ada@x.com' })]);
    render([{ displayName: 'ada lovelace', email: 'ada@x.com', source: 'manual' }]);
    await search('ada');
    act(() => button('Ada Lovelace').click());
    expect(latest).toEqual([{ entityUuid: 'ent-1', displayName: 'Ada Lovelace', email: 'ada@x.com', source: 'manual' }]);
  });

  it('same email but a different name keeps the typed-in person and says so', async () => {
    apiFetch.mockResolvedValue([person(1, { display_name: 'Alice', email: 'team@x.com' })]);
    render([{ displayName: 'Bob', email: 'team@x.com', source: 'manual' }]);
    await search('alice');
    act(() => button('Alice').click());
    expect(latest.map(a => a.displayName)).toEqual(['Bob', 'Alice']);
    expect(host.querySelector('[role="status"]')?.textContent).toContain('Kept the typed-in Bob as well');
  });

  it('aria-controls is set only while the form is open', () => {
    render();
    const toggle = () => button('Add someone not in the list');
    expect(toggle().hasAttribute('aria-controls')).toBe(false);
    act(() => toggle().click());
    expect(toggle().getAttribute('aria-controls')).toBe(host.querySelector('[role="group"][aria-label="Add someone not in the list"]')!.id);
  });

  it('chips show the email and linked versus typed-in as visible text', () => {
    render([
      { entityUuid: 'ent-1', displayName: 'Sam A', email: 'sam.a@x.com', source: 'manual' },
      { displayName: 'Sam B', email: 'sam.b@x.com', source: 'manual' },
    ]);
    const items = Array.from(host.querySelectorAll('ul[aria-label="People in this meeting"] li')).map(li => li.textContent);
    expect(items[0]).toContain('sam.a@x.com');
    expect(items[0]).toContain('In your contacts');
    expect(items[1]).toContain('sam.b@x.com');
    expect(items[1]).toContain('Typed in');
    expect(host.querySelector('button[aria-label="Remove Sam A (sam.a@x.com)"]')).not.toBeNull();
  });

  it('aria-expanded follows the manual form, and focus returns to the search field after pick, remove and Done', async () => {
    apiFetch.mockResolvedValue([person(1)]);
    render([{ displayName: 'Zed', source: 'manual' }]);
    const toggle = button('Add someone not in the list');
    expect(toggle.getAttribute('aria-expanded')).toBe('false');
    act(() => toggle.click());
    expect(button('Add someone not in the list').getAttribute('aria-expanded')).toBe('true');
    const searchEl = byLabel('Search people to add to this meeting');
    act(() => button('Done').click());
    await act(async () => { await new Promise(r => requestAnimationFrame(() => r(null))); });
    expect(document.activeElement).toBe(searchEl);
    expect(button('Add someone not in the list').getAttribute('aria-expanded')).toBe('false');
    await search('p');
    (document.activeElement as HTMLElement | null)?.blur();
    act(() => button('Person 1').click());
    expect(document.activeElement).toBe(searchEl);
    (document.activeElement as HTMLElement).blur();
    act(() => button('Remove Zed').click());
    expect(document.activeElement).toBe(searchEl);
  });

  it('truthful duplicate message for a typed-in name with no email', () => {
    render([{ displayName: 'Sam', source: 'manual' }]);
    act(() => button('Add someone not in the list').click());
    type(byLabel('Name'), 'sam');
    act(() => button('Add').click());
    expect(host.querySelector('[role="alert"]')?.textContent).toBe('A person named sam with no email is already listed.');
  });
});

