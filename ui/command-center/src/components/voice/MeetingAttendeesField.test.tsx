/**
 * @vitest-environment jsdom
 *
 * "Who is in it" — directory search, adding a typed name, chips, dedupe, and
 * the rule that a failed or slow directory never blocks anything. The PersonPicker
 * replaced the manual form: a typed line becomes the last row, "Add “…” as a new name".
 */
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { act, useState } from 'react';
import { createRoot, type Root } from 'react-dom/client';

const { apiFetch } = vi.hoisted(() => ({ apiFetch: vi.fn() }));
vi.mock('../../lib/api', () => ({ api: {}, apiFetch }));
vi.mock('../../lib/systemAudio', async orig => ({ ...(await orig<typeof import('../../lib/systemAudio')>()) }));

import { MeetingAttendeesField, PEOPLE_SEARCH_DEBOUNCE_MS, parseTypedPerson } from './MeetingAttendeesField';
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
const SEARCH = 'Search people to add to this meeting';
const field = () => host.querySelector<HTMLInputElement>(`input[aria-label="${SEARCH}"]`)!;
const button = (text: string) => {
  const all = Array.from(host.querySelectorAll('button'));
  return all.find(b => b.textContent?.trim() === text || b.getAttribute('aria-label') === text)
    ?? all.find(b => b.textContent?.includes(text) || b.getAttribute('aria-label')?.includes(text))!;
};
function type(el: HTMLInputElement, value: string) {
  const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
  act(() => { set.call(el, value); el.dispatchEvent(new Event('input', { bubbles: true })); });
}
const wait = (ms: number) => act(async () => { await new Promise(r => setTimeout(r, ms)); });
const search = async (q: string) => { type(field(), q); await wait(PEOPLE_SEARCH_DEBOUNCE_MS + 40); };
const found = () => host.querySelector('ul[aria-label="People found"]');
/** The result rows that are people (not the "Add … as a new name" row). */
const personRows = () => Array.from(found()?.querySelectorAll('button') ?? []).filter(b => !b.textContent?.startsWith('Add'));

describe('parseTypedPerson', () => {
  it('keeps an email typed with a name, or names the person after the email', () => {
    expect(parseTypedPerson('Di Park di@example.com')).toEqual({ name: 'Di Park', email: 'di@example.com', badEmail: false });
    expect(parseTypedPerson('sam@example.com')).toEqual({ name: 'sam', email: 'sam@example.com', badEmail: false });
    expect(parseTypedPerson('Cy Young')).toEqual({ name: 'Cy Young', email: null, badEmail: false });
    expect(parseTypedPerson('Eve not-an-email@')).toMatchObject({ badEmail: true });
    expect(parseTypedPerson('   ')).toBeNull();
  });
});

