/** @vitest-environment jsdom
 *
 * A held approval on Home is never lost, never unseen, and never overridden
 * (Opus review B2, 2026-11-25): pinned on screen, cancelled with a plain
 * explanation when answered elsewhere, shared with the page's inbox/hero
 * through the held store, and sent (keepalive) on pagehide like the inbox does.
 */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Decision, DecisionsResponse } from '../decisions/types';

const fixture = vi.hoisted(() => ({
  data: null as DecisionsResponse | null, error: false, refresh: vi.fn(), pending: false, clear: vi.fn(),
  answer: vi.fn(async (..._a: unknown[]) => ({ ok: true })),
}));
vi.mock('../decisions/useDecisions', () => ({ useDecisions: () => ({ ...fixture, loading: !fixture.data, reviews: {} }) }));
vi.mock('../decisions/DecisionInbox', () => ({ DecisionInbox: () => null }));
vi.mock('../../settings/useSettings', () => ({ usePersona: () => ({ data: { display_name: 'Aria' } }) }));
vi.mock('../../world/shared/useOrchestratorName', () => ({ useOrchestratorName: () => 'Aria' }));
const toastMock = vi.hoisted(() => vi.fn());
vi.mock('../../../lib/notifications', () => ({ toast: toastMock, retireToastAction: vi.fn() }));
vi.mock('../../../lib/store', () => ({
  useCommandCenter: Object.assign(
    (select: (s: Record<string, unknown>) => unknown) => select({ pendingDecisionInbox: false, clearPendingDecisionInbox: fixture.clear, goalDetail: null }),
    { getState: () => ({ bumpPeople: () => {} }) },
  ),
}));
vi.mock('../../../lib/api', () => ({ apiFetch: vi.fn(), eventsWsUrl: async () => 'ws://localhost/events' }));
vi.mock('../../../lib/emitActivity', () => ({ emitActivity: vi.fn() }));
vi.mock('../../../lib/useLiveGoals', () => ({ useLiveGoals: () => ({ activeCount: 0, loaded: true }) }));
vi.mock('../decisions/DiscussionPane', () => ({ DiscussionPane: () => null }));
vi.mock('../decisions/EvidenceDigest', () => ({ EvidenceDigest: () => null }));
import { WaitingForYouCard, INLINE_HOLD_MS } from './WaitingForYouCard';
import { useDecisionReviewState } from '../decisions/DecisionReview';
import { HELD_STORE_KEY, useHeldElsewhere } from '../decisions/DecisionReview.heldStore';
import { motionCoordinator, resetSurfaceActivity } from '../../common/useSurfaceMotion';
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const dec = (id: string, over: Partial<Decision> = {}): Decision => ({
  id, kind: 'choice', goal_id: 'g', project_id: 'p', tier: 2, headline: `Review ${id}`, detail: 'd',
  payload: { options: [{ id: 'csv', label: 'Use CSV' }, { id: 'json', label: 'Use JSON' }], default: 'csv' },
  rank: 1, status: 'open', answer: null, answer_note: null, answer_choice_id: null, answer_input: null, acted_by: null,
  created_at: new Date(Date.now() - 3 * 3600_000).toISOString(), resolved_at: null, ...over,
});
const resp = (ds: Decision[], total = ds.length) => ({ total_pending: total, handled_count: 0, goals_needing_attention: 0, goals_in_flight: 1,
  oldest_pending_at: null, decisions: ds, attention_goals: [] }) as unknown as DecisionsResponse;

/** What the page's inbox / hero sees: the real review state over the same data. */
let seen: { queue: string[]; held: string[] } = { queue: [], held: [] };
function Probe() {
  const state = useDecisionReviewState({ ...fixture, loading: false, reviews: {} } as never, 'Aria');
  const held = useHeldElsewhere();
  seen = { queue: state.queue.ordered.map(d => d.id), held: [...held] };
  return null;
}

let host: HTMLDivElement; let root: Root;
beforeEach(() => {
  vi.useFakeTimers();
  localStorage.clear(); resetSurfaceActivity(); motionCoordinator.reset(); toastMock.mockClear(); fixture.refresh.mockClear();
  fixture.data = resp([dec('one'), dec('two')]);
  fixture.error = false; fixture.answer.mockReset(); fixture.answer.mockResolvedValue({ ok: true });
  host = document.createElement('div'); document.body.append(host); root = createRoot(host);
});
afterEach(() => { act(() => root.unmount()); host.remove(); vi.useRealTimers(); });
const render = () => act(() => root.render(<><WaitingForYouCard /><Probe /></>));
const btn = (name: RegExp) => [...host.querySelectorAll<HTMLButtonElement>('button')].find(b => name.test(b.getAttribute('aria-label') ?? b.textContent ?? ''))!;
const tile = (id: string) => host.querySelector<HTMLElement>(`[data-testid="waiting-tile-${id}"]`);
const status = (id: string) => host.querySelector<HTMLElement>(`[data-testid="waiting-status-${id}"]`);
const approve = (id = 'one') => btn(new RegExp(`^[^:]+: Review ${id}$`));
const settle = async (ms = 0) => { await act(async () => { vi.advanceTimersByTime(ms); await Promise.resolve(); await Promise.resolve(); }); };
const stored = () => JSON.parse(localStorage.getItem(HELD_STORE_KEY) ?? '[]') as Array<{ id: string }>;

