/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from 'vitest';


const setCardDone = vi.hoisted(() => vi.fn());
vi.mock('../../lib/api', () => ({ api: { setCardDone }, apiFetch: vi.fn(), getApiBaseUrl: vi.fn(() => 'http://localhost:1234') }));
import { PersonMeetingsList } from './PersonMeetings';
import { useCommandCenter } from '../../lib/store';
import type { PersonMeeting } from '../projects/types';
import { byLabel, byText, click, flush, httpError, mount, type Mounted } from './testUtils';

const now = new Date(2026, 10, 18, 15, 0);
const at = (y: number, mo: number, d: number) => new Date(y, mo - 1, d, 10).toISOString();
const row = (over: Partial<PersonMeeting>): PersonMeeting => ({
  id: 'r', entity_uuid: 'e', title: 'Meeting', starts_at: at(2026, 11, 18), ends_at: null, notes: '', calendar_synced: false,
  project_id: null, follow_up_at: null, follow_up_note: '', follow_up_done: false, calendar_uid: null, created_at: 't', updated_at: 't', ...over,
});

let m: Mounted;
afterEach(() => { m?.unmount(); document.body.innerHTML = ''; });
const render = async (rows: PersonMeeting[], onDone = vi.fn().mockResolvedValue(undefined)) => {
  m = await mount(<PersonMeetingsList rows={rows} firstName="Dana" onFollowUpDone={onDone} now={now} />);
  await flush(2);
  return onDone;
};

