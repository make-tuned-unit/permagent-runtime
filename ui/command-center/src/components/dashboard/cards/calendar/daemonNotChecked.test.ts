import { describe, expect, it, vi } from 'vitest';

const { apiFetch } = vi.hoisted(() => ({ apiFetch: vi.fn() }));
vi.mock('../../../../lib/api', () => ({ apiFetch }));

import { fetchDaemonRangeChecked } from './useCalendarEvents';

const NOW = new Date(2026, 11, 16, 12, 0, 0).getTime();
const DAY = { startMs: new Date(2026, 11, 16).getTime(), endMs: new Date(2026, 11, 17).getTime() };

describe('daemon calendar: empty day versus unchecked day', () => {
  it('treats a successful read with no events as a checked, empty day', async () => {
    apiFetch.mockResolvedValue({ cells: [], note: 'No events today' });
    expect(await fetchDaemonRangeChecked(DAY, NOW)).toEqual({ events: [], notChecked: null });
    apiFetch.mockResolvedValue({ cells: [], note: 'No events today (as of 9:00 AM)' });
    expect((await fetchDaemonRangeChecked(DAY, NOW)).notChecked).toBeNull();
  });

  it.each([
    'Reading Calendar...',
    "Today's calendar has not been read yet",
    'Calendar has not answered; it may be waiting for access',
  ])('reports "%s" as not checked, with the reason', async (note) => {
    apiFetch.mockResolvedValue({ cells: [], note });
    expect(await fetchDaemonRangeChecked(DAY, NOW)).toEqual({ events: [], notChecked: note });
  });
});
