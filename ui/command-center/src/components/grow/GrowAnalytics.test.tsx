/**
 * @vitest-environment jsdom
 *
 * UX_BENCHMARK_RESEARCH §8 (dagK, 2026-09-25): the four metric tiles were one
 * even grid with no hierarchy — Reach, the one tile backed by a live source,
 * sat visually equal to "Active channels" and a permanently-"—" Conversions
 * tile. This pins that Reach now renders as its own lead tile, ahead of and
 * larger than the rest, and that the rest keep rendering (nothing lost).
 */

import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';

const { apiFetch } = vi.hoisted(() => ({ apiFetch: vi.fn() }));

vi.mock('../../lib/api', () => ({
  apiFetch,
  getApiBaseUrl: vi.fn(() => 'http://localhost:1234'),
}));

import { computeDelta, GrowAnalytics } from './GrowAnalytics';
import { getThemedColors } from '../../styles/tokens';
import type { Project } from '../projects/types';
import type { SocialCard } from './calendarPosts';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const colors = getThemedColors();

const project: Project = {
  id: 'p1', slug: 'p1', name: 'GrocerySaver', description: '', status: 'active',
  rootPath: null, siteUrl: null, repoUrl: null, tags: [], metadataJson: {},
  createdAt: '2026-08-01T00:00:00Z', updatedAt: '2026-08-01T00:00:00Z',
  lastOpenedAt: '2026-08-01T00:00:00Z',
};

function routeAll() {
  apiFetch.mockImplementation((url: string) => {
    if (url.includes('/analytics/connection')) {
      return Promise.resolve({ connected: true, provider: 'plausible', baseUrl: 'https://x', siteId: 's', hasApiKey: true });
    }
    if (url.includes('/analytics/stats')) {
      return Promise.resolve({ connected: true, provider: 'plausible', periodDays: 30, visitors: 700, pageviews: 1023, error: null });
    }
    if (url.includes('/analytics/first_party/stats')) {
      return Promise.resolve({ receiving: false, pageviews: 0, deviceSignatures: 0, sessions: 0, byDay: [] });
    }
    if (url.includes('/publisher')) {
      return Promise.resolve({ configured: true, channels: {} });
    }
    return Promise.resolve({});
  });
}

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  apiFetch.mockReset();
  routeAll();
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

async function flush() {
  await act(async () => { await Promise.resolve(); await Promise.resolve(); await Promise.resolve(); });
}

it('clears the previous project metrics and distinguishes unavailable sources from empty sources', async () => {
  const pending: Array<(reason: Error) => void> = [];
  apiFetch.mockImplementation((url: string) => {
    if (url.includes('/p2/') && (url.endsWith('/analytics/connection') || url.endsWith('/analytics/first_party/stats') || url.endsWith('/publisher'))) {
      return new Promise((_resolve, reject) => pending.push(reject));
    }
    if (url.endsWith('/analytics/connection')) return Promise.resolve({ connected: false });
    if (url.endsWith('/analytics/first_party/stats')) return Promise.resolve({ receiving: true, pageviews: 987, deviceSignatures: 100, sessions: 150, byDay: [], period: { days: 30 }, topPages: [], topSources: [], topReferrers: [], topCampaigns: [], topEntryPages: [], topEvents: [] });
    if (url.includes('/analytics/first_party/step_options')) return Promise.resolve({ events: [], paths: [], periodDays: 30, includingBots: false });
    if (url.endsWith('/publisher')) return Promise.resolve({ configured: true, channels: { instagram: { integrationId: 'fixture-channel' } } });
    return Promise.resolve({});
  });
  await act(async () => root.render(<GrowAnalytics project={project} posts={[]} colors={colors} />));
  await flush();
  expect(container.querySelector('[data-testid="fp-stat-tiles"]')?.textContent).toContain('987');
  await act(async () => root.render(<GrowAnalytics project={{ ...project, id: 'p2', name: 'New project' }} posts={[]} colors={colors} />));
  expect(container.querySelector('[data-testid="fp-stat-tiles"]')?.textContent ?? '').not.toContain('987');
  expect(container.textContent).toContain('Checking analytics sources');
  expect(container.textContent).toContain('Connection status unknown');
  expect(container.textContent).not.toContain('No source is receiving');
  await act(async () => pending.forEach(reject => reject(new Error('offline'))));
  await flush();
  expect(container.textContent).toContain('Analytics source status is unavailable');
  expect(container.textContent).not.toContain('No source is receiving');
  expect(Array.from(container.querySelectorAll('button')).some(button => button.textContent === 'Retry analytics')).toBe(true);
});

