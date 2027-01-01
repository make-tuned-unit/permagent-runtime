/** @vitest-environment jsdom */
import { act, createElement, useRef } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const doubles = vi.hoisted(() => ({
  apiFetch: vi.fn(),
  invoke: vi.fn(),
  eventsWsUrl: vi.fn(async () => 'ws://synthetic-daemon.invalid/events'),
  isFocused: vi.fn(async () => true),
}));

vi.mock('../lib/api', () => ({
  apiFetch: doubles.apiFetch,
  eventsWsUrl: doubles.eventsWsUrl,
  api: { fetchAuthed: vi.fn() },
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: doubles.invoke }));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({ isFocused: doubles.isFocused }) }));

import { useBrowserContentBridge } from './useBrowserContentBridge';
import { useBrowserActBridge } from './useBrowserActBridge';
import { waitForPanelTurn } from './browserPanelTurn';

type SocketMessage = { data: string };
class SyntheticEventSocket {
  static latest: SyntheticEventSocket;
  static all: SyntheticEventSocket[] = [];
  onmessage: ((event: SocketMessage) => void | Promise<void>) | null = null;
  onclose: (() => void) | null = null;
  onerror: (() => void) | null = null;
  readonly url: string;
  closed = false;
  constructor(url: string) {
    this.url = url;
    SyntheticEventSocket.latest = this;
    SyntheticEventSocket.all.push(this);
  }
  close() { this.closed = true; }
  async sendEvent(event: unknown) {
    await this.onmessage?.({ data: JSON.stringify(event) });
  }
}

function BrowserContentBridgeFixture() {
  const loadStates = useRef(new Map([['fixture-webview', {
    committed: true,
    loading: false,
    generation: 7,
    url: 'https://fixture.invalid/reader',
  }]]));
  useBrowserContentBridge('fixture-webview', loadStates);
  return null;
}

function BrowserActBridgeFixture() {
  useBrowserActBridge('fixture-webview', ['fixture-webview']);
  return null;
}

/** A second browser panel, open without a tab. */
function PanelWithoutTabFixture() {
  useBrowserContentBridge(null, useRef(new Map()));
  useBrowserActBridge(null, []);
  return null;
}

/** A browser panel on a workspace that is not currently shown. */
function HiddenPanelFixture() {
  const loadStates = useRef(new Map([['hidden-webview', {
    committed: true,
    loading: false,
    generation: 2,
    url: 'https://fixture.invalid/hidden',
  }]]));
  useBrowserContentBridge('hidden-webview', loadStates, false);
  useBrowserActBridge('hidden-webview', ['hidden-webview'], false);
  return null;
}

