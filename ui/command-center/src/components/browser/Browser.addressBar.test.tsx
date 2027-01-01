// @vitest-environment jsdom
import React, { act } from 'react';
import appCss from '../../index.css?raw';
import { createRoot, type Root } from 'react-dom/client';
import { Simulate } from 'react-dom/test-utils';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { SEARCH_TEMPLATE_KEY, DUCKDUCKGO_SEARCH, GOOGLE_SEARCH } from './addressInput';

const bridge = vi.hoisted(() => {
  const state: any = {
    overlayBlockingBrowser: 0, chatLauncherSize: null, chatDockOpen: false,
    pendingBrowserUrl: null as string | null,
    pendingBrowserNavigationRequestId: null as string | null,
    pendingBrowserNavigationDeadlineUnixMs: null as number | null,
    buildBrowserHidden: false,
    clearPendingBrowserUrl: vi.fn((requestId?: string) => {
      if (!requestId || state.pendingBrowserNavigationRequestId === requestId) {
        state.pendingBrowserUrl = null;
        state.pendingBrowserNavigationRequestId = null;
        state.pendingBrowserNavigationDeadlineUnixMs = null;
      }
    }),
    setBrowserPaneRect: () => {},
  };
  return {
    state,
    invoke: vi.fn(async (command: string) => command === 'create_browser_webview' ? 'test-webview' : {}),
    pending: vi.fn(async (_requestId: string) => true),
    acknowledge: vi.fn(async (_requestId: string, _result: unknown) => true),
    pageLoadHandler: null as null | ((event: { payload: { webview_id: string; url: string; loading: boolean } }) => void),
  };
});
vi.mock('@tauri-apps/api/core', () => ({ invoke: bridge.invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async (name: string, handler: (event: unknown) => void) => {
  if (name === 'browser_page_load') bridge.pageLoadHandler = handler as typeof bridge.pageLoadHandler;
  return () => {};
}) }));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({
  isMinimized: async () => false,
  onFocusChanged: async () => () => {}, onResized: async () => () => {}, onMoved: async () => () => {},
}) }));
vi.mock('../../lib/store', () => {
  return { useCommandCenter: Object.assign((select: (value: typeof bridge.state) => unknown) => select(bridge.state), { getState: () => bridge.state }) };
});
vi.mock('../../styles/useTheme', () => ({ useTheme: () => ({ colors: { bg: '#111111', inputBg: '#222222', border: '#444444', cyan: '#00d5ff', text: '#ffffff', textMuted: '#999999' }, reduceMotion: true }) }));
vi.mock('../common/Glass', () => ({ useGlass: () => ({}) }));
vi.mock('../common/Button', () => ({ Button: ({ children, onClick, disabled }: React.ComponentProps<'button'>) => <button onClick={onClick} disabled={disabled}>{children}</button> }));
vi.mock('../common/Tooltip', () => ({ Tooltip: ({ children }: { children: React.ReactNode }) => children }));
vi.mock('../../hooks/useBrowserContentBridge', () => ({
  useBrowserContentBridge: () => () => true,
  acknowledgeNavigation: bridge.acknowledge,
  isNavigationPending: bridge.pending,
}));
vi.mock('../../hooks/useBrowserActBridge', () => ({ useBrowserActBridge: () => {} }));
vi.mock('./BrowserTabs', () => ({ BrowserTabs: () => null }));
vi.mock('./BookmarksBar', () => ({ BookmarksBar: () => null }));
vi.mock('../chat/ChatLauncher', () => ({ CHAT_LAUNCHER_MARGIN: 12, LAUNCHER_FOOTER_ATTR: 'data-launcher-footer' }));
vi.mock('../build/paneTabCycling', () => ({ nextPaneTabId: () => null, usePaneTabCycling: () => () => {} }));
vi.mock('../../lib/api', () => ({ api: { getBrowserHistory: async () => ({ entries: [] }), recordBrowserHistory: async () => {} } }));
vi.mock('../../lib/paneWindows', () => ({ createPaneWindow: async () => 'window' }));
import { Browser } from './Browser';

