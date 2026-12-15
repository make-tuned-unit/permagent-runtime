/** @vitest-environment jsdom */
import { act, Suspense } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ErrorBoundary } from './ErrorBoundary';
import { lazyPanel, PanelLoading } from './lazyPanel';

let host: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  host = document.createElement('div');
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

it('offers a manual reload after a stall and still accepts a late module', async () => {
  vi.useFakeTimers();
  let finish!: () => void;
  const pending = new Promise<void>(resolve => { finish = resolve; });
  const Panel = lazyPanel(async () => {
    await pending;
    return { default: () => <span>Ready</span> };
  });
  act(() => root.render(<Suspense fallback={<PanelLoading name="Build" />}><Panel /></Suspense>));
  expect(host.textContent).toContain('Loading Build');
  act(() => vi.advanceTimersByTime(9999));
  expect(host.querySelector('button')).toBeNull();
  act(() => vi.advanceTimersByTime(1));
  expect(host.querySelector('button')?.textContent).toBe('Reload window');
  await act(async () => { finish(); });
  expect(host.textContent).toBe('Ready');
});

it('keeps surrounding work usable after a failed import and hides raw URLs', async () => {
  vi.spyOn(console, 'error').mockImplementation(() => {});
  const Panel = lazyPanel(async () => { throw new Error('stale.js?token=private'); });
  await act(async () => root.render(<>
    <div>Chat draft</div>
    <ErrorBoundary surface="Build"><Suspense><Panel /></Suspense></ErrorBoundary>
  </>));
  expect(host.textContent).toContain('Chat draft');
  expect(host.textContent).toContain('Couldn’t load Build');
  expect(host.textContent).not.toContain('private');
  expect(host.querySelector('button')?.textContent).toBe('Reload window');
});

it('recovers from a render exception locally without reloading other panels', async () => {
  vi.spyOn(console, 'error').mockImplementation(() => {});
  let broken = true;
  const Panel = lazyPanel(async () => ({ default: () => {
    if (broken) throw new Error('render');
    return <div>Recovered</div>;
  } }));
  await act(async () => root.render(<ErrorBoundary><Suspense><Panel /></Suspense></ErrorBoundary>));
  const retry = host.querySelector('button')!;
  expect(retry.textContent).toBe('Try again');
  broken = false;
  act(() => retry.click());
  expect(host.textContent).toBe('Recovered');
});
