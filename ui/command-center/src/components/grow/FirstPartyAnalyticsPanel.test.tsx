/**
 * @vitest-environment jsdom
 *
 * Loading and failure must never read as "no data": the owner saw
 * "No first-party data yet." while the stats request was still running.
 */
import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

const { apiFetch } = vi.hoisted(() => ({ apiFetch: vi.fn() }));
vi.mock('../../lib/api', () => ({ apiFetch, getApiBaseUrl: vi.fn(() => 'http://localhost:1234') }));

import { FirstPartyAnalyticsPanel } from './FirstPartyAnalyticsPanel';
import { getThemedColors } from '../../styles/tokens';
import type { FirstPartyStats } from './growTypes';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
const colors = getThemedColors();
const NONE = 'No first-party data yet.';

let container: HTMLDivElement;
let root: Root;
beforeEach(() => {
  apiFetch.mockReset();
  apiFetch.mockImplementation(() => Promise.resolve({ enabled: false }));
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

async function render(stats: FirstPartyStats | null, statsState: 'loading' | 'ready' | 'error', onRefresh = vi.fn()) {
  await act(async () => {
    root.render(
      <FirstPartyAnalyticsPanel colors={colors} projectId="p1" stats={stats} statsState={statsState} onRefresh={onRefresh} />,
    );
  });
  return onRefresh;
}

const empty = { enabled: false, receiving: false, periodDays: 30, pageviews: 0, deviceSignatures: 0, sessions: 0, byDay: [] } as unknown as FirstPartyStats;

describe('FirstPartyAnalyticsPanel - loading is not empty', () => {
  it('shows a loading state, not "no data", while the first stats request is pending', async () => {
    await render(null, 'loading');
    expect(container.textContent).not.toContain(NONE);
    expect(container.textContent).toContain('Loading analytics');
  });

  it('says it could not load, with Retry, after a failure', async () => {
    const onRefresh = await render(null, 'error');
    expect(container.textContent).not.toContain(NONE);
    expect(container.textContent).toContain("Couldn't load first-party analytics");
    const retry = Array.from(container.querySelectorAll('button')).find((b) => /retry/i.test(b.textContent ?? ''));
    expect(retry, 'Retry button').toBeTruthy();
    await act(async () => { retry!.click(); });
    expect(onRefresh).toHaveBeenCalled();
  });

  it('a failed request outranks "refreshing" on the same figures', async () => {
    const live = { ...empty, enabled: true, receiving: true, pageviews: 12, eventsLast5m: 2, computedAt: '2026-12-16T13:05:00Z', refreshing: true } as unknown as FirstPartyStats;
    await render(live, 'error');
    expect(container.textContent).toContain('refresh failed');
    expect(container.textContent).not.toContain('refreshing');
  });

  it('reports no data only after a successful answer that says so', async () => {
    await render(empty, 'ready');
    expect(container.textContent).toContain(NONE);
  });

  it('keeps the last good figures, with their time, while refreshing', async () => {
    const live = { ...empty, enabled: true, receiving: true, pageviews: 12, eventsLast5m: 2, computedAt: '2026-12-16T13:05:00Z' } as unknown as FirstPartyStats;
    await render(live, 'loading');
    expect(container.textContent).toContain('live');
    expect(container.textContent).toContain('as of');
    expect(container.textContent).toContain('refreshing');
    expect(container.textContent).not.toContain(NONE);
  });
});
