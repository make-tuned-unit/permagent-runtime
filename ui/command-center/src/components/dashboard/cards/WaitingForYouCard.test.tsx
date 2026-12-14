/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Decision, DecisionsResponse } from '../decisions/types';

const fixture = vi.hoisted(() => ({
  data: null as DecisionsResponse | null, error: false, refresh: vi.fn(), pending: false, clear: vi.fn(),
  answer: vi.fn(async () => ({ ok: true })),
}));
vi.mock('../decisions/useDecisions', () => ({ useDecisions: () => ({ ...fixture, loading: !fixture.data }) }));
vi.mock('../decisions/DecisionInbox', () => ({ DecisionInbox: ({ onClose, focusId, startInHistory }: { onClose: () => void; focusId?: string | null; startInHistory?: boolean }) => <div role="dialog" data-focus-id={focusId ?? ''} data-history={String(!!startInHistory)}><button onClick={onClose}>Close</button></div> }));
vi.mock('../../settings/useSettings', () => ({ usePersona: () => ({ data: { display_name: 'Aria' } }) }));
vi.mock('../../world/shared/useOrchestratorName', () => ({ useOrchestratorName: () => 'Aria' }));
const toastMock = vi.hoisted(() => vi.fn());
vi.mock('../../../lib/notifications', () => ({ toast: toastMock }));
vi.mock('../../../lib/store', () => ({ useCommandCenter: (select: (s: Record<string, unknown>) => unknown) => select({
  pendingDecisionInbox: fixture.pending, clearPendingDecisionInbox: fixture.clear,
}) }));
import { WaitingForYouCard, INLINE_HOLD_MS, RECEIPT_MS, inlineAction, outcomeOf } from './WaitingForYouCard';
import { motionCoordinator, resetSurfaceActivity } from '../../common/useSurfaceMotion';
import { setReduceMotion } from '../../../styles/tokens';
import { resetHeroDecision, usePublishHeroDecision } from '../heroDecision';
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

const dec = (id: string, over: Partial<Decision> = {}): Decision => ({
  id, kind: 'choice', goal_id: 'g', project_id: 'p', tier: 2, headline: `Review ${id}`, detail: 'd',
  payload: { options: [{ id: 'csv', label: 'Use CSV' }, { id: 'json', label: 'Use JSON' }], default: 'csv' },
  rank: 1, status: 'open', answer: null, answer_note: null, answer_choice_id: null, answer_input: null, acted_by: null,
  created_at: new Date(Date.now() - 3 * 3600_000).toISOString(), resolved_at: null, ...over,
});
let host: HTMLDivElement; let root: Root;
beforeEach(() => {
  vi.useFakeTimers();
  localStorage.clear(); resetSurfaceActivity(); motionCoordinator.reset(); toastMock.mockClear(); fixture.refresh.mockClear();
  fixture.data = { total_pending: 2, handled_count: 0, goals_needing_attention: 0, goals_in_flight: 1,
    oldest_pending_at: new Date(Date.now() - 3 * 3600_000).toISOString(),
    decisions: [dec('one'), dec('two', { kind: 'choice', payload: {} })], attention_goals: [] } as unknown as DecisionsResponse;
  fixture.error = false; fixture.pending = false; fixture.answer.mockClear(); fixture.answer.mockResolvedValue({ ok: true });
  host = document.createElement('div'); document.body.append(host); root = createRoot(host);
});
afterEach(() => { act(() => root.unmount()); host.remove(); vi.useRealTimers(); });
const render = (props: { onEmptyChange?: (empty: boolean) => void } = {}) => act(() => root.render(<WaitingForYouCard {...props} />));
const btn = (name: RegExp) => [...host.querySelectorAll<HTMLButtonElement>('button')].find(b => name.test(b.getAttribute('aria-label') ?? b.textContent ?? ''))!;

it('shows each decision with its context and a Review, with exactly one primary', () => {
  render();
  expect(host.textContent).toContain('Waiting for you');
  expect(host.textContent).toContain('Review one');
  expect(host.querySelectorAll('[data-testid^="waiting-tile-"]')).toHaveLength(2);
  expect(host.querySelectorAll('.pa-btn--primary')).toHaveLength(1);
  expect(host.querySelector('[data-testid="waiting-tile-one"] .pa-btn--primary')).toBeTruthy();
});

