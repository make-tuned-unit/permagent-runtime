/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useCommandCenter } from '../../lib/store';
import { VoiceBriefs } from './VoiceBriefs';

const data = vi.hoisted(() => ({ showAll: vi.fn(), read: vi.fn<(path: string, options?: RequestInit) => Promise<unknown>>() }));
vi.mock('../../lib/api', () => ({ apiFetch: data.read, api: {} }));
vi.mock('./decisions/useDecisions', () => ({
  useDecisions: () => ({ showAll: data.showAll, data: { decisions: [{ id: 'decision-1', status: 'open' }] } }),
}));
vi.mock('./decisions/DecisionInbox', () => ({
  DecisionInbox: ({ focusId }: { focusId: string }) => <div role="dialog">Review {focusId}</div>,
}));

const path = '/api/voice/briefs';
const draft = () => ({
  id: 'request-1', source: 'watch', status: 'pending', expires_at: Date.now() / 1000 + 900,
  transcript: 'Send to Home, create project Cedar and research pricing',
  project_id: null, site_url: null, approval_id: null, goal_id: null, steps: [], analytics: null,
  plan: { kind: 'project', project: 'Cedar', create: true, note: 'Review trial plan', research: 'Pricing', goal: 'Ship checkout', analytics: true },
});
const audit = () => ({
  ...draft(), project_id: 'p-1', site_url: 'https://example.test/',
  plan: { kind: 'guard', project: 'Cedar', create: false, note: null, research: null, goal: null, analytics: true },
});
let host: HTMLDivElement;
let root: Root;
const show = () => act(async () => { root.render(<VoiceBriefs />); });
const tick = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
const button = (name: string) => [...host.querySelectorAll('button')].find(b => b.textContent === name);
const click = (name: string) => act(async () => { button(name)!.click(); });
const writes = () => data.read.mock.calls.filter(([, options]) => options?.method === 'POST');
const serve = (...briefs: unknown[]) => data.read.mockResolvedValue({ briefs });

beforeEach(() => {
  (globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
  useCommandCenter.setState({
    activePanel: 'chat', activeWorkspaceId: 'home', openGoalDetail: vi.fn(),
    workspaces: [{ id: 'home', name: 'Home', layoutJson: { type: 'panel', tool: 'dashboard', config: {} }, orderIndex: 0 } as never],
  });
  vi.useFakeTimers();
  data.read.mockReset();
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.useRealTimers();
});

describe('mobile requests on Home', () => {
  it('renders no chrome while empty or expired, and stops polling off Home', async () => {
    serve();
    await show();
    expect(host.textContent).toBe('');
    serve({ ...draft(), expires_at: Date.now() / 1000 - 1 });
    await tick(4000);
    expect(host.textContent).toBe('');
    serve(draft());
    await tick(4000);
    expect(host.textContent).toContain('Cedar');
    act(() => useCommandCenter.setState({ activePanel: 'settings' }));
    await tick(12_000);
    expect(host.textContent).toBe('');
    expect(data.read).toHaveBeenCalledTimes(3);
  });

  it('shows the full effect before a single approval, follows partial progress and never implies landing', async () => {
    const pending = draft();
    serve(pending);
    await show();
    for (const detail of ['Cedar', 'Create this project', 'Review trial plan', 'Pricing', 'Ship checkout', 'one goal', '30 days']) {
      expect(host.textContent).toContain(detail);
    }
    expect(writes()).toHaveLength(0);
    const running = { ...pending, status: 'running', steps: ['Checking scope'] };
    data.read.mockResolvedValueOnce({ briefs: [pending] }).mockResolvedValueOnce(undefined);
    serve(running);
    const approve = button('Approve request')!;
    await act(async () => { approve.click(); approve.click(); });
    expect(writes().map(([url]) => url)).toEqual([path + '/request-1/approve']);
    expect(host.textContent).toContain('Checking scope');
    serve({ ...running, project_id: 'p', goal_id: 'g', steps: ['Dispatch requested.'], status: 'completed' });
    await tick(1200);
    expect(host.textContent).toContain('Dispatch requested.');
    expect(host.textContent).not.toMatch(/landed|goal complete/i);
    await click('Track goal');
    expect(useCommandCenter.getState().openGoalDetail).toHaveBeenCalledWith('p', 'g');
  });

  it('never approves a changed address or lets a stale dismiss stop running work', async () => {
    const original = audit();
    serve(original);
    await show();
    expect(host.textContent).toContain('https://example.test/');
    expect(host.querySelector('a')).toBeNull();
    serve({ ...original, site_url: 'https://new.test/' });
    await click('Approve request');
    expect(host.textContent).toContain('This request changed');
    expect(host.textContent).toContain('https://new.test/');
    serve({ ...original, status: 'running' });
    await click('Dismiss');
    expect(writes()).toHaveLength(0);
    expect(button('Stop after this step')).toBeTruthy();
  });

  it('routes a named phone audit through its exact Decision and never exposes direct acceptance', async () => {
    serve({ ...audit(), source: 'phone', approval_id: 'decision-1' });
    await show();
    expect(button('Dismiss')).toBeUndefined();
    expect(button('Approve request')).toBeUndefined();
    await click('Review in Decisions');
    expect(data.showAll).toHaveBeenCalledTimes(1);
    expect(host.querySelector('[role=dialog]')?.textContent).toContain('decision-1');
    expect(writes()).toHaveLength(0);
  });

  it('scopes Guard to configured sources, and separates a stop from cancelling submitted goals', async () => {
    const all = { ...audit(), plan: { ...audit().plan, project: null, analytics: false }, site_url: null, project_id: null };
    serve(all);
    await show();
    expect(host.textContent).toContain('all active projects');
    expect(host.textContent).toContain('configured source');
    expect(host.textContent).toContain('separate recheck');
    serve({ ...all, status: 'running' });
    await tick(4000);
    expect(host.textContent).toContain('submitted goals remain');
    await click('Stop after this step');
    expect(writes().map(([url]) => url)).toEqual([path + '/request-1/dismiss?expected_status=running']);
  });

  it('hides private previews on failed reads and never sends a tap after expiration', async () => {
    serve({ ...draft(), expires_at: Date.now() / 1000 + 1 });
    await show();
    await tick(1500);
    await click('Approve request');
    expect(writes()).toHaveLength(0);
    data.read.mockRejectedValue(new Error('offline'));
    await tick(2500);
    expect(button('Approve request')).toBeUndefined();
    expect(host.textContent).not.toContain('Cedar');
  });

  it('reports sparse first-party traffic without inventing dates, conversions or revenue', async () => {
    serve({ ...audit(), status: 'completed', analytics: {
      days: 30, including_bots: false, event_count: 42, unique_visitors: 8, pageviews: 28,
      top_paths: { items: [{ name: '/plans', count: 20 }], truncated: false },
      daily: [
        { date: '2026-12-10', pageviews: 8, visitors: 4, events: 17 },
        { date: '2026-12-12', pageviews: 20, visitors: 5, events: 25 },
      ],
    } });
    await show();
    expect(host.textContent).toContain('28 pageviews · 8 unique visitors');
    expect(host.textContent).toContain('Excludes bots');
    expect(host.textContent).toContain('/plans');
    expect(host.textContent).toContain('Conversion and revenue data aren’t included');
    const bars = host.querySelectorAll<HTMLElement>('figure [data-traffic-day]');
    expect(bars).toHaveLength(2);
    expect(bars[1].style.gridColumn).toBe('3');
    expect(bars[0].style.height).toBe('40%');
  });
});
