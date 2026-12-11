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
  maxReviewsPerCommit: 3, canReviewAgain: false, reviewAgainBlocked: null, cancelNote: null, ...patch,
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
  mocks.list.mockResolvedValue(listing([review({ state: 'not_approved', reason: 'Needs tests.' })]));
  const listCalls = mocks.list.mock.calls.length;
  await act(async () => {
    FakeWebSocket.last!.onmessage!({ data: JSON.stringify({ id: 'e1', type: 'decision_review_changed', timestamp: new Date(Date.now() + 1000).toISOString(), payload: { decision_id: 'dec-001', goal_id: 'goal-queue-saving', job_id: 'job-1', state: 'not_approved' } }) });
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
    FakeWebSocket.last!.onmessage!({ data: JSON.stringify({ id: 'e2', type: 'decision_review_changed', timestamp: new Date(Date.now() + 1000).toISOString(), payload: { decision_id: 'dec-001', state: 'running' } }) });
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
    FakeWebSocket.last!.onmessage!({ data: JSON.stringify({ id: 'e3', type: 'decision_review_changed', timestamp: new Date(Date.now() + 1000).toISOString(), payload: { decision_id: 'dec-001', state: 'approved' } }) });
  });
  await send(); await flush();
  expect(mocks.toast).toHaveBeenCalledTimes(1);
  expect(mocks.toast.mock.calls[0][0]).toBe('Independent review approved');
  await send(); await flush();
  expect(mocks.toast).toHaveBeenCalledTimes(1);
  focus.mockRestore();
});

const event = (payload: unknown) => act(async () => {
  FakeWebSocket.last!.onmessage!({ data: JSON.stringify({ id: 'e', type: 'decision_review_changed', timestamp: new Date(Date.now() + 1000).toISOString(), payload }) });
});

it('an event with no readable decision id refreshes the list instead', async () => {
  await mount();
  const calls = mocks.list.mock.calls.length;
  await event({ job_id: 'x' });
  await flush();
  expect(mocks.review).not.toHaveBeenCalled();
  expect(mocks.list.mock.calls.length).toBeGreaterThan(calls);
});

it('a 404 from the review route drops the held review', async () => {
  mocks.list.mockResolvedValue(listing([review()]));
  await mount();
  expect(api.reviews['dec-001']).toBeTruthy();
  mocks.review.mockResolvedValue(null);
  await act(async () => { await api.refreshReview('dec-001'); });
  expect(api.reviews['dec-001']).toBeUndefined();
});

it('a list that no longer has a review for an open decision drops it, but not a fresh local 202', async () => {
  mocks.list.mockResolvedValue(listing([review()]));
  await mount();
  mocks.list.mockResolvedValue(listing([]));
  await act(async () => { await api.refresh(); });
  expect(api.reviews['dec-001']).toBeUndefined();

  mocks.answer.mockResolvedValue({ kind: 'review', decision: decision(), effect: null, effect_error: null, review: review({ jobId: 'job-2' }) });
  await act(async () => { await api.answer('dec-001', { answer: 'approve' }); });
  await act(async () => { await api.refresh(); });
  expect(api.reviews['dec-001']?.jobId).toBe('job-2');
});

it('a late answer from an older job does not replace a newer job', async () => {
  mocks.list.mockResolvedValue(listing([review({ jobId: 'new', createdAt: '2026-06-12T10:00:00Z' })]));
  await mount();
  mocks.review.mockResolvedValue(review({ jobId: 'old', createdAt: '2026-06-12T09:00:00Z', state: 'failed' }));
  await act(async () => { await api.refreshReview('dec-001'); });
  expect(api.reviews['dec-001']?.jobId).toBe('new');
});

it('a 202 without a usable review fetches it and still emits no decision_resolved', async () => {
  await mount();
  mocks.answer.mockResolvedValue({ kind: 'review', decision: null, effect: null, effect_error: null, review: null });
  mocks.review.mockResolvedValue(review({ jobId: 'fetched' }));
  await act(async () => { await api.answer('dec-001', { answer: 'approve' }); });
  expect(mocks.emit).not.toHaveBeenCalled();
  expect(api.reviews['dec-001']?.jobId).toBe('fetched');
});

it('polls an active review every 15 s as a fallback, and stops when it is terminal', async () => {
  vi.useFakeTimers();
  try {
    mocks.list.mockResolvedValue(listing([review()]));
    await mount();
    mocks.review.mockResolvedValue(review({ elapsedSecs: 99 }));
    await act(async () => { await vi.advanceTimersByTimeAsync(15_100); });
    expect(mocks.review).toHaveBeenCalledWith('dec-001');
    expect(api.reviews['dec-001']?.elapsedSecs).toBe(99);
    mocks.review.mockResolvedValue(review({ state: 'failed' }));
    await act(async () => { await vi.advanceTimersByTimeAsync(15_100); });
    const calls = mocks.review.mock.calls.length;
    await act(async () => { await vi.advanceTimersByTimeAsync(31_000); });
    expect(mocks.review.mock.calls.length).toBe(calls);
  } finally { vi.useRealTimers(); }
});

it('a double submit shares one request', async () => {
  await mount();
  let release!: (v: unknown) => void;
  mocks.answer.mockReturnValue(new Promise(r => { release = r; }));
  let a!: Promise<unknown>, b!: Promise<unknown>;
  act(() => { a = api.answer('dec-001', { answer: 'approve' }); b = api.answer('dec-001', { answer: 'approve' }); });
  expect(mocks.answer).toHaveBeenCalledTimes(1);
  await act(async () => { release({ kind: 'refused', decision: null, reason: 'x' }); await Promise.all([a, b]); });
});

it('a stale read never moves a finished review of the same job back to running', async () => {
  mocks.list.mockResolvedValue(listing([review()]));
  await mount();
  mocks.review.mockResolvedValue(review({ state: 'not_approved', reason: 'Needs tests.' }));
  await act(async () => { await api.refreshReview('dec-001'); });
  expect(api.reviews['dec-001']?.state).toBe('not_approved');
  // A list response that left the daemon before the job finished arrives late.
  mocks.list.mockResolvedValue(listing([review()]));
  await act(async () => { await api.refresh(); });
  expect(api.reviews['dec-001']?.state).toBe('not_approved');
  // A NEW job for the same decision is still taken.
  mocks.list.mockResolvedValue(listing([review({ jobId: 'job-2' })]));
  await act(async () => { await api.refresh(); });
  expect(api.reviews['dec-001']).toMatchObject({ jobId: 'job-2', state: 'running' });
});

it('a finished review is pruned once its decision leaves the list; a running one is kept', async () => {
  mocks.list.mockResolvedValue(listing([review({ state: 'approved', outcome: 'approved' })]));
  await mount();
  expect(api.reviews['dec-001']?.state).toBe('approved');
  const gone = { ...listing(), decisions: [], total_pending: 0 };
  mocks.list.mockResolvedValue(gone);
  await act(async () => { await api.refresh(); });
  expect(api.reviews['dec-001']).toBeUndefined();

  mocks.list.mockResolvedValue(listing([review({ jobId: 'job-3' })]));
  await act(async () => { await api.refresh(); });
  mocks.list.mockResolvedValue(gone);
  await act(async () => { await api.refresh(); });
  expect(api.reviews['dec-001']).toMatchObject({ jobId: 'job-3', state: 'running' });
});