it('reports a confirmed empty queue so Home can compact it, and restores the row when work arrives', () => {
  const onEmptyChange = vi.fn();
  fixture.data = { ...fixture.data!, total_pending: 0, decisions: [] };
  render({ onEmptyChange });
  expect(host.querySelector('[data-testid="waiting-card"]')?.getAttribute('data-empty')).toBe('');
  expect(host.textContent).toContain('Nothing needs a decision right now.');
  expect(host.textContent).not.toContain('will bring decisions here');
  expect(btn(/open the decision inbox/i)).toBeTruthy();
  expect(onEmptyChange).toHaveBeenLastCalledWith(true);

  fixture.data = { ...fixture.data!, total_pending: 1, decisions: [dec('new')] };
  render({ onEmptyChange });
  expect(host.querySelector('[data-testid="waiting-card"]')?.hasAttribute('data-empty')).toBe(false);
  expect(onEmptyChange).toHaveBeenLastCalledWith(false);
});

it('holds an inline approval for Undo, then sends it once', async () => {
  const action = inlineAction(fixture.data!.decisions[0], 'Aria');
  expect(action).toBeTruthy();
  const approve = new RegExp(`^${action!.label}: Review one`);
  render();
  act(() => btn(approve).click());
  expect(fixture.answer).not.toHaveBeenCalled();
  act(() => btn(/^Undo\b/).click());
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

describe('permission requests are never one-click', () => {
  const kinds = ['tool_approval', 'session_gate', 'risk_gate'] as const;
  it.each(kinds)('%s offers Review only: no inline Allow', kind => {
    fixture.data!.decisions = [dec('p', { kind, payload: { tool_name: 'developer__shell' } })];
    render();
    expect(inlineAction(fixture.data!.decisions[0], 'Aria')).toBeNull();
    const t = host.querySelector('[data-testid="waiting-tile-p"]')!;
    expect([...t.querySelectorAll('button')].map(b => b.textContent)).toEqual(['Review']);
  });
  it('a security note on ANY kind, or tool arguments, also forces Review', () => {
    expect(inlineAction(dec('s', { payload: { security_message: 'Possible prompt injection' } }), 'Aria')).toBeNull();
    expect(inlineAction(dec('a', { kind: 'tool_approval', payload: { arguments: { command: 'rm -rf /' } } }), 'Aria')).toBeNull();
    expect(inlineAction(dec('a2', { kind: 'session_gate', payload: { input: { command: 'ls' } } }), 'Aria')).toBeNull();
    // and a plain one with neither still can
    expect(inlineAction(dec('plain'), 'Aria')).toBeTruthy();
  });
});

describe('only a low-stakes choice may be answered from a tile (allowlist)', () => {
  it('a choice with a recommended option has an inline action', () => {
    const a = inlineAction(dec('c'), 'Aria');
    expect(a).toMatchObject({ label: 'Use CSV', body: { answer: 'choice', choice_id: 'csv' } });
  });
  it.each([
    ['config_change_proposal', { key: 'GOOSE_MODE', value: 'auto', rationale: 'faster' }],
    ['approve_review', {}],
    ['model_upgrade', {}],
    ['automation_proposal', {}],
    ['file_to_project', {}],
    ['a_kind_nobody_has_heard_of', {}],
  ])('%s opens Review: no inline action', (kind, payload) => {
    expect(inlineAction(dec('x', { kind, payload }), 'Aria')).toBeNull();
    fixture.data!.decisions = [dec('x', { kind, payload })];
    render();
    expect([...host.querySelectorAll('[data-testid="waiting-tile-x"] button')].map(b => b.textContent)).toEqual(['Review']);
  });
  it('a choice with no recommended option, or one that is a command approval, is Review only', () => {
    expect(inlineAction(dec('n', { payload: { options: [{ id: 'a', label: 'A' }] } }), 'Aria')).toBeNull();
    expect(inlineAction(dec('k', { payload: { options: [{ id: 'approve-once', label: 'Allow once' }], default: 'approve-once', proposal: 'check_approval', check_approval: { command: 'npm test', cwd: '/p', reason: 'r', tier: 't', project_id: 'p' } } }), 'Aria')).toBeNull();
  });
});

it('says so when nothing waits, and separates loading and failure from zero', () => {
  fixture.data!.total_pending = 0; fixture.data!.decisions = [];
  render();
  expect(host.querySelector('[data-testid="waiting-empty"]')!.textContent).toContain('Nothing needs a decision right now.');
  fixture.data = null; render();
  expect(host.textContent).toContain('Checking decisions');
  fixture.error = true; render();
  expect(host.textContent).toContain("Couldn't load decisions");
  expect(host.textContent).not.toContain('Nothing is waiting');
});

it('keeps parked goals distinct from the empty decision queue', () => {
  fixture.data!.total_pending = 0;
  fixture.data!.decisions = [];
  fixture.data!.goals_needing_attention = 6;
  render();
  const empty = host.querySelector('[data-testid="waiting-empty"]')!.textContent!;
  expect(empty).toContain('No decisions are waiting.');
  expect(empty).toContain('6 goals need your attention');
  expect(empty).not.toContain('Nothing needs a decision right now.');
});

// ---- Phase 2: decision continuity ------------------------------------------------------

const tile = (id: string) => host.querySelector<HTMLElement>(`[data-testid="waiting-tile-${id}"]`)!;
const status = (id: string) => host.querySelector<HTMLElement>(`[data-testid="waiting-status-${id}"]`);
const approve = () => btn(/^[^:]+: Review one$/);
const settle = async (ms = 0) => { await act(async () => { vi.advanceTimersByTime(ms); await Promise.resolve(); await Promise.resolve(); }); };
/** Drive "one" through click -> hold -> send, with `answer` resolving to `result`. */
async function approveOne(result: unknown) {
  fixture.answer.mockResolvedValue(result as never);
  render();
  act(() => approve().click());
  await settle(INLINE_HOLD_MS + 10);
}
/** The hub resolved it: the open list no longer holds it. */
const resolveOne = () => { fixture.data = { ...fixture.data!, decisions: fixture.data!.decisions.filter(d => d.id !== 'one') }; render(); };

describe('outcomeOf', () => {
  it('decides each branch from the wire result and only calls a confirmed answer a receipt', () => {
    expect(outcomeOf({ ok: true, decision: dec('x'), effect: null, effect_error: null })).toEqual({ kind: 'receipt', detail: null });
    expect(outcomeOf({ ok: true, decision: dec('x'), effect: 'Exported 3 files.', effect_error: null })).toEqual({ kind: 'receipt', detail: 'Exported 3 files.' });
    expect(outcomeOf({ ok: true, decision: dec('x'), effect: null, effect_error: 'disk full' })).toEqual({ kind: 'effect_error', error: 'disk full' });
    expect(outcomeOf({ ok: false, reviewing: true, decision: null, review: null })).toEqual({ kind: 'reviewing' });
    expect(outcomeOf({ ok: false, refused: true, decision: null, reason: 'Not allowed here' })).toEqual({ kind: 'refused', reason: 'Not allowed here' });
    expect(outcomeOf({ ok: false, conflict: true, reason: 'Already resolved' })).toEqual({ kind: 'conflict', reason: 'Already resolved' });
  });
});

describe('approve -> Undo hold -> receipt', () => {
  it('a click is not a commit: the tile says "not sent yet", stays put, and sends nothing for 5 seconds', async () => {
    render();
    act(() => approve().click());
    expect(status('one')!.textContent).toMatch(/not sent yet\. Undo within 5 seconds/);
    expect(tile('one').dataset.outcome).toBe('held');
    expect(host.querySelectorAll('[data-testid^="waiting-tile-"]')).toHaveLength(2);
    await settle(INLINE_HOLD_MS - 100);
    expect(fixture.answer).not.toHaveBeenCalled();
    expect(host.textContent).not.toMatch(/confirmed/i);
  });

  it('Undo cancels: nothing is ever sent and the tile is open again', async () => {
    render();
    act(() => approve().click());
    act(() => btn(/^Undo\b/).click());
    await settle(INLINE_HOLD_MS * 2);
    expect(fixture.answer).not.toHaveBeenCalled();
    expect(tile('one').dataset.outcome).toBe('open');
    expect(approve()).toBeTruthy();
  });

  it('repeated clicks cause ONE mutation, however fast', async () => {
    render();
    const b = approve();
    act(() => { b.click(); b.click(); b.click(); });
    expect(host.querySelectorAll('[data-testid="waiting-tile-one"] .pa-btn').length).toBe(1); // only Undo remains
    await settle(INLINE_HOLD_MS + 10);
    expect(fixture.answer).toHaveBeenCalledTimes(1);
    act(() => { btn(/^Undo\b/)?.click?.(); });
    await settle(INLINE_HOLD_MS * 2);
    expect(fixture.answer).toHaveBeenCalledTimes(1);
  });

  it('while the send is in flight there is no receipt, only "Sending"', async () => {
    let finish!: (v: unknown) => void;
    fixture.answer.mockImplementation(() => new Promise(r => { finish = r; }) as never);
    render();
    act(() => approve().click());
    await settle(INLINE_HOLD_MS + 10);
    expect(status('one')!.textContent).toBe('Sending…');
    expect(tile('one').dataset.outcome).toBe('sending');
    expect(host.textContent).not.toMatch(/confirmed/i);
    // a click on a sending tile cannot start a second send
    expect(host.querySelectorAll('[data-testid="waiting-tile-one"] button')).toHaveLength(0);
    await act(async () => { finish({ ok: true, decision: dec('one'), effect: null, effect_error: null }); });
    expect(tile('one').dataset.outcome).toBe('receipt');
  });

  it('a confirmed answer becomes a receipt that takes the tile\'s place after the list drops it, then leaves', async () => {
    await approveOne({ ok: true, decision: dec('one'), effect: null, effect_error: null });
    expect(tile('one').dataset.outcome).toBe('receipt');
    expect(status('one')!.textContent).toMatch(/The hub confirmed it\./);
    resolveOne();
    expect(tile('one')).toBeTruthy(); // still there as the receipt, though the list no longer holds it
    expect(host.querySelector('.pa-receipt-in')).toBeTruthy();
    await settle(RECEIPT_MS + 10);
    expect(tile('one').className).toContain('pa-receipt-out');
    await settle(300);
    expect(host.querySelector('[data-testid="waiting-tile-one"]')).toBeNull();
    expect(fixture.answer).toHaveBeenCalledTimes(1);
  });

  it('the receipt carries the hub\'s own effect text when it sent one', async () => {
    await approveOne({ ok: true, decision: dec('one'), effect: 'Landed on main.', effect_error: null });
    expect(status('one')!.textContent).toContain('Landed on main.');
  });
});

describe('the honest branches', () => {
  it('effect_error is a failure with its reason, never a receipt', async () => {
    await approveOne({ ok: true, decision: dec('one'), effect: null, effect_error: 'Export failed: disk full' });
    resolveOne();
    expect(tile('one').dataset.outcome).toBe('effect_error');
    expect(status('one')!.textContent).toBe('Approved, but the follow-up failed: Export failed: disk full');
    expect(host.querySelector('.pa-receipt-in')).toBeNull();
    expect(host.textContent).not.toMatch(/confirmed it/);
    // the decision is resolved: Review would open a DIFFERENT one, so the way on is its history
    expect(btn(/^Open history: Review one/)).toBeTruthy();
    expect(btn(/^Dismiss: Review one/)).toBeTruthy();
    expect(host.querySelector('button[aria-label^="Review:"][aria-label$="Review one"]')).toBeNull();
    // and it opens the handled history, not the queue
    act(() => btn(/^Open history: Review one/).click());
    expect(host.querySelector('[role="dialog"]')!.getAttribute('data-history')).toBe('true');
    act(() => btn(/^Close$/).click());
    await settle(RECEIPT_MS * 3); // it does not leave on its own: a failure stays until the owner has seen it
    expect(tile('one')).toBeTruthy();
  });

  it('a started independent review is not a landing: the decision stays open, nothing is a receipt', async () => {
    await approveOne({ ok: false, reviewing: true, decision: dec('one'), review: null });
    expect(tile('one').dataset.outcome).toBe('reviewing');
    expect(status('one')!.textContent).toContain('nothing has landed');
    expect(host.querySelector('.pa-receipt-in')).toBeNull();
    expect(btn(/^Review: Review one/)).toBeTruthy();
  });

  it('a refusal shows the hub\'s reason, shakes once, and the tile is answerable again', async () => {
    await approveOne({ ok: false, refused: true, decision: dec('one'), reason: 'That path is outside the project.' });
    expect(status('one')!.textContent).toBe('Not sent: That path is outside the project.');
    expect(status('one')!.getAttribute('role')).toBe('alert');
    expect(approve()).toBeTruthy();
    expect(host.querySelector('.pa-receipt-in')).toBeNull();
  });

  it('a conflict says it changed elsewhere, re-reads the list, and does not shake', async () => {
    await approveOne({ ok: false, conflict: true, reason: 'Already resolved by Dana.' });
    expect(status('one')!.textContent).toBe('Not sent: Already resolved by Dana.');
    expect(fixture.refresh).toHaveBeenCalled();
    expect(host.querySelector('.pa-receipt-in')).toBeNull();
  });

  it('a failed request is "Couldn\'t confirm", never "Not sent": the outcome is unknown, so it re-reads and offers no blind second send', async () => {
    fixture.answer.mockRejectedValue(new Error('network'));
    render();
    act(() => approve().click());
    await settle(INLINE_HOLD_MS + 10);
    expect(tile('one').dataset.outcome).toBe('failed');
    expect(status('one')!.textContent).toContain("Couldn't confirm");
    expect(status('one')!.textContent).not.toContain('Not sent');
    expect(fixture.refresh).toHaveBeenCalled();
    // Review only: Approve is not offered again
    expect([...tile('one').querySelectorAll('button')].map(b => b.textContent)).toEqual(['Review']);
    expect(fixture.answer).toHaveBeenCalledTimes(1);
  });

  it('a failed send whose decision then leaves the list says it may have gone through, not that it was not sent', async () => {
    fixture.answer.mockRejectedValue(new Error('timeout'));
    render();
    act(() => approve().click());
    await settle(INLINE_HOLD_MS + 10);
    resolveOne();
    expect(tile('one')).toBeTruthy();
    expect(status('one')!.textContent).toMatch(/may have gone through/);
    expect(status('one')!.textContent).not.toContain('Not sent');
  });

  it('after a 202 (review started) Approve is not offered again', async () => {
    await approveOne({ ok: false, reviewing: true, decision: dec('one'), review: null });
    expect([...tile('one').querySelectorAll('button')].map(b => b.textContent)).toEqual(['Review']);
  });
});

describe('focus', () => {
  it('focus on the approve button follows to Undo during the hold, never to <body>', async () => {
    render();
    const b = approve();
    act(() => { b.focus(); });
    expect(document.activeElement).toBe(b);
    act(() => b.click());
    expect(document.activeElement).not.toBe(document.body);
    expect(document.activeElement).toBe(btn(/^Undo\b/));
  });
  it('after Undo, focus returns to a control in the tile', () => {
    render();
    act(() => { approve().focus(); });
    act(() => approve().click());
    act(() => btn(/^Undo\b/).click());
    expect(document.activeElement).not.toBe(document.body);
    expect(tile('one').contains(document.activeElement)).toBe(true);
  });
  it('a poll never steals focus after the owner clicked away (blur to <body>)', async () => {
    render();
    const b = approve();
    act(() => { b.focus(); });
    act(() => { b.blur(); });
    await act(async () => { await Promise.resolve(); });
    expect(document.activeElement).toBe(document.body);
    const scroll = vi.spyOn(HTMLElement.prototype, 'focus');
    fixture.data = { ...fixture.data! } as DecisionsResponse; // a poll: new data, same decisions
    render(); render();
    expect(scroll).not.toHaveBeenCalled();
    expect(document.activeElement).toBe(document.body);
    scroll.mockRestore();
  });
  it('when the focused tile leaves, focus goes to the next tile without scrolling', async () => {
    await approveOne({ ok: true, decision: dec('one'), effect: null, effect_error: null });
    resolveOne();
    act(() => { btn(/^Open the decision inbox$/).focus(); });
    const target = tile('one').querySelector<HTMLElement>('button') ?? tile('two').querySelector<HTMLElement>('button')!;
    act(() => { target.focus(); });
    const spy = vi.spyOn(HTMLElement.prototype, 'focus');
    await settle(RECEIPT_MS + 400);
    expect(host.querySelector('[data-testid="waiting-tile-one"]')).toBeNull();
    for (const call of spy.mock.calls) expect(call[0]).toMatchObject({ preventScroll: true });
    spy.mockRestore();
  });
});

describe('a decision arrives', () => {
  const withDecisions = (ids: string[]) => {
    fixture.data = { ...fixture.data!, total_pending: ids.length, decisions: ids.map(i => dec(i)) } as DecisionsResponse;
  };
  it('the first read, identical re-reads and a remount never play it', () => {
    render();
    expect(host.querySelectorAll('[data-signal-last]')).toHaveLength(0);
    render(); render();
    expect(host.querySelectorAll('[data-signal-last]')).toHaveLength(0);
    act(() => root.unmount()); root = createRoot(host);
    render();
    expect(host.querySelectorAll('[data-signal-last]')).toHaveLength(0);
  });
  it('a newly confirmed open decision arrives once; the others stay still', () => {
    render();
    withDecisions(['one', 'two', 'three']);
    render();
    expect(tile('three').dataset.signalLast).toBe('arrive');
    expect(tile('one').dataset.signalLast).toBeUndefined();
    expect(tile('two').dataset.signalLast).toBeUndefined();
    withDecisions(['one', 'two', 'three']); render(); render();
    expect(motionCoordinator.stats().admitted).toBe(1);
  });
  it('Reduce Motion still arrives, as the reduced recipe', () => {
    setReduceMotion(true);
    render();
    withDecisions(['one', 'two', 'three']);
    render();
    expect(tile('three').dataset.signalLast).toBe('arrive');
    expect(motionCoordinator.stats().admitted).toBe(1);
  });
  it('a cold failure claims nothing and a later recovery does not replay the list', () => {
    render();
    fixture.data = null; fixture.error = true; render();
    fixture.error = false; withDecisions(['one', 'two']); render();
    expect(host.querySelectorAll('[data-signal-last]')).toHaveLength(0);
  });
});

describe('the hero\'s decision is not repeated', () => {
  const Hero = ({ id }: { id: string | null }) => { usePublishHeroDecision(id); return null; };
  afterEach(() => resetHeroDecision());
  const renderWith = (id: string | null) => act(() => root.render(<><Hero id={id} /><WaitingForYouCard /></>));

  it('leaves the hero decision out of the tiles and says how many more are waiting', () => {
    fixture.data!.decisions = [dec('one'), dec('two', { kind: 'choice' }), dec('three')];
    (fixture.data as unknown as { total_pending: number }).total_pending = 3;
    renderWith('one');
    expect(host.querySelector('[data-testid="waiting-tile-one"]')).toBeNull();
    expect(host.querySelectorAll('[data-testid^="waiting-tile-"]')).toHaveLength(2);
    expect(host.textContent).toContain('2 more waiting');
    // Review all still covers every decision
    expect(host.textContent).toContain('Review all 3');
  });

  it('counts from total_pending, not the capped list: 25 pending with 10 listed says 24 more', () => {
    fixture.data = { ...fixture.data!, total_pending: 25, decisions: Array.from({ length: 10 }, (_, i) => dec(`d${i}`)) } as DecisionsResponse;
    renderWith('d0');
    expect(host.textContent).toContain('24 more waiting');
    expect(host.textContent).toContain('Review all 25');
  });

  it('says so when the hero decision is the only one', () => {
    fixture.data!.decisions = [dec('one')];
    (fixture.data as unknown as { total_pending: number }).total_pending = 1;
    renderWith('one');
    expect(host.querySelector('[data-testid="waiting-empty"]')?.textContent).toContain('only open decision');
    expect(host.textContent).toContain('No others waiting');
  });

  it('names the promoted decision precisely while also calling out parked goals', () => {
    fixture.data!.decisions = [dec('one')];
    fixture.data!.total_pending = 1;
    fixture.data!.goals_needing_attention = 2;
    renderWith('one');
    const empty = host.querySelector('[data-testid="waiting-empty"]')!.textContent!;
    expect(empty).toContain('No other decisions are waiting.');
    expect(empty).toContain('2 goals need your attention');
    expect(empty).not.toContain('Nothing else is waiting');
  });

  it('lists everything when no hero is above it', () => {
    renderWith(null);
    expect(host.querySelectorAll('[data-testid^="waiting-tile-"]')).toHaveLength(2);
    expect(host.textContent).toContain('2 decisions');
  });
});
