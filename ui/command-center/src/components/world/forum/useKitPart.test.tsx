/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { KIT_RETRY_DELAYS_MS, checkKitManifest, useKitPart, type KitManifestResult } from './useKitPart';
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;

let root: Root, host: HTMLDivElement;
type Part = ReturnType<typeof useKitPart>;
beforeEach(() => { vi.useFakeTimers(); host = document.createElement('div'); root = createRoot(host); });
afterEach(() => { act(() => root.unmount()); vi.useRealTimers(); });

function mount(check: () => Promise<KitManifestResult>, onRetry?: () => void) {
  const seen: { part: Part } = { part: null as unknown as Part };
  function Probe() { seen.part = useKitPart(check, { onRetry }); return null; }
  act(() => root.render(<Probe />));
  return seen;
}
const flush = async (ms = 0) => { await act(async () => { await vi.advanceTimersByTimeAsync(ms); }); };

it('a slow manifest keeps the part loading and mounts nothing until it arrives', async () => {
  let resolve!: (r: KitManifestResult) => void;
  const seen = mount(() => new Promise(r => { resolve = r; }));
  await flush(30_000);
  expect(seen.part.mount).toBe(false);
  expect(seen.part.phase).toBe('loading');
  await act(async () => { resolve('ok'); });
  expect(seen.part.mount).toBe(true);
  expect(seen.part.phase).toBe('loading'); // mounted, not yet built
  act(() => seen.part.reportBuilt());
  expect(seen.part.phase).toBe('built');
});

it('a manifest that fails once is retried after the first backoff and then loads', async () => {
  const check = vi.fn<() => Promise<KitManifestResult>>().mockResolvedValueOnce('unavailable').mockResolvedValue('ok');
  const onRetry = vi.fn();
  const seen = mount(check, onRetry);
  await flush();
  expect(seen.part.mount).toBe(false);
  expect(seen.part.retrying).toBe(true);
  await flush(KIT_RETRY_DELAYS_MS[0] - 1);
  expect(check).toHaveBeenCalledTimes(1);
  await flush(1);
  expect(check).toHaveBeenCalledTimes(2);
  expect(onRetry).toHaveBeenCalledTimes(1);
  expect(seen.part.mount).toBe(true);
  expect(seen.part.retrying).toBe(false);
  expect(seen.part.phase).toBe('loading');
});

it('a manifest that never loads is retried with backoff, then reported failed, and the user can retry', async () => {
  const check = vi.fn<() => Promise<KitManifestResult>>().mockResolvedValue('unavailable');
  const seen = mount(check);
  await flush();
  for (const delay of KIT_RETRY_DELAYS_MS) await flush(delay);
  expect(check).toHaveBeenCalledTimes(1 + KIT_RETRY_DELAYS_MS.length);
  expect(seen.part.phase).toBe('failed');
  expect(seen.part.mount).toBe(false);
  await flush(60_000);
  expect(check).toHaveBeenCalledTimes(1 + KIT_RETRY_DELAYS_MS.length); // no endless loop
  check.mockResolvedValue('ok');
  await act(async () => { seen.part.retry(); });
  expect(seen.part.phase).toBe('loading');
  expect(seen.part.mount).toBe(true);
});

it('an incompatible manifest fails at once without retrying', async () => {
  const check = vi.fn<() => Promise<KitManifestResult>>().mockResolvedValue('incompatible');
  const seen = mount(check);
  await flush(60_000);
  expect(check).toHaveBeenCalledTimes(1);
  expect(seen.part.phase).toBe('failed');
});

it('an asset failure reported by the boundary drops that asset, remounts the part under a new key, and gives up after the last retry', async () => {
  const onRetry = vi.fn();
  const seen = mount(async () => 'ok', onRetry);
  await flush();
  const key = seen.part.attempt;
  act(() => seen.part.reportFailure());
  expect(seen.part.mount).toBe(false);
  await flush(KIT_RETRY_DELAYS_MS[0]);
  expect(onRetry).toHaveBeenCalledTimes(1);
  expect(seen.part.attempt).toBe(key + 1);
  expect(seen.part.mount).toBe(true);
  for (const delay of KIT_RETRY_DELAYS_MS.slice(1)) { act(() => seen.part.reportFailure()); await flush(delay); }
  act(() => seen.part.reportFailure());
  expect(seen.part.phase).toBe('failed');
});

it('two parts fail and recover independently', async () => {
  const seen: { a: Part; b: Part } = { a: null as unknown as Part, b: null as unknown as Part };
  function Probe() { seen.a = useKitPart(async () => 'ok'); seen.b = useKitPart(async () => 'ok'); return null; }
  act(() => root.render(<Probe />));
  await flush();
  act(() => seen.a.reportBuilt()); act(() => seen.b.reportBuilt());
  act(() => seen.a.reportFailure());
  expect(seen.a.mount).toBe(false);
  expect(seen.b.mount).toBe(true);
  expect(seen.b.phase).toBe('built');
});

it('classifies manifest reads', async () => {
  const accepts = (v?: string) => v === 'ok-1';
  expect(await checkKitManifest('u', accepts, (async () => ({ ok: true, json: async () => ({ version: 'ok-1' }) })) as never)).toBe('ok');
  expect(await checkKitManifest('u', accepts, (async () => ({ ok: true, json: async () => ({ version: 'old' }) })) as never)).toBe('incompatible');
  expect(await checkKitManifest('u', accepts, (async () => ({ ok: false })) as never)).toBe('unavailable');
  expect(await checkKitManifest('u', accepts, (async () => { throw new Error('offline'); }) as never)).toBe('unavailable');
});
