/** @vitest-environment jsdom */
/** An answer made through one useDecisions() instance refreshes the others at once (the hero and the card never disagree). */
import { act } from 'react-dom/test-utils';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({ list: vi.fn(), answer: vi.fn() }));
vi.mock('../../../lib/api', () => ({ eventsWsUrl: async () => 'ws://localhost/events' }));
vi.mock('../../../lib/emitActivity', () => ({ emitActivity: vi.fn() }));
vi.mock('../../../lib/notifications', () => ({ toast: vi.fn(), retireToastAction: vi.fn() }));
vi.mock('../../../lib/store', () => ({ useCommandCenter: (select: (s: Record<string, unknown>) => unknown) => select({}) }));
vi.mock('./client', () => ({ decisionsClient: { list: mocks.list, answer: mocks.answer, review: vi.fn() } }));
import { MOCK_PENDING_DECISIONS } from './mockDecisions';
import { useDecisions } from './useDecisions';
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
(globalThis as Record<string, unknown>).WebSocket = class { onmessage = null; onclose = null; onerror = null; close() {} };

it('a second instance re-reads when the first one answers, and the answering one does not read twice', async () => {
  const d = MOCK_PENDING_DECISIONS[0];
  const full = { decisions: [d], total_pending: 1, handled_count: 0, goals_in_flight: 0, goals_needing_attention: 0, attention_goals: [], oldest_pending_at: null };
  mocks.list.mockResolvedValue(full);
  mocks.answer.mockResolvedValue({ kind: 'answered', decision: { ...d, status: 'answered' }, effect: null, effect_error: null });
  const hooks: Array<ReturnType<typeof useDecisions>> = [];
  function A() { hooks[0] = useDecisions(); return null; }
  function B() { hooks[1] = useDecisions(); return null; }
  const host = document.createElement('div'); document.body.append(host);
  const root = createRoot(host);
  await act(async () => { root.render(<><A /><B /></>); });
  await act(async () => { await Promise.resolve(); });
  mocks.list.mockClear();
  mocks.list.mockResolvedValue({ ...full, decisions: [], total_pending: 0 });
  await act(async () => { await hooks[0].answer(d.id, { answer: 'approve' }); });
  await act(async () => { await Promise.resolve(); });
  expect(mocks.list).toHaveBeenCalledTimes(2); // one for the answering instance, one for the other
  expect(hooks[1].data?.decisions).toEqual([]);
  act(() => root.unmount()); host.remove();
});