let root: Root;
let container: HTMLDivElement;
let focusStyle: HTMLStyleElement;
const focusCss = appCss.slice(appCss.indexOf(':focus-visible {'), appCss.indexOf('/* Honor the OS reduced-motion'));
beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('__TAURI_INTERNALS__', {});
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
  localStorage.clear();
  focusStyle = document.createElement('style');
  focusStyle.textContent = focusCss;
  document.head.appendChild(focusStyle);
  bridge.invoke.mockClear();
  bridge.invoke.mockImplementation(async (command: string) => command === 'create_browser_webview' ? 'test-webview' : {});
  bridge.pending.mockReset().mockResolvedValue(true);
  bridge.acknowledge.mockReset().mockResolvedValue(true);
  bridge.pageLoadHandler = null;
  Object.assign(bridge.state, {
    overlayBlockingBrowser: 0, chatLauncherSize: null, chatDockOpen: false,
    pendingBrowserUrl: null, pendingBrowserNavigationRequestId: null,
    pendingBrowserNavigationDeadlineUnixMs: null, buildBrowserHidden: false,
  });
  bridge.state.clearPendingBrowserUrl.mockClear();
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  focusStyle.remove();
  vi.unstubAllGlobals();
});
async function mount() {
  await act(async () => { root.render(<Browser detached initialTab={{ id: 'test-tab', label: 'New Tab', webviewId: null, url: '', loading: false }} />); });
  await act(async () => { await new Promise(resolve => setTimeout(resolve, 10)); });
}
async function enter(text: string) {
  const input = container.querySelector('input[aria-label="Search or enter URL"]') as HTMLInputElement;
  await act(async () => Simulate.change(input, { target: Object.assign(input, { value: text }) }));
  await act(async () => Simulate.keyDown(input, { key: 'Enter' }));
}

it('submits a default DuckDuckGo search through the real Browser navigation handler', async () => {
  await mount();
  await enter('how to write Rust');
  expect(bridge.invoke).toHaveBeenCalledWith('create_browser_webview', expect.objectContaining({ url: 'https://duckduckgo.com/?q=how%20to%20write%20Rust' }));
});

it('persists Google selection, uses it immediately, and restores it after remount', async () => {
  await mount();
  const select = container.querySelector('select[aria-label="Search engine"]') as HTMLSelectElement;
  expect(select.value).toBe(DUCKDUCKGO_SEARCH);
  await act(async () => Simulate.change(select, { target: Object.assign(select, { value: GOOGLE_SEARCH }) }));
  expect(localStorage.getItem(SEARCH_TEMPLATE_KEY)).toBe(GOOGLE_SEARCH);
  await enter('C++ examples');
  expect(bridge.invoke).toHaveBeenCalledWith('create_browser_webview', expect.objectContaining({ url: 'https://www.google.com/search?q=C%2B%2B%20examples' }));
  await act(async () => root.unmount());
  root = createRoot(container);
  await mount();
  expect((container.querySelector('select') as HTMLSelectElement).value).toBe(GOOGLE_SEARCH);
});

it('keeps direct URL navigation and one address-bar focus treatment', async () => {
  await mount();
  const input = container.querySelector('input[aria-label="Search or enter URL"]') as HTMLInputElement;
  await act(async () => input.focus());
  expect(getComputedStyle(input).outline).toBe('none');
  expect(input.parentElement?.style.borderColor).toBe('rgb(0, 213, 255)');
  const picker = container.querySelector('select') as HTMLSelectElement;
  await act(async () => picker.focus());
  expect(picker.style.outline).toBe('');
  expect(getComputedStyle(picker).outline).not.toBe('none');
  await enter('localhost:3000/docs');
  expect(bridge.invoke).toHaveBeenCalledWith('create_browser_webview', expect.objectContaining({ url: 'http://localhost:3000/docs' }));
});