describe('the person page meetings', () => {
  it('says when you last met, and what is open between you, with the meeting it came from', async () => {
    await render([
      row({ id: 'a', meeting_id: 'rec-a', title: 'Acme renewal sync', notes: 'Wants the renewal signed before the holidays.', follow_up_note: 'Send the quote', follow_up_at: at(2026, 11, 20) }),
      row({ id: 'b', title: 'Old chat', starts_at: at(2026, 3, 2) }),
    ]);
    const t = m.container.textContent!;
    expect(t).toContain('Last met today. 2 meetings since March.');
    expect(t).toContain('Open with Dana');
    expect(t).toContain('You owe');
    expect(t).toContain('Send the quote');
    expect(t).toContain('Fri 20 Nov');
    expect(t).toContain('from Acme renewal sync');
    expect(t).toContain('Wants the renewal signed before the holidays.');
    expect(t).not.toMatch(/iCal|Calendar|Dana owes/);
    expect(byText(m.container, 'button', 'Done')).toBeUndefined();
  });

  it('ticking is a checkbox that calls the follow-up write and keeps the row, struck through', async () => {
    const onDone = await render([row({ id: 'a', follow_up_note: 'Send the quote', follow_up_at: at(2026, 11, 20) })]);
    await click(byLabel(m.container, 'Done: Send the quote'));
    await flush(2);
    expect(onDone).toHaveBeenCalledWith(expect.objectContaining({ id: 'a' }), true);
    expect(byLabel(m.container, 'Done: Send the quote')?.getAttribute('aria-checked')).toBe('true');
  });

  it('a failed tick goes back', async () => {
    const onDone = vi.fn().mockRejectedValue(httpError(500));
    await render([row({ id: 'a', follow_up_note: 'Send the quote', follow_up_at: at(2026, 11, 20) })], onDone);
    await click(byLabel(m.container, 'Done: Send the quote'));
    await flush(3);
    expect(byLabel(m.container, 'Done: Send the quote')?.getAttribute('aria-checked')).toBe('false');
  });

  it('an overdue date reads "Was due", and done items hide behind Show done', async () => {
    await render([
      row({ id: 'a', follow_up_note: 'Late one', follow_up_at: at(2026, 11, 13) }),
      row({ id: 'b', follow_up_note: 'Finished', follow_up_at: at(2026, 11, 12), follow_up_done: true }),
    ]);
    expect(m.container.textContent).toContain('Was due Fri 13 Nov');
    expect(m.container.textContent).not.toContain('Finished');
    await click(byText(m.container, 'button', 'Show 1 done'));
    expect(m.container.textContent).toContain('Finished');
  });

  it('opens the meeting from its title; a hand-logged one is not a link; attended with nothing attributed', async () => {
    useCommandCenter.setState({ activeMeeting: null });
    await render([
      row({ id: 'a', meeting_id: 'rec-a', note_id: 'n-a', title: 'Recorded one', notes: '' }),
      row({ id: 'b', title: 'Coffee', starts_at: at(2026, 11, 10), notes: 'typed notes' }),
    ]);
    expect(m.container.textContent).toContain('Attended.');
    expect(byText(m.container, 'button', 'Coffee')).toBeUndefined();
    await click(byText(m.container, 'button', 'Recorded one'));
    expect(useCommandCenter.getState().activeMeeting).toEqual({ meetingId: 'rec-a', noteId: 'n-a', title: 'Recorded one' });
  });

  it('opening a meeting closes a person panel docked over the app, so it never covers the page', async () => {
    useCommandCenter.setState({ activeMeeting: null, personDetail: { projectId: 'p1', person: { entity_uuid: 'e' } as never, association: null } });
    await render([row({ id: 'a', meeting_id: 'rec-a', title: 'Recorded one' })]);
    await click(byText(m.container, 'button', 'Recorded one'));
    expect(useCommandCenter.getState().personDetail).toBeNull();
    expect(useCommandCenter.getState().activeMeeting?.meetingId).toBe('rec-a');
  });

  it('dates today\'s meeting "Today"', async () => {
    await render([row({ id: 'a', title: 'Now', starts_at: now.toISOString() })]);
    expect(m.container.textContent).toContain('Today');
    expect(m.container.textContent).not.toContain('Wed 18 Nov');
  });

  it('shows three meetings, then the rest on request; long notes expand with More', async () => {
    const long = 'word '.repeat(80);
    const rows = [1, 2, 3, 4, 5].map(i => row({ id: `r${i}`, title: `Meeting ${i}`, starts_at: at(2026, 11, 18 - i), notes: i === 1 ? long : '' }));
    await render(rows);
    expect(m.container.textContent).toContain('Meeting 3');
    expect(m.container.textContent).not.toContain('Meeting 4');
    expect(byText(m.container, 'button', 'More')).toBeTruthy();
    await click(byText(m.container, 'button', 'Show 2 earlier meetings'));
    expect(m.container.textContent).toContain('Meeting 5');
  });

  it('renders the notes as untrusted text', async () => {
    await render([row({ id: 'a', notes: '![x](https://evil.example/a.png) [j](javascript:alert(1)) ok' })]);
    expect(m.container.querySelector('img')).toBeNull();
    expect([...m.container.querySelectorAll('a')].some(a => a.getAttribute('href')?.startsWith('javascript:'))).toBe(false);
  });

  it('lists what the person owes you and ticks it by moving the card', async () => {
    setCardDone.mockResolvedValue(undefined);
    m = await mount(<PersonMeetingsList rows={[row({ id: 'a' })]} firstName="Dana" onFollowUpDone={vi.fn()} now={now}
      owed={[{ id: 'c1', title: 'Share seat usage', projectId: 'p1', columnName: 'To do', due: at(2026, 11, 23), meetingId: 'rec-a', meetingTitle: 'Acme renewal sync' }]} />);
    await flush(2);
    expect(m.container.textContent).toContain('Dana owes');
    expect(m.container.textContent).toContain('Share seat usage');
    expect(m.container.textContent).toContain('from Acme renewal sync');
    await click(byLabel(m.container, 'Done: Share seat usage'));
    await flush(2);
    expect(setCardDone).toHaveBeenCalledWith('p1', 'c1', true);
  });

  it('a failed tick on the person page says why beside the row, using the board\'s own sentence', async () => {
    setCardDone.mockRejectedValue(Object.assign(new Error('x'), { userMessage: 'This board has no Done column.' }));
    m = await mount(<PersonMeetingsList rows={[row({ id: 'a' })]} firstName="Dana" onFollowUpDone={vi.fn()} now={now}
      owed={[{ id: 'c1', title: 'Share seat usage', projectId: 'p1', due: null, meetingId: null, meetingTitle: null }]} />);
    await click(byLabel(m.container, 'Done: Share seat usage'));
    await flush(3);
    expect(m.container.textContent).toContain('This board has no Done column.');
    expect(byLabel(m.container, 'Done: Share seat usage')?.getAttribute('aria-checked')).toBe('false');
  });
});
