/**
 * @vitest-environment jsdom
 *
 * Ticking a to-do through the page, with the REAL client: it reads the board's
 * columns and cards and moves the card (PATCH columnId) exactly as the board does.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { MeetingPage } from './MeetingPage';
import { byLabel, click, flush, mount, type Mounted } from './testUtils';

const detail = {
  id: 'rec-1', projectId: 'p1', title: 'Sync', updatedAt: 't#1', summaryMarkdown: 'S', hasTranscript: false, attendees: [], people: [],
  receipt: { status: 'completed' },
  cards: [{ id: 'c1', title: 'Send the quote', status: 'open', ownerLabel: 'You', ownerEntityUuid: null, due: null }],
};
let m: Mounted;
let patches: { url: string; body: unknown }[] = [];
let columns: unknown[] = [];

const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } });

beforeEach(() => {
  patches = [];
  localStorage.setItem('permagent-daemon-token', 'test-token');
  vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url.endsWith('/api/meetings/rec-1')) return json(detail);
    if (url.endsWith('/api/projects/p1/columns')) return json(columns);
    if (url.endsWith('/api/projects/p1/cards') && !init?.method) return json([{ id: 'c1', columnId: 'todo' }]);
    if (url.endsWith('/api/projects/p1/cards/c1') && init?.method === 'PATCH') { patches.push({ url, body: JSON.parse(String(init.body)) }); return json({}); }
    return json([]);
  }));
});
afterEach(() => { m?.unmount(); document.body.innerHTML = ''; vi.unstubAllGlobals(); localStorage.clear(); });

describe('ticking a to-do on the page', () => {
  it('moves the card to the board\'s done column', async () => {
    columns = [{ id: 'todo', name: 'To do', position: 0 }, { id: 'x', name: 'Cancelled', position: 1 }, { id: 'done', name: 'Done', position: 2 }];
    m = await mount(<MeetingPage meetingId="rec-1" onBack={() => {}} />);
    await flush(6);
    await click(byLabel(m.container, 'Done: Send the quote'));
    await flush(6);
    expect(patches).toEqual([{ url: expect.stringContaining('/api/projects/p1/cards/c1'), body: { columnId: 'done' } }]);
    expect(byLabel(m.container, 'Done: Send the quote')?.getAttribute('aria-checked')).toBe('true');
  });

  it('says so beside the row, and un-ticks, when the board has no Done column', async () => {
    columns = [{ id: 'todo', name: 'To do', position: 0 }, { id: 'x', name: 'Cancelled', position: 1 }];
    m = await mount(<MeetingPage meetingId="rec-1" onBack={() => {}} />);
    await flush(6);
    await click(byLabel(m.container, 'Done: Send the quote'));
    await flush(6);
    expect(patches).toEqual([]);
    expect(m.container.textContent).toContain('This board has no Done column.');
    expect(byLabel(m.container, 'Done: Send the quote')?.getAttribute('aria-checked')).toBe('false');
  });
});
