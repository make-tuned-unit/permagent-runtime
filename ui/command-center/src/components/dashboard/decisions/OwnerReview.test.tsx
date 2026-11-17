/** @vitest-environment jsdom */
/**
 * Approve-then-review on the card: the button label, what 202 / 422 / 409
 * leave on screen, the running and finished states, Send back as the cancel
 * path, and the one-time note.
 */
import { act } from 'react-dom/test-utils';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({
  apiFetch: vi.fn(), toast: vi.fn(), retire: vi.fn(),
  answer: vi.fn(), showAll: vi.fn(), refresh: vi.fn(), discard: vi.fn(), history: vi.fn(),
}));
vi.mock('../../../lib/api', () => ({ apiFetch: mocks.apiFetch }));
vi.mock('../../../lib/store', () => ({
  useCommandCenter: (select: (state: Record<string, unknown>) => unknown) => select({ goalDetail: null }),
}));
vi.mock('../../../lib/notifications', () => ({ toast: mocks.toast, retireToastAction: mocks.retire }));
vi.mock('../../../lib/useLiveGoals', () => ({ useLiveGoals: () => ({ activeCount: 0, loaded: true }) }));
vi.mock('../../settings/useSettings', () => ({ usePersona: () => ({ data: null }) }));
vi.mock('./DiscussionPane', () => ({ DiscussionPane: () => null }));
vi.mock('./EvidenceDigest', () => ({ EvidenceDigest: () => null }));
vi.mock('./client', () => ({ decisionsClient: { dispatchEvidence: async () => null, cancelGoal: vi.fn() } }));

import { DecisionInbox } from './DecisionInbox';
import { HELD_STORE_KEY } from './DecisionReview.heldStore';
import { MOCK_PENDING_DECISIONS } from './mockDecisions';
import type { Decision, OwnerReviewView } from './types';
import type { useDecisions } from './useDecisions';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let root: Root;
let container: HTMLDivElement;

const NOTE_KEY = 'permagent.decisions.approvalReviewNoteDismissed';
const goal = () => ({ ...MOCK_PENDING_DECISIONS.find(d => d.id === 'dec-001')! });
function review(patch: Partial<OwnerReviewView> = {}): OwnerReviewView {
  return {
    jobId: 'job-1', decisionId: 'dec-001', goalId: 'goal-queue-saving', state: 'running', outcome: null, reason: null,
    findings: [], candidateHead: 'abc', trunkHead: 'def', createdAt: null, startedAt: null, finishedAt: null,
    elapsedSecs: 75, timeLimitSecs: 600, currentReviewer: 'acme/reviewer-1', spentUsd: 0.034, heldUsd: 0.1,
    commitSpentUsd: 0.034, reviewsOfThisCommit: 1, maxReviewsPerCommit: 3, canReviewAgain: false,
    cancelNote: 'Spend already made on this review is not refunded.', ...patch,
  };
}
function render(rows: Decision[], reviews: Record<string, OwnerReviewView> = {}) {
  const inbox = {
    data: { decisions: rows, total_pending: rows.length, handled_count: 0, goals_in_flight: 0, goals_needing_attention: 0, attention_goals: [], oldest_pending_at: null },
    loading: false, error: false, answer: mocks.answer, refresh: mocks.refresh, showAll: mocks.showAll,
    discardStaged: mocks.discard, loadHistory: mocks.history, reviews, refreshReview: async () => null,
  } as unknown as ReturnType<typeof useDecisions>;
  act(() => root.render(<DecisionInbox inbox={inbox} onClose={() => {}} placement="center" />));
}
function buttons() { return Array.from(document.body.querySelectorAll('button')); }
function find(label: string) {
  return buttons().find(b => b.getAttribute('aria-label') === label || b.textContent === label
    || b.querySelector('.pa-btn__label')?.firstChild?.textContent === label);
}
async function click(label: string) {
  const b = find(label);
  expect(b, label).toBeTruthy();
  await act(async () => b!.click());
}
const text = () => document.body.textContent ?? '';
const card = () => document.body.querySelector('[data-testid="owner-review"]');