describe('MeetingAttendeesField', () => {
  it('debounces the directory search, shows name, role/company and email, and picking carries the entityUuid', async () => {
    apiFetch.mockResolvedValue([ADA, BOB]);
    render();
    type(field(), 'a'); type(field(), 'ad'); type(field(), 'ada');
    expect(apiFetch).not.toHaveBeenCalled();
    await wait(PEOPLE_SEARCH_DEBOUNCE_MS + 40);
    expect(apiFetch).toHaveBeenCalledTimes(1);
    expect(apiFetch).toHaveBeenCalledWith('/api/people?q=ada&limit=12', { signal: expect.any(AbortSignal) });
    expect(found()!.textContent).toContain('Ada Lovelace');
    expect(found()!.textContent).toContain('Engineer · Analytical Co · ada@example.com');
    act(() => button('Ada Lovelace').click());
    expect(latest).toEqual([{ entityUuid: 'ent-ada', displayName: 'Ada Lovelace', email: 'ada@example.com', source: 'manual' }]);
    // Already-listed people are not offered again.
    await search('ada');
    expect(personRows().map(b => b.textContent).join()).not.toContain('Ada Lovelace');
  });

  it('adds a typed name as the last row: never an entityUuid, an email typed with it is kept', async () => {
    apiFetch.mockResolvedValue([]);
    render();
    await search('Cy Young');
    expect(found()!.textContent).toContain('No one called “Cy Young” in your contacts.');
    act(() => button('Add “Cy Young” as a new name').click());
    await search('Di Park di@example.com');
    act(() => button('Add “Di Park” as a new name').click());
    expect(latest).toEqual([
      { displayName: 'Cy Young', source: 'manual' },
      { displayName: 'Di Park', email: 'di@example.com', source: 'manual' },
    ]);
    expect(latest.every(a => !('entityUuid' in a))).toBe(true);
  });

  it('rejects a malformed email and a duplicate, and removes a chip', async () => {
    apiFetch.mockResolvedValue([]);
    render([{ displayName: 'Di Park', email: 'di@example.com', source: 'manual' }]);
    await search('Eve not-an-email@');
    expect(found()!.querySelector('[role="alert"]')?.textContent).toMatch(/email does not look right/);
    expect(Array.from(found()!.querySelectorAll('button')).some(b => b.textContent?.startsWith('Add'))).toBe(false);
    await search('Eve DI@example.com');
    act(() => button('Add “Eve” as a new name').click());
    expect(host.textContent).toContain('Someone with that email is already listed.');
    expect(latest).toHaveLength(1);
    act(() => button('Remove Di Park (di@example.com)').click());
    expect(latest).toEqual([]);
  });

  it('a failed directory search says so, and adding a name still works', async () => {
    apiFetch.mockRejectedValue(new Error('daemon down'));
    render();
    await search('Fay');
    expect(found()!.textContent).toMatch(/Could not search your contacts\. You can still add a name\./);
    act(() => button('Add “Fay” as a new name').click());
    expect(latest.map(a => a.displayName)).toEqual(['Fay']);
  });

  it('shows the helper line when given one', () => {
    render();
    expect(host.textContent).toContain('helper line');
  });

  const person = (n: number, over: Record<string, unknown> = {}) => ({
    entity_uuid: `ent-${n}`, canonical_id: `c${n}`, display_name: `Person ${n}`, role: null, company: null, email: `p${n}@x.com`, ...over,
  });

  it('never offers the owner\'s own record, and caps what it shows', async () => {
    apiFetch.mockResolvedValue([
      person(0, { is_self: true }), person(1, { kind: 'self' }),
      ...Array.from({ length: 10 }, (_, i) => person(i + 2)),
    ]);
    render();
    await search('p');
    const names = personRows().map(b => b.textContent);
    expect(names.some(t => t?.includes('Person 0') || t?.includes('Person 1 '))).toBe(false);
    expect(names.length).toBe(6);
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
    const list = found()!.textContent;
    expect(list).toContain('Person 9');
    expect(list).not.toContain('Person 1p1');
  });

  it('shows two people with the same email as separate offers (ids decide)', async () => {
    apiFetch.mockResolvedValue([person(1, { email: 'team@x.com' }), person(2, { email: 'team@x.com' })]);
    render();
    await search('team');
    act(() => button('Person 1').click());
    await search('team');
    expect(found()?.textContent).toContain('Person 2');
    expect(personRows().map(b => b.textContent).join()).not.toContain('Person 1');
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
    expect(host.querySelector('[role="status"][aria-live="polite"]')?.textContent).toContain('Kept the typed-in Bob as well');
  });

  it('chips tell linked from typed-in by their accessible names, and a remove name carries the email', () => {
    render([
      { entityUuid: 'ent-1', displayName: 'Sam A', email: 'sam.a@x.com', source: 'manual' },
      { displayName: 'Sam B', email: 'sam.b@x.com', source: 'manual' },
    ]);
    expect(host.querySelector('[aria-label="Sam A, in your contacts"]')).not.toBeNull();
    expect(host.querySelector('[aria-label="Sam B, typed in, not in your contacts"]')).not.toBeNull();
    expect(host.querySelector('button[aria-label="Remove Sam A (sam.a@x.com)"]')).not.toBeNull();
  });

  it('focus returns to the field after pick and remove', async () => {
    apiFetch.mockResolvedValue([person(1)]);
    render([{ displayName: 'Zed', source: 'manual' }]);
    await search('p');
    (document.activeElement as HTMLElement | null)?.blur();
    act(() => button('Person 1').click());
    expect(document.activeElement).toBe(field());
    (document.activeElement as HTMLElement).blur();
    act(() => button('Remove Zed').click());
    expect(document.activeElement).toBe(field());
  });

  it('truthful duplicate message for a typed-in name with no email', async () => {
    apiFetch.mockResolvedValue([]);
    render([{ displayName: 'Sam', source: 'manual' }]);
    await search('sam');
    act(() => button('Add “sam” as a new name').click());
    expect(host.textContent).toContain('A person named sam with no email is already listed.');
  });

  const enter = () => act(() => { field().dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true })); });

  it('Enter NEVER links the one directory match: it moves to that person\'s row, and only Enter or a click there links', async () => {
    apiFetch.mockResolvedValue([person(1, { display_name: 'Samantha Lee', email: 's@x.com' })]);
    render();
    await search('Sam');
    enter();
    expect(latest).toEqual([]);
    const row = personRows()[0];
    expect(document.activeElement).toBe(row);
    act(() => row.click());
    expect(latest).toEqual([{ entityUuid: 'ent-1', displayName: 'Samantha Lee', email: 's@x.com', source: 'manual' }]);
  });

  it('Enter adds the typed name only when no contact matches (three names in a row stay typed-in)', async () => {
    apiFetch.mockResolvedValue([]);
    render();
    for (const n of ['Ann', 'Bo', 'Cy']) { await search(n); enter(); }
    expect(latest).toEqual([{ displayName: 'Ann', source: 'manual' }, { displayName: 'Bo', source: 'manual' }, { displayName: 'Cy', source: 'manual' }]);
    expect(latest.every(a => !('entityUuid' in a))).toBe(true);
  });

  it('the placeholder says a name or a name and email are accepted', () => {
    render();
    expect(field().placeholder).toBe('Name, or name and email');
  });
});
