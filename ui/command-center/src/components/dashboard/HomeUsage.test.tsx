/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { HomeUsage } from './HomeUsage';
import { useCommandCenter } from '../../lib/store';
import { setTheme } from '../../styles/tokens';

const data = vi.hoisted(() => ({
  read: vi.fn<(path: string, options: RequestInit) => Promise<unknown>>(),
}));
vi.mock('../../lib/api', () => ({ apiFetch: data.read, api: {} }));

const spend = {
  runningTotalUsd: 100, totalTokens: 1000, sessionCount: 9,
  sessions: [{ name: 'Never show session text', costUsd: 50 }],
  projects: [
    { path: '/private/alpha', label: 'Alpha', costUsd: 50, tokens: 50 },
    { path: '/private/beta', label: 'Beta', costUsd: 40, tokens: 750 },
    { path: '/private/gamma', label: 'Gamma', costUsd: 6, tokens: 190 },
    { path: '/private/delta', label: 'Delta', costUsd: 3, tokens: 10 },
    { path: '/private/epsilon', label: 'Epsilon', costUsd: 1, tokens: 0 },
  ],
};
const external = { available: true, engine: 'external_cli' };
const workers = {
  codex: { ...external, display_name: 'Codex', key: 'codex', starts_by_hour_24h: [...Array(23).fill(0), 3], quota: {
    dispatches_24h: 67, windows: [{ window_minutes: 300, left_percent: 15 }], source: 'codex_sessions',
  } },
  cursor: { ...external, display_name: 'Cursor', key: 'cursor', starts_by_hour_24h: [...Array(23).fill(0), 6], quota: { dispatches_24h: 6, source: 'permagent_dispatches' } },
  missing: { ...external, display_name: 'No data', key: 'missing', quota: null },
  off: { ...external, display_name: 'Turned off', key: 'off', enabled: false },
  local: { ...external, display_name: 'Local', key: 'local', engine: 'native' },
};
const ledgers = '/api/governance/spend?limit=1&history=true';
const cli = '/api/agent/workers';
let host: HTMLDivElement;
let root: Root;
const show = () => act(async () => { root.render(<HomeUsage />); });
const tick = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
const firstSlice = () => host.querySelector('circle[stroke-dasharray]')?.getAttribute('stroke-dasharray');