beforeEach(() => {
  vi.clearAllMocks();
  mocks.showAll.mockResolvedValue(undefined); mocks.refresh.mockResolvedValue(undefined); mocks.history.mockResolvedValue([]);
  mocks.toast.mockReturnValue('t');
  try { localStorage.removeItem(HELD_STORE_KEY); localStorage.removeItem(NOTE_KEY); } catch { /* */ }
  container = document.createElement('div'); document.body.appendChild(container); root = createRoot(container);
});
afterEach(() => { act(() => root.unmount()); container.remove(); });

describe('Approve & Land', () => {
  it('labels a goal approval by its outcome', () => {
    render([goal()]);
    expect(find('Approve & Land')).toBeTruthy();
    expect(find('Accept work')).toBeUndefined();
  });

  it('202 keeps the card, starts nothing held, and never says it landed', async () => {
    mocks.answer.mockResolvedValue({ ok: false, reviewing: true, decision: goal(), review: review() });
    render([goal()]);
    await click('Approve & Land');
    expect(mocks.answer).toHaveBeenCalledWith('dec-001', { answer: 'approve' });
    expect(document.body.querySelector('[data-testid="decision-dec-001"]')).toBeTruthy();
    expect(mocks.toast).not.toHaveBeenCalled();
    expect(mocks.refresh).not.toHaveBeenCalled();
  });

  it('422 shows the daemon reason on the card and the decision stays answerable', async () => {
    mocks.answer.mockResolvedValue({ ok: false, refused: true, decision: goal(), reason: 'Verification has not passed yet.' });
    render([goal()]);
    await click('Approve & Land');
    expect(document.body.querySelector('[data-testid="refusal-dec-001"]')!.textContent).toContain('Verification has not passed yet.');
    expect(mocks.refresh).not.toHaveBeenCalled();
    expect(find('Approve & Land')).toBeTruthy();
  });

  it('409 without a reason refreshes and toasts, as before', async () => {
    mocks.answer.mockResolvedValue({ ok: false, conflict: true });
    render([goal()]);
    await click('Approve & Land');
    expect(mocks.refresh).toHaveBeenCalled();
    expect(mocks.toast).toHaveBeenCalledWith("That answer wasn't accepted", expect.any(String), undefined, { force: true });
  });

  it('200 is still an answer: the Approved toast fires', async () => {
    mocks.answer.mockResolvedValue({ ok: true, decision: goal(), effect: null, effect_error: null });
    render([goal()]);
    await click('Approve & Land');
    expect(mocks.toast).toHaveBeenCalledWith('Approved', expect.any(String), undefined, { force: true });
  });
});

describe('a running review', () => {
  it('restored from the list: spinner, limit wording, reviewer, spend, polite status, ticking time hidden from it', () => {
    render([goal()], { 'dec-001': review() });
    const panel = card()!;
    expect(panel.getAttribute('data-state')).toBe('running');
    const status = panel.querySelector('[role="status"]')!;
    expect(status.getAttribute('aria-live')).toBe('polite');
    expect(status.textContent).toBe('Independent review running with acme/reviewer-1');
    const ticker = panel.querySelector('[data-testid="owner-review-ticker"]')!;
    expect(ticker.getAttribute('aria-hidden')).toBe('true');
    expect(status.contains(ticker)).toBe(false);
    expect(ticker.textContent).toContain('1 min');
    expect(ticker.textContent).toContain('up to 10 min');
    expect(ticker.textContent).toContain('$0.03');
    expect(panel.querySelector('.pa-spin')).toBeTruthy();
    expect(panel.querySelector('[role="progressbar"]')).toBeNull();
    expect(panel.textContent).toContain('ceiling, not an estimate');
    expect(panel.textContent).toContain('has not landed');
  });

  it('offers Send back but not Approve & Land', () => {
    render([goal()], { 'dec-001': review() });
    expect(find('Approve & Land')).toBeUndefined();
    expect(find('Send back')).toBeTruthy();
  });

  it("Send back asks first and says the server's cancel note", async () => {
    render([goal()], { 'dec-001': review() });
    await click('Send back');
    expect(mocks.answer).not.toHaveBeenCalled();
    expect(text()).toContain('Spend already made on this review is not refunded.');
    expect(text()).toContain('stops the independent review');
  });
});

