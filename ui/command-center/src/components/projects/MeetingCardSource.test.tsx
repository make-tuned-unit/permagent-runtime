/** @vitest-environment jsdom */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const getMeeting = vi.hoisted(() => vi.fn());
vi.mock('../../lib/api', () => ({ api: { getMeeting }, apiFetch: vi.fn(), getApiBaseUrl: vi.fn(() => 'http://localhost:1234') }));

import { MeetingCardSource } from './MeetingCardSource';
import { useCommandCenter } from '../../lib/store';
import { byText, click, flush, httpError, mount, type Mounted } from '../meetings/testUtils';

let m: Mounted;
const onNavigate = vi.fn();
const meta = { source: 'meeting_triage', source_note_id: 'n1', source_recording_id: 'rec-1', source_triage_id: 't1' };
beforeEach(() => {
  getMeeting.mockReset(); onNavigate.mockReset();
  useCommandCenter.setState({ activeMeeting: null, activePanel: 'chat' });
});
afterEach(() => { m?.unmount(); document.body.innerHTML = ''; });
const render = async (metadata: Record<string, unknown> = meta) => {
  m = await mount(<MeetingCardSource projectId="p1" metadata={metadata} onNavigate={onNavigate} />);
  await flush(3);
};

describe('MeetingCardSource', () => {
  it('is one line naming the meeting and the day, with no machinery words and no buttons but the line itself', async () => {
    getMeeting.mockResolvedValue({ id: 'rec-1', title: 'Acme renewal sync', startedAt: new Date().toISOString(), updatedAt: 't' });
    await render();
    expect(m.container.textContent).toBe('From Acme renewal sync, Today');
    expect(m.container.textContent).not.toMatch(/triage|orchestrator|source meeting|refresh/i);
    expect(m.container.querySelectorAll('button')).toHaveLength(1);
  });

  it('opens the meeting page through openMeeting', async () => {
    getMeeting.mockResolvedValue({ id: 'rec-1', title: 'Acme renewal sync', startedAt: null, updatedAt: 't' });
    await render();
    await click(byText(m.container, 'button', 'From Acme renewal sync'));
    expect(useCommandCenter.getState().activeMeeting).toEqual({ meetingId: 'rec-1', noteId: 'n1', title: 'Acme renewal sync' });
    expect(onNavigate).toHaveBeenCalled();
  });

  it('without the meetings route it still opens the source note in its project', async () => {
    getMeeting.mockRejectedValue(httpError(404));
    const focus = vi.fn();
    useCommandCenter.setState({ focusProjectNote: focus });
    await render();
    await click(byText(m.container, 'button', 'From a meeting'));
    expect(focus).toHaveBeenCalledWith('p1', 'n1');
    expect(useCommandCenter.getState().activeMeeting).toBeNull();
  });

  it('shows nothing when the card has no meeting reference', async () => {
    await render({ source: 'meeting_triage' });
    expect(m.container.textContent).toBe('');
    expect(getMeeting).not.toHaveBeenCalled();
  });
});
