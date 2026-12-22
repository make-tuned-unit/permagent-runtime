/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useCommandCenter } from '../../lib/store';
import { VoiceBriefs } from './VoiceBriefs';
import { FollowHenryBar, FollowHenryButton, HenryFollowProvider } from './HenryFollow';

const data = vi.hoisted(() => ({
  showAll: vi.fn(), decisions: [] as unknown[],
  read: vi.fn<(path: string, options?: RequestInit) => Promise<unknown>>(),
}));
vi.mock('../../lib/api', () => ({ apiFetch: data.read, api: {} }));
vi.mock('./decisions/useDecisions', () => ({
  useDecisions: () => ({ showAll: data.showAll, data: { decisions: data.decisions } }),
}));
vi.mock('./decisions/DecisionInbox', () => ({
  DecisionInbox: ({ focusId, onClose }: { focusId: string; onClose: () => void }) =>
    <div role="dialog">Review {focusId}<button onClick={onClose}>Close review</button></div>,
}));

const path = '/api/voice/briefs';
const draft = () => ({
  id: 'request-1', source: 'watch', status: 'pending', expires_at: Date.now() / 1000 + 900,
  transcript: 'Send to Home, create project Cedar and research pricing',
  project_id: null, site_url: null, approval_id: null, goal_id: null, steps: [] as string[], analytics: null,
  plan: { kind: 'project', project: 'Cedar', create: true, note: 'Review trial plan', research: 'Pricing', goal: 'Ship checkout', analytics: true },
});
const audit = () => ({
  ...draft(), project_id: 'p-1', site_url: 'https://example.test/',
  plan: { kind: 'guard', project: 'Cedar', create: false, note: null, research: null, goal: null, analytics: true },
});
const gate = (action: string, id: string, project: string | null = 'p-1') => ({
  id, status: 'open', kind: 'risk_gate', tier: 2, project_id: project,
  detail: 'Full scope', payload: { action_class: action, description: 'Full scope' },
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
  data.showAll.mockReset();
  data.decisions = [gate('voice_project_audit', 'decision-1')];
  // Use a deterministic, empty Grow configuration even on Node without Web Storage.
  vi.stubGlobal('localStorage', { getItem: () => null });
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});


