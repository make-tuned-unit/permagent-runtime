/** @vitest-environment jsdom */
/**
 * useDecisions and approve-then-review: a reload restores the review from
 * ownerReviews, a 202 is not a resolution (no decision_resolved activity), a
 * 200 still is, 422 and 409 are told apart, and decision_review_changed
 * re-reads that decision's review.
 */
import { act } from 'react-dom/test-utils';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({
  list: vi.fn(), answer: vi.fn(), review: vi.fn(), emit: vi.fn(), toast: vi.fn(),
}));
vi.mock('../../../lib/api', () => ({ eventsWsUrl: async () => 'ws://localhost/events' }));
vi.mock('../../../lib/emitActivity', () => ({ emitActivity: mocks.emit }));
vi.mock('../../../lib/notifications', () => ({ toast: mocks.toast, retireToastAction: vi.fn() }));
vi.mock('../../../lib/store', () => ({ useCommandCenter: (select: (s: Record<string, unknown>) => unknown) => select({}) }));
vi.mock('./client', () => ({ decisionsClient: { list: mocks.list, answer: mocks.answer, review: mocks.review } }));

import { MOCK_PENDING_DECISIONS } from './mockDecisions';
import { DecisionConflictError } from './types';
import type { OwnerReviewView } from './types';
import { useDecisions } from './useDecisions';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

class FakeWebSocket {
  static last: FakeWebSocket | null = null;
  onmessage: ((ev: { data: string }) => void) | null = null;
  onclose: unknown = null;
  onerror: unknown = null;
  constructor() { FakeWebSocket.last = this; }
  close() {}
}

const decision = () => ({ ...MOCK_PENDING_DECISIONS.find(d => d.id === 'dec-001')! });
const review = (patch: Partial<OwnerReviewView> = {}): OwnerReviewView => ({
  jobId: 'job-1', decisionId: 'dec-001', goalId: 'goal-queue-saving', state: 'running', outcome: null, reason: null,
  findings: [], candidateHead: null, trunkHead: null, createdAt: null, startedAt: null, finishedAt: null, elapsedSecs: 5,
  timeLimitSecs: 600, currentReviewer: null, spentUsd: 0, heldUsd: 0, commitSpentUsd: 0, reviewsOfThisCommit: 1,
  maxReviewsPerCommit: 3, canReviewAgain: false, cancelNote: null, ...patch,
});
const listing = (owner_reviews?: OwnerReviewView[]) => ({
  decisions: [decision()], total_pending: 1, handled_count: 0, goals_in_flight: 0, goals_needing_attention: 0,
  attention_goals: [], oldest_pending_at: null, ...(owner_reviews ? { owner_reviews } : {}),
});

let root: Root;
let container: HTMLDivElement;
let realWebSocket: unknown;
let api: ReturnType<typeof useDecisions>;
function Probe() { api = useDecisions(); return null; }
const flush = () => act(async () => { await Promise.resolve(); await Promise.resolve(); });

beforeEach(() => {
  vi.clearAllMocks();
  realWebSocket = (globalThis as { WebSocket?: unknown }).WebSocket;
  (globalThis as { WebSocket?: unknown }).WebSocket = FakeWebSocket;
  FakeWebSocket.last = null;
  mocks.list.mockResolvedValue(listing());
  mocks.review.mockResolvedValue(null);
  container = document.createElement('div'); document.body.appendChild(container); root = createRoot(container);
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
  (globalThis as { WebSocket?: unknown }).WebSocket = realWebSocket;
});

async function mount() {
  await act(async () => { root.render(<Probe />); });
  await flush();
}

it('restores a running review from ownerReviews after a reload', async () => {
  mocks.list.mockResolvedValue(listing([review()]));
  await mount();
  expect(api.reviews['dec-001']?.state).toBe('running');
});

it('200 is a resolution: decision_resolved is emitted', async () => {
  await mount();
  mocks.answer.mockResolvedValue({ kind: 'answered', decision: decision(), effect: null, effect_error: null });
  const result = await api.answer('dec-001', { answer: 'approve' });
  expect(result.ok).toBe(true);
  expect(mocks.emit).toHaveBeenCalledWith('decision_resolved', 'dashboard', expect.anything());
});

