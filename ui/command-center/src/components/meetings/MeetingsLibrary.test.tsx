/**
 * @vitest-environment jsdom
 *
 * The library: grouping, search, filters, paging with before/before_id, the
 * first-run and empty states, and a service without the route.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act } from 'react-dom/test-utils';

const listMeetings = vi.hoisted(() => vi.fn());
vi.mock('../../lib/api', () => ({ api: { listMeetings }, apiFetch: vi.fn(), getApiBaseUrl: vi.fn(() => 'http://localhost:1234') }));

import { MeetingsLibrary } from './MeetingsLibrary';
import { NEW_MEETING_EVENT, onNewMeeting } from './newMeeting';
import { notifyMeetingDeleted, notifyMeetingPatched } from './meetingsBus';
import type { MeetingListItem } from '../../lib/api';
import { byLabel, byText, click, flush, httpError, key, mount, type, type Mounted } from './testUtils';

const iso = (d: Date) => d.toISOString();
const ago = (days: number, h = 10) => { const d = new Date(); d.setDate(d.getDate() - days); d.setHours(h, 0, 0, 0); return iso(d); };
const item = (id: string, over: Partial<MeetingListItem> = {}): MeetingListItem => ({
  id, projectId: 'p1', projectName: 'Acme renewal', title: `Meeting ${id}`, noteId: `n-${id}`, source: 'desktop',
  startedAt: ago(0, 9), endedAt: ago(0, 10), occurredAt: ago(0, 9), durationMs: 3_600_000, createdAt: ago(0, 9),
  attendees: [{ entityUuid: 'e-dana', displayName: 'Dana Whitfield' }], attendeeCount: 1, confirmedAttendeeCount: 1,
  hasSummary: true, summaryEdited: false, updatedAt: ago(0, 10), versionToken: `${ago(0, 10)}#1`,
  openTodoCount: 0, openOwnTodoCount: 0, openFollowUpCount: 0, status: 'completed', ...over,
} as MeetingListItem);

let m: Mounted;
const onOpen = vi.fn();
beforeEach(() => { listMeetings.mockReset(); onOpen.mockReset(); });
afterEach(() => { vi.useRealTimers(); m?.unmount(); document.body.innerHTML = ''; });
const render = async () => { m = await mount(<MeetingsLibrary onOpen={onOpen} />); await flush(4); };

describe('MeetingsLibrary', () => {
  it('groups by day, shows a row per meeting, and opens one on click', async () => {
    listMeetings.mockResolvedValue({ meetings: [
      item('a', { title: 'Acme renewal sync', openTodoCount: 5, openOwnTodoCount: 2, openFollowUpCount: 1, attendeeCount: 4, confirmedAttendeeCount: 2, attendees: [{ entityUuid: 'e-a', displayName: 'A' }, { entityUuid: 'e-b', displayName: 'B' }] }),
      item('b', { occurredAt: ago(1), startedAt: ago(1), title: 'Hiring debrief', status: 'running', hasSummary: false }),
      item('c', { occurredAt: ago(40), startedAt: ago(40), title: 'Old one', status: 'failed', hasSummary: false }),
    ] });
    await render();
    const text = m.container.textContent!;
    expect(text).toContain('Today'); expect(text).toContain('Yesterday');
    expect(text).toContain('A, B and 2 others');
    expect(text).toContain('3 to do'); // their own open to-dos plus open follow-ups, not the other attendees'
    expect(text).toContain('1 hr');
    expect(text).toContain('Writing notes');
    expect(text).toContain('Notes not written');
    await click(byLabel(m.container, /^Acme renewal sync, /));
    expect(onOpen).toHaveBeenCalledWith('a', 'n-a', 'Acme renewal sync');
  });

  it('first run: one heading, one paragraph, no search field', async () => {
    listMeetings.mockResolvedValue({ meetings: [] });
    await render();
    expect(m.container.textContent).toContain('No meetings yet');
    expect(m.container.textContent).toContain('no bot joins');
    expect(m.container.querySelector('input[type="search"]')).toBeNull();
  });

  it('shows a skeleton while loading, then an error with Try again', async () => {
    let reject: (e: unknown) => void = () => {};
    listMeetings.mockReturnValue(new Promise((_, r) => { reject = r; }));
    m = await mount(<MeetingsLibrary onOpen={onOpen} />);
    expect(m.container.querySelector('[aria-label="Loading your meetings"]')).toBeTruthy();
    await act(async () => { reject(httpError(500)); await Promise.resolve(); });
    await flush(2);
    expect(m.container.textContent).toContain('Could not load your meetings.');
    listMeetings.mockResolvedValue({ meetings: [item('a')] });
    await click(byText(m.container, 'button', 'Try again'));
    await flush(3);
    expect(m.container.textContent).toContain('Meeting a');
  });

  it('a service without the route says so (404, 405, 401) instead of showing an empty list', async () => {
    for (const status of [404, 405, 401]) {
      listMeetings.mockRejectedValue(httpError(status));
      await render();
      expect(m.container.textContent).toContain('Meetings need a newer version of Permagent.');
      m.unmount();
    }
  });

  it('pages with the last row\'s start time and id', async () => {
    const first = item('a', { startedAt: '2026-11-17T09:00:00Z', occurredAt: '2026-11-17T09:00:00Z' });
    listMeetings.mockResolvedValueOnce({ meetings: [first], truncated: true, next: { before: '2026-11-17T09:00:00Z', beforeId: 'a' } });
    await render();
    listMeetings.mockResolvedValueOnce({ meetings: [item('b', { startedAt: '2026-11-16T09:00:00Z', occurredAt: '2026-11-16T09:00:00Z' })], truncated: false });
    await click(byText(m.container, 'button', 'Show older meetings'));
    await flush(3);
    expect(listMeetings).toHaveBeenLastCalledWith(expect.objectContaining({ before: '2026-11-17T09:00:00Z', beforeId: 'a' })); // camelCase, from the response's next
    expect(m.container.textContent).toContain('Meeting b');
    expect(byText(m.container, 'button', 'Show older meetings')).toBeUndefined();
  });

  it('searches after 250ms and says when nothing matches', async () => {
    vi.useFakeTimers();
    listMeetings.mockResolvedValue({ meetings: [item('a')] });
    await render();
    listMeetings.mockResolvedValue({ meetings: [] });
    await type(m.container.querySelector('input[type="search"]') as HTMLInputElement, 'pricing');
    expect(listMeetings).toHaveBeenCalledTimes(1);
    await act(async () => { await vi.advanceTimersByTimeAsync(260); });
    await flush(3);
    expect(listMeetings).toHaveBeenLastCalledWith(expect.objectContaining({ q: 'pricing' }));
    expect(m.container.textContent).toContain('Nothing matches "pricing".');
    expect(m.container.textContent).toContain('Try a name, a project, or fewer words.');
  });

  it('a known person is offered within one debounce, and choosing them becomes a filter chip', async () => {
    vi.useFakeTimers();
    listMeetings.mockResolvedValue({ meetings: [item('a'), item('b')] });
    await render();
    await type(m.container.querySelector('input[type="search"]') as HTMLInputElement, 'dana');
    await act(async () => { await vi.advanceTimersByTimeAsync(260); });
    await flush(3);
    expect(m.container.textContent).toContain('People');
    expect(m.container.textContent).toContain('2 meetings');
    listMeetings.mockClear();
    await click(byText(m.container, 'button', /Dana Whitfield/));
    await act(async () => { await vi.advanceTimersByTimeAsync(260); });
    await flush(3);
    expect(m.container.textContent).toContain('With Dana Whitfield');
    expect(listMeetings).toHaveBeenLastCalledWith(expect.objectContaining({ person: 'e-dana' }));
    await click(byText(m.container, 'button', /With Dana Whitfield/));
    await flush(3);
    expect(m.container.textContent).not.toContain('With Dana Whitfield');
  });

  it('"/" focuses search; Esc clears it; Down moves into the rows', async () => {
    listMeetings.mockResolvedValue({ meetings: [item('a')] });
    await render();
    const input = m.container.querySelector('input[type="search"]') as HTMLInputElement;
    await key(document.body, '/');
    expect(document.activeElement).toBe(input);
    await type(input, 'x');
    await key(input, 'Escape');
    expect(input.value).toBe('');
    await key(input, 'ArrowDown');
    expect((document.activeElement as HTMLElement).getAttribute('role')).toBe('link');
  });

  it('New meeting asks the recorder to open its start popover', async () => {
    listMeetings.mockResolvedValue({ meetings: [item('a')] });
    const handler = vi.fn();
    const off = onNewMeeting(handler); // the recorder registers its listener
    await render();
    await click(byText(m.container, 'button', 'New meeting'));
    off();
    expect(handler).toHaveBeenCalled();
    expect(NEW_MEETING_EVENT).toBe('permagent:new-meeting');
  });

  it('is exactly one filled button, New meeting, once something can answer it', async () => {
    listMeetings.mockResolvedValue({ meetings: [item('a')] });
    const off = onNewMeeting(() => {});
    await render();
    off();
    const buttons = [...m.container.querySelectorAll('button')];
    expect(buttons.filter(b => /New meeting/.test(b.textContent ?? ''))).toHaveLength(1);
  });

  it('drops a deleted meeting and updates a renamed one without refetching', async () => {
    listMeetings.mockResolvedValue({ meetings: [item('a', { title: 'First' }), item('b', { title: 'Second' })] });
    await render();
    const calls = listMeetings.mock.calls.length;
    await act(async () => { notifyMeetingDeleted('a'); notifyMeetingPatched('b', { title: 'Renamed' }); });
    expect(m.container.textContent).not.toContain('First');
    expect(m.container.textContent).toContain('Renamed');
    expect(listMeetings.mock.calls.length).toBe(calls);
  });

  it('shows no New meeting button until something can answer it (absent, not inert), and points first-run at Meetings', async () => {
    listMeetings.mockResolvedValue({ meetings: [] });
    await render();
    expect(byText(m.container, 'button', 'New meeting')).toBeUndefined();
    expect(m.container.textContent).toContain('Use Meetings in the sidebar');
    m.unmount();
    const off = onNewMeeting(() => {});
    listMeetings.mockResolvedValue({ meetings: [item('a')] });
    await render();
    expect(byText(m.container, 'button', 'New meeting')).toBeTruthy();
    off();
  });
});
