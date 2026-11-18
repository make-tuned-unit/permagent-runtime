/** @vitest-environment jsdom */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const A = vi.hoisted(() => ({ listMeetings: vi.fn(), getMeeting: vi.fn(), getMeetingTriage: vi.fn(), getMeetingTranscript: vi.fn(), deleteMeeting: vi.fn() }));
vi.mock('../../lib/api', () => ({ api: A, apiFetch: vi.fn(), getApiBaseUrl: vi.fn(() => 'http://localhost:1234') }));

import { MeetingsView } from './MeetingsView';
import { useCommandCenter } from '../../lib/store';
import { byLabel, byText, click, flush, mount, type, type Mounted } from './testUtils';

let m: Mounted;
const row = { id: 'a', projectId: 'p1', projectName: 'Acme', title: 'Acme renewal sync', noteId: 'n1', occurredAt: new Date().toISOString(), startedAt: new Date().toISOString(), attendees: [], attendeeCount: 0, hasSummary: true, status: 'completed' };
beforeEach(() => {
  Object.values(A).forEach(f => f.mockReset());
  A.listMeetings.mockResolvedValue({ meetings: [row] });
  A.getMeeting.mockReturnValue(new Promise(() => {}));
  A.getMeetingTriage.mockResolvedValue({ status: 'completed' });
  useCommandCenter.setState({ activeMeeting: null, activePanel: 'meetings' });
});
afterEach(() => { m?.unmount(); document.body.innerHTML = ''; });

describe('MeetingsView', () => {
  it('keeps the library (its search) mounted while a page is open, and shows the real title at once', async () => {
    m = await mount(<MeetingsView />);
    await flush(4);
    await type(m.container.querySelector('input[type="search"]') as HTMLInputElement, 'acme');
    await click(byLabel(m.container, /^Acme renewal sync, /));
    await flush(2);
    expect(useCommandCenter.getState().activeMeeting).toMatchObject({ meetingId: 'a', title: 'Acme renewal sync' });
    expect(m.container.querySelector('[data-testid="meeting-page"] h1')?.textContent).toBe('Acme renewal sync'); // page, still loading
    expect((m.container.querySelector('[data-testid="meetings-library"]') as HTMLElement).closest('div[style*="display: none"]')).toBeTruthy();
    await click(byText(m.container, 'button', 'Meetings'));
    await flush(2);
    expect(useCommandCenter.getState().activeMeeting).toBeNull();
    expect((m.container.querySelector('input[type="search"]') as HTMLInputElement).value).toBe('acme'); // survived Back
  });

  it('a meeting deleted on its page is gone from the library when you go Back', async () => {
    A.getMeeting.mockReset().mockResolvedValue({ id: 'a', projectId: 'p1', title: 'Acme renewal sync', updatedAt: 't#1', summaryMarkdown: 'S', hasTranscript: false, attendees: [], cards: [], people: [], receipt: { status: 'completed' } });
    A.deleteMeeting.mockResolvedValue({ deleted: true });
    m = await mount(<MeetingsView />);
    await flush(4);
    await click(byLabel(m.container, /^Acme renewal sync, /));
    await flush(4);
    await click(byLabel(document.body, 'More'));
    await click(byText(document.body, '[role="menuitem"]', 'Delete meeting…'));
    await click(byText(document.body, 'button', 'Delete meeting'));
    await flush(4);
    expect(useCommandCenter.getState().activeMeeting).toBeNull();
    expect(m.container.textContent).not.toContain('Acme renewal sync');
  });
});
