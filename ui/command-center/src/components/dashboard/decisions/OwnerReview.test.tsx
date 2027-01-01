/** @vitest-environment jsdom */
/**
 * Approve-then-review on the card: the button label, what 202 / 422 / 409
 * leave on screen, the running and finished states, Send back as the cancel
 * path, and the one-time note.
 */
import { act, Simulate } from 'react-dom/test-utils';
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
import { HELD_STORE_KEY, UNDO_MS } from './DecisionReview.heldStore';
import { findHitAreaConflicts } from '../../common/hitAreaGuard';
import { planForReview, decisionPlan } from './decisionEffects';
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
    commitSpentUsd: 0.034, reviewsOfThisCommit: 1, maxReviewsPerCommit: 3, canReviewAgain: false, reviewAgainBlocked: null,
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
function live() { return document.body.querySelector('[data-testid="decision-review"] .sr-only')?.textContent ?? ''; }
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

async function elapse(ms: number) { await act(async () => { await vi.advanceTimersByTimeAsync(ms); }); }
function enter() {
  act(() => { document.body.querySelector('[data-testid="decision-review"]')!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true })); });
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.clearAllMocks();
  mocks.showAll.mockResolvedValue(undefined); mocks.refresh.mockResolvedValue(undefined); mocks.history.mockResolvedValue([]);
  mocks.toast.mockReturnValue('t');
  try { localStorage.removeItem(HELD_STORE_KEY); localStorage.removeItem(NOTE_KEY); } catch { /* */ }
  container = document.createElement('div'); document.body.appendChild(container); root = createRoot(container);
});
afterEach(() => { act(() => root.unmount()); container.remove(); vi.useRealTimers(); });

describe('Approve & Land', () => {
  it('labels a goal approval by its outcome', () => {
    render([goal()]);
    expect(find('Approve & Land')).toBeTruthy();
    expect(find('Accept work')).toBeUndefined();
  });

  it('is held for Undo like every answer: nothing is sent, and the toast says what starts', async () => {
    render([goal()]);
    await click('Approve & Land');
    expect(mocks.answer).not.toHaveBeenCalled();
    expect(mocks.toast).toHaveBeenCalledWith(`Starting independent review in ${UNDO_MS / 1000} s`, expect.any(String), undefined, expect.objectContaining({ action: expect.objectContaining({ label: 'Undo' }) }));
    await elapse(UNDO_MS - 100);
    expect(mocks.answer).not.toHaveBeenCalled();
  });

  it('Undo inside the window sends nothing and brings the card back', async () => {
    render([goal()]);
    await click('Approve & Land');
    const undo = mocks.toast.mock.calls.find(c => c[3]?.action)![3].action;
    act(() => undo.onAction());
    await elapse(UNDO_MS + 500);
    expect(mocks.answer).not.toHaveBeenCalled();
    expect(find('Approve & Land')).toBeTruthy();
  });

  it('a double click sends one request', async () => {
    render([goal()]);
    await click('Approve & Land');
    // The card is out of the queue while held: there is no second click.
    expect(find('Approve & Land')).toBeUndefined();
    await elapse(UNDO_MS);
    expect(mocks.answer).toHaveBeenCalledTimes(1);
    expect(mocks.answer).toHaveBeenCalledWith('dec-001', { answer: 'approve' });
  });

  it('202 keeps the card and never says it landed', async () => {
    mocks.answer.mockResolvedValue({ ok: false, reviewing: true, decision: goal(), review: review() });
    render([goal()]);
    await click('Approve & Land');
    await elapse(UNDO_MS);
    expect(mocks.answer).toHaveBeenCalledWith('dec-001', { answer: 'approve' });
    expect(document.body.querySelector('[data-testid="decision-dec-001"]')).toBeTruthy();
    expect(mocks.toast.mock.calls.some(c => c[0] === 'Approved')).toBe(false);
    expect(mocks.refresh).not.toHaveBeenCalled();
    expect(live()).not.toMatch(/no longer pending/);
  });

  it('422 shows the daemon reason on the card and the decision stays answerable', async () => {
    mocks.answer.mockResolvedValue({ ok: false, refused: true, decision: goal(), reason: 'Verification has not passed yet.' });
    render([goal()]);
    await click('Approve & Land');
    await elapse(UNDO_MS);
    expect(document.body.querySelector('[data-testid="refusal-dec-001"]')!.textContent).toContain('Verification has not passed yet.');
    expect(mocks.refresh).not.toHaveBeenCalled();
    expect(find('Approve & Land')).toBeTruthy();
  });

  it('409 without a reason refreshes and toasts, as before', async () => {
    mocks.answer.mockResolvedValue({ ok: false, conflict: true });
    render([goal()]);
    await click('Approve & Land');
    await elapse(UNDO_MS);
    expect(mocks.refresh).toHaveBeenCalled();
    expect(mocks.toast).toHaveBeenCalledWith("That answer wasn't accepted", expect.any(String), undefined, { force: true });
  });
});

describe('the card', () => {
  it('has no extended hit area beside a destructive control', () => {
    render([goal()], { 'dec-001': review() });
    expect(findHitAreaConflicts(document.body)).toEqual([]);
  });
});