it('updates the engine when another browser window changes the stored preference', async () => {
  await mount();
  await act(async () => {
    localStorage.setItem(SEARCH_TEMPLATE_KEY, GOOGLE_SEARCH);
    window.dispatchEvent(new StorageEvent('storage', { key: SEARCH_TEMPLATE_KEY, newValue: GOOGLE_SEARCH }));
  });
  expect((container.querySelector('select') as HTMLSelectElement).value).toBe(GOOGLE_SEARCH);
  await enter('multi window search');
  expect(bridge.invoke).toHaveBeenCalledWith('create_browser_webview', expect.objectContaining({ url: 'https://www.google.com/search?q=multi%20window%20search' }));
});

it('preserves an existing custom search engine', async () => {
  localStorage.setItem(SEARCH_TEMPLATE_KEY, 'https://search.example/?q=%s');
  await mount();
  expect((container.querySelector('select') as HTMLSelectElement).value).toBe('https://search.example/?q=%s');
  await enter('custom query');
  expect(bridge.invoke).toHaveBeenCalledWith('create_browser_webview', expect.objectContaining({ url: 'https://search.example/?q=custom%20query' }));
});

it('allows the address field to wrap below navigation controls in a narrow pane', async () => {
  await mount();
  const toolbar = container.querySelector('[aria-label="Search or enter URL"]')?.parentElement?.parentElement as HTMLElement;
  const address = container.querySelector('[aria-label="Search or enter URL"]')?.parentElement as HTMLElement;
  expect(toolbar.style.flexWrap).toBe('wrap');
  expect(address.style.flex).toBe('1 1 260px');
  expect(container.querySelector('[aria-label="Search engine"]')).toBeTruthy();
  expect(toolbar.firstElementChild?.children.length).toBeGreaterThan(0);
});

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => { resolve = done; });
  return { promise, resolve };
}

async function mountPendingNavigation(requestId: string, deadline = Date.now() + 5_000) {
  Object.assign(bridge.state, {
    pendingBrowserUrl: 'https://example.test/page',
    pendingBrowserNavigationRequestId: requestId,
    pendingBrowserNavigationDeadlineUnixMs: deadline,
    buildBrowserHidden: false,
  });
  await mount();
}

it('does not create a native tab when a delayed Browser mount receives an expired request', async () => {
  await mountPendingNavigation('expired', Date.now() - 1);
  expect(bridge.invoke).not.toHaveBeenCalledWith('create_browser_webview', expect.anything());
  expect(bridge.acknowledge).not.toHaveBeenCalledWith('expired', expect.objectContaining({ ok: true }));
});

it('closes only the tab created by a request superseded while native creation is pending', async () => {
  const creation = deferred<string>();
  bridge.invoke.mockImplementation(async (command: string) => command === 'create_browser_webview' ? creation.promise : {});
  bridge.pending.mockImplementation(async (requestId: string) => requestId !== 'request-b');
  await mountPendingNavigation('request-a');
  expect(bridge.invoke).toHaveBeenCalledWith('create_browser_webview', expect.objectContaining({ url: 'https://example.test/page' }));

  bridge.state.pendingBrowserNavigationRequestId = 'request-b';
  bridge.state.pendingBrowserNavigationDeadlineUnixMs = Date.now() + 5_000;
  bridge.state.pendingBrowserUrl = 'https://example.test/next';
  await act(async () => { root.render(<Browser detached initialTab={{ id: 'test-tab', label: 'New Tab', webviewId: null, url: '', loading: false }} />); });
  creation.resolve('created-for-a');
  await act(async () => { await new Promise(resolve => setTimeout(resolve, 20)); });

  expect(bridge.invoke).toHaveBeenCalledWith('close_browser', { webviewId: 'created-for-a' });
  expect(bridge.acknowledge).not.toHaveBeenCalledWith('request-a', expect.objectContaining({ ok: true }));
});

