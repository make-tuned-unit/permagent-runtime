// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const h = vi.hoisted(() => ({
  order: [] as string[],
  handlers: null as null | { signal: (s: unknown) => void; cleared: (c: unknown) => void },
  snapshot: null as unknown,
  release: null as null | (() => void),
  gate: Promise.resolve() as Promise<void>,
}));
vi.mock('../../lib/callDetect', async orig => ({
  ...(await orig<typeof import('../../lib/callDetect')>()),
  watchAppFrontmost: () => () => {},
  neverList: async () => null,
  calendarNow: async () => null,
  listenCallEvents: async (handlers: { signal: (s: unknown) => void; cleared: (c: unknown) => void }) => {
    await new Promise<void>(r => { h.release = r; });
    h.order.push('listening'); h.handlers = handlers; return () => {};
  },
  callSnapshot: async () => { h.order.push('snapshot'); await h.gate; return h.snapshot; },
}));
import { CallDetectHost } from './CallDetectHost';
import { resetCallOfferStore, useCallOfferStore } from '../../lib/callOfferStore';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
let root: Root; let host: HTMLDivElement;
beforeEach(() => { resetCallOfferStore(); h.order = []; h.handlers = null; h.release = null; h.gate = Promise.resolve(); host = document.createElement('div'); document.body.append(host); root = createRoot(host); });
afterEach(() => { act(() => root.unmount()); host.remove(); });
const tick = () => act(async () => { await new Promise(r => setTimeout(r, 0)); });
const snap = (since: number) => ({ captureApi: 'available', tabs: [{ webviewId: 'browser-1', mic: 'active', cam: 'none', sinceMs: since, dismissed: false }] });

describe('startup (review N2)', () => {
  it('the snapshot is read only after the listeners are registered', async () => {
    h.snapshot = snap(1);
    act(() => root.render(<CallDetectHost />));
    await tick();
    expect(h.order).toEqual([]); // still registering: no snapshot yet
    await act(async () => { h.release!(); await new Promise(r => setTimeout(r, 0)); });
    expect(h.order).toEqual(['listening', 'snapshot']);
    expect(useCallOfferStore.getState().state.tabs['browser-1']?.capturing).toBe(true);
  });
  it('a tab an event already spoke about is not resurrected by the older snapshot', async () => {
    let open!: () => void;
    h.gate = new Promise<void>(r => { open = r; });
    h.snapshot = snap(1); // read before the call ended
    act(() => root.render(<CallDetectHost />));
    await act(async () => { h.release!(); await new Promise(r => setTimeout(r, 0)); });
    expect(h.order).toEqual(['listening', 'snapshot']); // the snapshot is in flight
    act(() => { h.handlers!.signal({ webviewId: 'browser-1', mic: 'active', cam: 'none', sinceMs: 1 }); h.handlers!.cleared({ webviewId: 'browser-1', reason: 'ended' }); });
    await act(async () => { open(); await new Promise(r => setTimeout(r, 0)); });
    expect(useCallOfferStore.getState().state.tabs['browser-1']).toBeUndefined();
  });
  it('entries for tabs that events have not mentioned are taken from the snapshot', async () => {
    h.snapshot = snap(5);
    act(() => root.render(<CallDetectHost />));
    await act(async () => { h.release!(); await new Promise(r => setTimeout(r, 0)); });
    expect(useCallOfferStore.getState().state.tabs['browser-1']?.session).toBe(5);
  });
});