it('shows the first-party chart and metrics in the main view without opening setup details', async () => {
  apiFetch.mockImplementation((url: string) => {
    if (url.endsWith('/analytics/connection')) return Promise.resolve({ connected: false });
    if (url.endsWith('/analytics/first_party/stats')) return Promise.resolve({
      receiving: true,
      pageviews: 1234,
      deviceSignatures: 321,
      sessions: 250,
      signedUpUsers: 42,
      signupEventName: 'signup',
      bounceRate: 0.32,
      pagesPerSession: 2.4,
      periodDays: 30,
      period: { days: 30 },
      byDay: [{ day: '2026-10-17', pageviews: 18, visitors: 12 }],
      topPages: [{ name: '/home', count: 900 }],
      topSources: [], topReferrers: [], topCampaigns: [], topEntryPages: [], topEvents: [],
      botsExcluded: 0, includingBots: false,
    });
    if (url.endsWith('/analytics/first_party')) return Promise.resolve({ enabled: true, drainUrl: 'https://example.test/drain' });
    if (url.includes('/analytics/first_party/step_options')) return Promise.resolve({ events: [], paths: [], periodDays: 30, includingBots: false });
    if (url.includes('/publisher')) return Promise.resolve({ configured: true, channels: {} });
    return Promise.resolve({});
  });

  await act(async () => root.render(<GrowAnalytics project={project} posts={[]} colors={colors} />));
  await flush();

  expect(container.querySelector('[data-testid="daily-pageviews-chart"]')).toBeTruthy();
  expect(container.querySelector('[data-testid="fp-stat-tiles"]')?.textContent).toContain('1,234');
  expect(container.querySelector('[data-testid="fp-stat-tiles"]')?.textContent).toContain('42');
  expect(container.textContent).toContain('/home');
  expect(container.querySelector('[data-testid="metric-tile-lead"]')).toBeNull();
  expect(Array.from(container.querySelectorAll('details')).every((details) => !details.open)).toBe(true);
});

