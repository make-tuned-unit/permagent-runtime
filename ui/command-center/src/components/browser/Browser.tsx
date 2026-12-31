import { useState, useCallback, useRef, useEffect, useId, useImperativeHandle, forwardRef, type CSSProperties } from 'react';
import { useCommandCenter } from '../../lib/store';
import { useWorkspaceVisible } from '../../lib/workspaceVisibility';
import { QuickStartHint } from './QuickStartHint';
import { SEARCH_TEMPLATE_KEY, DUCKDUCKGO_SEARCH, GOOGLE_SEARCH, getSearchTemplate, resolveAddress } from './addressInput';
import { concentric, duration, ease, font, radius, space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { GlassView } from '../common/GlassView';
import { OnGlassContext } from '../../styles/onGlass';
import { useGlass } from '../common/Glass';
import { acknowledgeNavigation, isNavigationPending, useBrowserContentBridge } from '../../hooks/useBrowserContentBridge';
import { useBrowserActBridge } from '../../hooks/useBrowserActBridge';
import {
  FiRefreshCw,
  FiChevronLeft,
  FiChevronRight,
  FiLock,
  FiAlertTriangle,
  FiShield,
  FiGlobe,
  FiInbox,
} from 'react-icons/fi';
import { BrowserTabs, type BrowserTab } from './BrowserTabs';
import { BookmarksBar } from './BookmarksBar';
import { BookmarksSlot } from '../voice/CallOfferSurfaces';
import { useCallDecision, useCallOfferStore } from '../../lib/callOfferStore';
import {
  ADDRESS_RADIUS,
  CHROME_GEOM,
  chromeBareVars,
} from './browserChrome';
import {
  applyEvent,
  bufferEvent,
  browserNavigationReady,
  browserNavigationTiming,
  downloadCapturedDecision,
  extractTitle,
  isPlaceholderUrl,
  popupTabDecision,
  replayEvents,
  updateBrowserPageLoadState,
  type BrowserPageLoadState,
  type PendingEvent,
} from './tabIdentity';
import { CHAT_LAUNCHER_MARGIN, LAUNCHER_FOOTER_ATTR } from '../chat/ChatLauncher';
import { nextPaneTabId, usePaneTabCycling } from '../build/paneTabCycling';
import { createBoundsPump } from './boundsPump';
import { api as browserApi, type BrowserHistoryEntry } from '../../lib/api';
import { historySuggestions, recordHistory } from './historyLogic';
import { canStartBrowserNavigation, isCurrentBrowserNavigation } from '../../lib/browserNavigationRequest';

import { Tooltip } from '../common/Tooltip';
// ── Tauri API loader (cached, no module-level mutation) ──

interface TauriApi {
  invoke: (cmd: string, args?: Record<string, unknown>) => Promise<unknown>;
  listen: (event: string, handler: (e: { payload: unknown }) => void) => Promise<() => void>;
}

let cachedApi: TauriApi | null = null;
let apiPromise: Promise<TauriApi | null> | null = null;

function getTauriApi(): Promise<TauriApi | null> {
  if (cachedApi) return Promise.resolve(cachedApi);
  // No IPC bridge (a plain browser tab, e.g. the dev server): the Tauri module
  // imports fine but every `listen` throws `transformCallback` of undefined.
  // Behave as "not under Tauri" instead (QA 2026-10-07 Q6).
  if (typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window)) return Promise.resolve(null);
  if (!apiPromise) {
    apiPromise = (async () => {
      try {
        const core = await import('@tauri-apps/api/core');
        const event = await import('@tauri-apps/api/event');
        cachedApi = { invoke: core.invoke, listen: event.listen };
        return cachedApi;
      } catch {
        return null;
      }
    })();
  }
  return apiPromise;
}

// TODO: Frontend-driven emission is transitional. Lifecycle hooks should move
// to Rust-owned surfaces in Phase 2.5 (see docs/architecture/PHASE_2_5_TAURI_REFACTOR.md).
function emitActivity(api: TauriApi | null, eventType: string, payload: Record<string, unknown>) {
  if (!api) return;
  api.invoke('emit_activity', {
    event_type: eventType,
    source_surface: 'browser',
    payload,
    session_id: null,
    project_id: null,
  }).catch((err: unknown) => console.debug('[activity] emit failed:', err));
}

let tabCounter = 0;

function createTab(): BrowserTab {
  tabCounter++;
  return {
    id: `btab-${Date.now()}-${tabCounter}`,
    label: 'New Tab',
    webviewId: null,
    url: '',
    loading: false,
  };
}

function getUrlProtocol(url: string): 'https' | 'http' | 'other' {
  if (url.startsWith('https://')) return 'https';
  if (url.startsWith('http://')) return 'http';
  return 'other';
}

// ── Module-level state persists across workspace switches (mount/unmount) ──
let persistedTabs: BrowserTab[] | null = null;
let persistedActiveTabId: string | null = null;

interface BrowserProps { initialTab?: BrowserTab | null; ownerWindowLabel?: string; detached?: boolean }

