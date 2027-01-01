/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useCommandCenter } from '../../lib/store';
import { mayShowMobileRequest } from '../../lib/browserNavigationRequest';
import { HenryFollowProvider, FollowHenryButton, FollowHenryBar, nextRequest, revealRequest } from './HenryFollow';

const read = vi.hoisted(() => vi.fn<(path: string, options?: RequestInit) => Promise<unknown>>());
vi.mock('../../lib/api', () => ({ apiFetch: read, api: {} }));

let root: Root;
let host: HTMLDivElement;
const card = vi.fn();
const note = vi.fn();
const workspace = vi.fn();
const pending = {
  id: 'r-1', status: 'pending', source: 'phone', project: 'Aurora', phase: 'Review in Decisions',
  project_id: 'p-1', goal_id: null, note_id: null, browser: false, created: false, report: false,
} as const;
const done = { ...pending, status: 'completed', goal_id: 'g-1', phase: 'Goal saved' } as const;
const show = (enabled = true) => act(async () => { root.render(
  <HenryFollowProvider enabled={enabled}>
    <FollowHenryBar /><FollowHenryButton /><button type="button">Other work</button>
  </HenryFollowProvider>,
); });
const click = (label: string) => act(async () => {
  [...host.querySelectorAll('button')].find(b => b.textContent === label)!.click();
});
const tick = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
const serve = (...items: unknown[]) => read.mockResolvedValue({ items });

