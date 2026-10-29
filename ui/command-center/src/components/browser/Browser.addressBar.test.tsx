// @vitest-environment jsdom
import React, { act } from 'react';
import appCss from '../../index.css?raw';
import { createRoot, type Root } from 'react-dom/client';
import { Simulate } from 'react-dom/test-utils';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { SEARCH_TEMPLATE_KEY, DUCKDUCKGO_SEARCH, GOOGLE_SEARCH } from './addressInput';

const bridge = vi.hoisted(() => ({ invoke: vi.fn(async (command: string) => command === 'create_browser_webview' ? 'test-webview' : {}) }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: bridge.invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({
  isMinimized: async () => false,
  onFocusChanged: async () => () => {}, onResized: async () => () => {}, onMoved: async () => () => {},
}) }));
vi.mock('../../lib/store', () => {
  const state = { overlayBlockingBrowser: 0, chatLauncherSize: null, chatDockOpen: false, pendingBrowserUrl: null,
    clearPendingBrowserUrl: () => {}, setBrowserPaneRect: () => {} };
  return { useCommandCenter: Object.assign((select: (value: typeof state) => unknown) => select(state), { getState: () => state }) };
});
vi.mock('../../styles/useTheme', () => ({ useTheme: () => ({ colors: { bg: '#111111', inputBg: '#222222', border: '#444444', cyan: '#00d5ff', text: '#ffffff', textMuted: '#999999' }, reduceMotion: true }) }));
vi.mock('../common/Glass', () => ({ useGlass: () => ({}) }));
vi.mock('../common/Button', () => ({ Button: ({ children, onClick, disabled }: React.ComponentProps<'button'>) => <button onClick={onClick} disabled={disabled}>{children}</button> }));
vi.mock('../common/Tooltip', () => ({ Tooltip: ({ children }: { children: React.ReactNode }) => children }));
vi.mock('../../hooks/useBrowserContentBridge', () => ({ useBrowserContentBridge: () => {} }));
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
  await act(async () => Simulate.change(input, { target: { value: text } } as unknown as React.ChangeEvent<HTMLInputElement>));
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
  await act(async () => Simulate.change(select, { target: { value: GOOGLE_SEARCH } } as unknown as React.ChangeEvent<HTMLSelectElement>));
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