export const Browser = forwardRef<{ getActiveTab: () => BrowserTab }, BrowserProps>(function Browser({ initialTab, ownerWindowLabel = 'main', detached = false }, ref) {
  const { colors, reduceMotion } = useTheme();
  // One glass plane for the top chrome stack + one for the status bar (D1/D3).
  // Content between them stays opaque. Material comes from the shared token
  // via useGlass — never a hand-rolled backdropFilter (D7).
  // R1-M8: the tab/address strip is a toolbar band — bar tier. (Outside
  // the byte-hashed syncBounds region.)
  const chromeGlass = useGlass('bar');
  const overlayBlocking = useCommandCenter(s => s.overlayBlockingBrowser);
  const chatLauncherSize = useCommandCenter(s => s.chatLauncherSize);
  const chatDockOpen = useCommandCenter(s => s.chatDockOpen);
  const pendingBrowserUrl = useCommandCenter(s => s.pendingBrowserUrl);
  const pendingBrowserNavigationRequestId = useCommandCenter(s => s.pendingBrowserNavigationRequestId);
  const pendingBrowserNavigationDeadlineUnixMs = useCommandCenter(s => s.pendingBrowserNavigationDeadlineUnixMs);
  const clearPendingBrowserUrl = useCommandCenter(s => s.clearPendingBrowserUrl);

  const [searchTemplate, setSearchTemplate] = useState(getSearchTemplate);
  useEffect(() => {
    const syncSearchEngine = (event: StorageEvent) => {
      if (event.key === SEARCH_TEMPLATE_KEY || event.key === null) setSearchTemplate(getSearchTemplate());
    };
    window.addEventListener('storage', syncSearchEngine);
    return () => window.removeEventListener('storage', syncSearchEngine);
  }, []);
  const changeSearchEngine = (template: string) => {
    setSearchTemplate(template);
    try { localStorage.setItem(SEARCH_TEMPLATE_KEY, template); } catch { /* Keep this window's choice. */ }
  };
  const [tabs, setTabs] = useState<BrowserTab[]>(() => {
    if (initialTab) return [initialTab];
    if (!detached && persistedTabs) return persistedTabs;
    return [createTab()];
  });
  const [activeTabId, setActiveTabId] = useState<string>(() => {
    return initialTab?.id || (!detached ? persistedActiveTabId : null) || tabs[0].id;
  });
  const [closingTabId, setClosingTabId] = useState<string | null>(null);
  const [urlInput, setUrlInput] = useState('');
  const [api, setApi] = useState<TauriApi | null>(null);
  const [zoomLevel, setZoomLevel] = useState(1.0);
  const [history, setHistory] = useState<BrowserHistoryEntry[]>([]);
  const urlInputRef = useRef<HTMLInputElement>(null);
  const containerRef = useRef<HTMLDivElement>(null);
  const rootRef = useRef<HTMLDivElement>(null);

  // Refs that always hold the latest value (for callbacks and cleanup)
  const tabsRef = useRef(tabs);
  tabsRef.current = tabs;
  const activeTabIdRef = useRef(activeTabId);
  activeTabIdRef.current = activeTabId;
  const apiRef = useRef(api);
  apiRef.current = api;
  const chatLauncherSizeRef = useRef(chatLauncherSize);
  chatLauncherSizeRef.current = chatLauncherSize;
  const chatDockOpenRef = useRef(chatDockOpen);
  chatDockOpenRef.current = chatDockOpen;
  // Stable handle to syncBounds for effects registered before its definition
  // (the pane_redock listener needs to snap bounds on arrival).
  const syncBoundsRef = useRef<(() => void) | null>(null);

  // The rect we last actually handed to `update_browser_bounds`. The suspended
  // pump's drift probe compares the container against this: if they disagree,
  // the native surface is somewhere the container is not — which is the
  // stranded-after-restore symptom, stated as a checkable fact.
  const lastAppliedBoundsRef = useRef<{ x: number; y: number; width: number; height: number } | null>(null);
  // Events that arrived for a webview React does not know about yet.
  // `create_browser_webview` starts loading the page before it returns, so the
  // first `browser_page_load` can beat the `setTabs` that records the
  // webviewId — and a handler that `map`s over tabs matches nothing, drops the
  // update, and never sees it again because these events are not replayed.
  // The tab then sits on "New Tab" forever, which also blinds the agent: it
  // picks tabs by label (reported 2026-08-04). See tabIdentity.ts.
  const pendingEventsRef = useRef<Map<string, PendingEvent[]>>(new Map());
  const pageLoadStatesRef = useRef<Map<string, BrowserPageLoadState>>(new Map());
  const pageLoadListenerReadyRef = useRef<Promise<boolean> | null>(null);
  const processingNavigationRequestsRef = useRef<Set<string>>(new Set());

  /** Apply an event to the tab owning `webviewId`, or buffer it if no tab has
   *  claimed that id yet. The single entry point for every identity update. */
  const ingest = useCallback((webviewId: string, ev: PendingEvent) => {
    setTabs((prev) => {
      if (!prev.some((t) => t.webviewId === webviewId)) {
        bufferEvent(pendingEventsRef.current, webviewId, ev);
        return prev;
      }
      let changed = false;
      const next = prev.map((t) => {
        if (t.webviewId !== webviewId) return t;
        const updated = applyEvent(t, ev);
        if (updated !== t) changed = true;
        return updated;
      });
      return changed ? next : prev;
    });
  }, []);

  // Reap browser webviews the shell has forgotten (#548).
  //
  // BrowserSessions and the native children live for the PROCESS; this
  // component's memory of their ids dies with the page. After a shell reload
  // (or a dev hot-reload) every previously-open child keeps compositing above
  // the DOM — native webviews always render over HTML — while nothing left
  // running can address them. That is the "force-quit required" state.
  //
  // Must wait for the Tauri API. The first version of this effect ran on
  // mount, read `apiRef.current` (still null — `getTauriApi` is async), set
  // `reapedRef`, and returned. A Cmd+R then left the old page painted over
  // the new shell with no close button that could reach it (2026-08-21).
  // Waiting on `api` retries until invoke is real; `reapedRef` still
  // guarantees one sweep. Right after a reload `keep` is empty, so every
  // native child of THIS window is orphaned and gets closed.
  const reapedRef = useRef(false);
  useEffect(() => {
    if (reapedRef.current || !api) return;
    reapedRef.current = true;
    const keep = tabsRef.current.map(t => t.webviewId).filter((id): id is string => !!id);
    api.invoke('reap_orphan_browsers', { keep, ownerWindow: ownerWindowLabel })
      .catch(() => { /* older shell without the command — nothing to reap */ });
  }, [api, ownerWindowLabel]);

  // Replay buffered events onto tabs that have since registered their
  // webviewId. Runs after every tabs change, so whichever of the two orderings
  // happened, the tab ends up correct — and in event order, so a title that
  // followed a page load still wins.
  useEffect(() => {
    if (pendingEventsRef.current.size === 0) return;
    let changed = false;
    const next = tabs.map((t) => {
      if (!t.webviewId) return t;
      const held = pendingEventsRef.current.get(t.webviewId);
      if (!held) return t;
      pendingEventsRef.current.delete(t.webviewId);
      const updated = replayEvents(t, held);
      if (updated !== t) changed = true;
      return updated;
    });
    if (changed) setTabs(next);
  }, [tabs]);

  const activeTab = tabs.find((t) => t.id === activeTabId);

  // Call detection: which tabs exist and which one is in front (the main window's Browser only; a pop-out
  // window has no detector of its own). The tab glyph and the offer row read the one shared decision.
  const callGlyphs = useCallDecision().glyphs;
  const callViewId = useId();
  useEffect(() => {
    if (detached) return;
    useCallOfferStore.getState().publishBrowser(
      callViewId,
      tabs.flatMap((t) => (t.webviewId ? [{ webviewId: t.webviewId, url: t.url, title: t.label }] : [])),
      activeTab?.webviewId ?? null,
    );
  }, [tabs, activeTab?.webviewId, detached, callViewId]);
  useEffect(() => () => { if (!detached) useCallOfferStore.getState().clearBrowser(callViewId); }, [detached, callViewId]);
  // Is this Browser on screen? A workspace that is not current stays mounted with display:none, so its content area has no
  // size. Its own observer, apart from the frozen `syncBounds` (gate 6): a popover over the pane does not hide the pane.
  useEffect(() => {
    if (detached) return;
    const el = containerRef.current;
    if (!el) return;
    const report = () => {
      const r = el.getBoundingClientRect();
      useCallOfferStore.getState().setBrowserVisible(callViewId, r.width > 0 && r.height > 0);
    };
    report();
    if (typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(report);
    ro.observe(el);
    return () => ro.disconnect();
  }, [detached, callViewId]);

  // ── The address bar mirrors the ACTIVE TAB'S URL. One source of truth ──
  //
  // It used to be independent state written from a dozen call sites, one of
  // which was the raw navigation event — so the bar could disagree with the
  // tab it belongs to and nothing would ever bring them back together. CBC
  // showed tab `cbc.ca` and status bar `cbc.ca/` while the address bar read
  // `google.com/recaptcha/api2/aframe` (reported 2026-08-04). Now the bar is
  // derived; the ONLY thing that can hold it away from the tab's URL is the
  // user actively typing in it.
  // A half-typed URL survives the page navigating under it, but NOT a switch to
  // a different tab — that is a different address, so the edit is abandoned.
  // Centralising the reset here means every path that changes the active tab
  // (select, cycle, close, new, pop-out, redock, an agent opening a link) gets
  // it without having to remember to.
  const urlDirtyRef = useRef(false);
  const mirroredTabRef = useRef<string | null>(null);
  useEffect(() => {
    const nextId = activeTab?.id ?? null;
    if (mirroredTabRef.current !== nextId) {
      mirroredTabRef.current = nextId;
      urlDirtyRef.current = false;
    }
    if (urlDirtyRef.current) return;
    setUrlInput(activeTab?.url ?? '');
  }, [activeTab?.url, activeTab?.id]);

  // Back/forward availability, straight from WKWebView. The buttons were
  // removed in the 2026-07 audit for being permanently disabled with no
  // handler; they only come back with the REAL history stack behind them, so
  // this is never inferred from a URL list — a redirect or a fragment change
  // would desync that immediately.
  const [navState, setNavState] = useState<{ canGoBack: boolean; canGoForward: boolean }>({
    canGoBack: false,
    canGoForward: false,
  });

  /** Re-read the webview's real main-frame URL. WebKit fires no navigation
   *  callback for a same-document change (`pushState`, hash, SPA route), so a
   *  signal that the page probably moved — a title change, or a tab rejoining
   *  the event stream — pulls the truth instead. Not a poll: event-driven. */
  const resyncUrl = useCallback((webviewId: string) => {
    const inv = apiRef.current;
    if (!inv) return;
    inv.invoke('browser_nav_state', { webviewId })
      .then((s) => {
        const st = s as { url?: string; canGoBack?: boolean; canGoForward?: boolean };
        if (st?.url) ingest(webviewId, { kind: 'url', url: st.url });
        if (webviewId === tabsRef.current.find(t => t.id === activeTabIdRef.current)?.webviewId) {
          setNavState({ canGoBack: !!st?.canGoBack, canGoForward: !!st?.canGoForward });
        }
      })
      .catch(() => { /* webview gone — the tab close path handles it */ });
  }, [ingest]);

  const workspaceVisible = useWorkspaceVisible();
  // Bridge: daemon MCP tool → Tauri webview content extraction → daemon fulfillment
  const contentBridgeHasActiveWebview = useBrowserContentBridge(
    activeTab?.webviewId ?? null,
    pageLoadStatesRef,
    workspaceVisible,
  );
  // Bridge: daemon MCP tool → Tauri webview snapshot/act (#649) → daemon fulfillment
  // Owned webviews (all tabs), not just the active one: the act event fans out
  // to every client, so ownership decides who performs it (#939).
  useBrowserActBridge(
    activeTab?.webviewId ?? null,
    tabs.map((t) => t.webviewId),
    workspaceVisible,
  );

  // Initialize Tauri API
  useEffect(() => {
    getTauriApi().then((resolved) => {
      setApi(resolved);
    });
  }, []);

  // Address suggestions use the same daemon-persisted browser state as
  // bookmarks and tab sets. Loading is best-effort: a down daemon must not
  // make the browser address field unusable.
  useEffect(() => {
    let cancelled = false;
    browserApi.getBrowserHistory()
      .then((response) => { if (!cancelled) setHistory(response.entries); })
      .catch(() => {});
    return () => { cancelled = true; };
  }, []);

  // ── Persist CONTINUOUSLY, not on unmount ──
  //
  // Persisting in the unmount cleanup looks right and is a race React always
  // wins. Toggling the terminal changes the PanelGroup's `key` in BuildView,
  // which remounts this component — and React runs the RENDER phase before the
  // COMMIT phase. The incoming instance's `useState` initializer (which reads
  // `persistedTabs`) therefore executes BEFORE the outgoing instance's cleanup
  // writes it. The new Browser read stale-or-null state, called `createTab()`,
  // and rendered an empty "New Tab" — while the old native webview, which is
  // Rust-side and outlives React, kept compositing on top. That is the
  // reported "browser lost the page": a fresh tab with an orphaned surface
  // over it (screenshot 2026-08-04 — tab "New Tab", url bar empty,
  // `about:blank` in the status bar, Google still painted).
  //
  // Writing on every change means the value is always current before any
  // remount, whatever order React chooses.
  useEffect(() => {
    if (!detached) {
      persistedTabs = tabs;
      persistedActiveTabId = activeTabId;
    }
  }, [tabs, activeTabId, detached]);

  // ── Park webviews offscreen on unmount (workspace switch) ──
  useEffect(() => {
    return () => {
      // Move all child webviews offscreen
      const inv = apiRef.current;
      tabsRef.current.forEach((t) => {
        if (t.webviewId && inv) {
          inv.invoke('hide_browser', { webviewId: t.webviewId }).catch(() => {});
        }
      });
    };
  }, [detached]);

  useImperativeHandle(ref, () => ({
    getActiveTab: () => tabsRef.current.find(t => t.id === activeTabIdRef.current) || tabsRef.current[0],
    // Every tab this browser owns — a detached pane window needs all of them
    // to destroy their child webviews when the window is genuinely closed.
    getAllTabs: () => tabsRef.current,
  }), []);

  useEffect(() => {
    if (detached || !('__TAURI_INTERNALS__' in window)) return;
    let unlisten: (() => void) | undefined;
    import('@tauri-apps/api/event').then(({ listen }) => listen<{ kind: string; tab: BrowserTab }>('pane_redock', e => {
      if (e.payload.kind !== 'browser') return;
      setTabs(prev => [...prev.filter(t => t.id !== e.payload.tab.id), e.payload.tab]);
      setActiveTabId(e.payload.tab.id);
      // The tab travelled as a snapshot; it may have navigated since. Pull the
      // webview's real URL now that it is back on this window's event stream.
      if (e.payload.tab.webviewId) resyncUrl(e.payload.tab.webviewId);
      // Place the incoming webview NOW — it arrives parked offscreen (the pane
      // hid it before reparenting) and waiting up to 500ms for the pump left a
      // visible gap (or, before the hide, a flash over the terminal panel).
      requestAnimationFrame(() => syncBoundsRef.current?.());
    })).then(fn => { unlisten = fn; });
    return () => unlisten?.();
  }, [detached, resyncUrl]);

  // ── Sync active webview position with the container div ──
  const syncBounds = useCallback(() => {
    const inv = apiRef.current;
    if (!containerRef.current || !inv) return;

    // A transient DOM overlay is up (record-meeting picker, modals): the
    // native webview always composites above DOM, so the only correct bounds
    // are offscreen. This must live HERE, not only in the overlay effect —
    // the 500 ms pump and the ResizeObserver both call syncBounds, and
    // without this check they snapped the webview back over the overlay
    // within a tick of the hide (reported live 2026-08-06).
    if (useCommandCenter.getState().overlayBlockingBrowser > 0) {
      lastAppliedBoundsRef.current = null;
      useCommandCenter.getState().setBrowserPaneRect(null);
      tabsRef.current.forEach((t) => {
        if (t.webviewId) inv.invoke('hide_browser', { webviewId: t.webviewId }).catch(() => {});
      });
      return;
    }

    const rect = containerRef.current.getBoundingClientRect();

    const currentTabs = tabsRef.current;
    const currentActiveId = activeTabIdRef.current;

    // Hide webviews when container is hidden (workspace switch)
    if (rect.width === 0 || rect.height === 0) {
      lastAppliedBoundsRef.current = null;
      useCommandCenter.getState().setBrowserPaneRect(null);
      currentTabs.forEach((t) => {
        if (t.webviewId) inv.invoke('hide_browser', { webviewId: t.webviewId }).catch(() => {});
      });
      return;
    }

    // Bounds-subtract the collapsed chat launcher's corner (#553, ruled D2 in
    // WEBVIEW_LIFECYCLE.md). The launcher is DOM inside the main webview; the
    // browser is a native child surface that always composites above it, so
    // the only way to keep the launcher visible is to keep the webview's rect
    // out of its corner. When the webview's bottom-right reaches the reserved
    // corner (launcher size + margins, anchored bottom-right), raise the
    // webview's bottom edge above it. When the chat window is open the
    // launcher unmounts (size = null) and the webview gets the full rect —
    // that window is a separate native surface ordered above main already.
    let height = rect.height;
    let width = rect.width;
    // Chat dock: on wide screens the dock is a flex sibling of <main>, so the
    // container rect ALREADY excludes it — subtracting again would shrink the
    // webview by a second dock width. Only the narrow (<640) full-width sheet
    // still overlays, and it covers the pane entirely, so reserve nothing here.
    const launcher = chatLauncherSizeRef.current;
    if (launcher) {
      const reservedTop = window.innerHeight - launcher.height - 2 * CHAT_LAUNCHER_MARGIN - (launcher.bottomInset ?? 0);
      const reservedLeft = window.innerWidth - launcher.width - 2 * CHAT_LAUNCHER_MARGIN;
      const intersectsCorner =
        rect.y + rect.height > reservedTop && rect.x + rect.width > reservedLeft;
      if (intersectsCorner && reservedTop - rect.y > 0) {
        height = reservedTop - rect.y;
      }
    }

    // NOTE what is deliberately NOT here any more: a sidebar-tooltip
    // reservation. Until 2026-09-01 this bounds-subtracted the sidebar hover
    // label's rect the same way the launcher corner is subtracted above, so
    // that a portalled DOM tooltip (which a native child surface always
    // composites over) stayed visible. That worked, but it meant showing a
    // tooltip could push a real `update_browser_bounds` call — the Browser's
    // geometry held hostage to whether a hover happened to be up elsewhere in
    // the shell. `SidebarTooltip` now reads `browserPaneRect` (published just
    // below) and places ITSELF out of the way instead
    // (sidebar/tooltipPlacement.ts has the non-intersection proof). This
    // component reacts to nothing about the sidebar, full stop.
    const finalRect = { x: rect.x, y: rect.y, width, height };
    useCommandCenter.getState().setBrowserPaneRect(finalRect);

    currentTabs.forEach((t) => {
      if (!t.webviewId) return;
      if (t.id === currentActiveId) {
        lastAppliedBoundsRef.current = { ...finalRect };
        inv.invoke('update_browser_bounds', {
          webviewId: t.webviewId,
          x: finalRect.x,
          y: finalRect.y,
          width: finalRect.width,
          height: finalRect.height,
        }).catch(() => {});
      } else {
        inv.invoke('hide_browser', { webviewId: t.webviewId }).catch(() => {});
      }
    });
  }, []);
  syncBoundsRef.current = syncBounds;

  // ── ResizeObserver + visibility polling keeps webview in sync ──
  //
  // Nap-safe pump (#562 C1). The 500 ms poll drives a MAIN-THREAD native op
  // (`set_position`/`set_size`) on the child WKWebView every tick. Left running
  // while the window is hidden/occluded it keeps the app's AppKit main thread
  // coupled to a throttled/App-Napped WebContent process — the mechanism of the
  // idle-wedge. So we SUSPEND the pump whenever `document.hidden` and resume it
  // (with one immediate re-sync) on return. Nothing keeps the main thread busy
  // against a napped surface while idle, so App-Nap becomes harmless rather than
  // something to hold a wake-lock against. ResizeObserver/resize fire only on
  // real layout changes (never while hidden), so they need no gating.
  useEffect(() => {
    if (!containerRef.current || !api) return;

    // Restore any persisted webviews on mount.
    //
    // Retried, not fired once. Toggling the terminal changes the PanelGroup's
    // `key` in BuildView, which REMOUNTS this component — and the outgoing
    // instance's cleanup fires `hide_browser` (a move to -10000,-10000) for
    // every tab without awaiting it. Those invokes can land AFTER the incoming
    // instance's `update_browser_bounds`, which parks the webview offscreen
    // and reads to the user as "the browser lost the page" (reported
    // 2026-08-04 on exactly this sequence). The page is fine; the surface is
    // just parked.
    //
    // A few cheap re-syncs cover the ordering window regardless of which side
    // wins the race. They are idempotent — syncBounds only ever sets position
    // and size — so an unnecessary one costs nothing.
    syncBounds();
    const settleTimers = [50, 150, 400].map(ms => setTimeout(syncBounds, ms));

    const observer = new ResizeObserver(() => syncBounds());
    observer.observe(containerRef.current);

    // The 500 ms poll exists because ResizeObserver doesn't fire on display:none
    // changes (workspace switches). It suspends while the surface is off screen
    // (the #562 C1 nap-safety property), but WHO gets to say "off screen" is no
    // longer the Page Visibility API alone — see boundsPump.ts. Reported
    // 2026-08-19: minimised for ten minutes, and on restore the browser was
    // still painting at the coordinates it had before, because the
    // `visibilitychange` that says "back" never arrived.
    const pump = createBoundsPump({
      sync: syncBounds,
      // The last-resort drift check, run only while suspended. It performs NO
      // native op — it compares the container's rect against the bounds we last
      // actually applied — so it cannot reintroduce the idle wedge.
      probe: () => {
        const el = containerRef.current;
        const last = lastAppliedBoundsRef.current;
        if (!el || !last) return false;
        const rect = el.getBoundingClientRect();
        if (rect.width === 0 || rect.height === 0) return false;
        return (
          Math.abs(rect.x - last.x) > 0.5 ||
          Math.abs(rect.y - last.y) > 0.5 ||
          Math.abs(rect.width - last.width) > 0.5 ||
          Math.abs(rect.height - last.height) > 0.5
        );
      },
    });
    pump.signal(document.hidden ? 'page-hidden' : 'page-visible');

    const onVisibility = () => {
      pump.signal(document.hidden ? 'page-hidden' : 'page-visible');
    };
    document.addEventListener('visibilitychange', onVisibility);

    // NATIVE window events. These are the signals that actually survive a
    // macOS minimise/restore, and the window — not the page — is asked whether
    // it is miniaturised, because `document.hidden` is precisely the value that
    // cannot be trusted here. Asking also stops the `Resized` macOS emits ON
    // minimise from restarting the pump behind a miniaturised window.
    let disposed = false;
    const windowUnlisteners: Array<() => void> = [];
    (async () => {
      try {
        if (!('__TAURI_INTERNALS__' in window)) return;
        const { getCurrentWindow } = await import('@tauri-apps/api/window');
        const win = getCurrentWindow();
        const onWindowSignal = async () => {
          if (disposed) return;
          let minimized = false;
          try {
            minimized = await win.isMinimized();
          } catch {
            minimized = false;
          }
          if (disposed) return;
          pump.signal(minimized ? 'window-occluded' : 'window-active');
        };
        const handlers = await Promise.all([
          win.onFocusChanged(({ payload: focused }) => {
            if (focused) void onWindowSignal();
          }),
          win.onResized(() => void onWindowSignal()),
          win.onMoved(() => void onWindowSignal()),
        ]);
        if (disposed) {
          handlers.forEach(fn => fn());
          return;
        }
        windowUnlisteners.push(...handlers);
      } catch {
        // Not running under Tauri (unit tests, a browser preview): the Page
        // Visibility path above is all there is, which is where we started.
      }
    })();

    // DOM focus as well. Cheap, and it lands in cases where the native event is
    // late — it can only ever cause an extra idempotent re-align.
    const onWindowFocus = () => pump.signal('window-active');
    window.addEventListener('focus', onWindowFocus);
    window.addEventListener('resize', syncBounds);

    return () => {
      disposed = true;
      settleTimers.forEach(clearTimeout);
      observer.disconnect();
      pump.dispose();
      windowUnlisteners.forEach(fn => fn());
      document.removeEventListener('visibilitychange', onVisibility);
      window.removeEventListener('focus', onWindowFocus);
      window.removeEventListener('resize', syncBounds);
    };
  }, [api, syncBounds]);

  // ── Re-sync whenever active tab changes ──
  useEffect(() => {
    syncBounds();
  }, [activeTabId, tabs, syncBounds]);

  // ── Re-sync when the chat launcher appears/disappears/resizes (#553) ──
  // Event-driven, not polled — composes with the nap-safe pump suspension.
  // Deliberately NOT dependent on anything sidebar/tooltip-related — see the
  // note in syncBounds. This is what makes "update_browser_bounds gets called
  // zero times for a tooltip" true by construction rather than by discipline.
  useEffect(() => {
    syncBounds();
  }, [chatLauncherSize, chatDockOpen, syncBounds]);

  // ── Hide all webviews when a transient overlay is open ──
  useEffect(() => {
    if (overlayBlocking > 0) {
      const inv = apiRef.current;
      if (inv) {
        tabsRef.current.forEach(t => {
          if (t.webviewId) inv.invoke('hide_browser', { webviewId: t.webviewId }).catch(() => {});
        });
      }
    } else {
      syncBounds();
    }
  }, [overlayBlocking, syncBounds]);

  // Stable open-URL handle for Tauri event listeners registered in an effect
  // that must NOT re-subscribe every time handleOpenUrl's identity changes.
  // Calling a stale closure after a remount is how a popup click can create a
  // native webview whose setTabs never lands in the live tab strip — the click
  // then looks like it did nothing.
  const openUrlRef = useRef<(url: string, label?: string) => Promise<void>>(async () => {});

  // Last popup this instance turned into a tab. Guards the belt-and-braces
  // path: the injected interceptor cancels the default before re-expressing a
  // gesture as window.open, so WebKit's own new-frame path should never also
  // fire — but one click must be one tab even if it does.
  const lastPopupRef = useRef<{ url: string; at: number } | null>(null);

  // Webviews whose main frame has actually committed a page (`browser_page_load`
  // with loading:true — see tabIdentity.ts's doc on that field). A
  // download-converted navigation never fires that event at all: WebKit hands
  // us a WKDownload instead of content, so `downloadCapturedDecision` below
  // uses membership here to tell a tab that is genuinely dead (never showed
  // anything) from one that already has real content behind it.
  const committedWebviewsRef = useRef<Set<string>>(new Set());

  // Listen for navigation events from Tauri
  useEffect(() => {
    if (!api) return;

    let unlisten: (() => void) | null = null;
    let resolvePageLoadListenerReady: (ready: boolean) => void = () => {};
    const pageLoadListenerReady = new Promise<boolean>((resolve) => {
      resolvePageLoadListenerReady = resolve;
    });
    pageLoadListenerReadyRef.current = pageLoadListenerReady;

    // MAIN-FRAME page loads. Emitted from Rust's `on_page_load`, which wraps
    // WebKit's didCommit/didFinish — main-frame-only callbacks carrying the
    // webview's own URL. Its predecessor (`on_navigation`) fired for every
    // frame, so an ad iframe could rename the tab and rewrite the address bar.
    api.listen('browser_page_load', (e) => {
      const payload = e.payload as { webview_id: string; url: string; loading: boolean };
      pageLoadStatesRef.current.set(
        payload.webview_id,
        updateBrowserPageLoadState(
          pageLoadStatesRef.current.get(payload.webview_id),
          payload.url,
          payload.loading,
          performance.now(),
        ),
      );
      if (payload.loading) {
        // A commit: this webview's main frame now has real content behind
        // it. Recorded so `browser_download_captured` (below) can tell a
        // dead download-only tab from one someone is actually looking at.
        committedWebviewsRef.current.add(payload.webview_id);
        const navTab = tabsRef.current.find((t) => t.webviewId === payload.webview_id);
        emitActivity(api, 'browser_navigated', {
          url: payload.url,
          title: extractTitle(payload.url),
          referrer: navTab?.url || '',
          tab_id: navTab?.id || payload.webview_id,
        });
      }
      ingest(payload.webview_id, { kind: 'load', url: payload.url, loading: payload.loading });
    }).then((fn) => {
      unlisten = fn;
      resolvePageLoadListenerReady(true);
    }).catch(() => resolvePageLoadListenerReady(false));

    // Listen for page title changes from the native webview.
    let unlistenTitle: (() => void) | null = null;
    api.listen('browser_title_changed', (e) => {
      const payload = e.payload as { webview_id: string; title: string };
      ingest(payload.webview_id, { kind: 'title', title: payload.title });
      // A title change with no page load behind it means a same-document
      // navigation — an SPA route, `pushState`, a hash. WebKit has no callback
      // for those, so this is the moment to pull the real URL.
      resyncUrl(payload.webview_id);
    }).then((fn) => {
      unlistenTitle = fn;
    });

    // Every "open in a new tab" gesture lands here, and this is the ONLY place
    // that turns one into a tab. Two sources feed it, both via browser.rs's
    // `on_new_window`: WebKit's own new-frame path (window.open, target=_blank)
    // and browser_links.js, which re-expresses the mouse gestures WebKit will
    // not route there (right-click menu, middle-click, Cmd-click) as a
    // window.open. Without this listener every one of them is a silent no-op —
    // WKWebView returns nil from createWebViewWithConfiguration and the click
    // just does nothing (#240 / #709 / #973).
    //
    // OAuth / GSI popups never arrive here. browser.rs answers those with
    // NewWindowResponse::Create so window.opener stays set; emitting them as
    // tabs is how Vercel Google sign-in died on a blank gsi/transform page.
    //
    // A DECLINE IS LOGGED WITH ITS REASON. That is the whole point: those three
    // regressions each survived weeks because a dropped popup left no trace.
    let unlistenNewWindow: (() => void) | null = null;
    api.listen('browser_new_window_request', (e) => {
      const payload = e.payload as { source_webview_id: string; url: string };
      const owned = tabsRef.current.map((t) => t.webviewId);
      const decision = popupTabDecision(
        owned,
        payload.source_webview_id,
        payload.url,
        lastPopupRef.current,
      );
      if (!decision.open) {
        console.warn(
          `[browser] new-tab request DROPPED (${decision.reason}):`,
          payload.url,
          'from',
          payload.source_webview_id,
          'owned by this Browser:',
          owned,
        );
        return;
      }
      lastPopupRef.current = { url: payload.url, at: Date.now() };
      console.info('[browser] new-tab request accepted:', payload.url, 'from', payload.source_webview_id);
      void openUrlRef.current(payload.url);
    }).then((fn) => {
      unlistenNewWindow = fn;
    });

    // Listen for OAuth URL open events
    let unlistenOAuth: (() => void) | null = null;
    api.listen('browser_open_url', (e) => {
      const payload = e.payload as { url: string; oauth?: boolean; provider?: string };
      void openUrlRef.current(
        payload.url,
        payload.oauth ? `OAuth: ${payload.provider || ''}` : undefined,
      );
    }).then((fn) => {
      unlistenOAuth = fn;
    });

    // Listen for OAuth completion to close the OAuth tab
    let unlistenOAuthComplete: (() => void) | null = null;
    api.listen('browser_oauth_complete', () => {
      // Close the native child before removing the OAuth tab, using the same
      // authoritative ordering as a user-confirmed tab close.
      void (async () => {
        const oauthTab = tabsRef.current.find(
          (t) => t.url.includes('accounts.google.com') || t.label.startsWith('OAuth:'),
        );
        if (oauthTab?.webviewId && apiRef.current) {
          try {
            await apiRef.current.invoke('close_browser', { webviewId: oauthTab.webviewId });
          } catch (error) {
            console.error('[browser] OAuth close failed; retaining tab:', error);
            return;
          }
        }
        setTabs((prev) => {
          const remaining = prev.filter(
            (t) => !t.url.includes('accounts.google.com') && !t.label.startsWith('OAuth:'),
          );
          if (remaining.length === 0) {
            const newTab = createTab();
            setActiveTabId(newTab.id);
            return [newTab];
          }
          return remaining;
        });
      })();
    }).then((fn) => {
      unlistenOAuthComplete = fn;
    });

    // A download-converted navigation (browser.rs's `on_download`, Requested
    // arm). The tab this landed in either never committed anything — WebKit
    // handed us a WKDownload instead of a page, so the tab is a dead end with
    // no content and no way to close itself (reported 2026-09-01, a Gmail
    // `.docx` chip) — or it already had a real page loaded, in which case the
    // click just triggered a download from content the user is still looking
    // at. `downloadCapturedDecision` tells the two apart.
    let unlistenDownloadCaptured: (() => void) | null = null;
    api.listen('browser_download_captured', (e) => {
      const payload = e.payload as { webview_id: string; filename: string; url: string };
      const decision = downloadCapturedDecision(
        tabsRef.current,
        committedWebviewsRef.current,
        payload.webview_id,
      );
      console.info(
        '[browser] download captured:',
        payload.filename,
        decision.shouldClose ? '— closing the dead tab it opened in' : '— tab already had content, leaving it',
      );
      if (decision.shouldClose && decision.tabId) {
        const closedTabId = decision.tabId;
        committedWebviewsRef.current.delete(payload.webview_id);
        if (apiRef.current) {
          apiRef.current.invoke('close_browser', { webviewId: payload.webview_id }).catch(() => {});
        }
        setTabs((prev) => {
          const idx = prev.findIndex((t) => t.id === closedTabId);
          if (idx === -1) return prev;
          const next = prev.filter((t) => t.id !== closedTabId);
          if (closedTabId === activeTabIdRef.current) {
            if (next.length === 0) {
              const replacement = createTab();
              setActiveTabId(replacement.id);
              return [replacement];
            }
            setActiveTabId(next[Math.min(idx, next.length - 1)].id);
          }
          return next;
        });
      }
      // Same affordance the manual "Save to inbox" button lights up, so an
      // auto-captured download is not a silent success only the console saw.
      setLastSavedFilename(payload.filename);
      setSavingToInbox('done');
      setTimeout(() => setSavingToInbox(null), 2500);
    }).then((fn) => {
      unlistenDownloadCaptured = fn;
    });

    return () => {
      resolvePageLoadListenerReady(false);
      if (pageLoadListenerReadyRef.current === pageLoadListenerReady) {
        pageLoadListenerReadyRef.current = null;
      }
      unlisten?.();
      unlistenTitle?.();
      unlistenNewWindow?.();
      unlistenOAuth?.();
      unlistenOAuthComplete?.();
      unlistenDownloadCaptured?.();
    };
  }, [api, ingest, resyncUrl]);

  const handleOpenUrl = useCallback(
    async (url: string, label?: string, navigationRequestId?: string, navigationDeadlineUnixMs?: number) => {
      const navigationIsCurrent = () => {
        if (!navigationRequestId || navigationDeadlineUnixMs === undefined) return false;
        const state = useCommandCenter.getState();
        return isCurrentBrowserNavigation(
          navigationRequestId,
          navigationDeadlineUnixMs,
          state.pendingBrowserNavigationRequestId,
          state.pendingBrowserNavigationDeadlineUnixMs,
          Date.now(),
        ) && !state.buildBrowserHidden;
      };

      if (!apiRef.current) {
        if (navigationRequestId) await acknowledgeNavigation(navigationRequestId, { ok: false, error: 'Browser API unavailable.' });
        return;
      }
      if (isPlaceholderUrl(url) || !/^https?:\/\//i.test(url)) {
        if (navigationRequestId) await acknowledgeNavigation(navigationRequestId, { ok: false, error: 'Invalid browser URL.' });
        return;
      }

      if (navigationRequestId) {
        if (!(await canStartBrowserNavigation(
          navigationRequestId,
          navigationDeadlineUnixMs ?? 0,
          () => Date.now(),
          navigationIsCurrent,
          isNavigationPending,
        ))) {
          return;
        }
        const listenerReady = pageLoadListenerReadyRef.current;
        if (!listenerReady || !(await listenerReady)) {
          await acknowledgeNavigation(navigationRequestId, {
            ok: false,
            requested_url: url,
            error: 'The browser page-load listener is not ready.',
          });
          return;
        }
      }

      const rect = containerRef.current?.getBoundingClientRect();
      const tab = createTab();
      const previousActiveTabId = activeTabIdRef.current;
      tab.url = url;
      tab.label = label || extractTitle(url);
      tab.loading = true;
      // Snapshot before creating the native view. Page-load events can arrive
      // before create_browser_webview returns its identifier, and native view
      // IDs may be reused; both cases are handled by comparing the resulting
      // generation against this pre-request baseline.
      const pageLoadGenerationsBeforeOpen = new Map<string, number>();
      let openedAt: number | undefined;

      try {
        if (navigationRequestId && !(await canStartBrowserNavigation(
          navigationRequestId,
          navigationDeadlineUnixMs ?? 0,
          () => Date.now(),
          navigationIsCurrent,
          isNavigationPending,
        ))) return;
        if (navigationRequestId) {
          // Sample after the last asynchronous ownership check. A stale
          // commit during that check must be part of the old baseline.
          pageLoadStatesRef.current.forEach((state, id) => {
            pageLoadGenerationsBeforeOpen.set(id, state.generation);
          });
          openedAt = performance.now();
        }
        const webviewId = (await apiRef.current.invoke('create_browser_webview', {
          url,
          windowLabel: ownerWindowLabel,
          x: rect?.x ?? 0,
          y: rect?.y ?? 0,
          width: rect?.width ?? 800,
          height: rect?.height ?? 600,
        })) as string;
        tab.webviewId = webviewId;
        tab.loading = false;
      } catch (err) {
        if (navigationRequestId) {
          await acknowledgeNavigation(navigationRequestId, {
            ok: false,
            requested_url: url,
            error: `Could not create browser tab: ${err}`,
          });
          return;
        }
        tab.label = `Error: ${err}`;
        tab.loading = false;
      }

      if (navigationRequestId) {
        const pending = await isNavigationPending(navigationRequestId);
        if (!pending || !navigationIsCurrent()) {
          if (tab.webviewId) {
            await apiRef.current.invoke('close_browser', { webviewId: tab.webviewId }).catch(() => {});
          }
          return;
        }
      }

      if (tab.webviewId) {
        const nextHistory = recordHistory(history, url, tab.label);
        setHistory(nextHistory);
        browserApi.recordBrowserHistory(nextHistory.find((entry) => entry.url === url)!).catch(() => {});
      }

      setTabs((prev) => [...prev, tab]);
      setActiveTabId(tab.id);

      if (navigationRequestId) {
        const deadline = navigationDeadlineUnixMs ?? 0;
        let selected = false;
        let loaded: BrowserPageLoadState | undefined;
        while (Date.now() < deadline && navigationIsCurrent()) {
          await new Promise<void>((resolve) => setTimeout(resolve, 25));
          const active = tabsRef.current.find((candidate) => candidate.id === tab.id);
          loaded = tab.webviewId ? pageLoadStatesRef.current.get(tab.webviewId) : undefined;
          if (browserNavigationReady({
            tabId: tab.id,
            webviewId: tab.webviewId ?? undefined,
            minimumGeneration: tab.webviewId
              ? (pageLoadGenerationsBeforeOpen.get(tab.webviewId) ?? 0)
              : 0,
            activeTabId: activeTabIdRef.current,
            activeTabWebviewId: active?.webviewId ?? undefined,
            readBridgeWebviewId: tab.webviewId && contentBridgeHasActiveWebview(tab.webviewId)
              ? tab.webviewId
              : undefined,
            page: loaded,
          })) {
            selected = true;
            break;
          }
        }
        if (selected && !navigationIsCurrent()) selected = false;
        const acknowledged = await acknowledgeNavigation(navigationRequestId, selected
          ? {
              ok: true,
              requested_url: url,
              navigation_started: true,
              webview_id: tab.webviewId ?? undefined,
              url: loaded?.url,
              navigation_generation: loaded?.generation,
              timing: browserNavigationTiming(openedAt, loaded),
            }
          : { ok: false, requested_url: url, error: 'The requested page did not finish loading in the active browser tab.' });
        if (!selected || !acknowledged) {
          if (tab.webviewId) {
            await apiRef.current.invoke('close_browser', { webviewId: tab.webviewId }).catch(() => {});
          }
          setTabs((prev) => {
            const next = prev.filter((candidate) => candidate.id !== tab.id);
            if (activeTabIdRef.current === tab.id) {
              const fallback = next.some((candidate) => candidate.id === previousActiveTabId)
                ? previousActiveTabId
                : next[0]?.id;
              if (fallback) {
                setActiveTabId(fallback);
              } else {
                const replacement = createTab();
                next.push(replacement);
                setActiveTabId(replacement.id);
              }
            }
            return next;
          });
        }
      }
    },
    [history, ownerWindowLabel, contentBridgeHasActiveWebview],
  );
  openUrlRef.current = handleOpenUrl;

  // ── Open a URL pushed from elsewhere (chat-link click, agent tour #353) ──
  // Waits for the Tauri API to be ready, opens it in a new tab, then clears the
  // signal so it fires once.
  useEffect(() => {
    if (!pendingBrowserUrl || !api) return;
    let cancelled = false;
    const requestId = pendingBrowserNavigationRequestId ?? undefined;
    if (requestId && processingNavigationRequestsRef.current.has(requestId)) return;
    if (requestId && (pendingBrowserNavigationDeadlineUnixMs === null || Date.now() >= pendingBrowserNavigationDeadlineUnixMs)) {
      clearPendingBrowserUrl(requestId);
      return;
    }
    if (requestId) processingNavigationRequestsRef.current.add(requestId);
    (async () => {
      try {
        await handleOpenUrl(
          pendingBrowserUrl,
          undefined,
          requestId,
          pendingBrowserNavigationDeadlineUnixMs ?? undefined,
        );
      } finally {
        if (requestId) {
          processingNavigationRequestsRef.current.delete(requestId);
          clearPendingBrowserUrl(requestId);
        } else if (!cancelled) {
          clearPendingBrowserUrl();
        }
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [pendingBrowserUrl, pendingBrowserNavigationRequestId, pendingBrowserNavigationDeadlineUnixMs, api, handleOpenUrl, clearPendingBrowserUrl]);

  // Resolves whether the navigation actually happened. Both failure paths below
  // swallow into `console.error`, so a caller that awaits this (the quick-link
  // buttons) would otherwise report a dead click as a success.
  const handleNavigate = useCallback(
    async (url: string): Promise<boolean> => {
      const resolved = resolveAddress(url, searchTemplate);
      const normalized = resolved.kind === 'url' ? resolved.url : '';
      if (!normalized || !apiRef.current) return false;

      const tab = tabs.find((t) => t.id === activeTabId);
      if (!tab) return false;

      // The edit is committed — hand the address bar back to the active tab,
      // and show the normalized form now rather than after the round trip.
      urlDirtyRef.current = false;
      setUrlInput(normalized);

      if (tab.webviewId) {
        // Navigate existing webview
        try {
          await apiRef.current.invoke('navigate_browser', {
            webviewId: tab.webviewId,
            url: normalized,
          });
          setTabs((prev) =>
            prev.map((t) =>
              t.id === activeTabId
                ? { ...t, url: normalized, label: extractTitle(normalized), loading: true }
                : t,
            ),
          );
          const nextHistory = recordHistory(history, normalized, extractTitle(normalized));
          setHistory(nextHistory);
          browserApi.recordBrowserHistory(nextHistory.find((entry) => entry.url === normalized)!).catch(() => {});
          return true;
        } catch (err) {
          console.error('Navigate failed:', err);
          return false;
        }
      } else {
        // Create new child webview for this tab
        const rect = containerRef.current?.getBoundingClientRect();
        try {
          const webviewId = (await apiRef.current.invoke('create_browser_webview', {
            url: normalized,
            windowLabel: ownerWindowLabel,
            x: rect?.x ?? 0,
            y: rect?.y ?? 0,
            width: rect?.width ?? 800,
            height: rect?.height ?? 600,
          })) as string;
          // Activity: browser session started
          emitActivity(apiRef.current, 'browser_session_started', { tab_id: tab.id });
          setTabs((prev) =>
            prev.map((t) =>
              t.id === activeTabId
                ? {
                    ...t,
                    webviewId,
                    url: normalized,
                    label: extractTitle(normalized),
                    loading: false,
                  }
                : t,
            ),
          );
          const nextHistory = recordHistory(history, normalized, extractTitle(normalized));
          setHistory(nextHistory);
          browserApi.recordBrowserHistory(nextHistory.find((entry) => entry.url === normalized)!).catch(() => {});
          return true;
        } catch (err) {
          console.error('Create webview failed:', err);
          return false;
        }
      }
    },
    [tabs, activeTabId, history, ownerWindowLabel, searchTemplate],
  );

  const handleNewTab = useCallback(() => {
    const tab = createTab();
    setTabs((prev) => [...prev, tab]);
    setActiveTabId(tab.id);
    setTimeout(() => urlInputRef.current?.focus(), 50);
  }, []);

  // The close affordance is its own real, sibling `<button>` in BrowserTabs
  // (not nested inside the tab's own control) — it stops its own
  // propagation, so nothing here needs a mouse event to do it too.
  const handleCloseTab = useCallback(async (tabId: string) => {
    if (closingTabId !== tabId) {
      setClosingTabId(tabId);
      setTimeout(() => setClosingTabId((p) => (p === tabId ? null : p)), 2000);
      return;
    }

    // Close the native child first. Removing the React tab before this await
    // used to hide a failed close, leaving media playing in a webview the UI
    // no longer knew how to address.
    const tab = tabsRef.current.find((candidate) => candidate.id === tabId);
    if (tab?.webviewId && apiRef.current) {
      try {
        await apiRef.current.invoke('close_browser', { webviewId: tab.webviewId, owner: true });
        // The owner confirmed this close (not a reap, a pop-out or an OAuth tab): the one thing that may
        // start the call-ended countdown, together with the shell's own `closed` event.
        useCallOfferStore.getState().noteOwnerClosed(tab.webviewId);
        emitActivity(apiRef.current, 'browser_session_ended', { tab_id: tab.id });
      } catch (error) {
        console.error('[browser] close failed; tab retained for retry:', error);
        emitActivity(apiRef.current, 'browser_session_close_failed', {
          tab_id: tab.id,
          webview_id: tab.webviewId,
          error: String(error),
        });
        setClosingTabId(null);
        return;
      }
    }

    setTabs((prevTabs) => {
      const next = prevTabs.filter((candidate) => candidate.id !== tabId);
      if (next.length === 0) {
        const newTab = createTab();
        setActiveTabId(newTab.id);
        return [newTab];
      }
      if (tabId === activeTabIdRef.current) {
        const idx = prevTabs.findIndex((candidate) => candidate.id === tabId);
        const nextActive = next[Math.min(idx, next.length - 1)];
        setActiveTabId(nextActive.id);
      }
      return next;
    });
    setClosingTabId(null);
  }, [closingTabId]);

  const handleSelectTab = useCallback(
    (tabId: string) => {
      setActiveTabId(tabId);
      // The address bar and syncBounds both follow from activeTabId.
    },
    [],
  );

  const cycleTabs = useCallback((backwards = false) => {
    const nextId = nextPaneTabId(
      tabsRef.current.map(tab => tab.id),
      activeTabIdRef.current,
      backwards,
    );
    if (!nextId) return;
    setActiveTabId(nextId);
  }, []);
  const selectPane = usePaneTabCycling('browser', rootRef, cycleTabs);

  // Any page load or tab switch can change what history holds.
  useEffect(() => {
    const id = activeTab?.webviewId;
    if (!id) { setNavState({ canGoBack: false, canGoForward: false }); return; }
    resyncUrl(id);
  }, [activeTab?.webviewId, activeTab?.url, activeTab?.loading, resyncUrl]);

  const goHistory = useCallback((forward: boolean) => {
    const id = tabsRef.current.find(t => t.id === activeTabIdRef.current)?.webviewId;
    if (!id || !apiRef.current) return;
    apiRef.current.invoke('browser_go', { webviewId: id, forward })
      .then(() => {
        // WKWebView commits asynchronously; the page_load event will correct
        // the URL, this just stops the buttons lagging a beat behind.
        setTimeout(() => resyncUrl(id), 120);
      })
      .catch(() => {});
  }, [resyncUrl]);

  // Save the open tab into the Downloads inbox (#392/#393, and the 2026-08-19
  // report that nothing downloaded ever arrived there).
  //
  // This is the human-facing half of the capture path. WebKit renders a PDF,
  // a CSV or an image instead of downloading it — `canShowMIMEType` is true
  // for those — so there is no download event to hook for them and no amount
  // of fixing `on_download` produces one. The only way one of those reaches
  // the inbox is for someone to ask for it, so: a button.
  //
  // A Word document is the OTHER case (corrected 2026-09-01): WebKit cannot
  // render `.docx`, `canShowMIMEType` is false, and `on_download`'s Requested
  // arm DOES fire and DOES capture it — the button is not the only path for
  // that one. `lastSavedFilename` below is shared with that auto-captured
  // path so both light up the same "Saved to your inbox" affordance instead
  // of a docx save being visible only in the console.
  const [savingToInbox, setSavingToInbox] = useState<null | 'busy' | 'done' | 'failed'>(null);
  const [lastSavedFilename, setLastSavedFilename] = useState<string | null>(null);
  const saveToInbox = useCallback(async () => {
    const inv = apiRef.current;
    const tab = tabsRef.current.find(t => t.id === activeTabIdRef.current);
    if (!inv || !tab?.webviewId) return;
    setSavingToInbox('busy');
    // Resolves false on failure: this swallows its own error into the 'failed'
    // glyph, so the button must not also tick as though the save landed.
    let ok = true;
    try {
      const capture = await inv.invoke('save_tab_to_inbox', {
        webviewId: tab.webviewId,
        projectId: null,
        expectDocument: false,
      }) as { filename: string };
      console.info('[permagent] browser: saved to inbox:', capture.filename);
      setLastSavedFilename(capture.filename);
      setSavingToInbox('done');
    } catch (err) {
      console.error('[permagent] browser: save to inbox failed:', err);
      setSavingToInbox('failed');
      ok = false;
    }
    setTimeout(() => setSavingToInbox(null), 2500);
    return ok;
  }, []);

  const handleReload = useCallback(() => {
    if (!activeTab?.webviewId || !apiRef.current) return;
    apiRef.current.invoke('navigate_browser', {
      webviewId: activeTab.webviewId,
      url: activeTab.url,
    }).catch(() => {});
  }, [activeTab]);

  const handleZoom = useCallback((delta: number) => {
    if (!activeTab?.webviewId || !apiRef.current) return;
    const newZoom = Math.max(0.25, Math.min(3.0, zoomLevel + delta));
    setZoomLevel(newZoom);
    apiRef.current.invoke('zoom_browser', {
      webviewId: activeTab.webviewId,
      zoomLevel: newZoom,
    }).catch(() => {});
  }, [activeTab, zoomLevel]);

  const handleUrlKeyDown = (e: React.KeyboardEvent) => {
    if (e.key === 'Enter') {
      handleNavigate(urlInput);
      urlInputRef.current?.blur();
    } else if (e.key === 'Escape') {
      // Abandon the edit; the mirror effect puts the tab's URL back.
      urlDirtyRef.current = false;
      setUrlInput(activeTab?.url || '');
      urlInputRef.current?.blur();
    }
  };

  // Keyboard shortcuts — scoped to the visible workspace and focused browser
  // pane (or a detached browser window) so Cmd+T/W/L/R never collide with the
  // adjacent Terminal pane or fire from a hidden workspace.
  useEffect(() => {
    if (!workspaceVisible) return;
    const handler = (e: KeyboardEvent) => {
      const inPane = detached || Boolean(rootRef.current?.contains(document.activeElement));
      if (e.metaKey || e.ctrlKey) {
        switch (e.key) {
          case 't':
            if (!inPane) break;
            e.preventDefault();
            handleNewTab();
            break;
          case 'w':
            if (!inPane) break;
            e.preventDefault();
            handleCloseTab(activeTabIdRef.current);
            break;
          case 'l':
            if (!inPane) break;
            e.preventDefault();
            urlInputRef.current?.focus();
            urlInputRef.current?.select();
            break;
          case 'r':
            if (!inPane) break;
            e.preventDefault();
            handleReload();
            break;
          // M2 (review): the page-zoom keys are the browser's only while
          // focus is IN the browser pane (its toolbar, address bar); anywhere
          // else they are the app's text size (hooks/useTextSizeShortcuts
          // yields on the same signal). When the page itself has focus, the
          // native webview gets the keys and this handler never sees them.
          case '=':
          case '+':
            if (!rootRef.current?.contains(document.activeElement)) break;
            e.preventDefault();
            handleZoom(0.1);
            break;
          case '-':
            if (!rootRef.current?.contains(document.activeElement)) break;
            e.preventDefault();
            handleZoom(-0.1);
            break;
          case '0':
            if (!rootRef.current?.contains(document.activeElement)) break;
            e.preventDefault();
            setZoomLevel(1.0);
            if (activeTabIdRef.current) {
              const tab = tabsRef.current.find(t => t.id === activeTabIdRef.current);
              if (tab?.webviewId && apiRef.current) {
                apiRef.current.invoke('zoom_browser', { webviewId: tab.webviewId, zoomLevel: 1.0 }).catch(() => {});
              }
            }
            break;
        }
      }
    };
    window.addEventListener('keydown', handler);
    return () => window.removeEventListener('keydown', handler);
  }, [workspaceVisible, detached, handleNewTab, handleCloseTab, handleReload, handleZoom]);

  const protocol = activeTab?.url ? getUrlProtocol(activeTab.url) : 'other';

  /** Nav glyphs on the glass toolbar — fillHover/fillActive, not a second
   *  material (D2/D10). Pad frozen at CHROME_GEOM.navIconPad so the URL row
   *  height (and therefore the webview rect) cannot drift. */
  const navIconVars: CSSProperties = chromeBareVars(colors);

  /** The zoom steppers sit inside the status bar's own micro mono run and took
   *  their resting ink from it — `inherit` keeps that, rather than pinning a
   *  colour the surrounding text does not have. */
  const zoomStepVars: CSSProperties = {
    ...chromeBareVars(colors, {
      fg: 'inherit',
      fgHover: colors.cyan,
      pad: `0 ${CHROME_GEOM.chipPadY}px`,
      radiusPx: 0,
    }),
    '--pa-btn-bg-hover': 'transparent',
    '--pa-btn-bg-active': 'transparent',
    fontSize: textSize.micro,
  } as CSSProperties;

  const addressTransition = reduceMotion
    ? 'none'
    : `border-color ${duration.fast}ms ${ease.out}`;

  const popOutActive = useCallback(async () => {
    const tab = tabsRef.current.find(t => t.id === activeTabIdRef.current);
    if (!tab || detached) return false;
    try {
      const { createPaneWindow } = await import('../../lib/paneWindows');
      const label = await createPaneWindow('browser', tab);
      if (tab.webviewId && apiRef.current) {
        await apiRef.current.invoke('reparent_browser', { webviewId: tab.webviewId, windowLabel: label });
      }
      setTabs(prev => {
        const next = prev.filter(t => t.id !== tab.id);
        if (next.length) { setActiveTabId(next[0].id); return next; }
        const replacement = createTab();
        setActiveTabId(replacement.id);
        return [replacement];
      });
      return true;
    } catch (err) { console.error('[browser] pop-out failed:', err); return false; }
  }, [detached]);

  return (
    <GlassView ref={rootRef} data-browser-pane onFocusCapture={selectPane} className="flex h-full flex-col">
      {/* Top chrome — ONE glass plane (D1/D3). Tabs + URL + bookmarks share it;
          children use fillHover/fillActive, never a second backdrop-filter (D2).
          Geometry is frozen in CHROME_GEOM so containerRef's leftover (the
          native webview rect) cannot shift. */}
      <div style={{ ...chromeGlass, borderRadius: concentric(radius.glass, radius.glass) }}>
        <BrowserTabs
          tabs={tabs}
          activeTabId={activeTabId}
          closingTabId={closingTabId}
          onSelectTab={handleSelectTab}
          onCloseTab={handleCloseTab}
          onNewTab={handleNewTab}
          onCycleTab={() => cycleTabs()}
          onPopOut={detached ? undefined : popOutActive}
          callGlyphs={callGlyphs}
        />

        {/* URL bar */}
        <div
          className="flex items-center"
          style={{
            // The browser can live in a narrow dock beside chat and the
            // expanded workspace rail. Let the address field move to its own
            // row before the engine picker or navigation controls get clipped.
            flexWrap: 'wrap',
            gap: CHROME_GEOM.toolbarGap,
            padding: `${CHROME_GEOM.toolbarPadY}px ${CHROME_GEOM.toolbarPadX}px`,
            borderBottom: `1px solid ${colors.border}`,
          }}
        >
          {/* Back/Forward act on WKWebView's own history via `browser_go`, and
              their enabled state comes from canGoBack/canGoForward rather than a
              URL list we keep ourselves — that is the "real history" the 2026-07
              audit was waiting for before restoring these. */}
          <div className="flex items-center" style={{ gap: CHROME_GEOM.bookmarksGap }}>
            {/* C7: each tooltip span shows the ring (no inline suppression)
                and is a tab stop only while its button is disabled — to keep
                the tip reachable — never a second stop in front of it (R2). */}
            <Tooltip content="Back">
              <span tabIndex={navState.canGoBack ? -1 : 0} style={{ display: 'inline-flex' }}>
                <Button size="legacy"
                  colors={colors}
                  variant="bare"
                  onClick={() => goHistory(false)}
                  style={navIconVars}
                  aria-label="Back"
                  disabled={!navState.canGoBack}
                >
                  <FiChevronLeft size={16} />
                </Button>
              </span>
            </Tooltip>
            <Tooltip content="Forward">
              <span tabIndex={navState.canGoForward ? -1 : 0} style={{ display: 'inline-flex' }}>
                <Button size="legacy"
                  colors={colors}
                  variant="bare"
                  onClick={() => goHistory(true)}
                  style={navIconVars}
                  aria-label="Forward"
                  disabled={!navState.canGoForward}
                >
                  <FiChevronRight size={16} />
                </Button>
              </span>
            </Tooltip>
            <Tooltip content="Reload (Cmd+R)">
              <span tabIndex={activeTab?.webviewId ? -1 : 0} style={{ display: 'inline-flex' }}>
                <Button size="legacy"
                  colors={colors}
                  variant="bare"
                  onClick={handleReload}
                  style={{ ...navIconVars, '--pa-btn-fg-hover': colors.text } as CSSProperties}
                  aria-label="Reload"
                  disabled={!activeTab?.webviewId}
                >
                  <FiRefreshCw size={14} className={activeTab?.loading ? 'animate-spin' : ''} />
                </Button>
              </span>
            </Tooltip>
            <Tooltip content={savingToInbox === 'done'
                  ? lastSavedFilename
                    ? `Saved "${lastSavedFilename}" to your inbox`
                    : 'Saved to your inbox'
                  : savingToInbox === 'failed'
                    ? 'Could not save this tab — see the console for why'
                    : 'Save this page or document to your Downloads inbox'}>
              <span tabIndex={!activeTab?.webviewId || savingToInbox === 'busy' ? 0 : -1} style={{ display: 'inline-flex' }}>
                <Button size="legacy"
                  colors={colors}
                  variant="bare"
                  onClick={saveToInbox}
                  style={{
                    ...navIconVars,
                    '--pa-btn-fg':
                      savingToInbox === 'done'
                        ? colors.cyan
                        : savingToInbox === 'failed'
                          ? colors.danger
                          : colors.textMuted,
                  } as CSSProperties}
                  aria-label="Save to inbox"
                  disabled={!activeTab?.webviewId || savingToInbox === 'busy'}
                >
                  <FiInbox size={14} />
                </Button>
              </span>
            </Tooltip>
          </div>

          {/* Address bar — opaque inset on glass (D2), concentric radius (D4). */}
          <div
            className="flex-1 flex items-center"
            style={{
              flex: '1 1 260px',
              minWidth: 0,
              backgroundColor: colors.inputBg,
              border: `1px solid ${colors.border}`,
              borderRadius: ADDRESS_RADIUS,
              transition: addressTransition,
            }}
            onFocus={e => { e.currentTarget.style.borderColor = colors.cyan; }}
            onBlur={e => { e.currentTarget.style.borderColor = colors.border; }}
          >
            <span className="pl-2.5 pr-1">
              {protocol === 'https' ? (
                <FiLock size={12} style={{ color: colors.cyan }} />
              ) : protocol === 'http' ? (
                <FiAlertTriangle size={12} style={{ color: colors.warning }} />
              ) : (
                <FiShield size={12} style={{ color: colors.textMuted }} />
              )}
            </span>
            <input
              ref={urlInputRef}
              type="text"
              value={urlInput}
              onChange={(e) => { urlDirtyRef.current = true; setUrlInput(e.target.value); }}
              onKeyDown={handleUrlKeyDown}
              onFocus={(e) => e.target.select()}
              autoComplete="off"
              autoCapitalize="none"
              autoCorrect="off"
              spellCheck={false}
              list={`browser-history-${ownerWindowLabel}`}
              placeholder="Search or enter URL..."
              // text-xs / py-1.5 / pr-3 kept as classes so the URL row's box
              // (and the flex-1 webview leftover) stays pixel-identical.
              className="browser-url-input flex-1 bg-transparent text-xs py-1.5 pr-3 outline-none"
              // The containing address bar already supplies a visible focus border.
              style={{ fontFamily: font.mono, color: colors.text, outline: 'none', minWidth: 0 }}
              aria-label="Search or enter URL"
            />
            <select
              aria-label="Search engine"
              title="Search engine"
              value={searchTemplate}
              onChange={(event) => changeSearchEngine(event.target.value)}
              className="text-xs py-1 mr-2"
              style={{ color: colors.textMuted, backgroundColor: colors.inputBg, border: 0, maxWidth: 112 }}
            >
              <option value={DUCKDUCKGO_SEARCH}>DuckDuckGo</option>
              <option value={GOOGLE_SEARCH}>Google</option>
              {searchTemplate !== DUCKDUCKGO_SEARCH && searchTemplate !== GOOGLE_SEARCH && (
                <option value={searchTemplate}>Custom engine</option>
              )}
            </select>
            {/* Daemon-persisted history, offered as native suggestions. The id
                is per-window so a popped-out browser does not share the list
                with the docked one. */}
            <datalist id={`browser-history-${ownerWindowLabel}`}>
              {historySuggestions(history, urlInput).map((entry) => (
                <option key={entry.url} value={entry.url}>{entry.title}</option>
              ))}
            </datalist>
            <style>{`.browser-url-input::placeholder { color: ${colors.textMuted}; opacity: 0.6; }`}</style>
          </div>
        </div>

        {/* Bookmarks + saved tab sets row (#790) — daemon-persisted state */}
        <BookmarksSlot>
          <BookmarksBar
            currentUrl={activeTab?.url ?? ''}
            currentTitle={activeTab?.label ?? ''}
            openTabs={tabs}
            onNavigate={handleNavigate}
            onOpenInNewTab={handleOpenUrl}
          />
        </BookmarksSlot>
      </div>

      {/* Content area — opaque (D1). The child webview overlays this div;
          its getBoundingClientRect is what syncBounds hands to native — do
          not insert chrome or padding here. */}
      <OnGlassContext.Provider value={false}>
      <div ref={containerRef} className="flex-1 min-h-0 relative" style={{ backgroundColor: colors.bg }}>
        {!api ? (
          <div className="flex items-center justify-center h-full">
            <div className="text-center p-8">
              <FiShield size={48} className="mx-auto mb-4" style={{ color: colors.textMuted }} />
              <h3 className="text-lg mb-2" style={{ fontFamily: font.display, fontWeight: 600, color: colors.text }}>Desktop App Required</h3>
              <p className="text-xs max-w-md" style={{ fontFamily: font.body, color: colors.textMuted }}>
                The embedded browser requires the Permagent desktop app. Open Build in the desktop app to use it.
              </p>
            </div>
          </div>
        ) : !activeTab?.webviewId ? (
          // Scrolls instead of overlapping when the pane is short (1024x640
          // leaves ~170px): the content stacks, wraps, and the globe is small.
          <div data-testid="browser-empty-state" className="h-full overflow-y-auto">
            <div className="min-h-full flex flex-col items-center justify-center text-center" style={{ padding: space.xxl, gap: space.md }}>
              <FiGlobe size={28} className="shrink-0" style={{ color: colors.cyan, opacity: 0.3 }} />
              <h3 className="text-sm" style={{ fontFamily: font.display, fontWeight: 600, color: colors.text }}>Ready to Browse</h3>
              <p className="text-xs" style={{ fontFamily: font.body, color: colors.textMuted, maxWidth: '100%', overflowWrap: 'anywhere' }}>
                Search or enter a URL above, or press{' '}
                <kbd className="px-1.5 py-0.5 rounded text-pa-micro" style={{ fontFamily: font.mono, backgroundColor: colors.fillSubtle }}>Cmd+L</kbd> to
                focus the address bar
              </p>
              <QuickStartHint
                template={searchTemplate}
                colors={colors}
                onFocusAddress={() => document.querySelector<HTMLInputElement>('.browser-url-input')?.focus()}
              />
            </div>
          </div>
        ) : null /* Child webview renders natively over this area */}
      </div>
      </OnGlassContext.Provider>

      {/* Status bar — separate glass plane below the opaque content (D1). */}
      <div
        {...{ [LAUNCHER_FOOTER_ATTR]: '' }}
        className="flex items-center"
        style={{
          ...chromeGlass,
          borderRadius: concentric(radius.glass, radius.glass),
          gap: CHROME_GEOM.statusGap,
          padding: `${CHROME_GEOM.statusPadY}px ${CHROME_GEOM.statusPadX}px`,
          borderTop: `1px solid ${colors.border}`,
        }}
      >
        <span className="text-pa-micro flex-1 truncate" style={{ fontFamily: font.mono, color: colors.textMuted }}>
          {activeTab?.loading
            ? 'Loading...'
            : activeTab?.webviewId
              ? activeTab.url
              : 'Ready'}
        </span>
        {activeTab?.webviewId && (
          <span className="flex items-center gap-1 text-pa-micro" style={{ fontFamily: font.mono, color: colors.textMuted }}>
            <Button size="legacy"
              colors={colors}
              variant="bare"
              onClick={() => handleZoom(-0.1)}
              aria-label="Zoom out"
              style={zoomStepVars}
            >−</Button>
            <span className="w-8 text-center">{Math.round(zoomLevel * 100)}%</span>
            <Button size="legacy"
              colors={colors}
              variant="bare"
              onClick={() => handleZoom(0.1)}
              aria-label="Zoom in"
              style={zoomStepVars}
            >+</Button>
          </span>
        )}
        <span className="text-pa-micro" style={{ fontFamily: font.mono, color: colors.textMuted }}>
          {tabs.length} tab{tabs.length !== 1 ? 's' : ''}
        </span>
      </div>
    </GlassView>
  );
});
