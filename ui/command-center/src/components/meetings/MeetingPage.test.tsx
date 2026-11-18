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
  removeMeetingAttendee: vi.fn(), setMeetingTodoDone: vi.fn(), setFollowUpDone: vi.fn(),
}));
const apiFetch = vi.hoisted(() => vi.fn());
vi.mock('../../lib/api', () => ({ api: A, apiFetch, getApiBaseUrl: vi.fn(() => 'http://localhost:1234') }));

import { MeetingPage, resetPeopleIndex } from './MeetingPage';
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
    { id: 'a2', displayName: 'Marcus', matchKind: 'name_suggestion', suggestedEntityUuid: 'e-marcus', confirmed: false },
    { id: 'a3', displayName: 'Sam', matchKind: 'unmatched', confirmed: false },
  ],
  cards: [
    { id: 'c1', title: 'Send the revised quote', status: 'open', ownerIsYou: true, due: '2026-11-20T12:00:00Z' },
    { id: 'c2', title: 'Share seat usage', status: 'open', ownerName: 'Dana Whitfield', ownerEntityUuid: 'e-dana' },
    { id: 'c3', title: 'Old idea', status: 'open', archived: true },
  ],
  people: [{ entityUuid: 'e-dana', displayName: 'Dana Whitfield', personMeetingId: 'pm1', followUp: { text: 'Send the quote', due: '2026-11-20T12:00:00Z', done: false } }],
  triage: { status: 'completed' },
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
  resetPeopleIndex();
  Object.values(A).forEach(f => f.mockReset());
  A.getMeetingTriage.mockResolvedValue({ status: 'completed' });
  A.setMeetingAttendees.mockResolvedValue({});
  A.confirmMeetingAttendee.mockResolvedValue({});
  apiFetch.mockReset().mockImplementation(async (url: string) => {
    if (url === '/api/people') return [{ entity_uuid: 'e-marcus', display_name: 'Marcus Lee', role: 'Procurement', company: 'Acme' }];
    return [];
  });
  back.mockReset();
  useCommandCenter.setState({ activeMeeting: null });
});
afterEach(() => { vi.useRealTimers(); m?.unmount(); document.body.innerHTML = ''; });

describe('people chips', () => {
  it('tells linked, suggested and typed-in apart, and never links a suggestion', async () => {
    await render();
    expect(byLabel(m.container, 'Dana Whitfield, in your contacts. Open their page')).toBeTruthy();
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

  it('Yes confirms with the suggested id, then reloads (the attendee id may change)', async () => {
    await render();
    A.getMeeting.mockResolvedValue(base({
      attendees: [
        { id: 'a1', displayName: 'Dana Whitfield', entityUuid: 'e-dana', matchKind: 'manual', confirmed: true },
        { id: 'a-new', displayName: 'Marcus Lee', entityUuid: 'e-marcus', matchKind: 'manual', confirmed: true },
      ],
    }));
    await click(byLabel(m.container, 'Yes, Marcus is Marcus Lee'));
    await flush(3);
    expect(A.confirmMeetingAttendee).toHaveBeenCalledWith('rec-1', 'a2', 'e-marcus');
    expect(byLabel(m.container, 'Marcus Lee, in your contacts. Open their page')).toBeTruthy();
    expect(m.container.textContent).toContain("Linked. Marcus's page now has this meeting.");
  });

  it('dismissing sends unlink for that entry only, and keeps linked people linked in the write', async () => {
    await render();
    await click(byLabel(m.container, 'No, Marcus is not Marcus Lee'));
    await flush(2);
    const list = A.setMeetingAttendees.mock.calls[0]![1];
    expect(list).toEqual([
      { displayName: 'Dana Whitfield', source: 'manual', entityUuid: 'e-dana' },
      { displayName: 'Marcus', source: 'manual', unlink: true },
      { displayName: 'Sam', source: 'manual' },
    ]);
  });

  it('unlinking a linked person sends unlink: true', async () => {
    await render();
    await click(byLabel(m.container, 'Unlink Dana Whitfield from this meeting'));
    await flush(2);
    expect(A.setMeetingAttendees.mock.calls[0]![1][0]).toEqual({ displayName: 'Dana Whitfield', source: 'manual', entityUuid: 'e-dana', unlink: true });
  });

  it('a failed confirm says nothing changed', async () => {
    await render();
    A.confirmMeetingAttendee.mockRejectedValue(httpError(500));
    await click(byLabel(m.container, 'Yes, Marcus is Marcus Lee'));
    await flush(3);
    expect(m.container.textContent).toContain('Could not link that person. Nothing was changed.');
  });

  it('without a resolvable name the suggestion reads "not linked" and offers no Yes', async () => {
    apiFetch.mockImplementation(async () => []);
    await render();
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
  it('shows owner and due, hides archived cards, and ticks through the to-do route', async () => {
    await render();
    expect(m.container.textContent).toContain('Send the revised quote');
    expect(m.container.textContent).toContain('You');
    expect(m.container.textContent).toContain('Fri 20 Nov');
    expect(m.container.textContent).toContain('No date');
    expect(m.container.textContent).not.toContain('Old idea');
    A.setMeetingTodoDone.mockResolvedValue({});
    await click(byLabel(m.container, 'Done: Send the revised quote'));
    await flush(2);
    expect(A.setMeetingTodoDone).toHaveBeenCalledWith('rec-1', 'c1', true);
    expect(byLabel(m.container, 'Done: Send the revised quote')?.getAttribute('aria-checked')).toBe('true');
  });

  it('a failed tick goes back and says so', async () => {
    await render();
    A.setMeetingTodoDone.mockRejectedValue(httpError(500));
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

  it('marks a superseded to-do as not in the latest notes', async () => {
    await render(base({ cards: [{ id: 'c9', title: 'Reworded', status: 'open', superseded: true }] }));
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
    await render(base({ summaryMarkdown: null, triage: { status: 'running' } }));
    expect(m.container.textContent).toContain('Writing your notes…');
    expect(m.container.textContent).not.toContain('To-dos');
  });

  it('not written: says what is saved and offers one primary', async () => {
    await render(base({ summaryMarkdown: null, triage: { status: 'failed' } }));
    expect(m.container.textContent).toContain('The notes could not be written.');
    expect(m.container.textContent).toContain('Your recording, transcript and typed notes are saved.');
    expect(byText(m.container, 'button', 'Write the notes')).toBeTruthy();
  });

  it('local model did not answer', async () => {
    await render(base({ summaryMarkdown: null, triage: { status: 'failed', privacyRoute: 'local_unreachable' } }));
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
});