describe('a finished review that did not approve', () => {
  const finished = (state: OwnerReviewView['state'], patch: Partial<OwnerReviewView> = {}) =>
    review({ state, outcome: 'request_changes', reason: 'The change breaks the <b>queue</b> order.', findings: ['No test covers the retry', 'Uses <i>unwrap</i>'], reviewsOfThisCommit: 2, ...patch });

  it('shows reason and findings as plain text, with "Review N of M"', () => {
    render([goal()], { 'dec-001': finished('not_approved', { canReviewAgain: true }) });
    const panel = card()!;
    expect(panel.textContent).toContain('The change breaks the <b>queue</b> order.');
    expect(panel.querySelector('b, i')).toBeNull();
    expect(Array.from(panel.querySelectorAll('li')).map(li => li.textContent)).toEqual(['No test covers the retry', 'Uses <i>unwrap</i>']);
    expect(panel.textContent).toContain('Review 2 of 3');
    expect(panel.querySelector('.pa-spin')).toBeNull();
  });

  it.each(['not_approved', 'uncertain', 'failed', 'interrupted', 'cancelled'] as const)('%s: Approve & Land is offered only when canReviewAgain', (state) => {
    render([goal()], { 'dec-001': finished(state, { canReviewAgain: true }) });
    expect(find('Approve & Land')).toBeTruthy();
    render([goal()], { 'dec-001': finished(state, { canReviewAgain: false }) });
    expect(card()!.textContent).toContain('The change breaks');
    expect(find('Send back')).toBeTruthy();
    expect(find('Approve & Land')).toBeUndefined();
  });

  it('omits "Review N of M" when no review has counted', () => {
    render([goal()], { 'dec-001': finished('failed', { reviewsOfThisCommit: 0, canReviewAgain: true }) });
    expect(card()!.textContent).not.toContain('Review 0');
  });
});

describe('the one-time note', () => {
  const NOTE = '[data-testid="approval-review-note"]';
  it('explains the paid review, is dismissible, and stays dismissed', () => {
    render([goal()]);
    const note = document.body.querySelector(NOTE)!;
    expect(note.textContent).toContain('paid independent review');
    expect(note.textContent).toContain('exact spend is shown on this card');
    act(() => (find('Got it') as HTMLButtonElement).click());
    expect(document.body.querySelector(NOTE)).toBeNull();
    expect(localStorage.getItem(NOTE_KEY)).toBe('1');
    act(() => root.unmount());
    root = createRoot(container);
    render([goal()]);
    expect(document.body.querySelector(NOTE)).toBeNull();
  });

  it('is not shown on other kinds of decision', () => {
    render([{ ...MOCK_PENDING_DECISIONS.find(d => d.kind !== 'approve_review')! }]);
    expect(document.body.querySelector(NOTE)).toBeNull();
  });

  it('still shows, and does not throw, when storage is unavailable', () => {
    const get = vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => { throw new Error('blocked'); });
    const set = vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => { throw new Error('blocked'); });
    render([goal()]);
    expect(document.body.querySelector(NOTE)).toBeTruthy();
    act(() => (find('Got it') as HTMLButtonElement).click());
    expect(document.body.querySelector(NOTE)).toBeNull();
    get.mockRestore(); set.mockRestore();
  });
});