describe('browser bridges with synthetic WebKit', () => {
  let host: HTMLDivElement;
  let root: Root;
  const originalWebSocket = globalThis.WebSocket;

  beforeEach(() => {
    vi.clearAllMocks();
    SyntheticEventSocket.latest = undefined as unknown as SyntheticEventSocket;
    SyntheticEventSocket.all = [];
    doubles.isFocused.mockResolvedValue(true);
    globalThis.WebSocket = SyntheticEventSocket as unknown as typeof WebSocket;
    doubles.apiFetch.mockResolvedValue(undefined);
    // Result captured earlier by an independent, non-persistent synthetic
    // WKWebView probe. The native Tauri IPC command is mocked at this seam.
    doubles.invoke.mockResolvedValue({
      title: 'Offline synthetic reader fixture',
      url: 'https://fixture.invalid/reader',
      content: 'Browser read smoke\n\nfixture-marker: visible synthetic text only',
      status: 'ok',
      truncated: false,
      content_type: 'text/html',
    });
    host = document.createElement('div');
    document.body.append(host);
    root = createRoot(host);
    (globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  });

  afterEach(() => {
    act(() => root.unmount());
    host.remove();
    globalThis.WebSocket = originalWebSocket;
    vi.restoreAllMocks();
  });

  it('ignores historical reads and frames after unmount', async () => {
    await act(async () => { root.render(createElement(BrowserContentBridgeFixture)); });
    const socket = SyntheticEventSocket.latest;
    const read = { type: 'browser_content_requested', payload: { request_id: 'read' } };
    await socket.sendEvent({ ...read, replayed: true });
    act(() => root.render(null));
    await socket.sendEvent(read);
    expect(doubles.invoke).not.toHaveBeenCalled();
    expect(doubles.apiFetch).not.toHaveBeenCalled();
    expect(doubles.eventsWsUrl).toHaveBeenCalledWith('content');
  });

  it('only executes a live action from the current connection', async () => {
    doubles.invoke.mockResolvedValue({ ok: true });
    await act(async () => { root.render(createElement(BrowserActBridgeFixture)); });
    const socket = SyntheticEventSocket.latest;
    const click = {
      event_type: 'browser_act_requested',
      payload: {
        request_id: 'click', webview_id: 'fixture-webview', page_url: 'https://fixture.invalid/',
        generation: 'current', action: 'click', ref: 3,
      },
    };
    await socket.sendEvent({ type: 'browser_snapshot_requested', replayed: true, payload: { request_id: 'old' } });
    await socket.sendEvent({ ...click, replayed: true });
    expect(doubles.invoke).not.toHaveBeenCalled();
    await socket.sendEvent(click);
    expect(doubles.invoke).toHaveBeenCalledWith('act_on_ref', expect.objectContaining({ refId: 3 }));
    act(() => root.render(null));
    await socket.sendEvent(click);
    expect(doubles.invoke).toHaveBeenCalledTimes(1);
    expect(doubles.apiFetch).toHaveBeenCalledTimes(1);
    expect(doubles.eventsWsUrl).toHaveBeenCalledWith('act');
  });

  it('routes a daemon page-read event through Tauri extraction to request fulfillment', async () => {
    await act(async () => { root.render(createElement(BrowserContentBridgeFixture)); await Promise.resolve(); });
    expect(SyntheticEventSocket.latest.url).toBe('ws://synthetic-daemon.invalid/events');

    await act(async () => {
      await SyntheticEventSocket.latest.sendEvent({
        type: 'browser_content_requested',
        payload: {
          request_id: 'fixture-request-7',
          expected: {
            webview_id: 'fixture-webview',
            navigation_generation: 7,
            url: 'https://fixture.invalid/reader',
          },
        },
      });
    });

    expect(doubles.invoke).toHaveBeenCalledWith('get_page_content', { webviewId: 'fixture-webview' });
    expect(doubles.invoke).toHaveBeenCalledTimes(1);
    expect(doubles.apiFetch).toHaveBeenCalledWith('/api/browser/content/fixture-request-7', expect.objectContaining({
      method: 'POST',
      body: expect.any(String),
    }));
    const body = JSON.parse(doubles.apiFetch.mock.calls[0][1].body);
    expect(body).toMatchObject({
      title: 'Offline synthetic reader fixture',
      url: 'https://fixture.invalid/reader',
      content: 'Browser read smoke\n\nfixture-marker: visible synthetic text only',
      status: 'ok',
      webview_id: 'fixture-webview',
      navigation_generation: 7,
    });
    expect(body.content).not.toContain('personal');
  });

  /** What each panel sent the daemon, in order: only the first answer counts. */
  const answers = () => doubles.apiFetch.mock.calls.map(([path, init]) => ({
    path, ...JSON.parse(init.body),
  }));

  it.each([
    ['read', 'browser_content_requested', '/api/browser/content/asked'],
    ['snapshot', 'browser_snapshot_requested', '/api/browser/snapshot/asked'],
  ])('lets the panel with a page answer a %s before a panel without a tab', async (_name, type, path) => {
    // The page takes longer to read than it takes to say "no tab".
    doubles.invoke.mockImplementation(async () => {
      await new Promise((resolve) => setTimeout(resolve, 100));
      return {
        title: 'Fixture', url: 'https://fixture.invalid/reader', content: 'text', content_type: 'text/html',
        elements: [], status: 'ok', truncated: false,
      };
    });
    await act(async () => {
      root.render([PanelWithoutTabFixture, BrowserContentBridgeFixture, BrowserActBridgeFixture]
        .map((fixture, key) => createElement(fixture, { key })));
    });
    expect(SyntheticEventSocket.all).toHaveLength(4);

    const event = { type, payload: { request_id: 'asked', panels: 2 } };
    await Promise.all(SyntheticEventSocket.all.map((socket) => socket.sendEvent(event)));

    expect(answers()).toEqual([
      expect.objectContaining({ path, status: 'ok', webview_id: 'fixture-webview' }),
      expect.objectContaining({ path, status: 'no_tab' }),
    ]);
  });

  it('gives each panel its turn and does not keep a single one waiting', async () => {
    const waits: number[] = [];
    vi.spyOn(globalThis, 'setTimeout').mockImplementation(((run: () => void, ms: number) => {
      waits.push(ms);
      run();
    }) as never);
    const turn = async (panels: number, hasPage: boolean, shown: boolean) => {
      waits.length = 0;
      await waitForPanelTurn(panels, { hasPage, shown });
      return waits[0] ?? 0;
    };

    expect(await turn(1, false, false)).toBe(0);
    const focused = await turn(2, true, true);
    doubles.isFocused.mockResolvedValue(false);
    const visible = await turn(2, true, true);
    const hidden = await turn(2, true, false);
    const empty = await turn(2, false, true);
    expect(focused).toBe(0);
    expect(visible).toBeGreaterThan(focused);
    expect(hidden).toBeGreaterThan(visible);
    expect(empty).toBeGreaterThan(hidden);
    // The daemon's routes wait 10 s for an answer.
    expect(empty).toBeLessThan(2_000);
  });

  it('lets a visible panel answer before a hidden workspace panel, and lets an expected tab answer first', async () => {
    doubles.invoke.mockImplementation(async (_cmd: string, args: { webviewId?: string }) => {
      await new Promise((resolve) => setTimeout(resolve, 60));
      const isHidden = args?.webviewId === 'hidden-webview';
      return {
        title: isHidden ? 'Hidden' : 'Visible',
        url: isHidden ? 'https://fixture.invalid/hidden' : 'https://fixture.invalid/reader',
        content: isHidden ? 'hidden text' : 'visible text',
        content_type: 'text/html',
        elements: [],
        status: 'ok',
        truncated: false,
      };
    });
    await act(async () => {
      root.render([HiddenPanelFixture, BrowserContentBridgeFixture, BrowserActBridgeFixture]
        .map((fixture, key) => createElement(fixture, { key })));
    });

    // Unqualified read: visible focused panel answers before the hidden one.
    await Promise.all(SyntheticEventSocket.all.map((socket) =>
      socket.sendEvent({ type: 'browser_content_requested', payload: { request_id: 'vis', panels: 2 } })));
    expect(answers()).toEqual([
      expect.objectContaining({ path: '/api/browser/content/vis', status: 'ok', webview_id: 'fixture-webview' }),
      expect.objectContaining({ path: '/api/browser/content/vis', status: 'ok', webview_id: 'hidden-webview' }),
    ]);

    // Targeted read for hidden-webview: the panel holding that tab answers
    // immediately while the other panel yields instead of racing with an error.
    doubles.apiFetch.mockClear();
    await Promise.all(SyntheticEventSocket.all.map((socket) =>
      socket.sendEvent({
        type: 'browser_content_requested',
        payload: {
          request_id: 'targeted',
          panels: 2,
          expected: {
            webview_id: 'hidden-webview',
            navigation_generation: 2,
            url: 'https://fixture.invalid/hidden',
          },
        },
      })));
    expect(answers()).toEqual([
      expect.objectContaining({ path: '/api/browser/content/targeted', status: 'ok', webview_id: 'hidden-webview' }),
      expect.objectContaining({ path: '/api/browser/content/targeted', status: 'error', webview_id: 'fixture-webview' }),
    ]);
  });
});
