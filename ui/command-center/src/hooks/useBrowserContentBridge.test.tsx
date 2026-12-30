/** @vitest-environment jsdom */
import { act, createElement, useRef } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const doubles = vi.hoisted(() => ({
  apiFetch: vi.fn(),
  invoke: vi.fn(),
  eventsWsUrl: vi.fn(async () => 'ws://synthetic-daemon.invalid/events'),
}));

vi.mock('../lib/api', () => ({
  apiFetch: doubles.apiFetch,
  eventsWsUrl: doubles.eventsWsUrl,
  api: { fetchAuthed: vi.fn() },
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: doubles.invoke }));

import { useBrowserContentBridge } from './useBrowserContentBridge';
import { useBrowserActBridge } from './useBrowserActBridge';

type SocketMessage = { data: string };
class SyntheticEventSocket {
  static latest: SyntheticEventSocket;
  onmessage: ((event: SocketMessage) => void | Promise<void>) | null = null;
  onclose: (() => void) | null = null;
  onerror: (() => void) | null = null;
  readonly url: string;
  closed = false;
  constructor(url: string) { this.url = url; SyntheticEventSocket.latest = this; }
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

describe('browser bridges with synthetic WebKit', () => {
  let host: HTMLDivElement;
  let root: Root;
  const originalWebSocket = globalThis.WebSocket;

  beforeEach(() => {
    vi.clearAllMocks();
    SyntheticEventSocket.latest = undefined as unknown as SyntheticEventSocket;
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
});