it('renders Reach as its own lead tile, ahead of the setup/config tiles', async () => {
  const posts: SocialCard[] = [];
  await act(async () => {
    root.render(<GrowAnalytics project={project} posts={posts} colors={colors} />);
  });
  await flush();

  const lead = container.querySelector('[data-testid="metric-tile-lead"]');
  expect(lead, 'lead tile').toBeTruthy();
  expect(lead!.textContent).toContain('PAGEVIEWS (30D)');
  expect(lead!.textContent).toContain('1,023');

  const rest = Array.from(container.querySelectorAll('[data-testid="metric-tile"]'));
  const labels = rest.map((el) => el.textContent);
  expect(labels.some((t) => t?.includes('Posts Published'))).toBe(true);
  expect(labels.some((t) => t?.includes('Active Channels'))).toBe(true);
  expect(labels.some((t) => t?.includes('Conversions'))).toBe(true);
  // Reach must not also be duplicated among the smaller tiles.
  expect(labels.some((t) => t?.includes('REACH'))).toBe(false);

  // The lead tile precedes the grid of the rest in document order.
  const grid = rest[0];
  expect(lead!.compareDocumentPosition(grid) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
});

// ── Period-over-period delta (dagK grow-deltas, 2026-09-26) ─────────────────
//
// `computeDelta` is pure, so the arithmetic behind the chip is pinned
// directly; the rendering tests below cover the two live sources (the
// third-party connector and the first-party self-hosted collector) and the
// "no prior period" honesty rule.

describe('computeDelta', () => {
  it('reports unknown, never a fabricated flat, when there is no prior figure', () => {
    expect(computeDelta(100, null)).toEqual({ direction: 'unknown', pct: null });
    expect(computeDelta(100, undefined)).toEqual({ direction: 'unknown', pct: null });
    expect(computeDelta(null, 100)).toEqual({ direction: 'unknown', pct: null });
  });

  it('computes an up or down percentage against a positive previous figure', () => {
    expect(computeDelta(120, 100)).toEqual({ direction: 'up', pct: 20 });
    expect(computeDelta(80, 100)).toEqual({ direction: 'down', pct: -20 });
  });

  it('reports flat with 0% when the two figures are exactly equal', () => {
    expect(computeDelta(50, 50)).toEqual({ direction: 'flat', pct: 0 });
    expect(computeDelta(0, 0)).toEqual({ direction: 'flat', pct: 0 });
  });

  it('reports up with no percentage when the previous period was genuinely zero', () => {
    // 0 -> N has no percentage form (division by zero); the direction is
    // still knowable (anything beats zero), the percentage is not.
    expect(computeDelta(10, 0)).toEqual({ direction: 'up', pct: null });
  });
});

describe('GrowAnalytics — Reach delta chip', () => {
  it('shows an up delta against the connector\'s previous period', async () => {
    apiFetch.mockImplementation((url: string) => {
      if (url.includes('/analytics/connection')) {
        return Promise.resolve({ connected: true, provider: 'plausible', baseUrl: 'https://x', siteId: 's', hasApiKey: true });
      }
      if (url.includes('/analytics/stats')) {
        return Promise.resolve({
          connected: true, provider: 'plausible', periodDays: 30, visitors: 700, pageviews: 1200, error: null,
          period: { start: '2026-08-01', end: '2026-08-30', days: 30 },
          previousPeriod: { visitors: 600, pageviews: 1000 },
        });
      }
      if (url.includes('/analytics/first_party/stats')) {
        return Promise.resolve({ receiving: false, pageviews: 0, deviceSignatures: 0, sessions: 0, byDay: [] });
      }
      if (url.includes('/publisher')) return Promise.resolve({ configured: true, channels: {} });
      return Promise.resolve({});
    });
    await act(async () => {
      root.render(<GrowAnalytics project={project} posts={[]} colors={colors} />);
    });
    await flush();

    const chip = container.querySelector('[data-testid="reach-delta"]');
    expect(chip, 'delta chip').toBeTruthy();
    expect(chip!.textContent).toContain('▲');
    expect(chip!.textContent).toContain('20%');
  });

  it('shows a down delta when the current period is lower than the previous one', async () => {
    apiFetch.mockImplementation((url: string) => {
      if (url.includes('/analytics/connection')) {
        return Promise.resolve({ connected: true, provider: 'plausible', baseUrl: 'https://x', siteId: 's', hasApiKey: true });
      }
      if (url.includes('/analytics/stats')) {
        return Promise.resolve({
          connected: true, provider: 'plausible', periodDays: 30, visitors: 400, pageviews: 800, error: null,
          period: { start: '2026-08-01', end: '2026-08-30', days: 30 },
          previousPeriod: { visitors: 600, pageviews: 1000 },
        });
      }
      if (url.includes('/analytics/first_party/stats')) {
        return Promise.resolve({ receiving: false, pageviews: 0, deviceSignatures: 0, sessions: 0, byDay: [] });
      }
      if (url.includes('/publisher')) return Promise.resolve({ configured: true, channels: {} });
      return Promise.resolve({});
    });
    await act(async () => {
      root.render(<GrowAnalytics project={project} posts={[]} colors={colors} />);
    });
    await flush();

    const chip = container.querySelector('[data-testid="reach-delta"]');
    expect(chip!.textContent).toContain('▼');
    expect(chip!.textContent).toContain('20%');
  });

  it('shows "no prior period" — never a fabricated 0% — when previousPeriod is null', async () => {
    apiFetch.mockImplementation((url: string) => {
      if (url.includes('/analytics/connection')) {
        return Promise.resolve({ connected: true, provider: 'plausible', baseUrl: 'https://x', siteId: 's', hasApiKey: true });
      }
      if (url.includes('/analytics/stats')) {
        return Promise.resolve({
          connected: true, provider: 'plausible', periodDays: 30, visitors: 400, pageviews: 800, error: null,
          period: { start: '2026-08-01', end: '2026-08-30', days: 30 },
          previousPeriod: null,
        });
      }
      if (url.includes('/analytics/first_party/stats')) {
        return Promise.resolve({ receiving: false, pageviews: 0, deviceSignatures: 0, sessions: 0, byDay: [] });
      }
      if (url.includes('/publisher')) return Promise.resolve({ configured: true, channels: {} });
      return Promise.resolve({});
    });
    await act(async () => {
      root.render(<GrowAnalytics project={project} posts={[]} colors={colors} />);
    });
    await flush();

    const chip = container.querySelector('[data-testid="reach-delta"]');
    expect(chip!.textContent).toContain('no prior period');
  });

  it('reads the delta from the first-party collector once it is live, not the connector', async () => {
    apiFetch.mockImplementation((url: string) => {
      if (url.includes('/analytics/connection')) {
        return Promise.resolve({ connected: false, provider: null, baseUrl: null, siteId: null, hasApiKey: false });
      }
      if (url.includes('/analytics/first_party/stats')) {
        return Promise.resolve({
          receiving: true, pageviews: 300, deviceSignatures: 120, sessions: 50, byDay: [], topPages: [], topSources: [], topReferrers: [], topCampaigns: [], topEntryPages: [], topEvents: [],
          period: { start: '2026-09-01T00:00:00Z', end: '2026-09-26T00:00:00Z', days: 30 },
          previousPeriod: { pageviews: 200, deviceSignatures: 90 },
        });
      }
      // `fpLive` mounts the FunnelPanel, which fetches its step options eagerly.
      if (url.includes('/analytics/first_party/step_options')) {
        return Promise.resolve({ events: [], paths: [], periodDays: 30, includingBots: false });
      }
      if (url.includes('/publisher')) return Promise.resolve({ configured: true, channels: {} });
      return Promise.resolve({});
    });
    await act(async () => {
      root.render(<GrowAnalytics project={project} posts={[]} colors={colors} />);
    });
    await flush();

    const statsTiles = container.querySelector('[data-testid="fp-stat-tiles"]');
    expect(statsTiles!.textContent).toContain('300');
    const chip = container.querySelector('[data-testid="reach-delta"]');
    // (300 - 200) / 200 = 50%.
    expect(chip!.textContent).toContain('▲');
    expect(chip!.textContent).toContain('50%');
  });
});

it('leads with measures and discloses installation and coverage without losing them', async () => {
  await act(async () => root.render(<GrowAnalytics project={project} posts={[]} colors={colors} />));
  await flush();
  const details = Array.from(container.querySelectorAll('details'));
  const source = details.find(el => el.querySelector('summary')?.textContent === 'Source data and installation')!;
  expect(source.open).toBe(false);
  const lead = container.querySelector('[data-testid="metric-tile-lead"]')!;
  expect(lead.compareDocumentPosition(source) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  expect(container.textContent).toContain('not conversion rates');
  expect(apiFetch.mock.calls.every(([, options]) => !options?.method || options.method === 'GET')).toBe(true);
});

describe('GrowAnalytics - first-party stats request discipline', () => {
  const statsCalls = () => apiFetch.mock.calls.filter(([url]) => String(url).includes('/analytics/first_party/stats'));

  it('makes one stats request per mount and aborts it on unmount', async () => {
    let signal: AbortSignal | undefined;
    apiFetch.mockImplementation((url: string, options?: RequestInit) => {
      if (url.includes('/analytics/first_party/stats')) {
        signal = options?.signal ?? undefined;
        return new Promise(() => {}); // a slow aggregate that never answers
      }
      if (url.includes('/analytics/connection')) return Promise.resolve({ connected: false });
      return Promise.resolve({});
    });
    await act(async () => {
      root.render(<GrowAnalytics project={project} posts={[]} colors={colors} />);
    });
    await flush();
    // A re-render with the same project (the parent passes fresh `posts`
    // arrays) must not start another request.
    await act(async () => {
      root.render(<GrowAnalytics project={project} posts={[]} colors={colors} />);
    });
    await flush();
    expect(statsCalls()).toHaveLength(1);
    expect(signal, 'request carries an abort signal').toBeTruthy();
    expect(signal!.aborted).toBe(false);
    act(() => root.unmount());
    expect(signal!.aborted).toBe(true);
    root = createRoot(container);
  });

  it('aborts the superseded request when the project changes', async () => {
    const signals: AbortSignal[] = [];
    apiFetch.mockImplementation((url: string, options?: RequestInit) => {
      if (url.includes('/analytics/first_party/stats')) {
        if (options?.signal) signals.push(options.signal);
        return new Promise(() => {});
      }
      if (url.includes('/analytics/connection')) return Promise.resolve({ connected: false });
      return Promise.resolve({});
    });
    await act(async () => {
      root.render(<GrowAnalytics project={project} posts={[]} colors={colors} />);
    });
    await act(async () => {
      root.render(<GrowAnalytics project={{ ...project, id: 'p2' }} posts={[]} colors={colors} />);
    });
    expect(signals).toHaveLength(2);
    expect(signals[0].aborted).toBe(true);
    expect(signals[1].aborted).toBe(false);
  });

  it('polls while enabled-but-not-receiving without stacking requests, and a user action forces a reload', async () => {
    vi.useFakeTimers();
    try {
      const signals: AbortSignal[] = [];
      apiFetch.mockImplementation((url: string, options?: RequestInit) => {
        if (url.includes('/analytics/first_party/stats')) {
          if (options?.signal) signals.push(options.signal);
          return new Promise(() => {}); // never answers
        }
        if (url.endsWith('/analytics/first_party')) {
          return Promise.resolve({ enabled: true, snippet: '', agentPrompt: '' });
        }
        if (url.includes('/analytics/connection')) return Promise.resolve({ connected: false });
        return Promise.resolve({});
      });
      await act(async () => {
        root.render(<GrowAnalytics project={project} posts={[]} colors={colors} />);
      });
      await act(async () => { await vi.advanceTimersByTimeAsync(30_000); });
      // Three 10 s polls fired, none started a second request.
      expect(statsCalls()).toHaveLength(1);
      // A click on Retry/Refresh (force) replaces the request in flight.
      const refresh = Array.from(container.querySelectorAll('button')).find((b) => /refresh/i.test(b.textContent ?? ''));
      expect(refresh, 'Refresh button').toBeTruthy();
      await act(async () => { refresh!.click(); });
      expect(statsCalls().length).toBeGreaterThan(1);
      expect(signals[0].aborted).toBe(true);
    } finally {
      vi.useRealTimers();
    }
  });

  it('keeps the figures and says "refreshing" while a refresh runs over them', async () => {
    let stats = 0;
    let resolveSecond: ((v: unknown) => void) | undefined;
    const live = { receiving: true, enabled: true, pageviews: 987, deviceSignatures: 100, sessions: 150, byDay: [], period: { days: 30 }, topPages: [], topSources: [], topReferrers: [], topCampaigns: [], topEntryPages: [], topEvents: [], eventsLast5m: 0, computedAt: '2026-12-16T13:05:00Z' };
    apiFetch.mockImplementation((url: string) => {
      if (url.includes('/analytics/first_party/stats')) {
        stats += 1;
        return stats === 1 ? Promise.resolve(live) : new Promise((r) => { resolveSecond = r; });
      }
      if (url.endsWith('/analytics/first_party')) return Promise.resolve({ enabled: true, snippet: '', agentPrompt: '' });
      if (url.includes('/analytics/first_party/step_options')) return Promise.resolve({ events: [], paths: [], periodDays: 30, includingBots: false });
      if (url.includes('/analytics/connection')) return Promise.resolve({ connected: false });
      return Promise.resolve({});
    });
    await act(async () => {
      root.render(<GrowAnalytics project={project} posts={[]} colors={colors} />);
    });
    await flush();
    expect(container.textContent).toContain('live');
    expect(container.textContent).not.toContain('refreshing');
    const refresh = Array.from(container.querySelectorAll('button')).find((b) => /refresh/i.test(b.textContent ?? ''));
    expect(refresh, 'Refresh button').toBeTruthy();
    await act(async () => { refresh!.click(); });
    expect(container.textContent).toContain('refreshing');
    expect(container.textContent).toContain('live');
    await act(async () => { resolveSecond!(live); });
    await flush();
    expect(container.textContent).not.toContain('refreshing');
  });

  describe('stale figures served while the server refreshes them', () => {
    const base = { receiving: true, enabled: true, pageviews: 987, deviceSignatures: 100, sessions: 150, byDay: [], period: { days: 30 }, topPages: [], topSources: [], topReferrers: [], topCampaigns: [], topEntryPages: [], topEvents: [], eventsLast5m: 0, computedAt: '2026-12-16T13:05:00Z' };
    const mockStats = (answer: (n: number) => unknown) => {
      let n = 0;
      apiFetch.mockImplementation((url: string) => {
        if (url.includes('/analytics/first_party/stats')) { n += 1; return Promise.resolve(answer(n)); }
        if (url.endsWith('/analytics/first_party')) return Promise.resolve({ enabled: true, snippet: '', agentPrompt: '' });
        if (url.includes('/analytics/first_party/step_options')) return Promise.resolve({ events: [], paths: [], periodDays: 30, includingBots: false });
        if (url.includes('/analytics/connection')) return Promise.resolve({ connected: false });
        return Promise.resolve({});
      });
    };

    it('says "refreshing…" after "as of" and asks again every 5 s until the server is done', async () => {
      vi.useFakeTimers();
      try {
        mockStats((n) => (n < 3 ? { ...base, refreshing: true, pageviews: 900 } : { ...base, refreshing: false, pageviews: 987 }));
        await act(async () => { root.render(<GrowAnalytics project={project} posts={[]} colors={colors} />); });
        await act(async () => { await vi.advanceTimersByTimeAsync(10); });
        expect(container.textContent).toMatch(/as of .*· refreshing…/);
        expect(container.textContent).toContain('900');
        expect(statsCalls()).toHaveLength(1);
        await act(async () => { await vi.advanceTimersByTimeAsync(5_000); });
        expect(statsCalls()).toHaveLength(2);
        await act(async () => { await vi.advanceTimersByTimeAsync(5_000); });
        expect(statsCalls()).toHaveLength(3);
        // Updated in place, and the note is gone.
        expect(container.textContent).toContain('987');
        expect(container.textContent).not.toContain('refreshing');
        await act(async () => { await vi.advanceTimersByTimeAsync(60_000); });
        expect(statsCalls()).toHaveLength(3);
      } finally {
        vi.useRealTimers();
      }
    });

    it('gives up after two minutes of asking', async () => {
      vi.useFakeTimers();
      try {
        mockStats(() => ({ ...base, refreshing: true }));
        await act(async () => { root.render(<GrowAnalytics project={project} posts={[]} colors={colors} />); });
        await act(async () => { await vi.advanceTimersByTimeAsync(10 * 60_000); });
        // The first load plus a poll every 5 s for 2 minutes (the 24th lands on the limit).
        expect(statsCalls().length).toBeLessThanOrEqual(1 + 24);
        expect(statsCalls().length).toBeGreaterThan(10);
      } finally {
        vi.useRealTimers();
      }
    });

    it('polls never ask for a fresh computation, never replace a request in flight, and stay quiet', async () => {
      vi.useFakeTimers();
      try {
        const signals: AbortSignal[] = [];
        let n = 0;
        apiFetch.mockImplementation((url: string, options?: RequestInit) => {
          if (url.includes('/analytics/first_party/stats')) {
            n += 1;
            if (n === 1) return Promise.resolve({ ...base, refreshing: true });
            if (options?.signal) signals.push(options.signal);
            return new Promise(() => {}); // a slow poll that never answers
          }
          if (url.endsWith('/analytics/first_party')) return Promise.resolve({ enabled: true, snippet: '', agentPrompt: '' });
          if (url.includes('/analytics/first_party/step_options')) return Promise.resolve({ events: [], paths: [], periodDays: 30, includingBots: false });
          if (url.includes('/analytics/connection')) return Promise.resolve({ connected: false });
          return Promise.resolve({});
        });
        await act(async () => { root.render(<GrowAnalytics project={project} posts={[]} colors={colors} />); });
        await act(async () => { await vi.advanceTimersByTimeAsync(10); });
        const state = () => container.querySelector('[data-stats-state]')?.getAttribute('data-stats-state');
        expect(state()).toBe('ready');
        await act(async () => { await vi.advanceTimersByTimeAsync(5_000); });
        // The first poll is in flight; quiet means the panel is not told it is loading.
        expect(statsCalls()).toHaveLength(2);
        expect(state()).toBe('ready');
        // Later polls neither stack on it nor abort it.
        await act(async () => { await vi.advanceTimersByTimeAsync(30_000); });
        expect(statsCalls()).toHaveLength(2);
        expect(signals[0].aborted).toBe(false);
        // And none of them asked for a fresh computation.
        expect(statsCalls().every(([u]) => !String(u).includes('fresh=1'))).toBe(true);
      } finally {
        vi.useRealTimers();
      }
    });

    it('after two minutes of asking, stops claiming the figures are refreshing', async () => {
      vi.useFakeTimers();
      try {
        mockStats(() => ({ ...base, refreshing: true }));
        await act(async () => { root.render(<GrowAnalytics project={project} posts={[]} colors={colors} />); });
        await act(async () => { await vi.advanceTimersByTimeAsync(60_000); });
        expect(container.textContent).toContain('refreshing…');
        await act(async () => { await vi.advanceTimersByTimeAsync(70_000); });
        expect(container.textContent).not.toContain('refreshing…');
        expect(container.textContent).toContain('Refresh to update');
      } finally {
        vi.useRealTimers();
      }
    });

    it('a failure outranks "refreshing", and Retry asks for a fresh computation', async () => {
      let n = 0;
      apiFetch.mockImplementation((url: string) => {
        if (url.includes('/analytics/first_party/stats')) {
          n += 1;
          return n === 1 ? Promise.reject(new Error('boom')) : Promise.resolve({ ...base, refreshing: false });
        }
        if (url.endsWith('/analytics/first_party')) return Promise.resolve({ enabled: true, snippet: '', agentPrompt: '' });
        if (url.includes('/analytics/first_party/step_options')) return Promise.resolve({ events: [], paths: [], periodDays: 30, includingBots: false });
        if (url.includes('/analytics/connection')) return Promise.resolve({ connected: false });
        return Promise.resolve({});
      });
      await act(async () => { root.render(<GrowAnalytics project={project} posts={[]} colors={colors} />); });
      await flush();
      const retry = Array.from(container.querySelectorAll('button')).find((b) => /retry analytics/i.test(b.textContent ?? ''));
      expect(retry, 'Retry analytics button').toBeTruthy();
      expect(String(statsCalls()[0][0])).not.toContain('fresh=1');
      await act(async () => { retry!.click(); });
      await flush();
      expect(String(statsCalls()[1][0])).toContain('?fresh=1');
    });

    it('says when the server\'s last background refresh failed, ahead of "refreshing…"', async () => {
      mockStats(() => ({ ...base, refreshing: true, refreshError: '2026-12-17T15:41:00Z' }));
      await act(async () => { root.render(<GrowAnalytics project={project} posts={[]} colors={colors} />); });
      await flush();
      expect(container.textContent).toContain('refresh failed');
      expect(container.textContent).not.toContain('refreshing…');
    });

    it('the first load answers from the server cache; the Refresh button asks for a fresh computation', async () => {
      mockStats(() => ({ ...base, refreshing: false }));
      await act(async () => { root.render(<GrowAnalytics project={project} posts={[]} colors={colors} />); });
      await flush();
      expect(String(statsCalls()[0][0])).not.toContain('fresh=1');
      const refresh = Array.from(container.querySelectorAll('button')).find((b) => /refresh/i.test(b.textContent ?? ''));
      expect(refresh, 'Refresh button').toBeTruthy();
      await act(async () => { refresh!.click(); });
      await flush();
      const urls = statsCalls().map(([u]) => String(u));
      expect(urls.some((u) => u.includes('?fresh=1'))).toBe(true);
    });
  });
});
