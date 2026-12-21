/**
 * @vitest-environment jsdom
 *
 * The meeting page: who was there (linked / suggested / typed), the summary
 * (untrusted rendering, edit with a version, conflict), Write again, the
 * to-do and follow-up ticks, the transcript, and a service without the routes.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act } from 'react-dom/test-utils';

const A = vi.hoisted(() => ({
  getMeeting: vi.fn(), getMeetingTranscript: vi.fn(), updateMeetingSummary: vi.fn(), regenerateMeeting: vi.fn(),
  getMeetingTriage: vi.fn(), renameMeeting: vi.fn(), setMeetingAttendees: vi.fn(), confirmMeetingAttendee: vi.fn(),
  removeMeetingAttendee: vi.fn(), setCardDone: vi.fn(), setFollowUpDone: vi.fn(), declineMeetingAttendee: vi.fn(), deleteMeeting: vi.fn(), addMeetingAttendee: vi.fn(), unlinkMeetingAttendee: vi.fn(), searchPeople: vi.fn(),
}));
const apiFetch = vi.hoisted(() => vi.fn());
vi.mock('../../lib/api', () => ({ api: A, apiFetch, getApiBaseUrl: vi.fn(() => 'http://localhost:1234') }));
const toastMock = vi.hoisted(() => vi.fn());
vi.mock('../../lib/notifications', async importOriginal => ({ ...(await importOriginal<typeof import('../../lib/notifications')>()), toast: toastMock }));

import { MeetingPage } from './MeetingPage';
import { useCommandCenter } from '../../lib/store';
import type { MeetingDetail } from '../../lib/api';
import { byLabel, byText, click, flush, httpError, key, mount, type, type Mounted } from './testUtils';

const base = (over: Partial<MeetingDetail> = {}): MeetingDetail => ({
  id: 'rec-1', projectId: 'p1', projectName: 'Acme renewal', noteId: 'n1', title: 'Acme renewal sync',
  startedAt: '2026-11-18T14:00:00Z', endedAt: '2026-11-18T14:32:00Z', sides: 'both',
  summaryMarkdown: '## Decided\n\n- Renew for 12 months.\n\n![x](https://evil.example/p.png)\n\n[click](javascript:alert(1)) and [ok](https://example.com)',
  userNotes: 'ask about SSO', summaryEdited: false, updatedAt: '2026-11-18T14:40:00.000Z#1', hasTranscript: true,
  provenance: { route: 'cloud_session', provider: 'anthropic', model: 'claude-x' },
  attendees: [
    { id: 'a1', displayName: 'Dana Whitfield', entityUuid: 'e-dana', matchKind: 'manual', confirmed: true },
    { id: 'a2', displayName: 'Marcus', matchKind: 'name_suggestion', suggestedEntityUuid: 'e-marcus', suggestedDisplayName: 'Marcus Lee', suggestedCompany: 'Acme', linkDeclined: false, confirmed: false },
    { id: 'a3', displayName: 'Sam', matchKind: 'unmatched', confirmed: false },
  ],
  cards: [
    { id: 'c1', title: 'Send the revised quote', columnName: 'To do', status: 'open', ownerLabel: 'You', ownerEntityUuid: null, due: '2026-11-20T12:00:00Z' },
    { id: 'c2', title: 'Share seat usage', columnName: 'To do', status: 'open', ownerLabel: 'Dana Whitfield', ownerEntityUuid: 'e-dana', due: null },
    { id: 'c3', title: 'Old idea', status: 'open', archived: true, ownerLabel: null, ownerEntityUuid: null },
  ],
  people: [{ entityUuid: 'e-dana', displayName: 'Dana Whitfield', personMeetingId: 'pm1', notes: 'Wants it signed', followUpAt: '2026-11-20T12:00:00Z', followUpNote: 'Send the quote', followUpDone: false }],
  receipt: { status: 'completed' },
  ...over,
});

let m: Mounted;
const back = vi.fn();
const render = async (meeting: MeetingDetail | Error = base()) => {
  A.getMeeting.mockReset();
  if (meeting instanceof Error) A.getMeeting.mockRejectedValue(meeting); else A.getMeeting.mockResolvedValue(meeting);
  m = await mount(<MeetingPage meetingId="rec-1" onBack={back} />);
  await flush(4);
};

beforeEach(() => {
  Object.values(A).forEach(f => f.mockReset());
  A.getMeetingTriage.mockResolvedValue({ status: 'completed' });
  A.getMeetingTranscript.mockResolvedValue({ transcript: '' });
  A.setMeetingAttendees.mockResolvedValue({});
  A.confirmMeetingAttendee.mockResolvedValue({});
  apiFetch.mockReset().mockResolvedValue([]);
  back.mockReset();
  useCommandCenter.setState({ activeMeeting: null });
});
afterEach(() => { vi.useRealTimers(); m?.unmount(); document.body.innerHTML = ''; });

describe('people chips', () => {
  it('tells linked, suggested and typed-in apart, and never links a suggestion', async () => {
    await render();
    expect(byLabel(m.container, 'Dana Whitfield, in your contacts')).toBeTruthy();
    const group = byLabel(m.container, 'Marcus, not linked');
    expect(group?.textContent).toContain('Is this Marcus Lee?');
    expect(byLabel(m.container, 'Yes, Marcus is Marcus Lee')).toBeTruthy();
    expect(byLabel(m.container, 'No, Marcus is not Marcus Lee')).toBeTruthy();
    expect(byLabel(m.container, 'Sam, typed in, not in your contacts')).toBeTruthy();
    // No initials disc on the suggestion.
    expect(group?.querySelector('[aria-hidden]')?.textContent ?? '').not.toMatch(/^[A-Z]{2}$/);
  });

  it('a confirmed attendee without an entity is not linked', async () => {
    await render(base({ attendees: [{ id: 'a9', displayName: 'Ghost', matchKind: 'manual', confirmed: true, entityUuid: null }] }));
    expect(byLabel(m.container, 'Ghost, typed in, not in your contacts')).toBeTruthy();
    expect(byLabel(m.container, /Ghost, in your contacts/)).toBeUndefined();
  });

  it('Yes confirms with the suggested id and uses the reply (the attendee id may change)', async () => {
    await render();
    const after = base({
      attendees: [
        { id: 'a1', displayName: 'Dana Whitfield', entityUuid: 'e-dana', matchKind: 'manual', confirmed: true },
        { id: 'a-new', displayName: 'Marcus Lee', entityUuid: 'e-marcus', matchKind: 'manual', confirmed: true },
      ],
      updatedAt: '2026-11-18T14:41:00.000Z#2',
    });
    A.getMeeting.mockClear();
    A.confirmMeetingAttendee.mockResolvedValue({ ...after, attendee: { id: 'a-new', displayName: 'Marcus Lee' } });
    await click(byLabel(m.container, 'Yes, Marcus is Marcus Lee'));
    await flush(3);
    expect(A.confirmMeetingAttendee).toHaveBeenCalledWith('rec-1', 'a2', 'e-marcus');
    expect(A.getMeeting).not.toHaveBeenCalled(); // the reply is used, no second fetch
    expect(byLabel(m.container, 'Marcus Lee, in your contacts')).toBeTruthy();
    expect(m.container.textContent).toContain("Linked. Marcus's page now has this meeting.");
  });

  it('saying no declines the suggestion (not an unlink), and the name stays as typed-in', async () => {
    await render();
    A.declineMeetingAttendee.mockResolvedValue({ ...base({ attendees: [
      { id: 'a1', displayName: 'Dana Whitfield', entityUuid: 'e-dana', matchKind: 'manual', confirmed: true },
      { id: 'a2', displayName: 'Marcus', matchKind: 'unmatched', linkDeclined: true, confirmed: false },
    ], updatedAt: 'tok#2' }), attendee: { id: 'a2' } });
    await click(byLabel(m.container, 'No, Marcus is not Marcus Lee'));
    await flush(3);
    expect(A.declineMeetingAttendee).toHaveBeenCalledWith('rec-1', 'a2');
    expect(A.setMeetingAttendees).not.toHaveBeenCalled();
    expect(byLabel(m.container, 'Marcus, typed in, not in your contacts')).toBeTruthy();
  });

  it('unlinking goes through the linked chip popover (a second step), on the single-row route', async () => {
    await render();
    A.unlinkMeetingAttendee.mockResolvedValue({ ...base({ attendees: [{ id: 'a1', displayName: 'Dana Whitfield', matchKind: 'unmatched', confirmed: false }] }) });
    await click(byLabel(m.container, 'Dana Whitfield, in your contacts'));
    expect(document.body.textContent).toContain('Dana Whitfield is in your contacts. This meeting is on their page.');
    expect(A.unlinkMeetingAttendee).not.toHaveBeenCalled(); // opening the popover changes nothing
    await click(byText(document.body, 'button', 'Unlink'));
    await flush(3);
    expect(A.unlinkMeetingAttendee).toHaveBeenCalledWith('rec-1', 'a1');
    expect(A.setMeetingAttendees).not.toHaveBeenCalled();
    expect(byLabel(m.container, 'Dana Whitfield, typed in, not in your contacts')).toBeTruthy();
  });

  it('a 404 with a JSON error from unlink means the person changed elsewhere: re-read, and NEVER write a stale list', async () => {
    await render();
    A.unlinkMeetingAttendee.mockRejectedValue(Object.assign(httpError(404), { body: { error: 'attendee not found' } }));
    A.getMeeting.mockClear();
    await click(byLabel(m.container, 'Dana Whitfield, in your contacts'));
    await click(byText(document.body, 'button', 'Unlink'));
    await flush(3);
    expect(A.setMeetingAttendees).not.toHaveBeenCalled();
    expect(A.getMeeting).toHaveBeenCalled();
    expect(m.container.textContent).toContain('That person changed elsewhere. The page is up to date.');
  });

  it('a 404 with a JSON error from add means the meeting is gone: re-read (the deleted state), never a list write', async () => {
    await render();
    A.addMeetingAttendee.mockRejectedValue(Object.assign(httpError(404), { body: { error: 'no such meeting' } }));
    A.searchPeople.mockResolvedValue([]);
    await click(byLabel(m.container, 'Add a person'));
    vi.useFakeTimers();
    await type(document.querySelector('[data-popover] input[type="search"]') as HTMLInputElement, 'Pat');
    await act(async () => { await vi.advanceTimersByTimeAsync(300); });
    vi.useRealTimers();
    await flush(3);
    A.getMeeting.mockRejectedValue(Object.assign(httpError(404), { body: { error: 'no such meeting' } }));
    await click(byText(document.body, 'button', 'Add "Pat" as a new name'));
    await flush(4);
    expect(A.setMeetingAttendees).not.toHaveBeenCalled();
    expect(m.container.textContent).toContain('This meeting was deleted.');
  });

  it('on a service without the single-row route (405, or a 404 that is not a JSON error), unlink falls back to the list write WITHOUT the entity (an entry with both keeps the link)', async () => {
    await render();
    A.unlinkMeetingAttendee.mockRejectedValue(httpError(405));
    A.setMeetingAttendees.mockResolvedValue(undefined);
    await click(byLabel(m.container, 'Dana Whitfield, in your contacts'));
    await click(byText(document.body, 'button', 'Unlink'));
    await flush(3);
    const list = A.setMeetingAttendees.mock.calls[0]![1];
    expect(list[0]).toEqual({ displayName: 'Dana Whitfield', source: 'manual', unlink: true });
    expect(list[0]).not.toHaveProperty('entityUuid');
  });

  it('the popover also opens the person (after guarding unsaved words)', async () => {
    await render();
    await click(byLabel(m.container, 'Dana Whitfield, in your contacts'));
    expect(byText(document.body, 'button', 'Open page')).toBeTruthy();
  });

  it('a failed confirm says nothing changed', async () => {
    await render();
    A.confirmMeetingAttendee.mockRejectedValue(httpError(500));
    await click(byLabel(m.container, 'Yes, Marcus is Marcus Lee'));
    await flush(3);
    expect(m.container.textContent).toContain('Could not link that person. Nothing was changed.');
  });

  it('without a resolvable name the suggestion reads "not linked" and offers no Yes', async () => {
    await render(base({ attendees: [{ id: 'a2', displayName: 'Marcus', matchKind: 'name_suggestion', suggestedEntityUuid: 'e-marcus', suggestedDisplayName: null, confirmed: false }] }));
    expect(byLabel(m.container, 'Marcus, not linked')?.textContent).toContain('not linked');
    expect(byLabel(m.container, /^Yes, /)).toBeUndefined();
  });
});

describe('the summary is untrusted text', () => {
  it('renders no <img>, and only http(s) links', async () => {
    await render();
    expect(m.container.querySelector('img')).toBeNull();
    const hrefs = [...m.container.querySelectorAll('a')].map(a => a.getAttribute('href'));
    expect(hrefs.some(h => h?.startsWith('javascript:'))).toBe(false);
    expect(hrefs).toContain('https://example.com');
  });

  it('shows the caption in plain words, with no model name, and no Send to agent', async () => {
    await render();
    expect(m.container.textContent).toContain('Written by your cloud model from the transcript and your notes.');
    expect(m.container.textContent).not.toMatch(/claude-x|anthropic/);
    expect(byText(document.body, 'button', 'Send to agent')).toBeUndefined();
  });

  it('adds "You have edited it since." when the owner edited', async () => {
    await render(base({ summaryEdited: true }));
    expect(m.container.textContent).toContain('You have edited it since.');
  });
});

describe('editing the summary', () => {
  const startEdit = async () => {
    await key(document, 'e', { metaKey: true });
    await flush(1);
    return m.container.querySelector('textarea[aria-label="Edit the notes"]') as HTMLTextAreaElement;
  };

  it('saves with the version token it opened on, byte for byte', async () => {
    await render();
    A.updateMeetingSummary.mockResolvedValue({ updatedAt: '2026-11-18T14:41:00.000Z#2' });
    const ta = await startEdit();
    expect(ta).toBeTruthy();
    await type(ta, '## Decided\n\n- Renew for 24 months.');
    A.getMeeting.mockResolvedValue(base({ summaryMarkdown: '## Decided\n\n- Renew for 24 months.', summaryEdited: true, updatedAt: '2026-11-18T14:41:00.000Z#2' }));
    await click(byText(m.container, 'button', 'Save'));
    await flush(3);
    expect(A.updateMeetingSummary).toHaveBeenCalledWith('rec-1', '## Decided\n\n- Renew for 24 months.', '2026-11-18T14:40:00.000Z#1');
    expect(m.container.querySelector('textarea')).toBeNull();
    expect(m.container.textContent).toContain('Renew for 24 months.');
  });

  it('a 409 keeps the draft, says so, and nothing is saved until one is chosen', async () => {
    await render();
    A.updateMeetingSummary.mockRejectedValueOnce(httpError(409));
    const ta = await startEdit();
    await type(ta, 'my words');
    await click(byText(m.container, 'button', 'Save'));
    await flush(3);
    expect(m.container.textContent).toContain('This changed somewhere else while you were editing. Your draft is safe.');
    expect((m.container.querySelector('textarea') as HTMLTextAreaElement).value).toBe('my words');
    expect(A.updateMeetingSummary).toHaveBeenCalledTimes(1);

    // Show the other version, then keep mine: written over it with the newer token.
    A.getMeeting.mockResolvedValue(base({ summaryMarkdown: 'their words', updatedAt: '2026-11-18T14:50:00.000Z#3' }));
    await click(byText(m.container, 'button', 'Show the other version'));
    await flush(3);
    A.updateMeetingSummary.mockResolvedValue({});
    await click(byText(m.container, 'button', 'Keep mine'));
    await flush(3);
    expect(A.updateMeetingSummary).toHaveBeenLastCalledWith('rec-1', 'my words', '2026-11-18T14:50:00.000Z#3');
  });

  it('a meeting without a version token cannot be edited, so nothing can be written without one', async () => {
    await render(base({ updatedAt: '' }));
    expect(m.container.textContent).toContain('Meetings need a newer version of Permagent.');
    await key(document, 'e', { metaKey: true });
    expect(m.container.querySelector('textarea')).toBeNull();
    expect(A.updateMeetingSummary).not.toHaveBeenCalled();
  });

  it('asks before discarding a dirty draft', async () => {
    await render();
    const ta = await startEdit();
    await type(ta, 'x');
    await click(byText(m.container, 'button', 'Cancel'));
    expect(m.container.textContent).toContain('Discard your changes?');
    await click(byText(m.container, 'button', 'Keep editing'));
    expect(m.container.querySelector('textarea')).toBeTruthy();
    await click(byText(m.container, 'button', 'Cancel'));
    await click(byText(m.container, 'button', 'Discard'));
    expect(m.container.querySelector('textarea')).toBeNull();
  });

  it('a failed save shows its text and keeps the draft', async () => {
    await render();
    A.updateMeetingSummary.mockRejectedValueOnce(httpError(500));
    const ta = await startEdit();
    await type(ta, 'keep me');
    await click(byText(m.container, 'button', 'Save'));
    await flush(3);
    expect(m.container.textContent).toContain('Could not save your changes. Your draft is still here.');
    expect((m.container.querySelector('textarea') as HTMLTextAreaElement).value).toBe('keep me');
  });
});

describe('Write again', () => {
  const open = async () => {
    await click(byText(document.body, 'button', 'Write again'));
    await flush(1);
  };
  const submit = async (label = 'Write again') => {
    const popover = document.querySelector('[data-popover]') as HTMLElement;
    await click(byText(popover, 'button', label));
    await flush(2);
  };
  const tickPoll = async () => { await act(async () => { await vi.advanceTimersByTimeAsync(2100); }); await flush(2); };

  it('sends the instruction, follows the receipt, and says "Written again."', async () => {
    vi.useFakeTimers();
    await render();
    A.regenerateMeeting.mockResolvedValue({ status: 'running' });
    A.getMeetingTriage.mockResolvedValue({ status: 'completed' });
  A.getMeetingTranscript.mockResolvedValue({ transcript: '' });
    await open();
    await type(document.querySelector('[data-popover] input') as HTMLInputElement, 'focus on decisions');
    await submit();
    expect(A.regenerateMeeting).toHaveBeenCalledWith('rec-1', 'focus on decisions', undefined);
    await tickPoll();
    expect(m.container.textContent).toContain('Written again.');
  });

  it('over an edit it asks first and sends force only after "Replace my edits"', async () => {
    await render(base({ summaryEdited: true }));
    A.regenerateMeeting.mockResolvedValue({ status: 'running' });
    await open();
    const popover = document.querySelector('[data-popover]') as HTMLElement;
    expect(popover.textContent).toContain('This replaces your edits to the notes.');
    // Enter does nothing here.
    await key(popover.querySelector('input')!, 'Enter');
    expect(A.regenerateMeeting).not.toHaveBeenCalled();
    await submit('Replace my edits');
    expect(A.regenerateMeeting).toHaveBeenCalledWith('rec-1', undefined, true);
  });

  it.each([
    [{ status: 'completed', summaryKept: true }, 'Your version was kept.'],
    [{ status: 'completed', summaryKept: true, summaryConflict: true }, 'Your edit arrived while the notes were being written. Your version was kept.'],
    [{ status: 'failed' }, 'Could not write the notes again. The current notes are unchanged.'],
    [{ status: 'failed', privacyRoute: 'local_unreachable' }, 'The model on this Mac did not answer. Nothing was sent anywhere.'],
  ])('reports %j', async (receipt, text) => {
    vi.useFakeTimers();
    await render();
    A.regenerateMeeting.mockResolvedValue({ status: 'running' });
    A.getMeetingTriage.mockResolvedValue(receipt);
    await open();
    await submit();
    await tickPoll();
    expect(m.container.textContent).toContain(text);
  });

  it('a 409 while a run is going attaches to it', async () => {
    await render();
    A.regenerateMeeting.mockRejectedValue(httpError(409));
    A.getMeetingTriage.mockResolvedValue({ status: 'running' });
    await open();
    await submit();
    expect(m.container.textContent).toContain('The notes are already being written. This will update when they are done.');
  });

  it('a service without the route says so', async () => {
    await render();
    A.regenerateMeeting.mockRejectedValue(httpError(404));
    await open();
    await submit();
    expect(m.container.textContent).toContain('Writing again is not available in this version of Permagent yet.');
  });

  it('refuses an instruction over 240 characters', async () => {
    await render();
    await open();
    await type(document.querySelector('[data-popover] input') as HTMLInputElement, 'x'.repeat(241));
    const btn = byText(document.querySelector('[data-popover]') as HTMLElement, 'button', 'Write again') as HTMLButtonElement;
    expect(btn.disabled).toBe(true);
  });
});

describe('to-dos and follow-ups', () => {
  it('shows owner and due, hides archived cards, and ticks by moving the card', async () => {
    await render();
    expect(m.container.textContent).toContain('Send the revised quote');
    expect(m.container.textContent).toContain('You');
    expect(m.container.textContent).toContain('Fri 20 Nov');
    expect(m.container.textContent).toContain('No date');
    expect(m.container.textContent).not.toContain('Old idea');
    A.setCardDone.mockResolvedValue(undefined);
    await click(byLabel(m.container, 'Done: Send the revised quote'));
    await flush(2);
    expect(A.setCardDone).toHaveBeenCalledWith('p1', 'c1', true); // moved on the project's board, no new route
    expect(byLabel(m.container, 'Done: Send the revised quote')?.getAttribute('aria-checked')).toBe('true');
  });

  it('a failed tick goes back and says so', async () => {
    await render();
    A.setCardDone.mockRejectedValue(httpError(500));
    await click(byLabel(m.container, 'Done: Share seat usage'));
    await flush(3);
    expect(byLabel(m.container, 'Done: Share seat usage')?.getAttribute('aria-checked')).toBe('false');
    expect(m.container.textContent).toContain('Could not update that to-do. Try again.');
  });

  it('ticks a follow-up through the person-meeting write', async () => {
    await render();
    A.setFollowUpDone.mockResolvedValue({});
    await click(byLabel(m.container, 'Done: follow up with Dana Whitfield'));
    await flush(2);
    expect(A.setFollowUpDone).toHaveBeenCalledWith('e-dana', 'pm1', true);
  });

  it('shows an unsent draft only for active tasks and keeps model text inert', async () => {
    await render(base({ cards: [
      { id: 'c1', title: 'Prepare a recap', status: 'open', draft: 'Our pilot <img src=x> begins Friday.' },
      { id: 'c2', title: 'Old quote', status: 'open', draft: 'Stale', superseded: true },
      { id: 'c3', title: 'Done', status: 'done', draft: 'Closed draft' },
    ] }));
    const draft = byText(m.container, 'summary', /Review unsent draft/)?.parentElement;
    expect(draft?.textContent).toContain('Our pilot <img src=x> begins Friday.');
    expect(draft?.querySelector('img, a, button')).toBeNull();
    expect(m.container.textContent).not.toMatch(/Stale|Closed draft/);
  });

  it('shows inert suggestions and the original excerpt only on current owner items', async () => {
    const active = { id: 't1', title: 'Prepare a trial plan', status: 'open', ownerLabel: 'You',
      preparation: { evidence: 'I will send a trial plan tomorrow.', steps: ['Check the trial dates', 'Draft <a href="more">terms</a>'] } };
    const old = { ...active, preparation: { evidence: 'Private old text', steps: ['Stale suggestion'] }, draft: 'Stale draft' };
    await render(base({ cards: [
      active, { ...old, id: 't2', superseded: true }, { ...old, id: 't3', status: 'done' },
      { ...old, id: 't4', ownerLabel: 'Dana', ownerEntityUuid: 'other' },
      { ...old, id: 't5', ownerEntityUuid: 'wrong' }, { ...old, id: 't6', archived: true },
    ] }));
    const suggestions = byText(m.container, 'summary', /Review 2 suggested steps/)?.parentElement;
    expect(suggestions?.querySelectorAll('li')).toHaveLength(2);
    expect(suggestions?.querySelector('blockquote')?.textContent).toContain(active.preparation.evidence);
    expect(suggestions?.textContent).toContain(active.preparation.steps[1]);
    expect(suggestions?.querySelector('a,button,img,input')).toBeNull();
    expect(m.container.textContent).not.toMatch(/Stale|Private old text/);
  });

  it('marks a superseded to-do as not in the latest notes', async () => {
    await render(base({ cards: [{ id: 'c9', title: 'Reworded', status: 'open', superseded: true, ownerLabel: null, ownerEntityUuid: null }] }));
    expect(m.container.textContent).toContain('Not in the latest notes');
  });
});

describe('your notes and the transcript', () => {
  it('fetches the transcript only when opened and shows it as plain text', async () => {
    await render();
    A.getMeetingTranscript.mockResolvedValue({ transcript: '**Others:** <img src=x onerror=alert(1)> hello\n**You:** hi' });
    expect(A.getMeetingTranscript).not.toHaveBeenCalled();
    await click(byText(m.container, 'button', /Transcript/));
    await flush(3);
    expect(A.getMeetingTranscript).toHaveBeenCalledWith('rec-1');
    expect(m.container.querySelector('img')).toBeNull();
    expect(m.container.textContent).toContain('<img src=x onerror=alert(1)> hello');
    expect(m.container.textContent).toContain('Them');
  });

  it('says so when no transcript was kept', async () => {
    await render(base({ hasTranscript: false }));
    expect(m.container.textContent).toContain('No transcript was kept for this meeting.');
  });

  it('your notes are rendered untrusted too', async () => {
    await render(base({ userNotes: '![x](https://evil.example/a.png) pricing' }));
    await click(byText(m.container, 'button', /Your notes/));
    expect(m.container.querySelector('img')).toBeNull();
    expect(m.container.textContent).toContain('pricing');
  });
});

describe('states', () => {
  it('writing: shows the sentence, no side column', async () => {
    await render(base({ summaryMarkdown: null, receipt: { status: 'running' } }));
    expect(m.container.textContent).toContain('Writing your notes…');
    expect(m.container.textContent).not.toContain('To-dos');
  });

  it('not written: says what is saved and offers one primary', async () => {
    await render(base({ summaryMarkdown: null, receipt: { status: 'failed' } }));
    expect(m.container.textContent).toContain('The notes could not be written.');
    expect(m.container.textContent).toContain('Your recording, transcript and typed notes are saved.');
    expect(byText(m.container, 'button', 'Write the notes')).toBeTruthy();
  });

  it('local model did not answer', async () => {
    await render(base({ summaryMarkdown: null, receipt: { status: 'failed', privacyRoute: 'local_unreachable' } }));
    expect(m.container.textContent).toContain('The model on this Mac did not answer.');
    expect(m.container.textContent).toContain('Nothing was sent anywhere.');
  });

  it('a service without the routes (405) or a deleted meeting (404) degrades plainly', async () => {
    await render(httpError(405));
    expect(m.container.textContent).toContain('Meetings need a newer version of Permagent.');
    m.unmount();
    await render(httpError(404));
    expect(m.container.textContent).toContain('This meeting was deleted.');
  });

  it('a failed load offers Try again', async () => {
    await render(httpError(500));
    expect(m.container.textContent).toContain('Could not load this meeting.');
    A.getMeeting.mockResolvedValue(base());
    await click(byText(m.container, 'button', 'Try again'));
    await flush(3);
    expect(m.container.textContent).toContain('Acme renewal sync');
  });

  it('rename in place sends the new title', async () => {
    await render();
    A.renameMeeting.mockResolvedValue({});
    await click(byLabel(document.body, 'More'));
    await click(byText(document.body, '[role="menuitem"]', 'Rename…'));
    const field = m.container.querySelector('input[aria-label="Meeting title"]') as HTMLInputElement;
    await type(field, 'Renewal call');
    await key(field, 'Enter');
    await flush(2);
    expect(A.renameMeeting).toHaveBeenCalledWith('rec-1', 'Renewal call');
  });

  it('Esc goes back to the library', async () => {
    await render();
    await key(document, 'Escape');
    expect(back).toHaveBeenCalled();
  });

  it('Delete meeting… asks first with the spec wording, deletes with the id confirmed, then goes back', async () => {
    await render();
    A.deleteMeeting.mockResolvedValue({ deleted: true });
    await click(byLabel(document.body, 'More'));
    await click(byText(document.body, '[role="menuitem"]', 'Delete meeting…'));
    expect(document.body.textContent).toContain('Delete this meeting?');
    expect(document.body.textContent).toContain('The notes and transcript are removed, here and on the pages of the people in it. To-dos already on a board stay there.');
    expect(document.body.textContent).not.toContain('recording');
    expect(A.deleteMeeting).not.toHaveBeenCalled();
    await click(byText(document.body, 'button', 'Delete meeting'));
    await flush(3);
    expect(A.deleteMeeting).toHaveBeenCalledWith('rec-1');
    expect(back).toHaveBeenCalled();
  });

  it('a delete refused while the notes are being written says so and stays', async () => {
    await render();
    A.deleteMeeting.mockRejectedValue(httpError(409));
    await click(byLabel(document.body, 'More'));
    await click(byText(document.body, '[role="menuitem"]', 'Delete meeting…'));
    await click(byText(document.body, 'button', 'Delete meeting'));
    await flush(3);
    expect(document.body.textContent).toContain('still being written');
    expect(back).not.toHaveBeenCalled();
  });
});

describe('typed-in people: link, add, remove', () => {
  it('linking a typed-in name confirms THAT row with the picked person, never a list write, and leaves no popover behind', async () => {
    await render();
    A.searchPeople.mockResolvedValue([{ entity_uuid: 'e-sam', display_name: 'Sam Jones', role: 'CFO', company: 'Acme' }]);
    A.confirmMeetingAttendee.mockResolvedValue(base({ attendees: [
      { id: 'a1', displayName: 'Dana Whitfield', entityUuid: 'e-dana', matchKind: 'manual', confirmed: true },
      { id: 'a3', displayName: 'Sam Jones', entityUuid: 'e-sam', matchKind: 'manual', confirmed: true },
    ] }));
    await click(byLabel(m.container, 'Sam, typed in, not in your contacts'));
    await click(byText(document.body, 'button', 'Link to someone…'));
    const field = document.querySelector('[data-popover] input[type="search"]') as HTMLInputElement;
    vi.useFakeTimers();
    await type(field, 'sam');
    await act(async () => { await vi.advanceTimersByTimeAsync(300); });
    vi.useRealTimers();
    await flush(3);
    await click(byText(document.body, 'button', /Sam Jones/));
    await flush(3);
    expect(A.confirmMeetingAttendee).toHaveBeenCalledWith('rec-1', 'a3', 'e-sam');
    expect(A.setMeetingAttendees).not.toHaveBeenCalled();
    expect(byLabel(m.container, 'Sam Jones, in your contacts')).toBeTruthy();
    // No stale "not in your contacts" popover with a Remove button is left on screen.
    expect(document.body.textContent).not.toContain('is not in your contacts');
    expect(byText(document.body, 'button', 'Remove')).toBeUndefined();
  });

  it('removing a typed-in name calls the delete route, and a refused removal says so', async () => {
    await render();
    A.removeMeetingAttendee.mockResolvedValue({ ok: true });
    await click(byLabel(m.container, 'Sam, typed in, not in your contacts'));
    await click(byText(document.body, 'button', 'Remove'));
    await flush(3);
    expect(A.removeMeetingAttendee).toHaveBeenCalledWith('rec-1', 'a3');
    A.removeMeetingAttendee.mockRejectedValue(httpError(500));
    await click(byLabel(m.container, 'Sam, typed in, not in your contacts'));
    await click(byText(document.body, 'button', 'Remove'));
    await flush(3);
    expect(m.container.textContent).toContain('Could not remove that person. Nothing was changed.');
  });

  it('adding by name uses the add-one route, and falls back to the list write (keeping each row\'s source)', async () => {
    await render(base({ attendees: [{ id: 'a1', displayName: 'Dana Whitfield', entityUuid: 'e-dana', matchKind: 'manual', confirmed: true, source: 'calendar' }] }));
    A.searchPeople.mockResolvedValue([]);
    A.addMeetingAttendee.mockRejectedValue(httpError(404)); // a plain-text 404: an older service without the route
    A.setMeetingAttendees.mockResolvedValue(undefined);
    await click(byLabel(m.container, 'Add a person'));
    vi.useFakeTimers();
    await type(document.querySelector('[data-popover] input[type="search"]') as HTMLInputElement, 'Pat');
    await act(async () => { await vi.advanceTimersByTimeAsync(300); });
    vi.useRealTimers();
    await flush(3);
    await click(byText(document.body, 'button', 'Add "Pat" as a new name'));
    await flush(3);
    expect(A.addMeetingAttendee).toHaveBeenCalledWith('rec-1', { displayName: 'Pat' });
    expect(A.setMeetingAttendees.mock.calls[0]![1]).toEqual([
      { displayName: 'Dana Whitfield', source: 'calendar', entityUuid: 'e-dana' },
      { displayName: 'Pat', source: 'manual' },
    ]);
  });

  it('the unnamed suggestion offers Link, and its x says "not in my contacts"', async () => {
    await render(base({ attendees: [{ id: 'a2', displayName: 'Marcus', matchKind: 'name_suggestion', suggestedEntityUuid: 'e-marcus', suggestedDisplayName: null, confirmed: false }] }));
    expect(byLabel(m.container, 'Link Marcus to someone in your contacts')).toBeTruthy();
    expect(byLabel(m.container, 'Marcus is not in my contacts')).toBeTruthy();
  });
});

describe('the other version, and unsaved words', () => {
  const startEdit = async () => { await key(document, 'e', { metaKey: true }); await flush(1); return m.container.querySelector('textarea[aria-label="Edit the notes"]') as HTMLTextAreaElement; };

  it('a conflict shows the other version beside the draft before anything is chosen', async () => {
    await render();
    A.updateMeetingSummary.mockRejectedValueOnce(httpError(409));
    await type(await startEdit(), 'my words');
    await click(byText(m.container, 'button', 'Save'));
    await flush(3);
    A.getMeeting.mockResolvedValue(base({ summaryMarkdown: 'THEIR WORDS', updatedAt: 'tok#9' }));
    await click(byText(m.container, 'button', 'Show the other version'));
    await flush(3);
    const other = m.container.querySelector('section[aria-label="The other version"]')!;
    expect(other.textContent).toContain('The other version');
    expect(other.textContent).toContain('THEIR WORDS');
    expect((m.container.querySelector('textarea') as HTMLTextAreaElement).value).toBe('my words'); // draft still there
    expect(A.updateMeetingSummary).toHaveBeenCalledTimes(1); // nothing written yet
    expect(byText(m.container, 'button', 'Keep mine')).toBeTruthy();
    expect(byText(m.container, 'button', 'Use the other one')).toBeTruthy();
  });

  it('Back with a dirty draft asks first and does not leave', async () => {
    await render();
    await type(await startEdit(), 'dirty');
    await click(byText(m.container, 'button', 'Meetings'));
    expect(back).not.toHaveBeenCalled();
    expect(m.container.textContent).toContain('Discard your changes?');
  });

  it('a to-do title, a follow-up name and a person are guarded the same way', async () => {
    await render();
    await type(await startEdit(), 'dirty');
    await click(byText(m.container, 'button', 'Send the revised quote'));
    expect(m.container.textContent).toContain('Discard your changes?');
    await click(byText(m.container, 'button', 'Keep editing'));
    await click(byLabel(m.container, 'Dana Whitfield, in your contacts'));
    await click(byText(document.body, 'button', 'Open page'));
    expect(m.container.textContent).toContain('Discard your changes?');
  });

  it('leaving with unsaved words parks them, and they are offered back on return with their base token', async () => {
    await render();
    await type(await startEdit(), 'parked words');
    m.unmount();
    await render();
    expect(m.container.textContent).toContain('You have an unsaved draft of these notes.');
    await click(byText(m.container, 'button', 'Continue editing'));
    expect((m.container.querySelector('textarea') as HTMLTextAreaElement).value).toBe('parked words');
    A.updateMeetingSummary.mockResolvedValue({});
    await click(byText(m.container, 'button', 'Save'));
    await flush(3);
    // The restored draft keeps the token it was written against.
    expect(A.updateMeetingSummary).toHaveBeenCalledWith('rec-1', 'parked words', '2026-11-18T14:40:00.000Z#1');
  });

  it('a draft that is discarded or saved is not offered again', async () => {
    await render();
    await type(await startEdit(), 'gone');
    m.unmount();
    await render();
    await click(byText(m.container, 'button', 'Discard it'));
    m.unmount();
    await render();
    expect(m.container.textContent).not.toContain('unsaved draft');
  });

  it('Ctrl+E does not start an edit (it is end-of-line in a text field)', async () => {
    await render();
    await key(document, 'e', { ctrlKey: true });
    expect(m.container.querySelector('textarea')).toBeNull();
  });
});

describe('rename, the delete dialog, and the stall', () => {
  it('a rename takes the new version token so the next edit is not a self-inflicted conflict', async () => {
    await render();
    A.renameMeeting.mockResolvedValue(base({ title: 'Renewal call', updatedAt: '2026-11-18T14:42:00.000Z#2' }));
    await click(byLabel(document.body, 'More'));
    await click(byText(document.body, '[role="menuitem"]', 'Rename…'));
    const field = m.container.querySelector('input[aria-label="Meeting title"]') as HTMLInputElement;
    expect(field.maxLength).toBe(200);
    await type(field, 'Renewal call');
    await key(field, 'Enter');
    await flush(3);
    A.updateMeetingSummary.mockResolvedValue({});
    await key(document, 'e', { metaKey: true });
    await flush(1);
    await type(m.container.querySelector('textarea') as HTMLTextAreaElement, 'x');
    await click(byText(m.container, 'button', 'Save'));
    await flush(3);
    expect(A.updateMeetingSummary).toHaveBeenCalledWith('rec-1', 'x', '2026-11-18T14:42:00.000Z#2');
  });

  it('Esc in the delete dialog closes the dialog and stays on the meeting', async () => {
    await render();
    await click(byLabel(document.body, 'More'));
    await click(byText(document.body, '[role="menuitem"]', 'Delete meeting…'));
    await key(document, 'Escape');
    expect(back).not.toHaveBeenCalled();
  });

  it('stores still "pending" are not an error: the delete counts as done', async () => {
    await render();
    A.deleteMeeting.mockResolvedValue({ deleted: true, removed: { meeting: true, audio: 'unavailable' }, pending: ['audio'], failed: [] });
    await click(byLabel(document.body, 'More'));
    await click(byText(document.body, '[role="menuitem"]', 'Delete meeting…'));
    await click(byText(document.body, 'button', 'Delete meeting'));
    await flush(3);
    expect(back).toHaveBeenCalled();
    // ...but it does not claim every copy is gone.
    expect(toastMock).toHaveBeenCalledWith('Meeting deleted', 'The notes are removed here. Some copies will be removed when Permagent can reach them.', undefined, { force: true });
  });

  it('a delete with nothing pending says nothing extra', async () => {
    await render();
    toastMock.mockClear();
    A.deleteMeeting.mockResolvedValue({ deleted: true, removed: { meeting: true }, pending: [], failed: [] });
    await click(byLabel(document.body, 'More'));
    await click(byText(document.body, '[role="menuitem"]', 'Delete meeting…'));
    await click(byText(document.body, 'button', 'Delete meeting'));
    await flush(3);
    expect(back).toHaveBeenCalled();
    expect(toastMock).not.toHaveBeenCalled();
  });

  it('a 500 (some rows already gone) says some parts could not be removed, and a repeat is allowed', async () => {
    await render();
    A.deleteMeeting.mockRejectedValueOnce(Object.assign(httpError(500), { body: { deleted: false } }));
    await click(byLabel(document.body, 'More'));
    await click(byText(document.body, '[role="menuitem"]', 'Delete meeting…'));
    await click(byText(document.body, 'button', 'Delete meeting'));
    await flush(3);
    expect(document.body.textContent).toContain('Some parts could not be removed. Try again.');
    expect(back).not.toHaveBeenCalled();
    A.deleteMeeting.mockResolvedValue({ deleted: true });
    await act(async () => { await new Promise(r => setTimeout(r, 2500)); }); // the button's own failure flash
    await click(byText(document.body, 'button', 'Delete meeting'));
    await flush(3);
    expect(back).toHaveBeenCalled();
  });

  it('a delete that left parts behind keeps the page and says so; a plain failure shows no raw server text', async () => {
    await render();
    A.deleteMeeting.mockResolvedValueOnce({ deleted: true, failed: [{ store: 'record' }] });
    await click(byLabel(document.body, 'More'));
    await click(byText(document.body, '[role="menuitem"]', 'Delete meeting…'));
    await click(byText(document.body, 'button', 'Delete meeting'));
    await flush(3);
    expect(document.body.textContent).toContain('Some parts could not be removed. Try again.');
    expect(back).not.toHaveBeenCalled();
    A.deleteMeeting.mockRejectedValueOnce(Object.assign(new Error('SQLITE_BUSY: database is locked'), { status: 500 }));
    await click(byText(document.body, 'button', 'Delete meeting'));
    await flush(3);
    expect(document.body.textContent).not.toContain('SQLITE');
    expect(document.body.textContent).toContain('Could not delete the meeting');
  });

  it('More is there when the notes were never written (rename, delete), with Edit and Copy off', async () => {
    await render(base({ summaryMarkdown: null, receipt: { status: 'failed' } }));
    await click(byLabel(document.body, 'More'));
    expect(byText(document.body, '[role="menuitem"]', 'Rename…')).toBeTruthy();
    expect(byText(document.body, '[role="menuitem"]', 'Delete meeting…')).toBeTruthy();
    expect(byText(document.body, '[role="menuitem"]', /Edit notes/)?.getAttribute('aria-disabled')).toBe('true');
  });

  it('Your notes can be closed when it opened by itself, and Transcript opens by default when the notes were not written', async () => {
    await render(base({ summaryMarkdown: null, receipt: { status: 'failed' } }));
    const row = byText(m.container, 'button', /Your notes/)!;
    expect(row.getAttribute('aria-expanded')).toBe('true');
    await click(row);
    expect(byText(m.container, 'button', /Your notes/)!.getAttribute('aria-expanded')).toBe('false');
    expect(byText(m.container, 'button', /Transcript/)!.getAttribute('aria-expanded')).toBe('true');
  });

  it('a stalled Write again keeps polling slowly and offers Check again, and the header button is not stuck', async () => {
    vi.useFakeTimers();
    await render();
    A.regenerateMeeting.mockResolvedValue({ status: 'running' });
    A.getMeetingTriage.mockResolvedValue({ status: 'running' });
    await click(byText(document.body, 'button', 'Write again'));
    await flush(1);
    await click(byText(document.querySelector('[data-popover]') as HTMLElement, 'button', 'Write again'));
    await flush(2);
    for (let i = 0; i < 95; i++) await act(async () => { await vi.advanceTimersByTimeAsync(2100); });
    expect(m.container.textContent).toContain('Still writing. This one is taking longer than usual.');
    expect(byText(m.container, 'button', 'Check again')).toBeTruthy();
    // It finishes later: the state ends by itself.
    A.getMeetingTriage.mockResolvedValue({ status: 'completed' });
    // The slow poll fires within 15 s; the line is on screen for a few seconds after it, so look each second.
    let seen = false;
    for (let i = 0; i < 16 && !seen; i++) {
      await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
      seen = (m.container.textContent ?? '').includes('Written again.');
    }
    expect(seen).toBe(true);
    expect(byText(m.container, 'button', 'Check again')).toBeUndefined();
    expect(byText(m.container, 'button', 'Write again')).toBeTruthy();
  });
});

describe('one column', () => {
  const realRO = (globalThis as { ResizeObserver?: unknown }).ResizeObserver;
  beforeEach(() => {
    (globalThis as { ResizeObserver?: unknown }).ResizeObserver = class {
      constructor(private cb: (e: unknown[]) => void) {}
      observe() { this.cb([{ contentRect: { width: 700 } }]); }
      disconnect() {}
    };
  });
  afterEach(() => { (globalThis as { ResizeObserver?: unknown }).ResizeObserver = realRO; });

  it('puts the to-dos after the first section and before the rest, the caption, Your notes and Transcript', async () => {
    await render(base({ summaryMarkdown: '## Decided\n\n- Renew.\n\n## What was discussed\n\n- Seats.' }));
    const text = m.container.textContent!;
    const at = (s: string) => text.indexOf(s);
    expect(at('Decided')).toBeLessThan(at('To-dos'));
    expect(at('To-dos')).toBeLessThan(at('Follow-ups'));
    expect(at('Follow-ups')).toBeLessThan(at('What was discussed'));
    expect(at('What was discussed')).toBeLessThan(at('Written by your cloud model'));
    expect(at('Written by your cloud model')).toBeLessThan(at('Your notes'));
    expect(at('Your notes')).toBeLessThan(at('Transcript'));
  });
});

describe('the title while loading', () => {
  it('shows the real title at once when it is known', async () => {
    A.getMeeting.mockReset().mockReturnValue(new Promise(() => {}));
    m = await mount(<MeetingPage meetingId="rec-1" onBack={back} initialTitle="Acme renewal sync" />);
    expect(m.container.querySelector('h1')?.textContent).toBe('Acme renewal sync');
  });
});

describe('leaving and editing with a draft', () => {
  const startEdit = async () => { await key(document, 'e', { metaKey: true }); await flush(1); return m.container.querySelector('textarea[aria-label="Edit the notes"]') as HTMLTextAreaElement; };

  it('clicking Back twice does NOT discard the draft: only the Discard button does', async () => {
    await render();
    await type(await startEdit(), 'precious words');
    await click(byText(m.container, 'button', 'Meetings'));
    await click(byText(m.container, 'button', 'Meetings')); // a double-click
    expect(back).not.toHaveBeenCalled();
    expect((m.container.querySelector('textarea') as HTMLTextAreaElement).value).toBe('precious words');
    expect(m.container.textContent).toContain('Discard your changes?');
    m.unmount();
    await render();
    expect(m.container.textContent).toContain('You have an unsaved draft of these notes.'); // still parked
  });

  it('Edit notes while a draft is offered opens THAT draft and forgets nothing; it is still offered after leaving', async () => {
    await render();
    await type(await startEdit(), 'first draft');
    m.unmount();
    await render();
    expect(m.container.textContent).toContain('You have an unsaved draft of these notes.');
    const ta = await startEdit(); // ⌘E, not "Continue editing"
    expect(ta.value).toBe('first draft');
    m.unmount(); // leave again without saving or discarding
    await render();
    expect(m.container.textContent).toContain('You have an unsaved draft of these notes.');
  });

  it('a refresh that finds the meeting gone shows the deleted state; a save after that says so', async () => {
    await render();
    A.updateMeetingSummary.mockRejectedValue(httpError(404));
    await type(await startEdit(), 'words');
    await click(byText(m.container, 'button', 'Save'));
    await flush(3);
    expect(m.container.textContent).toContain('This meeting was deleted elsewhere. Your draft is still here.');
  });
});

describe('narrow layout: the transcript is fetched lazily, once', () => {
  const realRO = (globalThis as { ResizeObserver?: unknown }).ResizeObserver;
  beforeEach(() => {
    (globalThis as { ResizeObserver?: unknown }).ResizeObserver = class {
      constructor(private cb: (e: unknown[]) => void) {}
      observe() { this.cb([{ contentRect: { width: 700 } }]); }
      disconnect() {}
    };
  });
  afterEach(() => { (globalThis as { ResizeObserver?: unknown }).ResizeObserver = realRO; });

  it('fetches once on first open, keeps it across close and reopen', async () => {
    await render();
    A.getMeetingTranscript.mockResolvedValue({ transcript: '**You:** hi there' });
    expect(A.getMeetingTranscript).not.toHaveBeenCalled();
    expect(document.getElementById('ms-transcript')).toBeNull();
    const btn = () => byText(m.container, 'button', /Transcript/)!;
    await click(btn());
    await flush(3);
    await act(async () => { await new Promise(r => setTimeout(r, 400)); });
    expect(A.getMeetingTranscript).toHaveBeenCalledTimes(1);
    expect(m.container.textContent).toContain('hi there');
    await click(btn());
    await act(async () => { await new Promise(r => setTimeout(r, 400)); });
    const el = document.getElementById('ms-transcript')!;
    expect(el).not.toBeNull();
    expect(el.getAttribute('aria-hidden')).toBe('true');
    expect(el.hasAttribute('inert')).toBe(true);
    await click(btn());
    await flush(3);
    await act(async () => { await new Promise(r => setTimeout(r, 400)); });
    expect(A.getMeetingTranscript).toHaveBeenCalledTimes(1);
    expect(m.container.textContent).toContain('hi there');
  });
});