describe('pinned: a held tile cannot drop out of the visible rows', () => {
  it('stays, with a working Undo, when four higher-ranked decisions arrive during the hold', async () => {
    render();
    act(() => approve('two').click());
    fixture.data = resp([dec('n1'), dec('n2'), dec('n3'), dec('n4'), dec('one'), dec('two')]);
    render();
    expect(tile('two')).toBeTruthy();
    expect(tile('two')!.dataset.outcome).toBe('held');
    expect(host.querySelectorAll('[data-testid^="waiting-tile-"]').length).toBeLessThanOrEqual(3);
    act(() => btn(/^Undo\b/).click());
    await settle(INLINE_HOLD_MS * 2);
    expect(fixture.answer).not.toHaveBeenCalled();
  });

  it('a held tile in a truncated list (total_pending > listed) is NOT treated as answered elsewhere when it falls off the cap', async () => {
    fixture.data = resp([dec('one')], 25);
    render();
    act(() => approve().click());
    fixture.data = resp([dec('x1'), dec('x2')], 25); // list capped; "one" pushed out, still pending
    render();
    expect(tile('one')!.dataset.outcome).toBe('held');
    await settle(INLINE_HOLD_MS + 10);
    expect(fixture.answer).toHaveBeenCalledTimes(1);
  });
});

describe('answered elsewhere during the hold', () => {
  it('cancels the hold, sends nothing, says so plainly, and stays until dismissed', async () => {
    render();
    act(() => approve().click());
    fixture.data = resp([dec('two')]);
    render();
    expect(tile('one')!.dataset.outcome).toBe('elsewhere');
    expect(status('one')!.textContent).toMatch(/^Answered elsewhere — your .+ was not sent\.$/);
    await settle(INLINE_HOLD_MS * 3);
    expect(fixture.answer).not.toHaveBeenCalled();
    expect(stored()).toEqual([]);
    expect(seen.held).toEqual([]);
    expect(tile('one')).toBeTruthy(); // not on a timer: until the owner dismisses it
    act(() => btn(/^Dismiss/).click());
    expect(tile('one')).toBeNull();
  });
});

describe('the page shares the hold', () => {
  it('while a tile holds Allow, the inbox and hero queue do not offer that decision (no contrary Deny)', async () => {
    render();
    expect(seen.queue).toEqual(['one', 'two']);
    act(() => approve().click());
    expect(seen.held).toEqual(['one']);
    expect(seen.queue).toEqual(['two']);
    expect(stored().map(h => h.id)).toEqual(['one']); // a quit inside the window is recovered by the next page
    await settle(INLINE_HOLD_MS + 10);
    expect(fixture.answer).toHaveBeenCalledTimes(1);
    expect(seen.held).toEqual([]);
    expect(stored()).toEqual([]);
  });

  it('Undo gives the decision back to the inbox and clears the stored hold', () => {
    render();
    act(() => approve().click());
    act(() => btn(/^Undo\b/).click());
    expect(seen.held).toEqual([]);
    expect(seen.queue).toEqual(['one', 'two']);
    expect(stored()).toEqual([]);
  });

  it('a refused answer gives the decision back too (it is open again)', async () => {
    fixture.answer.mockResolvedValue({ ok: false, refused: true, decision: dec('one'), reason: 'no' } as never);
    render();
    act(() => approve().click());
    await settle(INLINE_HOLD_MS + 10);
    expect(seen.queue).toContain('one');
  });
});

describe('leaving the page during the hold (the inbox contract)', () => {
  it('pagehide sends what is held as a keepalive request, once, and Undo no longer matters', async () => {
    render();
    act(() => approve().click());
    act(() => { window.dispatchEvent(new Event('pagehide')); });
    await settle(0);
    expect(fixture.answer).toHaveBeenCalledTimes(1);
    expect(fixture.answer.mock.calls[0][2]).toEqual({ keepalive: true });
    await settle(INLINE_HOLD_MS * 2); // the timer was cleared: no second send
    expect(fixture.answer).toHaveBeenCalledTimes(1);
  });

  it('unmount (navigating away) sends it now, keepalive, once', async () => {
    render();
    act(() => approve().click());
    act(() => root.render(<Probe />));
    await settle(0);
    expect(fixture.answer).toHaveBeenCalledTimes(1);
    expect(fixture.answer.mock.calls[0][2]).toEqual({ keepalive: true });
  });
});