describe('Home and the live Follow window', () => {
  const stream = (item: ReturnType<typeof draft>) => ({
    id: item.id, source: item.source, project: item.plan.project, project_id: item.project_id,
    status: item.status, phase: 'Check the current request', goal_id: null, note_id: null,
    browser: false, created: false, report: false,
  });
  const followPage = async () => act(async () => { root.render(
    <HenryFollowProvider enabled>
      <FollowHenryBar /><FollowHenryButton /><VoiceBriefs />
    </HenryFollowProvider>,
  ); });
  const panelId = () => host.querySelector('#henry-requests')?.getAttribute('data-request-id');
  const bar = () => host.querySelector('[data-follow-controls]')?.textContent;
  const running = () => ({ ...draft(), status: 'running', steps: ['Preparing report'] });
  const another = () => ({ ...draft(), id: 'second', plan: { ...draft().plan, project: 'Aurora' } });
  const listen = (items: unknown[], briefs: unknown[]) => {
    data.read.mockImplementation(async url => url === '/api/voice/follow' ? { items } : { briefs });
  };

  beforeEach(() => {
    useCommandCenter.setState({
      agentName: 'Aria', pendingBrowserNavigationRequestId: null,
      goalDetail: null, activeMeeting: null, overlayBlockingBrowser: 0,
    });
  });

  it('shows the exact running request even when a newer pending request would normally win', async () => {
    const a = running();
    const b = another();
    listen([stream(a), stream(b)], [a, b]);
    await followPage();
    expect(panelId()).toBe(b.id);
    await click('Follow');
    expect(bar()).toContain('Following Aria · Cedar');
    expect(panelId()).toBe(a.id);
    await click('›'); // Assistive activation can arrive without pointer-down.
    expect(bar()).toContain('Following paused');
    expect(panelId()).toBe(b.id);
    await tick(3000);
    expect(panelId()).toBe(b.id);
    await click('Resume');
    expect(panelId()).toBe(a.id);
    await click('Done');
    expect(bar()).toBeUndefined();
    expect(writes()).toHaveLength(0);
  });

  it('keeps the correct review button under the pointer through pause and a new arrival', async () => {
    const a = { ...audit(), source: 'phone', approval_id: 'decision-1' };
    const b = { ...another(), ...audit(), id: 'second', status: 'completed', fix_decision_id: 'decision-2',
      plan: { ...audit().plan, project: 'Aurora' } };
    listen([stream(draft()), { ...stream(another()), status: 'completed' }], [a, b]);
    await followPage();
    expect(panelId()).toBe(b.id);
    await click('Follow');
    expect(panelId()).toBe(a.id);
    const review = button('Review in Decisions')!;
    act(() => review.dispatchEvent(new Event('pointerdown', { bubbles: true })));
    expect(bar()).toContain('Following paused');
    expect(button('Review in Decisions')).toBe(review);
    await act(async () => { review.click(); });
    expect(host.querySelector('[role="dialog"]')?.textContent).toContain('Review decision-1');
    const latest = { ...draft(), id: 'third' };
    listen([stream(latest)], [a, b, latest]);
    await tick(4100);
    expect(panelId()).toBe(a.id);
    expect(host.querySelector('[role="dialog"]')?.textContent).toContain('Review decision-1');
    expect(writes()).toHaveLength(0);
  });

  it('reloads lagging details without exposing unrelated approvals and releases a missing target', async () => {
    const a = draft();
    const b = another();
    listen([stream(b)], [a]);
    await followPage();
    expect(button('Approve request')).toBeTruthy();
    await click('Follow');
    expect(bar()).toContain('Aurora');
    expect(host.textContent).toContain('Loading the current request');
    expect(button('Approve request')).toBeUndefined();
    expect(data.read.mock.calls.filter(([url]) => url === path)).toHaveLength(2);
    listen([], [a]);
    await tick(1600);
    expect(bar()).toContain('Waiting for a phone or watch request');
    expect(panelId()).toBe(a.id);
    expect(writes()).toHaveLength(0);
  });

  it('holds stale approval controls until the actual running details catch up', async () => {
    const stale = draft();
    const a = running();
    listen([stream(a)], [stale]);
    await followPage();
    await click('Follow');
    expect(button('Approve request')).toBeUndefined();
    expect(host.textContent).toContain('Loading the current request');
    listen([stream(a)], [a]);
    await tick(4050);
    expect(button('Stop after this step')).toBeTruthy();
    expect(writes()).toHaveLength(0);
  });

  it('keeps the same project in view while the browser owns navigation, then scrolls once', async () => {
    const a = running();
    const b = another();
    listen([{ ...stream(a), browser: true }, stream(b)], [a, b]);
    await followPage();
    const heading = host.querySelector('h2')!;
    heading.scrollIntoView = vi.fn();
    vi.spyOn(heading, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 1500, 200, 30));
    await click('Follow');
    expect(panelId()).toBe(a.id);
    const done = { ...a, status: 'completed' };
    listen([{ ...stream(done), browser: true, report: true }, stream(b)], [done, b]);
    await tick(2100);
    expect(panelId()).toBe(a.id);
    expect(heading.scrollIntoView).not.toHaveBeenCalled();
    await tick(2200);
    expect(panelId()).toBe(a.id);
    expect(heading.scrollIntoView).toHaveBeenCalledTimes(1);
    expect(writes()).toHaveLength(0);
  });

  it('does not scroll to a late preview after a person interrupts the handoff', async () => {
    const a = draft();
    const b = another();
    listen([stream(b)], [a]);
    await followPage();
    let finish!: (value: unknown) => void;
    data.read.mockImplementation(url => url === path
      ? new Promise(resolve => { finish = resolve; }) : Promise.resolve({ items: [stream(b)] }));
    await click('Follow');
    expect(host.textContent).toContain('Loading the current request');
    act(() => host.dispatchEvent(new Event('wheel', { bubbles: true })));
    const heading = host.querySelector('h2')!;
    heading.scrollIntoView = vi.fn();
    vi.spyOn(heading, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 1500, 200, 30));
    await act(async () => { finish({ briefs: [a, b] }); });
    expect(bar()).toContain('Following paused');
    expect(heading.scrollIntoView).not.toHaveBeenCalled();
    expect(writes()).toHaveLength(0);
  });

  it.each([[-60, true], [300, false], [1400, true]] as const)(
    'reveals the matching heading at y=%i only if the request has left the visible window', async (y, moves) => {
      const a = running();
      const b = another();
      listen([stream(a), stream(b)], [a, b]);
      await followPage();
      const heading = host.querySelector('h2')!;
      const scroll = vi.fn();
      heading.scrollIntoView = scroll;
      vi.spyOn(heading, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, y, 200, 30));
      await click('Follow');
      expect(heading.textContent).toContain('Cedar');
      await tick(3200);
      expect(scroll).toHaveBeenCalledTimes(moves ? 1 : 0);
      act(() => host.dispatchEvent(new Event('wheel', { bubbles: true })));
      listen([stream(b)], [b]);
      await tick(4800);
      expect(scroll).toHaveBeenCalledTimes(moves ? 1 : 0);
      expect(writes()).toHaveLength(0);
    },
  );

  it('also observes the visible bounds of the Home scroll pane', async () => {
    const a = running();
    listen([stream(a)], [a]);
    await followPage();
    const heading = host.querySelector('h2')!;
    heading.scrollIntoView = vi.fn();
    vi.spyOn(heading, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 560, 200, 30));
    host.style.overflowY = 'auto';
    Object.defineProperties(host, { scrollHeight: { value: 1000 }, clientHeight: { value: 400 } });
    vi.spyOn(host, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 80, 500, 400));
    await click('Follow');
    expect(heading.scrollIntoView).toHaveBeenCalledWith({ block: 'nearest', inline: 'nearest' });
  });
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

  it('states what a code goal may change before approval, and never approves a changed scope', async () => {
    const scope = 'The goal may change any file in this project.';
    const code = { ...draft(), scope };
    serve(code);
    await show();
    expect(host.textContent).toContain(scope);
    const shown = [...host.querySelectorAll('div')].find(d => d.textContent === scope)!;
    expect(shown.compareDocumentPosition(button('Approve request')!) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    serve({ ...code, scope: null });
    await click('Approve request');
    expect(writes()).toHaveLength(0);
    expect(host.textContent).toContain('This request changed');
    await tick(4100);
    expect(host.textContent).not.toContain(scope);
    serve({ ...code, scope: 7 });
    await tick(4100);
    expect(button('Approve request')).toBeUndefined();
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

  it('selects the latest relevant work, anchors it for follow mode and keeps the original text closed', async () => {
    const recent = { ...draft(), source: 'phone', id: 'second', status: 'running', steps: ['Measuring one page load'] };
    const handled = { ...draft(), id: 'third', status: 'completed', steps: ['Saved an older note'] };
    serve(draft(), recent, handled);
    await show();
    const slab = () => host.querySelector('#henry-requests');
    expect(slab()?.getAttribute('data-request-id')).toBe('second');
    expect(slab()?.textContent).toContain('Phone request');
    expect(slab()?.querySelector('[role=status]')?.textContent).toContain('Measuring one page load');
    expect(slab()?.querySelector('blockquote')?.closest('details')?.open).toBe(false);
    expect(slab()?.querySelector('svg')?.getAttribute('aria-hidden')).toBe('true');
    const next = host.querySelector<HTMLButtonElement>('[aria-label="Next request"]')!;
    next.focus();
    await act(async () => { next.click(); });
    expect(document.activeElement).toBe(next);
    expect(slab()?.getAttribute('data-request-id')).toBe('request-1');
    expect(slab()?.querySelector('summary')?.textContent).toBe('Original request');
    const newest = { ...draft(), id: 'latest', status: 'pending' };
    serve(draft(), recent, handled, newest);
    await tick(1200);
    expect(slab()?.getAttribute('data-request-id')).toBe('latest');
    expect(writes()).toHaveLength(0);
  });

  it('preserves project work text and opens the tier-two creation decision without a project ID', async () => {
    const note = 'Review plan\n<em>Important</em>';
    const typed = { ...draft(), source: 'phone', approval_id: 'create', plan: { ...draft().plan, note } };
    data.decisions = [gate('voice_project_work', 'create', null)];
    serve(typed);
    await show();
    expect(host.querySelector('ul')?.textContent).toContain(note);
    expect(host.querySelector('em')).toBeNull();
    expect(button('Approve request')).toBeUndefined();
    await click('Review in Decisions');
    expect(host.querySelector('[role=dialog]')?.textContent).toContain('Review create');
    await click('Close review');
    expect(document.activeElement).toBe(button('Review in Decisions'));
    expect(writes()).toHaveLength(0);
  });

  it('follows a matching fix review, then restores focus and opens each distinct goal in its project', async () => {
    const fix = { ...audit(), source: 'phone', status: 'completed', approval_id: 'prior', fix_decision_id: 'fix' };
    data.decisions = [gate('voice_project_audit', 'prior'), gate('voice_guard_fixes', 'fix')];
    serve(fix);
    await show();
    expect(host.textContent).toContain('Guard fixes are ready for review');
    expect(button('Dismiss')).toBeUndefined();
    await click('Review fixes');
    expect(host.querySelector('[role=dialog]')?.textContent).toContain('Review fix');
    serve({ ...fix, fix_decision_id: null, fix_goal_ids: ['goal-a', 'goal-b'], goals: [
      { id: 'goal-a', stage: 'review', verified_commit: '111aaaa'.padEnd(40, '1'), guard_recheck: 'pending' },
      { id: 'goal-b', stage: 'running', landed_commit: null, live_commit: null },
    ] });
    await tick(4000);
    expect(host.querySelector('[role=dialog]')).toBeNull();
    expect(button('Review fixes')).toBeUndefined();
    expect(document.activeElement).toBe(host.querySelector('h2'));
    const goals = host.querySelector('details')!;
    expect(goals.querySelector('summary')?.textContent).toContain('2 goals · 1 running · 1 in review');
    await act(async () => { goals.querySelector('summary')!.click(); });
    expect(goals.textContent).toContain('Tests passed');
    expect(goals.textContent).not.toContain('Verified');
    expect(goals.textContent).toContain('111aaaa');
    expect(goals.textContent).toContain('Guard recheck pending');
    expect(goals.textContent).not.toMatch(/Landed|Live|Guard recheck passed/);
    await click('Track goal 1');
    await click('Track goal 2');
    expect(useCommandCenter.getState().openGoalDetail).toHaveBeenCalledWith('p-1', 'goal-a');
    expect(useCommandCenter.getState().openGoalDetail).toHaveBeenCalledWith('p-1', 'goal-b');
    expect(writes()).toHaveLength(0);
  });

  it('shows only independently supplied commit and recheck evidence for a goal', async () => {
    const done = { ...audit(), status: 'completed', goal_id: 'g', fix_goal_ids: ['g'] };
    const head = '11223344'.repeat(5);
    const goal = { id: 'g', stage: 'complete', verified_commit: head, landed_commit: head, guard_recheck: 'passed' };
    serve({ ...done, goals: [goal] });
    await show();
    expect(button('Track goal')).toBeDefined();
    expect(host.textContent).toContain('Guard recheck passed');
    expect(host.textContent).toContain('Landed');
    expect(host.textContent).not.toContain('Live');
    expect(host.textContent).toContain('Deployment unconfirmed');
    serve({ ...done, goals: [{ ...goal, live_commit: head }] });
    await tick(4000);
    expect(host.textContent).toContain('Verified · Landed · Live');
    expect(host.textContent).not.toContain('Deployment unconfirmed');
    expect(host.querySelector('span[role="group"]')?.getAttribute('aria-label')).toContain(head);
    for (const guard_recheck of ['pending', null]) {
      serve({ ...done, goals: [{ ...goal, live_commit: head, guard_recheck }] });
      await tick(4000);
      expect(host.textContent).not.toContain('Live');
      expect(host.textContent).toContain('Deployment unconfirmed');
    }
    for (const changes of [
      { live_commit: '7788990' }, { landed_commit: 'b'.repeat(40) }, { live_commit: 'x'.repeat(40) },
      { stage: 'running' }, { stage: 'review' }, { live_commit: head, verified_commit: null },
      { verified_commit: null, landed_commit: null, guard_recheck: 'passed' },
      { verified_commit: '111', landed_commit: '111', live_commit: '111' },
    ]) {
      serve({ ...done, goals: [{ ...goal, ...changes }] });
      await tick(4000);
      expect(host.textContent).toContain('Revision evidence does not match');
      expect(host.textContent).not.toMatch(/Verified|Landed|Live|Guard recheck passed/);
    }
    serve({ ...done, goals: [{ id: 'g', stage: 'complete', landed_commit: 'a'.repeat(64) }] });
    await tick(4000);
    expect(host.textContent).toContain('Landed');
    expect(host.textContent).toContain('Verification unconfirmed');
    expect(host.textContent).toContain('Deployment unconfirmed');
  });

  it('does not redirect a fix tap to a replaced gate or a decision for another project', async () => {
    const fix = { ...audit(), status: 'completed', fix_decision_id: 'fix' };
    serve(fix);
    await show();
    serve({ ...fix, fix_decision_id: 'replacement' });
    data.decisions = [gate('voice_guard_fixes', 'replacement', 'other-project')];
    await click('Review fixes');
    expect(host.textContent).toContain('This request changed');
    expect(data.showAll).not.toHaveBeenCalled();
    await click('Review fixes');
    expect(host.querySelector('[role=dialog]')).toBeNull();
    expect(host.textContent).toContain('This approval is unavailable');
    expect(writes()).toHaveLength(0);
  });

  it('does not post if another request started while the owner was reviewing', async () => {
    const waiting = draft();
    serve(waiting);
    await show();
    serve({ ...waiting, id: 'started', status: 'running' }, waiting);
    await click('Approve request');
    expect(writes()).toHaveLength(0);
    expect(button('Approve request')?.disabled).toBe(true);
    expect(host.textContent).toContain('Another request is in progress');
  });

  it('only uses evidence for linked goals and cannot open an unrelated goal', async () => {
    serve({ ...audit(), status: 'completed', fix_goal_ids: ['owned'],
      goals: [{ id: 'other', stage: 'complete', live_commit: '11223344' }] });
    await show();
    expect(host.textContent).not.toContain('11223344');
    await click('Track goal');
    expect(useCommandCenter.getState().openGoalDetail).toHaveBeenCalledWith('p-1', 'owned');
    expect(writes()).toHaveLength(0);
  });

  it('rejects ambiguous reads and clears a private preview while the window is hidden', async () => {
    const first = draft();
    serve(first);
    await show();
    data.read.mockResolvedValueOnce({ briefs: [first, first] });
    await click('Approve request');
    expect(writes()).toHaveLength(0);
    const hidden = vi.spyOn(document, 'hidden', 'get').mockReturnValue(true);
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')); });
    expect(host.textContent).toBe('');
    const reads = data.read.mock.calls.length;
    await tick(10_000);
    expect(data.read).toHaveBeenCalledTimes(reads);
    hidden.mockReturnValue(false);
    serve();
    await act(async () => { document.dispatchEvent(new Event('visibilitychange')); });
    expect(host.textContent).toBe('');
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
