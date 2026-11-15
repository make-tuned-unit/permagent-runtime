import { useCallback, useEffect, useRef } from 'react';
import { useCommandCenter } from '../lib/store';
import { eventsWsUrl, apiFetch } from '../lib/api';
import { wireEventType } from '../lib/wireEvent';
import {
  answerForCapture,
  answerForFailedCapture,
  pageContentAnswer,
  type InboxCapture,
  type PageContentResult,
} from '../lib/pageContentAnswer';
import type { MutableRefObject } from 'react';
import type { BrowserPageLoadState } from '../components/browser/tabIdentity';

interface BrowserReadExpectation {
  webview_id: string;
  navigation_generation: number;
  url: string;
}

/**
 * Subscribes to the daemon's global event bus (/events WebSocket).
 * When a BrowserContentRequested event arrives, extracts page content
 * from the active browser webview and POSTs it back to the daemon.
 *
 * Reconnects automatically on WebSocket drop (daemon restart, network blip).
 */
export function useBrowserContentBridge(
  activeWebviewId: string | null | undefined,
  pageLoadStatesRef: MutableRefObject<Map<string, BrowserPageLoadState>>,
) {
  const webviewIdRef = useRef(activeWebviewId);
  webviewIdRef.current = activeWebviewId;
  // Navigation acknowledgements consult the same ref the read bridge uses,
  // rather than trusting Browser.tsx's separate tab state alone.
  const isActiveWebview = useCallback((webviewId: string) => webviewIdRef.current === webviewId, []);

  useEffect(() => {
    let ws: WebSocket | null = null;
    let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
    let disposed = false;

    async function connect() {
      if (disposed) return;
      // Daemon token rides the WS query (C1/C2 auth); re-check `disposed`
      // after the await so a token load racing unmount never opens a socket.
      const url = await eventsWsUrl();
      if (disposed) return;
      ws = new WebSocket(url);

      ws.onmessage = async (ev) => {
        try {
          const event = JSON.parse(ev.data);
          const eventType = wireEventType(event);

          // #567: the agent asked the in-app browser to open a URL.
          if (eventType === 'browser_navigate_requested') {
            const url = event.payload?.url;
            const requestId = event.payload?.request_id;
            if (typeof requestId === 'string' && requestId.length > 0) {
              if (typeof url === 'string' && /^https?:\/\//.test(url)) {
                const accepted = useCommandCenter.getState().openInBrowser(url, requestId);
                if (!accepted) {
                  await acknowledgeNavigation(requestId, {
                    ok: false,
                    error: 'The Build browser surface could not be opened.',
                  });
                }
              } else {
                await acknowledgeNavigation(requestId, {
                  ok: false,
                  error: 'The navigation event did not contain a valid web URL.',
                });
              }
            } else if (typeof url === 'string' && /^https?:\/\//.test(url)) {
              // Compatibility with a daemon predating navigate acknowledgments.
              useCommandCenter.getState().openInBrowser(url);
            }
            return;
          }

          if (eventType !== 'browser_content_requested') return;

          const requestId = event.payload?.request_id;
          if (!requestId) return;
          const expected = event.payload?.expected as BrowserReadExpectation | null | undefined;

          const wvId = webviewIdRef.current;

          // Failure mode 1: no browser tab open
          if (!wvId) {
            await fulfill(requestId, {
              title: '',
              url: '',
              content: 'No browser tab is currently open in Permagent.',
              status: 'no_tab',
              truncated: false,
            });
            return;
          }

          const initialLoad = pageLoadStatesRef.current.get(wvId);
          if (expected && (
            expected.webview_id !== wvId
            || !initialLoad?.committed
            || initialLoad.loading
            || initialLoad.generation !== expected.navigation_generation
            || initialLoad.url !== expected.url
          )) {
            await fulfill(requestId, {
              title: '', url: '',
              content: 'The requested browser tab is not the active, finished page. Retry after the navigation settles.',
              status: 'error', truncated: false, webview_id: wvId,
              navigation_generation: initialLoad?.generation,
            });
            return;
          }

          // Attempt content extraction via Tauri command
          try {
            const core = await import('@tauri-apps/api/core');
            if (webviewIdRef.current !== wvId) {
              await fulfill(requestId, {
                title: '', url: '',
                content: 'The active browser tab changed before its content could be read. Retry on the current tab.',
                status: 'error', truncated: false, webview_id: wvId,
                navigation_generation: initialLoad?.generation,
              });
              return;
            }
            const result = (await core.invoke('get_page_content', {
              webviewId: wvId,
            })) as PageContentResult;

            const finalLoad = pageLoadStatesRef.current.get(wvId);
            if (
              webviewIdRef.current !== wvId
              || (initialLoad && (!finalLoad
                || finalLoad.generation !== initialLoad.generation
                || finalLoad.loading
                || finalLoad.url !== result.url))
              || (expected && (!finalLoad
                || finalLoad.generation !== expected.navigation_generation
                || finalLoad.url !== expected.url))
            ) {
              await fulfill(requestId, {
                title: '', url: '',
                content: 'The page navigated while its content was being read. Retry on the active, finished page.',
                status: 'error', truncated: false, webview_id: wvId,
                navigation_generation: finalLoad?.generation,
              });
              return;
            }
            const identity = { webview_id: wvId, navigation_generation: finalLoad?.generation };
            result.webview_id = identity.webview_id;
            result.navigation_generation = identity.navigation_generation;

            const answer = pageContentAnswer(result);

            // Failure mode 2 used to live here: an empty extraction became "the
            // page appears to be blank or still loading". That is right for an
            // HTML page and wrong for a PDF, where the document is present and
            // simply has no DOM. `pageContentAnswer` tells the two apart.
            if (!answer.capture) {
              await fulfill(requestId, { ...answer.reply, ...identity });
              return;
            }

            // A native-viewer tab: capture the FILE, and answer with its path.
            // Permagent can read a file; it can do nothing with an empty body.
            try {
              const capture = (await core.invoke('save_tab_to_inbox', {
                webviewId: wvId,
                projectId: null,
                expectDocument: true,
              })) as InboxCapture;
              await fulfill(requestId, { ...answerForCapture(result, capture), ...identity });
            } catch (captureErr) {
              await fulfill(requestId, { ...answerForFailedCapture(result, String(captureErr)), ...identity });
            }
            return;
          } catch (err) {
            // Failure mode 3: JS eval or Tauri command failed
            await fulfill(requestId, {
              title: '',
              url: '',
              content: `Failed to extract page content: ${err}`,
              status: 'error',
              truncated: false,
              webview_id: wvId,
              navigation_generation: initialLoad?.generation,
            });
          }
        } catch {
          // Ignore malformed events
        }
      };

      ws.onclose = () => {
        if (!disposed) {
          reconnectTimer = setTimeout(connect, 3000);
        }
      };

      ws.onerror = () => {
        ws?.close();
      };
    }

    connect();

    return () => {
      disposed = true;
      if (reconnectTimer) clearTimeout(reconnectTimer);
      ws?.close();
    };
  }, []);

  return isActiveWebview;
}

async function fulfill(
  requestId: string,
  content: {
    title: string;
    url: string;
    content: string;
    status: string;
    truncated: boolean;
    webview_id?: string;
    navigation_generation?: number;
  },
) {
  await apiFetch<unknown>(`/api/browser/content/${requestId}`, {
    method: 'POST',
    body: JSON.stringify(content),
  }).catch(() => {});
}

export async function acknowledgeNavigation(
  requestId: string,
  result: {
    ok: boolean;
    requested_url?: string;
    navigation_started?: boolean;
    webview_id?: string;
    url?: string;
    navigation_generation?: number;
    error?: string;
  },
) {
  await apiFetch<unknown>(`/api/browser/navigate/${encodeURIComponent(requestId)}/complete`, {
    method: 'POST',
    body: JSON.stringify(result),
  }).catch(() => {});
}
