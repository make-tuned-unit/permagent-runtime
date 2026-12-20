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
  codex: { ...external, display_name: 'Codex', key: 'codex', quota: {
    dispatches_24h: 3, windows: [{ window_minutes: 300, left_percent: 15 }], source: 'codex_sessions',
  } },
  cursor: { ...external, display_name: 'Cursor', key: 'cursor', quota: { dispatches_24h: 6, source: 'permagent_dispatches' } },
  missing: { ...external, display_name: 'No data', key: 'missing', quota: null },
  off: { ...external, display_name: 'Turned off', key: 'off', enabled: false },
  local: { ...external, display_name: 'Local', key: 'local', engine: 'native' },
};
const ledgers = '/api/governance/spend?limit=1';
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

  it('charts dispatched work separately from the plan allowance, and keeps missing readings distinct from zero', async () => {
    await show();
    const tools = host.querySelectorAll('[aria-label="Coding subscriptions"] li');
    expect(tools).toHaveLength(3);
    expect(tools[0].textContent).toContain('CursorNo quota reported6');
    expect(tools[1].textContent).toContain('15% left in this 5-hour window');
    expect(tools[1].querySelector<HTMLElement>('[aria-hidden] > div')?.style.width).toBe('50%');
    expect(tools[2].textContent).toContain('Unknown');
    expect(tools[2].querySelector('[aria-hidden]')).toBeNull();
    expect(host.textContent).toContain('Manage');
    expect(host.textContent).not.toMatch(/Turned off|Local/);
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