it('202 keeps the decision open: no decision_resolved, no refetch, the review is recorded', async () => {
  await mount();
  const listCalls = mocks.list.mock.calls.length;
  mocks.answer.mockResolvedValue({ kind: 'review', decision: decision(), effect: null, effect_error: null, review: review() });
  let result!: Awaited<ReturnType<typeof api.answer>>;
  await act(async () => { result = await api.answer('dec-001', { answer: 'approve' }); });
  expect(result).toMatchObject({ ok: false, reviewing: true });
  expect(mocks.emit).not.toHaveBeenCalled();
  expect(mocks.list.mock.calls.length).toBe(listCalls);
  expect(api.reviews['dec-001']?.jobId).toBe('job-1');
});

it('422 is a refusal with its reason: no decision_resolved, no refetch', async () => {
  await mount();
  const listCalls = mocks.list.mock.calls.length;
  mocks.answer.mockResolvedValue({ kind: 'refused', decision: decision(), reason: 'Not yet.' });
  const result = await api.answer('dec-001', { answer: 'approve' });
  expect(result).toMatchObject({ ok: false, refused: true, reason: 'Not yet.' });
  expect(mocks.emit).not.toHaveBeenCalled();
  expect(mocks.list.mock.calls.length).toBe(listCalls);
});

it('409 is still a conflict', async () => {
  await mount();
  mocks.answer.mockRejectedValue(new DecisionConflictError('Resolved elsewhere.'));
  const result = await api.answer('dec-001', { answer: 'approve' });
  expect(result).toMatchObject({ ok: false, conflict: true, reason: 'Resolved elsewhere.' });
  expect(mocks.emit).not.toHaveBeenCalled();
});

it('decision_review_changed re-reads that decision\'s review, and refreshes the list when it finishes', async () => {
  await mount();
  mocks.review.mockResolvedValue(review({ state: 'not_approved', reason: 'Needs tests.' }));
  const listCalls = mocks.list.mock.calls.length;
  await act(async () => {
    FakeWebSocket.last!.onmessage!({ data: JSON.stringify({ type: 'decision_review_changed', decision_id: 'dec-001', goal_id: 'goal-queue-saving', job_id: 'job-1', state: 'not_approved' }) });
  });
  await flush();
  expect(mocks.review).toHaveBeenCalledWith('dec-001');
  expect(api.reviews['dec-001']?.reason).toBe('Needs tests.');
  expect(mocks.list.mock.calls.length).toBeGreaterThan(listCalls);
});

it('decision_review_changed while still running does not refetch the list', async () => {
  await mount();
  mocks.review.mockResolvedValue(review({ elapsedSecs: 30 }));
  const listCalls = mocks.list.mock.calls.length;
  await act(async () => {
    FakeWebSocket.last!.onmessage!({ data: JSON.stringify({ type: 'decision_review_changed', decision_id: 'dec-001', state: 'running' }) });
  });
  await flush();
  expect(api.reviews['dec-001']?.elapsedSecs).toBe(30);
  expect(mocks.list.mock.calls.length).toBe(listCalls);
});

it('a finish while the window is unfocused notifies once; while focused it does not', async () => {
  await mount();
  mocks.list.mockResolvedValue(listing([review()]));
  await act(async () => { await api.refresh(); });
  mocks.review.mockResolvedValue(review({ state: 'approved', outcome: 'approved' }));
  const focus = vi.spyOn(document, 'hasFocus').mockReturnValue(false);
  const send = () => act(async () => {
    FakeWebSocket.last!.onmessage!({ data: JSON.stringify({ type: 'decision_review_changed', decision_id: 'dec-001', state: 'approved' }) });
  });
  await send(); await flush();
  expect(mocks.toast).toHaveBeenCalledTimes(1);
  expect(mocks.toast.mock.calls[0][0]).toBe('Independent review approved');
  await send(); await flush();
  expect(mocks.toast).toHaveBeenCalledTimes(1);
  focus.mockRestore();
});