it('cleans up the exact native tab when expiry occurs during native creation', async () => {
  let now = Date.now();
  const nowSpy = vi.spyOn(Date, 'now').mockImplementation(() => now);
  const creation = deferred<string>();
  bridge.invoke.mockImplementation(async (command: string) => command === 'create_browser_webview' ? creation.promise : {});
  await mountPendingNavigation('expires-during-create', now + 1_000);
  now += 1_001;
  creation.resolve('created-after-expiry');
  await act(async () => { await new Promise(resolve => setTimeout(resolve, 20)); });
  expect(bridge.invoke).toHaveBeenCalledWith('close_browser', { webviewId: 'created-after-expiry' });
  expect(bridge.acknowledge).not.toHaveBeenCalledWith('expires-during-create', expect.objectContaining({ ok: true }));
  nowSpy.mockRestore();
});

it('times a single fresh load when a reused view commits during the last pending check', async () => {
  const finish = (url: string) => {
    for (const loading of [true, false]) {
      bridge.pageLoadHandler?.({ payload: { webview_id: 'test-webview', url, loading } });
    }
  };
  bridge.pending.mockResolvedValueOnce(true).mockImplementationOnce(async () => {
    finish('https://example.test/stale');
    return true;
  });
  await mountPendingNavigation('measure-once');
  await act(async () => { await new Promise(resolve => setTimeout(resolve, 45)); });
  expect(bridge.acknowledge).not.toHaveBeenCalled();
  await act(async () => {
    finish('https://example.test/redirected');
    await new Promise(resolve => setTimeout(resolve, 45));
  });
  expect(bridge.invoke.mock.calls.filter(([name]) => name === 'create_browser_webview')).toHaveLength(1);
  expect(bridge.acknowledge).toHaveBeenCalledTimes(1);
  expect(bridge.acknowledge).toHaveBeenCalledWith('measure-once', expect.objectContaining({
    ok: true, webview_id: 'test-webview', url: 'https://example.test/redirected',
    navigation_generation: 2,
    timing: { navigation_generation: 2, open_to_commit_ms: expect.any(Number), commit_to_finish_ms: expect.any(Number) },
  }));
});

it('keeps an acknowledged tab if the ACK response crosses its deadline', async () => {
  let now = Date.now();
  const nowSpy = vi.spyOn(Date, 'now').mockImplementation(() => now);
  const ack = deferred<boolean>();
  bridge.invoke.mockImplementation(async (command: string) => command === 'create_browser_webview' ? 'accepted-webview' : {});
  bridge.acknowledge.mockImplementation(async () => ack.promise);
  await mountPendingNavigation('accepted-near-deadline', now + 1_000);
  await act(async () => {
    bridge.pageLoadHandler?.({ payload: { webview_id: 'accepted-webview', url: 'https://example.test/final', loading: true } });
    bridge.pageLoadHandler?.({ payload: { webview_id: 'accepted-webview', url: 'https://example.test/final', loading: false } });
    await new Promise(resolve => setTimeout(resolve, 40));
  });
  expect(bridge.acknowledge).toHaveBeenCalledWith('accepted-near-deadline', expect.objectContaining({ ok: true }));
  now += 1_001;
  ack.resolve(true);
  await act(async () => { await new Promise(resolve => setTimeout(resolve, 20)); });
  expect(bridge.invoke).not.toHaveBeenCalledWith('close_browser', { webviewId: 'accepted-webview' });
  nowSpy.mockRestore();
});

it('closes the exact created tab when the daemon refuses its success ACK', async () => {
  bridge.invoke.mockImplementation(async (command: string) => command === 'create_browser_webview' ? 'rejected-webview' : {});
  bridge.acknowledge.mockResolvedValue(false);
  await mountPendingNavigation('ack-rejected');
  await act(async () => {
    bridge.pageLoadHandler?.({ payload: { webview_id: 'rejected-webview', url: 'https://example.test/final', loading: true } });
    bridge.pageLoadHandler?.({ payload: { webview_id: 'rejected-webview', url: 'https://example.test/final', loading: false } });
    await new Promise(resolve => setTimeout(resolve, 40));
  });
  await act(async () => { await new Promise(resolve => setTimeout(resolve, 20)); });
  expect(bridge.invoke).toHaveBeenCalledWith('close_browser', { webviewId: 'rejected-webview' });
});