beforeEach(() => {
  (globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
  vi.useFakeTimers();
  vi.clearAllMocks();
  read.mockReset();
  useCommandCenter.setState({
    agentName: 'Henry', activePanel: 'chat', activeWorkspaceId: 'home', pendingBrowserNavigationRequestId: null,
    workspaces: ['dashboard', 'projects', 'build'].map(tool => ({
      id: tool === 'dashboard' ? 'home' : tool, name: tool, layoutJson: { type: 'panel', tool, config: {} }, orderIndex: 0,
    } as never)),
    goalDetail: null, activeMeeting: null, overlayBlockingBrowser: 0,
    pendingBrowserNavigationDeadlineUnixMs: null,
    openCardOnBoard: card, focusProjectNote: note, switchWorkspace: workspace,
  });
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.useRealTimers();
});

describe('Follow Henry', () => {
  it('shows the current configured identity and uses a neutral name while unavailable', async () => {
    useCommandCenter.setState({ agentName: '  ' });
    serve(pending);
    await show();
    expect(host.querySelector('[aria-label="Follow your agent"]')).toBeTruthy();
    act(() => useCommandCenter.setState({ agentName: 'Tess' }));
    expect(host.querySelector('[aria-label="Follow Tess"]')).toBeTruthy();
    await click('Follow');
    expect(host.textContent).toContain('Following Tess');
    act(() => useCommandCenter.setState({ agentName: 'Nico' }));
    expect(host.textContent).toContain('Following Nico');
    expect(read).toHaveBeenCalledTimes(1);
  });

  it('clears the subscription when the window stops being eligible', async () => {
    serve(pending);
    await show();
    await click('Follow');
    await show(false);
    await tick(3200);
    await show(true);
    await tick(3200);
    expect(read).toHaveBeenCalledTimes(1);
    expect(host.querySelector('[data-follow-controls]')).toBeNull();
    expect(host.querySelector('[aria-label="Follow Henry"]')).toBeTruthy();
  });

  it('is opt-in, read-only, Mac only, and does not replay finished requests', async () => {
    serve(done);
    await show(false);
    expect(host.textContent).not.toContain('Follow');
    await show();
    expect(read).not.toHaveBeenCalled();
    await click('Follow');
    expect(read).toHaveBeenCalledWith('/api/voice/follow', expect.objectContaining({ cache: 'no-store' }));
    expect(host.textContent).toContain('Waiting for a phone or watch request');
    await tick(3200);
    expect(card).not.toHaveBeenCalled();
    expect(read.mock.calls.every(([,options]) => !options?.method)).toBe(true);
    await click('Done');
    const count = read.mock.calls.length;
    await tick(5000);
    expect(read.mock.calls).toHaveLength(count);
  });

  it('waits on Meetings and follows on Home even with a remembered meeting', async () => {
    useCommandCenter.getState().openMeeting('recent');
    expect(revealRequest(done)).toBe(false);
    useCommandCenter.getState().setActivePanel('chat');
    serve(pending);
    await show();
    await click('Follow');
    expect(host.textContent).toContain('Review in Decisions');
    serve(done);
    await tick(1600);
    expect(card).toHaveBeenCalledWith('p-1', 'g-1');
    expect(useCommandCenter.getState().activeMeeting?.meetingId).toBe('recent');
    act(() => useCommandCenter.getState().openMeeting('next'));
    await tick(1600);
    expect(host.textContent).toContain('Following paused');
  });

  it('tracks new work even when it completes between reads and reveals the exact card once', async () => {
    serve(pending);
    await show();
    await click('Follow');
    expect(host.textContent).toContain('Review in Decisions');
    serve(done);
    await tick(1600);
    expect(host.textContent).toContain('Goal saved');
    expect(card).toHaveBeenCalledWith('p-1', 'g-1');
    await tick(5000);
    expect(card).toHaveBeenCalledTimes(1);
    serve(done, { ...done, id: 'r-2', phase: 'Note saved', note_id: 'n-2', goal_id: null });
    await tick(1600);
    expect(note).toHaveBeenCalledWith('p-1','n-2');
  });

  it.each(['pointerdown', 'click', 'wheel', 'keydown'])('pauses immediately on %s and ignores the in-flight answer', async type => {
    let resolve!: (data: unknown) => void;
    read.mockResolvedValueOnce({ items: [pending] }).mockImplementationOnce(() => new Promise(r => { resolve = r; }));
    await show();
    await click('Follow');
    await tick(1600);
    act(() => host.dispatchEvent(new Event(type, { bubbles: true })));
    expect(read.mock.calls[1][1]?.signal?.aborted).toBe(true);
    await act(async () => { resolve({ items: [done] }); });
    expect(card).not.toHaveBeenCalled();
    expect(host.textContent).toContain('Following paused');
    serve(done);
    await click('Resume');
    expect(card).not.toHaveBeenCalled();
    expect(host.textContent).not.toContain('Goal saved');
  });

  it('gives the owner priority while a phone-approved audit is arriving', async () => {
    const allowed = () => mayShowMobileRequest(useCommandCenter.getState(), document);
    serve();
    await show();
    expect(allowed()).toBe(true); // A separate Follow opt-in is optional for a reviewed load.
    await click('Follow');
    expect(allowed()).toBe(true);
    await click('Other work');
    expect(allowed()).toBe(false);
    await click('Resume');
    expect(allowed()).toBe(true);
    await click('Done');

    const field = host.appendChild(document.createElement('textarea'));
    field.focus();
    expect(allowed()).toBe(false);
    field.remove();
    const modal = host.appendChild(document.createElement('div'));
    modal.setAttribute('aria-modal', 'true');
    expect(allowed()).toBe(false);
    modal.remove();
    useCommandCenter.getState().openMeeting('current');
    expect(allowed()).toBe(false);
    useCommandCenter.getState().setActivePanel('chat');
    const visible = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('hidden');
    try { expect(allowed()).toBe(false); } finally { visible.mockRestore(); }
    expect(allowed()).toBe(true);
  });

  it('resumes after a native handoff deadline without clearing the outstanding request', async () => {
    useCommandCenter.setState({
      pendingBrowserNavigationRequestId: 'orphan',
      pendingBrowserNavigationDeadlineUnixMs: Date.now() + 3_000,
    });
    serve(pending);
    await show();
    await click('Follow');
    serve(done);
    await tick(2_900);
    expect(card).not.toHaveBeenCalled();
    await tick(1_000);
    expect(card).toHaveBeenCalledExactlyOnceWith('p-1', 'g-1');
    expect(useCommandCenter.getState().pendingBrowserNavigationRequestId).toBe('orphan');
  });

  it('leaves an active browser acknowledgement alone and drops a cancelled return to Home', async () => {
    useCommandCenter.setState({ activeWorkspaceId: 'build' });
    const browsing = { ...pending, status: 'running', browser: true, report: true };
    serve(browsing);
    await show();
    await click('Follow');
    expect(workspace).not.toHaveBeenCalled();
    serve({ ...browsing, status: 'completed', phase: 'Report ready' });
    await tick(1800);
    expect(workspace).not.toHaveBeenCalled();
    serve();
    await tick(4800);
    expect(workspace).not.toHaveBeenCalled();
    expect(host.textContent).not.toContain('Aurora');
  });

  it('does not steer past a local review, overlay, unacknowledged navigation or missing workspace', () => {
    useCommandCenter.setState({ activePanel: 'settings' });
    expect(revealRequest(done)).toBe(false);
    useCommandCenter.setState({ activePanel: 'chat', pendingBrowserNavigationRequestId:'waiting' });
    expect(revealRequest(done)).toBe(false);
    useCommandCenter.setState({ pendingBrowserNavigationRequestId:null, goalDetail: { projectId: 'other', cardId: 'review' } });
    expect(revealRequest(done)).toBe(false);
    useCommandCenter.setState({ goalDetail:null, workspaces:[] });
    expect(revealRequest(done)).toBe(false);
    expect(card).not.toHaveBeenCalled();
  });

  it('clears the old snapshot on failure without replaying a stale outcome', async () => {
    serve(pending);
    await show();
    await click('Follow');
    serve({ ...done, goal_id: '../outside' });
    await tick(1800);
    expect(host.textContent).toContain('Reconnecting');
    expect(host.textContent).not.toContain('Aurora');
    serve(done);
    await tick(5400);
    expect(card).not.toHaveBeenCalled();
  });

  it('recognizes new Guard goals on an already completed brief', () => {
    const complete = { ...pending, status: 'completed' as const };
    expect(nextRequest([complete], [done])).toBe(done);
    expect(nextRequest([done], [done])).toBeUndefined();
  });
});