beforeEach(() => {
  (globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
  useCommandCenter.setState({
    activePanel: 'chat',
    activeWorkspaceId: 'home',
    workspaces: [{ id: 'home', name: 'Home', layoutJson: { type: 'panel', tool: 'dashboard', config: {} }, orderIndex: 0 } as never],
  });
  data.read.mockReset().mockImplementation(async path => path === ledgers ? spend : workers);
  vi.useFakeTimers();
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.useRealTimers();
  setTheme('dark');
});

describe('Home usage', () => {
  it.each(['dark', 'silver'] as const)('charts all ledger groups and switches units locally on %s', async theme => {
    setTheme(theme);
    await show();
    expect(data.read.mock.calls.map(([url]) => url).sort()).toEqual([ledgers, cli].sort());
    expect(host.textContent).toContain('$100.00');
    expect(host.textContent).toContain('9 sessions');
    expect(host.textContent).toContain('Other (2)$4.00');
    expect(firstSlice()).toBe('0.5 1');
    expect(host.textContent).not.toMatch(/private|Never show/);
    const buttons = host.querySelectorAll<HTMLElement>('[role="radio"]');
    act(() => buttons[1].click());
    expect(buttons[1].getAttribute('aria-checked')).toBe('true');
    expect(firstSlice()).toBe('0.75 1');
    expect(host.textContent).toContain('Beta750');
    expect(data.read).toHaveBeenCalledTimes(2);
  });

  it('selects the matching ledger share without another read and resets on a change of units', async () => {
    await show();
    const rows = () => host.querySelectorAll<HTMLButtonElement>('.pa-spend-share');
    expect(rows()[1].getAttribute('aria-label')).toContain('40% of spend');
    act(() => rows()[1].click());
    expect(rows()[1].getAttribute('aria-pressed')).toBe('true');
    expect(host.querySelector('svg text')?.textContent).toBe('40%');
    expect(rows()[3].getAttribute('aria-label')).toContain('4% of spend');
    act(() => host.querySelectorAll<HTMLElement>('[role="radio"]')[1].click());
    expect(host.querySelector('[aria-pressed="true"].pa-spend-share')).toBeNull();
    act(() => rows()[0].click());
    expect(host.querySelector('svg text')?.textContent).toBe('75%');
    expect(rows()[0].getAttribute('aria-label')).toContain('75% of tokens');
    act(() => rows()[0].click());
    expect(rows()[0].getAttribute('aria-pressed')).toBe('false');
    expect(data.read).toHaveBeenCalledTimes(2);
  });

  it('explains the common lack of CLI quota data once while keeping real dispatches', async () => {
    const onlyCounts = { cursor: workers.cursor, other: { ...workers.cursor, key: 'other', display_name: 'Other tool' } };
    data.read.mockImplementation(async path => path === ledgers ? spend : onlyCounts);
    await show();
    const group = host.querySelector('[aria-label="Coding subscriptions"]')!;
    expect(group.textContent?.match(/No quota reported/g)).toHaveLength(1);
    expect(group.querySelectorAll('li')).toHaveLength(2);
    expect(group.querySelectorAll('[aria-label="6 goal starts"]')).toHaveLength(2);
  });

  it('charts dispatched work separately from the plan allowance, and keeps missing readings distinct from zero', async () => {
    await show();
    const tools = host.querySelectorAll('[aria-label="Coding subscriptions"] li');
    expect(tools).toHaveLength(3);
    expect(tools[0].textContent).toContain('CursorNo quota reported6');
    expect(tools[1].textContent).toContain('15% left in this 5-hour window');
    const plot = tools[1].querySelector<HTMLElement>('[role="slider"]')!;
    expect(plot.querySelectorAll('rect')).toHaveLength(24);
    expect(plot.getAttribute('aria-valuetext')).toContain('3 starts');
    act(() => plot.focus());
    act(() => plot.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft', bubbles: true })));
    expect(plot.getAttribute('aria-valuetext')).toContain('0 starts');
    expect(data.read).toHaveBeenCalledTimes(2);
    expect(tools[2].textContent).toContain('Unknown');
    expect(tools[2].querySelector('[aria-hidden]')).toBeNull();
    expect(host.textContent).toContain('Manage');
    expect(host.textContent).not.toMatch(/Turned off|Local/);
  });

  it('scrubs the same journal in each unit with no request and reports estimated calls', async () => {
    const history = { throughUnixSeconds: 1_802_000_000, hours: Array.from({ length: 24 }, (_, i) => ({
      calls: 2, tokens: 1000, costUsd: i === 23 ? 2 : .5, estimatedCalls: i === 0 ? 1 : 0,
    })) };
    data.read.mockImplementation(async path => path === ledgers ? { ...spend, history } : workers);
    await show();
    const amount = host.querySelector('[aria-label="Agent spend"]')!;
    expect(amount.textContent).toContain('≈$13.50 · 48 calls');
    const plot = amount.querySelector<HTMLElement>('[role="slider"]')!;
    act(() => plot.focus());
    expect(plot.getAttribute('aria-valuetext')).toContain('$2.00, 2 calls');
    act(() => plot.dispatchEvent(new KeyboardEvent('keydown', { key: 'Home', bubbles: true })));
    expect(plot.getAttribute('aria-valuetext')).toContain('$0.50, 2 calls, includes estimates');
    act(() => plot.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })));
    expect(amount.textContent).toContain('Last 24 hours');
    act(() => amount.querySelectorAll<HTMLElement>('[role="radio"]')[1].click());
    expect(amount.textContent).toContain('≈24.0k · 48 calls');
    expect(data.read).toHaveBeenCalledTimes(2);
  });

  it('shows unpriced hours as gaps, including when all other recorded hours cost zero', async () => {
    const history = { throughUnixSeconds: 1_802_000_000, hours: Array.from({ length: 24 }, (_, i) => ({
      calls: 1, tokens: 5, costUsd: i === 12 ? null : 0, estimatedCalls: i === 12 ? 1 : 0,
    })) };
    data.read.mockImplementation(async path => path === ledgers ? { ...spend, history } : workers);
    await show();
    const plot = host.querySelector<HTMLElement>('[aria-label="Hourly call spend"]')!;
    expect(host.textContent).toContain('Price missing · 24 calls');
    expect(plot.querySelectorAll('svg g')).toHaveLength(2);
    expect(plot.innerHTML).not.toMatch(/NaN|Infinity/);
    act(() => host.querySelectorAll<HTMLElement>('[role="radio"]')[1].click());
    expect(host.textContent).toContain('≈120 · 24 calls');
  });

  it('rejects partial usage history without hiding valid lifetime totals or quotas', async () => {
    const badWorkers = { codex: { ...workers.codex, starts_by_hour_24h: [1,2] } };
    data.read.mockImplementation(async path => path === ledgers ? { ...spend, history: { hours: [] } } : badWorkers);
    await show();
    expect(host.textContent).toContain('24-hour history unavailable');
    expect(host.textContent).toContain('$100.00');
    expect(host.querySelector('[aria-label="Goal starts unknown"]')).toBeTruthy();
    expect(host.textContent).toContain('15% left');
    expect(host.querySelector('[role="slider"]')).toBeNull();
  });

  it('does not substitute the card activity estimate for recorded launches', async () => {
    const noStarts = { codex: { ...workers.codex, starts_by_hour_24h: Array(24).fill(0) } };
    data.read.mockImplementation(async path => path === ledgers ? spend : noStarts);
    await show();
    expect(host.querySelector('[aria-label="0 goal starts"]')).toBeTruthy();
    expect(host.querySelector('[aria-label="3 goal starts"]')).toBeNull();
    expect(host.querySelector('[role="slider"]')?.innerHTML).not.toMatch(/NaN|Infinity/);
  });

  it('distinguishes a real zero, unavailable readings and totals without a reliable breakdown', async () => {
    data.read.mockImplementation(async path => path === ledgers ? { ...spend, projects: [] } : Promise.reject(new Error()));
    await show();
    expect(host.textContent).toContain('CLI usage unavailable');
    expect(host.textContent).toContain('Breakdown unavailable');
    expect(firstSlice()).toBeUndefined();
    data.read.mockImplementation(async () => ({ ...spend, projects: [], runningTotalUsd: 0 }));
    await tick(60_000);
    expect(host.textContent).toContain('No cost recorded');
    expect(host.textContent).not.toContain('Breakdown unavailable');
  });

  it('retains and labels the last readings, then recovers independently', async () => {
    await show();
    data.read.mockImplementation(async () => { throw new Error('offline'); });
    await tick(120_000);
    expect(host.textContent).toContain('Couldn’t refresh spend');
    expect(host.textContent).toContain('Couldn’t refresh CLI usage');
    expect(host.textContent).toContain('Alpha');
    data.read.mockImplementation(async path => path === ledgers ? spend : workers);
    await tick(60_000);
    expect(host.textContent).not.toContain('Couldn’t refresh spend');
    expect(host.textContent).toContain('Couldn’t refresh CLI usage');
    await tick(60_000);
    expect(host.textContent).not.toContain('Couldn’t refresh');
  });

  it('pauses off Home, aborts unmounted reads and ignores replies from before the switch', async () => {
    let release!: (v: unknown) => void;
    data.read.mockImplementationOnce(() => new Promise(resolve => { release = resolve; }));
    await show();
    act(() => useCommandCenter.setState({ activePanel: 'settings' }));
    expect(data.read.mock.calls[0][1].signal?.aborted).toBe(true);
    await tick(240_000);
    expect(data.read).toHaveBeenCalledTimes(2);
    await act(async () => { useCommandCenter.setState({ activePanel: 'chat' }); });
    expect(data.read).toHaveBeenCalledTimes(4);
    await act(async () => { release({ ...spend, runningTotalUsd: 999 }); });
    expect(host.textContent).toContain('$100.00');
    expect(host.textContent).not.toContain('$999');
  });

  it('coalesces a pending read across visibility changes and times out a hung source', async () => {
    data.read.mockImplementation(async path => path === ledgers ? new Promise(() => {}) : workers);
    await show();
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')); });
    expect(data.read.mock.calls.filter(([path]) => path === ledgers)).toHaveLength(1);
    await tick(15_000);
    expect(host.textContent).toContain('Agent spend unavailable');
    expect(host.textContent).toContain('Codex');
  });
});
