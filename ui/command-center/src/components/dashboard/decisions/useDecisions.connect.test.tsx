/** @vitest-environment jsdom */
/** A failed events-socket setup (token load, URL build) is a retry, never an unhandled rejection; unmount stops the retry. */
import { act } from 'react-dom/test-utils';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({ list: vi.fn(), url: vi.fn() }));
vi.mock('../../../lib/api', () => ({ eventsWsUrl: mocks.url }));
vi.mock('../../../lib/emitActivity', () => ({ emitActivity: vi.fn() }));
vi.mock('../../../lib/notifications', () => ({ toast: vi.fn(), retireToastAction: vi.fn() }));
vi.mock('../../../lib/store', () => ({ useCommandCenter: (select: (s: Record<string, unknown>) => unknown) => select({}) }));
vi.mock('./client', () => ({ decisionsClient: { list: mocks.list, answer: vi.fn(), review: vi.fn() } }));
import { useDecisions } from './useDecisions';
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
(globalThis as Record<string, unknown>).WebSocket = class { onmessage = null; onclose = null; onerror = null; close() {} };

beforeEach(() => { vi.useFakeTimers(); vi.spyOn(Math, 'random').mockReturnValue(0.5); mocks.list.mockResolvedValue({ decisions: [], total_pending: 0, handled_count: 0, goals_in_flight: 0, goals_needing_attention: 0, attention_goals: [], oldest_pending_at: null }); });
afterEach(() => { vi.restoreAllMocks(); vi.useRealTimers(); });

it('retries after a failed connect, once per 3 s, and stops when unmounted', async () => {
  const unhandled = vi.fn();
  process.on('unhandledRejection', unhandled);
  mocks.url.mockRejectedValue(new Error('no token'));
  function H() { useDecisions(); return null; }
  const host = document.createElement('div'); document.body.append(host);
  const root = createRoot(host);
  await act(async () => { root.render(<H />); });
  expect(mocks.url).toHaveBeenCalledTimes(1);
  await act(async () => { await vi.advanceTimersByTimeAsync(3000); });
  expect(mocks.url).toHaveBeenCalledTimes(2);
  act(() => root.unmount());
  await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
  expect(mocks.url).toHaveBeenCalledTimes(2);
  await Promise.resolve();
  expect(unhandled).not.toHaveBeenCalled();
  process.off('unhandledRejection', unhandled);
  host.remove();
});
