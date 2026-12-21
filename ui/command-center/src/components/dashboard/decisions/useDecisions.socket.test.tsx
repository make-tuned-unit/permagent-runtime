/** @vitest-environment jsdom */
/** The daemon /events socket: one connect in flight, handlers bound to their own socket, no leaked timers. */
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

class FakeSocket {
  static all: FakeSocket[] = [];
  static throwNext = false;
  closed = false;
  onopen: (() => void) | null = null;
  onmessage: ((ev: { data: string }) => void) | null = null;
  onclose: (() => void) | null = null;
  onerror: (() => void) | null = null;
  constructor(public url: string) {
    if (FakeSocket.throwNext) { FakeSocket.throwNext = false; throw new Error('bad url'); }
    FakeSocket.all.push(this);
  }
  close() { this.closed = true; }
}
(globalThis as Record<string, unknown>).WebSocket = FakeSocket;

const open = () => FakeSocket.all.filter(s => !s.closed);
function deferredUrl() {
  let resolve!: (u: string) => void;
  const promise = new Promise<string>(r => { resolve = r; });
  return { promise, resolve };
}

let host: HTMLDivElement;
let root: ReturnType<typeof createRoot>;
function H() { useDecisions(); return null; }
async function mount() {
  host = document.createElement('div'); document.body.append(host);
  root = createRoot(host);
  await act(async () => { root.render(<H />); });
}
const flush = () => act(async () => { await vi.advanceTimersByTimeAsync(0); });

beforeEach(() => {
  vi.useFakeTimers();
  vi.spyOn(Math, 'random').mockReturnValue(0.5);
  FakeSocket.all = [];
  FakeSocket.throwNext = false;
  mocks.url.mockReset();
  mocks.list.mockResolvedValue({ decisions: [], total_pending: 0, handled_count: 0, goals_in_flight: 0, goals_needing_attention: 0, attention_goals: [], oldest_pending_at: null });
});
afterEach(() => {
  try { act(() => root.unmount()); } catch { /* already unmounted */ }
  host?.remove();
  vi.restoreAllMocks();
  vi.useRealTimers();
});

it('visibilitychange while the URL is pending leaves exactly one open socket', async () => {
  const a = deferredUrl(); const b = deferredUrl();
  mocks.url.mockReturnValueOnce(a.promise).mockReturnValueOnce(b.promise);
  await mount();
  await act(async () => { document.dispatchEvent(new Event('visibilitychange')); });
  await act(async () => { a.resolve('ws://a'); b.resolve('ws://b'); });
  await flush();
  expect(open()).toHaveLength(1);
});

it('a replaced socket\'s late close neither drops the live socket nor schedules a reconnect', async () => {
  mocks.url.mockResolvedValue('ws://x');
  await mount();
  await flush();
  const first = FakeSocket.all[0];
  first.closed = true;
  act(() => first.onclose?.());
  await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
  const live = FakeSocket.all[1];
  expect(live).toBeDefined();
  expect(mocks.url).toHaveBeenCalledTimes(2);
  // A duplicate/late close from the replaced socket must be ignored.
  act(() => first.onclose?.());
  await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
  expect(mocks.url).toHaveBeenCalledTimes(2);
  expect(live.closed).toBe(false);
  expect(open()).toEqual([live]);
  // The live socket is still the tracked one: its own close does reconnect.
  act(() => live.onclose?.());
  await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
  expect(mocks.url).toHaveBeenCalledTimes(3);
});

it('a rejected older connect does not open a second socket beside the newer one', async () => {
  let rejectA!: (e: Error) => void;
  const a = new Promise<string>((_, rej) => { rejectA = rej; });
  const b = deferredUrl();
  mocks.url.mockReturnValueOnce(a).mockReturnValueOnce(b.promise).mockResolvedValue('ws://extra');
  await mount();
  await act(async () => { document.dispatchEvent(new Event('visibilitychange')); });
  await act(async () => { rejectA(new Error('no token')); });
  await act(async () => { b.resolve('ws://b'); });
  await flush();
  await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
  expect(mocks.url).toHaveBeenCalledTimes(2);
  expect(open()).toHaveLength(1);
});

it('an error closes the socket that errored, not a newer one', async () => {
  mocks.url.mockResolvedValue('ws://x');
  await mount();
  await flush();
  const first = FakeSocket.all[0];
  act(() => first.onclose?.());
  await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
  const second = FakeSocket.all[1];
  expect(second).toBeDefined();
  act(() => first.onerror?.());
  expect(second.closed).toBe(false);
  act(() => second.onerror?.());
  expect(second.closed).toBe(true);
});

it('a constructor throw schedules a reconnect', async () => {
  mocks.url.mockResolvedValue('ws://x');
  FakeSocket.throwNext = true;
  await mount();
  await flush();
  expect(FakeSocket.all).toHaveLength(0);
  await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
  expect(FakeSocket.all).toHaveLength(1);
});

it('unmount leaves no open socket and no pending timer, even if the URL resolves late', async () => {
  const a = deferredUrl();
  mocks.url.mockReturnValueOnce(a.promise);
  await mount();
  act(() => root.unmount());
  await act(async () => { a.resolve('ws://late'); });
  await flush();
  expect(open()).toHaveLength(0);
  expect(vi.getTimerCount()).toBe(0);
});

it('unmount closes a live socket and clears a pending reconnect timer', async () => {
  mocks.url.mockResolvedValue('ws://x');
  await mount();
  await flush();
  expect(open()).toHaveLength(1);
  act(() => root.unmount());
  expect(open()).toHaveLength(0);
  expect(vi.getTimerCount()).toBe(0);

  // And with a reconnect pending.
  await mount();
  await flush();
  const dying = open()[0];
  dying.closed = true;
  act(() => dying.onclose?.());
  expect(vi.getTimerCount()).toBeGreaterThan(0);
  act(() => root.unmount());
  expect(open()).toHaveLength(0);
  expect(vi.getTimerCount()).toBe(0);
});