describe('a held Approve & Land is discarded when the page or inbox closes', () => {
  const stored = () => JSON.parse(localStorage.getItem(HELD_STORE_KEY) ?? '[]') as { id: string }[];

  it('closing the inbox sends nothing and stores nothing', async () => {
    render([goal()]);
    await click('Approve & Land');
    expect(stored().map(h => h.id)).toEqual(['dec-001']);
    act(() => root.unmount());
    await elapse(UNDO_MS + 1000);
    expect(mocks.answer).not.toHaveBeenCalled();
    expect(stored()).toEqual([]);
    root = createRoot(container);
  });

  it('pagehide sends nothing, and the decision is back and answerable', async () => {
    render([goal()]);
    await click('Approve & Land');
    act(() => { window.dispatchEvent(new Event('pagehide')); });
    await elapse(UNDO_MS + 1000);
    expect(mocks.answer).not.toHaveBeenCalled();
    expect(stored()).toEqual([]);
    expect(find('Approve & Land')).toBeTruthy();
  });

  it('any other held answer still flushes on close', async () => {
    render([goal()]);
    await click('Send back');
    const field = document.body.querySelector('textarea[id^="field-"]') as HTMLTextAreaElement;
    act(() => Simulate.change(field, { target: { value: 'No' } } as never));
    enter();
    act(() => root.unmount());
    expect(mocks.answer).toHaveBeenCalledWith('dec-001', { answer: 'reject', note: 'No' });
    root = createRoot(container);
  });
});

