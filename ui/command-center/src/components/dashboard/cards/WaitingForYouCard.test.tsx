/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { Decision, DecisionsResponse } from '../decisions/types';

const fixture = vi.hoisted(() => ({
  data: null as DecisionsResponse | null, error: false, refresh: vi.fn(), pending: false, clear: vi.fn(),
  answer: vi.fn(async () => ({ ok: true })),
}));
vi.mock('../decisions/useDecisions', () => ({ useDecisions: () => ({ ...fixture, loading: !fixture.data }) }));
vi.mock('../decisions/DecisionInbox', () => ({ DecisionInbox: ({ onClose, focusId }: { onClose: () => void; focusId?: string | null }) => <div role="dialog" data-focus-id={focusId ?? ''}><button onClick={onClose}>Close</button></div> }));
vi.mock('../../settings/useSettings', () => ({ usePersona: () => ({ data: { display_name: 'Aria' } }) }));
vi.mock('../../world/shared/useOrchestratorName', () => ({ useOrchestratorName: () => 'Aria' }));
vi.mock('../../../lib/notifications', () => ({ toast: vi.fn() }));
vi.mock('../../../lib/store', () => ({ useCommandCenter: (select: (s: Record<string, unknown>) => unknown) => select({
  pendingDecisionInbox: fixture.pending, clearPendingDecisionInbox: fixture.clear,
}) }));
import { WaitingForYouCard, INLINE_HOLD_MS, inlineAction } from './WaitingForYouCard';
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const dec = (id: string, over: Partial<Decision> = {}): Decision => ({
  id, kind: 'approve_review', goal_id: 'g', project_id: 'p', tier: 2, headline: `Review ${id}`, detail: 'd', payload: {},
  rank: 1, status: 'open', answer: null, answer_note: null, answer_choice_id: null, answer_input: null, acted_by: null,
  created_at: new Date(Date.now() - 3 * 3600_000).toISOString(), resolved_at: null, ...over,
});
let host: HTMLDivElement; let root: Root;
beforeEach(() => {
  vi.useFakeTimers();
  fixture.data = { total_pending: 2, handled_count: 0, goals_needing_attention: 0, goals_in_flight: 1,
    oldest_pending_at: new Date(Date.now() - 3 * 3600_000).toISOString(),
    decisions: [dec('one'), dec('two', { kind: 'choice', payload: {} })], attention_goals: [] } as unknown as DecisionsResponse;
  fixture.error = false; fixture.pending = false; fixture.answer.mockClear(); fixture.answer.mockResolvedValue({ ok: true });
  host = document.createElement('div'); document.body.append(host); root = createRoot(host);
});
afterEach(() => { act(() => root.unmount()); host.remove(); vi.useRealTimers(); });
const render = () => act(() => root.render(<WaitingForYouCard />));
const btn = (name: RegExp) => [...host.querySelectorAll<HTMLButtonElement>('button')].find(b => name.test(b.getAttribute('aria-label') ?? b.textContent ?? ''))!;

it('shows each decision with its context and a Review, with exactly one primary', () => {
  render();
  expect(host.textContent).toContain('Waiting for you');
  expect(host.textContent).toContain('Review one');
  expect(host.querySelectorAll('[data-testid^="waiting-tile-"]')).toHaveLength(2);
  expect(host.querySelectorAll('.pa-btn--primary')).toHaveLength(1);
  expect(host.querySelector('[data-testid="waiting-tile-one"] .pa-btn--primary')).toBeTruthy();
});

it('holds an inline approval for Undo, then sends it once', async () => {
  const action = inlineAction(fixture.data!.decisions[0], 'Aria');
  expect(action).toBeTruthy();
  const approve = new RegExp(`^${action!.label}: Review one`);
  render();
  act(() => btn(approve).click());
  expect(fixture.answer).not.toHaveBeenCalled();
  act(() => btn(/^Undo$/).click());
  await act(async () => { vi.advanceTimersByTime(INLINE_HOLD_MS + 50); });
  expect(fixture.answer).not.toHaveBeenCalled();
  act(() => btn(approve).click());
  await act(async () => { vi.advanceTimersByTime(INLINE_HOLD_MS + 50); });
  expect(fixture.answer).toHaveBeenCalledOnce();
});

it('Review and Review all open the inbox', () => {
  render();
  act(() => btn(/^Review: Review one/).click());
  expect(host.querySelectorAll('[role="dialog"]')).toHaveLength(1);
});

it('a tile\'s Review opens the inbox on THAT decision; Review all opens it on the first', () => {
  render();
  act(() => btn(/^Review: Review two/).click());
  expect(host.querySelector('[role="dialog"]')!.getAttribute('data-focus-id')).toBe('two');
  act(() => btn(/^Close$/).click());
  expect(host.querySelector('[role="dialog"]')).toBeNull();
  act(() => btn(/^Open the decision inbox$/).click());
  expect(host.querySelector('[role="dialog"]')!.getAttribute('data-focus-id')).toBe('');
});

it('offers only Review when the verdict needs more than a click', () => {
  fixture.data!.decisions = [dec('x', { approveStartsReview: true })];
  render();
  expect(inlineAction(fixture.data!.decisions[0], 'Aria')).toBeNull();
  expect(host.querySelector('[data-testid="waiting-tile-x"] .pa-btn--primary')!.textContent).toBe('Review');
});

it('says so when nothing waits, and separates loading and failure from zero', () => {
  fixture.data!.total_pending = 0; fixture.data!.decisions = [];
  render();
  expect(host.querySelector('[data-testid="waiting-empty"]')!.textContent).toContain('Nothing is waiting for you.');
  fixture.data = null; render();
  expect(host.textContent).toContain('Checking decisions');
  fixture.error = true; render();
  expect(host.textContent).toContain("Couldn't load decisions");
  expect(host.textContent).not.toContain('Nothing is waiting');
});