describe('planForReview is an allow-list', () => {
  const plan = () => decisionPlan(goal(), 'Henry');
  const offers = (r: OwnerReviewView | null) => planForReview(plan(), r).actions.some(a => a.label === 'Approve & Land');
  it('offers Approve & Land with no review, or after a terminal non-approval that can be repeated', () => {
    expect(offers(null)).toBe(true);
    expect(offers(review({ state: 'not_approved', canReviewAgain: true }))).toBe(true);
    expect(offers(review({ state: 'cancelled', canReviewAgain: true }))).toBe(true);
  });
  it('hides it while running, once approved, when it cannot be repeated, and for an unknown state', () => {
    expect(offers(review({ state: 'running' }))).toBe(false);
    expect(offers(review({ state: 'pending' }))).toBe(false);
    expect(offers(review({ state: 'approved', canReviewAgain: true }))).toBe(false);
    expect(offers(review({ state: 'failed', canReviewAgain: false }))).toBe(false);
    expect(offers(review({ state: 'something_new' as never, canReviewAgain: true }))).toBe(false);
    expect(planForReview(plan(), review({ state: 'running' })).actions.some(a => a.label === 'Send back')).toBe(true);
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

  async function sendBackWithReason(r: OwnerReviewView) {
    render([goal()], { 'dec-001': r });
    await click('Send back');
    const field = document.body.querySelector('textarea[id^="field-"]') as HTMLTextAreaElement;
    expect(field, 'the reason field opens first').toBeTruthy();
    act(() => Simulate.change(field, { target: { value: 'Missing tests' } } as never));
    enter();
  }

  it("Send back opens the reason field, then asks, saying the server's cancel note", async () => {
    await sendBackWithReason(review());
    expect(mocks.answer).not.toHaveBeenCalled();
    expect(text()).toContain('Spend already made on this review is not refunded.');
    expect(text()).toContain('stops the independent review');
  });

  it('with no cancel note the line is neutral and says nothing about money', async () => {
    await sendBackWithReason(review({ cancelNote: null }));
    expect(text()).toContain('This stops the review.');
    expect(text()).not.toMatch(/refund|money|spent already/i);
  });

  it('once the review approved, Send back warns that landing may already have happened', async () => {
    await sendBackWithReason(review({ state: 'approved', outcome: 'approved' }));
    expect(text()).toContain('may already have landed');
  });

  it('a held Send back is brought back when a review starts, so the user is asked with the note', async () => {
    render([goal()]);
    await click('Send back');
    const field = document.body.querySelector('textarea[id^="field-"]') as HTMLTextAreaElement;
    act(() => Simulate.change(field, { target: { value: 'Nope' } } as never));
    enter();
    expect(document.body.querySelector('[data-testid="decision-dec-001"]')).toBeNull();
    render([goal()], { 'dec-001': review() });
    await elapse(UNDO_MS + 500);
    expect(mocks.answer).not.toHaveBeenCalled();
    expect(document.body.querySelector('[data-testid="decision-dec-001"]')).toBeTruthy();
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

describe('a goal approval the server does not review (approveStartsReview false)', () => {
  const plain = () => ({ ...goal(), approveStartsReview: false });
  const stored = () => JSON.parse(localStorage.getItem(HELD_STORE_KEY) ?? '[]') as { id: string; startsReview?: boolean }[];

  it('keeps the plain label and toast, and shows no paid-review note', async () => {
    render([plain()]);
    expect(find('Accept work')).toBeTruthy();
    expect(find('Approve & Land')).toBeUndefined();
    expect(document.body.querySelector('[data-testid="approval-review-note"]')).toBeNull();
    await click('Accept work');
    expect(mocks.toast).toHaveBeenCalledWith('Accepted', expect.any(String), undefined, expect.anything());
    expect(mocks.toast.mock.calls.some(c => String(c[0]).startsWith('Starting independent review'))).toBe(false);
    expect(stored()[0].startsReview).toBeUndefined();
  });

  it('is flushed on close like any other held answer', async () => {
    render([plain()]);
    await click('Accept work');
    act(() => root.unmount());
    expect(mocks.answer).toHaveBeenCalledWith('dec-001', { answer: 'approve' });
    root = createRoot(container);
  });

  it('an absent flag reads as a plain approval', () => {
    const { approveStartsReview: _flag, ...unflagged } = goal();
    render([unflagged as Decision]);
    expect(find('Accept work')).toBeTruthy();
  });
});

describe('why another review is not offered', () => {
  const ended = (patch: Partial<OwnerReviewView>) => review({ state: 'not_approved', outcome: 'request_changes', canReviewAgain: false, ...patch });
  const line = () => document.body.querySelector('[data-testid="owner-review-blocked"]')?.textContent;

  it('says the reviewer asked for changes', () => {
    render([goal()], { 'dec-001': ended({ reviewAgainBlocked: 'changes_requested' }) });
    expect(line()).toBe('The reviewer asked for changes — send the work back.');
    expect(find('Approve & Land')).toBeUndefined();
  });

  it('says how many times the commit was reviewed at the cap', () => {
    render([goal()], { 'dec-001': ended({ state: 'uncertain', reviewAgainBlocked: 'cap_reached', reviewsOfThisCommit: 3 }) });
    expect(line()).toBe('This commit has been reviewed 3 times — send the work back.');
  });

  it('falls back to the neutral line when the server gives no reason', () => {
    render([goal()], { 'dec-001': ended({ state: 'failed', reviewAgainBlocked: null }) });
    expect(line()).toContain('Another review isn');
  });
});

describe('a security fix is declined, never sent back', () => {
  const fix = (): Decision => ({ ...goal(), reject_ends_goal: true });

  it('while a review runs, the question also says that it stops the review', async () => {
    render([fix()], { 'dec-001': review() });
    expect(card()!.textContent).toContain('Declining the fix stops the review.');
    await click('Decline fix…');
    expect(text()).toContain("It won't be offered again. The branch stays on your Mac. This also stops the independent review. Spend already made on this review is not refunded.");
    expect(mocks.answer).not.toHaveBeenCalled();
    expect(text()).not.toContain('Send back');
  });

  it('while it is landing, the question says that it may be too late', async () => {
    render([fix()], { 'dec-001': review({ state: 'approved', outcome: 'approved' }) });
    expect(card()!.textContent).toContain('Declining now may be too late');
    await click('Decline fix…');
    expect(text()).toContain('It may already have landed, and declining will not undo that.');
    expect(text()).not.toMatch(/Send(ing)? back/);
  });

  it.each([
    ['changes_requested', 'The reviewer asked for changes, so this fix can only be declined.'],
    ['cap_reached', 'This commit has been reviewed 3 times, so this fix can only be declined.'],
    [null, "Another review isn't available for this change, so this fix can only be declined."],
  ] as const)('says why no other review is offered (%s)', (reviewAgainBlocked, line) => {
    render([fix()], { 'dec-001': review({ state: 'not_approved', outcome: 'request_changes', reviewAgainBlocked, reviewsOfThisCommit: 3 }) });
    expect(document.body.querySelector('[data-testid="owner-review-blocked"]')?.textContent).toBe(line);
  });
});

describe('approving past a review is not possible by key or by a staged verdict', () => {
  const spoken = (): Decision => ({ ...goal(), staged_answer: { answer: 'approve', note: null, staged_at: new Date().toISOString(), staged_via: 'voice' } });

  it('Return does nothing while Approve & Land is hidden', async () => {
    render([goal()], { 'dec-001': review() });
    enter();
    await elapse(UNDO_MS + 500);
    expect(mocks.answer).not.toHaveBeenCalled();
    expect(mocks.toast).not.toHaveBeenCalled();
  });

  it.each([
    ['running', review()],
    ['landing', review({ state: 'approved', outcome: 'approved' })],
    ['changes requested', review({ state: 'not_approved', outcome: 'request_changes', canReviewAgain: false, reviewAgainBlocked: 'changes_requested' })],
  ] as const)('a spoken approve is not offered for commit while the review is %s', (_name, r) => {
    render([spoken()], { 'dec-001': r });
    expect(document.body.querySelector('[data-testid="staged-dec-001"]')).toBeNull();
  });

  it('a spoken approve commits through the same hold and wording when approving is open', async () => {
    render([spoken()]);
    expect(document.body.querySelector('[data-testid="staged-dec-001"]')).toBeTruthy();
    await click('Approve & Land');
    expect(mocks.answer).not.toHaveBeenCalled();
    expect(mocks.toast).toHaveBeenCalledWith(`Starting independent review in ${UNDO_MS / 1000} s`, expect.any(String), undefined, expect.anything());
  });
});

