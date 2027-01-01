import { useEffect, useRef } from 'react';
import { eventsWsUrl } from '../lib/api';
import { textSize, font, radius, z, duration, ease } from '../styles/tokens';
import { copyText } from '../lib/clipboard';
import { wireEventType } from '../lib/wireEvent';
import { appendTraceRecord, claimTraceEventId, globalFrameToRecord } from '../lib/traceEvents';
import { useCommandCenter, navigateToTool } from '../lib/store';
import { requestProjectLens, requestProjectNotes, requestWorldPlace, requestRecordOpen, requestHomeFocus, isHomeSection, PROJECT_SECTIONS, WORLD_PLACE_IDS, requestFinanceArea, FINANCE_AREAS, requestAutomateArea, AUTOMATE_AREAS, useAppNavigationRequests } from '../lib/appNavigationRequests';
import { panelForSection } from '../components/settings/sections';
import type { ActivePanel } from '../lib/store';
import { createChatWindow } from '../lib/chatWindow';
import { useTheme } from '../styles/useTheme';
// The world view's replay classifier — the one in-repo source of truth for
// "did this /events frame arrive live, or in the daemon's replay buffer?".
// Prefers the daemon's server-side `"replayed": true` marker, with the
// per-epoch timestamp heuristic as the fallback for unmarked frames.
import { frameReplayed } from '../components/world/shared/worldEvents';
// #629 multi-client liveness: maps domain events (workspace/project/person/
// identity/session _changed) to the store refreshes that keep a second open
// client's surfaces current. Does its own replay gating + per-kind debounce.
import { applyLivenessFrame } from '../lib/livenessSync';
import {
  browserHasNavigation, BrowserNavigationDispatcher, mayShowMobileRequest, type BrowserNavigationPayload,
} from '../lib/browserNavigationRequest';
import { acknowledgeNavigation, isNavigationPending } from './useBrowserContentBridge';

const isTauri = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;

/** Payload of an `app_navigate` frame (daemon WS bus and cross-window Tauri event). */
export type NavigatePayload = {
  tool_type?: string;
  panel_type?: string;
  section?: string;
  state?: { project_id?: string; person?: string; entity_uuid?: string };
  reason?: string;
};

/** Payload of a `project_launch` frame (daemon WS bus and cross-window Tauri event). */
type LaunchPayload = {
  root_path?: string;
  label?: string;
  command?: string | null;
  reason?: string;
  /** S1/S2 (#427/#428): loop session id (`sup-<uuid>`) of a SUPERVISED
   *  stream-json launch. Threaded through to `spawn_pty_session` so the
   *  Tauri PTY reader tees output to the daemon's gate parser. */
  supervised_session_id?: string | null;
};

/**
 * Agent-driven app_action: act WITHIN a surface (not just navigate to it).
 * Mirrors the daemon's app_conductor ACTION_CATALOG — surface/action pairs are
 * validated daemon-side before emit, so this only maps known pairs to the store
 * actions that already back the human buttons. Reads live state imperatively via
 * getState() so the WebSocket callback never goes stale.
 */
function dispatchAppAction(
  payload: { surface?: string; action?: string; reason?: string },
  theme: ReturnType<typeof useTheme>['theme'],
) {
  const { surface, action } = payload ?? {};
  if (!surface || !action) return;
  const s = useCommandCenter.getState();

  if (surface === 'record') {
    if (action !== 'open') return;
    requestRecordOpen();
  } else if (surface === 'chat') {
    if (action === 'open') s.openChatDock();
    else if (action === 'close') s.closeChatDock();
    else if (action === 'detach') {
      s.closeChatDock();
      if (isTauri) createChatWindow(theme).catch(() => { /* keep dock closed; user can reopen */ });
    }
  } else if (surface === 'build') {
    // Acting on a Build pane only makes sense with the Build tab visible.
    navigateToTool('build');
    const st = useCommandCenter.getState();
    if (action === 'hide_browser' && !st.buildBrowserHidden) st.toggleBuildBrowser();
    else if (action === 'show_browser' && st.buildBrowserHidden) st.toggleBuildBrowser();
    else if (action === 'hide_terminal' && !st.buildTerminalHidden) st.toggleBuildTerminal();
    else if (action === 'show_terminal' && st.buildTerminalHidden) st.toggleBuildTerminal();
  }

  if (payload?.reason) showNavigationCue(payload.reason);
}

/**
 * Agent-driven open_item: the last mile past a tab — open a SPECIFIC item by id.
 * Mirrors the daemon's app_conductor ITEM_CATALOG 1:1 (kind is validated
 * daemon-side before emit), so this only maps known kinds to the store seams
 * that already back the human buttons (goal → openGoalDetail, grow →
 * growProject). Both seams self-navigate to their surface, so no extra nav here.
 * Reads live state imperatively via getState() so the WS callback never goes stale.
 *
 * Exported for wiring tests. Keep the handled kinds in lockstep with the Rust
 * ITEM_CATALOG (app_conductor.rs) — a kind on one side but not the other is a
 * silently-dropped event.
 */
export function dispatchOpenItem(payload: {
  kind?: string;
  project_id?: string;
  card_id?: string;
  reason?: string;
}) {
  const { kind, project_id, card_id } = payload ?? {};
  if (!kind || !project_id) return;
  const s = useCommandCenter.getState();

  if (kind === 'goal') {
    // Goal-detail modal needs both ids; a goal without its card_id is unopenable
    // (the daemon rejects this too, but guard the direct/cross-window path).
    if (!card_id) return;
    s.openGoalDetail(project_id, card_id);
  } else if (kind === 'card') {
    if (!card_id) return;
    s.openCardOnBoard(project_id, card_id);
  } else if (kind === 'grow') {
    s.growProject(project_id);
  } else {
    return; // unknown kind — drop rather than guess
  }

  if (payload?.reason) showNavigationCue(payload.reason);
}

/** Agent-driven clipboard write from a text-chat turn (voice uses `/voice`). */
function dispatchClipboard(payload: { text?: string; reason?: string }) {
  const text = payload?.text ?? '';
  if (!text) return;
  void copyText(text).then((ok) => {
    if (ok && payload?.reason) showNavigationCue(payload.reason);
  });
}

// Tool types that a workspace layout can host — the ONLY set the tool-host
// branch below searches. Overlay-only surfaces (inbox, sessions, trace) are
// deliberately absent: no seeded workspace hosts them, so their catalog entry
// carries panel_type:'overlay' and they route through the overlay branch
// (setActivePanel) instead. Listing 'trace' here made navigate_app("Trace")
// fall into the tool-host search, which no-ops because nothing hosts it.
const VALID_TOOL_TYPES = new Set<string>([
  'chat', 'skills', 'world', 'terminal', 'browser', 'memory', 'dashboard', 'build', 'automate', 'projects', 'people', 'grow', 'finance',
]);

/** Legacy Console overlay tool_types → the Settings section that replaced
 *  each (2026-08 Console consolidation). Governance's flagship view was
 *  Spend; its other panels merged into Sovereignty / Models / Autonomy. */
const LEGACY_OVERLAY_SECTIONS: Record<string, string> = {
  sessions: 'sessions',
  inbox: 'inbox',
  trace: 'activity',
  governance: 'spend',
};

/** Route a live intent. Returning true means queued locally, not rendered/acknowledged. */
export function dispatchNavigate(payload: NavigatePayload): boolean {
  const { tool_type, panel_type, section, state, reason } = payload ?? {};
  if (!tool_type) return false;
  const s = useCommandCenter.getState();
  if (panel_type === 'overlay') {
    if (tool_type === 'meetings' && section) return false;
    const legacySection = LEGACY_OVERLAY_SECTIONS[tool_type];
    const target = section ?? legacySection;
    const targetPanel = legacySection || (tool_type === 'settings' && target)
      ? panelForSection(target) : tool_type as ActivePanel;
    if (target) s.setPendingSettingsSection(target);
    s.dismissInAppBrowser();
    if (targetPanel === 'meetings') s.closeMeeting();
    s.setActivePanel(targetPanel);
    const observed = useCommandCenter.getState();
    if (observed.activePanel !== targetPanel || (target && observed.pendingSettingsSection !== target)) return false;
  } else if (VALID_TOOL_TYPES.has(tool_type)) {
    // Reject unsupported sections before changing views. A navigation ACK is
    // only valid when the requested target has a concrete state recipient.
    if (section && tool_type === 'projects' &&
      (!state?.project_id || !(PROJECT_SECTIONS as readonly string[]).includes(section))) return false;
    if (section && tool_type === 'world' && !(WORLD_PLACE_IDS as readonly string[]).includes(section)) return false;
    if (section && tool_type === 'dashboard' && !isHomeSection(section)) return false;
    if (section && tool_type === 'automate' && !(AUTOMATE_AREAS as readonly string[]).includes(section)) return false;
    if (section && tool_type === 'finance' && !(FINANCE_AREAS as readonly string[]).includes(section)) return false;
    if (section && !['projects', 'world', 'dashboard', 'finance', 'automate'].includes(tool_type)) return false;
    const ws = s.workspaces.find(w => hasToolType(w.layoutJson, tool_type));
    if (!ws) return false;
    if (tool_type !== 'build') s.dismissInAppBrowser();
    s.setActivePanel('chat');
    s.switchWorkspace(ws.id);
    if (tool_type === 'projects' && state?.project_id) {
      s.setPendingProjectNavigation(state.project_id);
      if (section === 'notes') {
        if (!requestProjectNotes(state.project_id)) return false;
      } else if (section && !requestProjectLens(state.project_id, section)) return false;
    }
    if (tool_type === 'world' && section && !requestWorldPlace(section)) return false;
    if (tool_type === 'dashboard' && section && !requestHomeFocus(section)) return false;
    if (tool_type === 'automate' && section && !requestAutomateArea(section)) return false;
    if (tool_type === 'finance' && section && !requestFinanceArea(section)) return false;
    if (tool_type === 'people' && (state?.entity_uuid || state?.person)) {
      s.setPendingPersonNavigation({ entity_uuid: state.entity_uuid, person: state.person });
    }
    const observed = useCommandCenter.getState();
    if (observed.activePanel !== 'chat' || observed.activeWorkspaceId !== ws.id) return false;
    if (tool_type === 'projects' && state?.project_id) {
      if (observed.pendingProjectNavigation !== state.project_id) return false;
      if (section) {
        const req = useAppNavigationRequests.getState().projectLens;
        if (section === 'notes') {
          const notes = useAppNavigationRequests.getState().projectNotes;
          if (req?.projectId !== state.project_id || req.lens !== 'details' || notes?.projectId !== state.project_id) return false;
        } else if (req?.projectId !== state.project_id || req.lens !== section) return false;
      }
    }
    if (tool_type === 'world' && section && useAppNavigationRequests.getState().worldPlace?.placeId !== section) return false;
    if (tool_type === 'dashboard' && section && useAppNavigationRequests.getState().homeFocus?.section !== section) return false;
    if (tool_type === 'automate' && section && useAppNavigationRequests.getState().automateArea?.area !== section) return false;
    if (tool_type === 'finance' && section && useAppNavigationRequests.getState().financeArea?.area !== section) return false;
    if (tool_type === 'people' && (state?.entity_uuid || state?.person)) {
      const pending = observed.pendingPersonNavigation;
      if (pending?.entity_uuid !== state.entity_uuid || pending?.person !== state.person) return false;
    }
  } else return false;
  if (reason) showNavigationCue(reason);
  return true;
}

/**
 * Record a global `/events` frame into the trace buffer (`store.events`) with
 * its real wire type — the ExecutionTrace's global-bus feed. Before this seam
 * the trace's only writer was the chat SSE, so it showed the user's own chat
 * frames while the Trace catalog entry promised the whole running system. The
 * daemon replays its buffer on every (re)connect, so records are deduped by
 * envelope id (first connect lands recent history once; reconnect bursts are
 * dropped). Exported for wiring tests.
 */
export function recordGlobalTraceFrame(frame: unknown): void {
  const rec = globalFrameToRecord(frame);
  if (!rec || !claimTraceEventId(rec.id)) return;
  useCommandCenter.setState(s => ({ events: appendTraceRecord(s.events, rec) }));
}

/**
 * The wire types the /events handler ACTS on (navigate / act-in-surface /
 * open-item / launch-terminal) — every other frame is trace-only. One set, so
 * the replay gate below cannot drift out of sync with the routing.
 */
const ACTION_FRAME_TYPES = new Set([
  'app_navigate', 'app_action', 'app_open_item', 'project_launch', 'app_clipboard', 'browser_navigate_requested',
]);

/**
 * Replay honesty for ACTION frames. The daemon's /events socket replays its
 * whole event buffer (≤1000 frames) on EVERY (re)connect. Without
 * discrimination, a sleep/wake or daemon-restart reconnect re-delivers an
 * hours-old `app_navigate` and the UI yanks the user.
 *
 * Primary discriminator — the SERVER-SIDE replay marker (via the shared
 * {@link frameReplayed} classifier): the daemon stamps `"replayed": true` on
 * every frame it re-delivers from its buffer (full backfill and `resume_from`
 * replays alike; routes/events.rs), which is authoritative and free of the
 * clock-skew caveat. A marked frame is never acted on, full stop.
 *
 * Fallback for UNMARKED frames — the per-CONNECTION epoch over the daemon's
 * own timestamps: a frame stamped before THIS connection opened is history,
 * not a live instruction. The fallback stays load-bearing in two real cases
 * the marker cannot cover: an older daemon that doesn't mark at all, and
 * client-side staleness (a live-sent frame delivered only after a sleep/wake
 * — live at send time, stale by the time this client processes it). This
 * remains the one deliberate departure from worldEvents' once-per-app epoch:
 * the world may still animate never-witnessed work after a reconnect; an
 * action must only fire for a frame emitted while this client was actually
 * connected.
 *
 * Clock-skew caveat (fallback path only, same as worldEvents accepts): server
 * stamp vs client clock, both failure directions bounded by the skew (NTP:
 * sub-second) and benign — a live action inside the first skew-window of a
 * connection is recorded but not acted on; a skew-old action acts, which is
 * indistinguishable from live. Untimestamped unmarked frames count as live
 * (the daemon stamps every event; absence means a test/dev frame).
 *
 * Exported for wiring tests.
 */
export function shouldActOnFrame(event: unknown, connectionEpoch: number): boolean {
  if (!ACTION_FRAME_TYPES.has(wireEventType(event))) return false;
  return !frameReplayed(event, connectionEpoch);
}

/**
 * Route one parsed /events frame: ALWAYS record it into the trace first
 * (deduped by envelope id, and a dispatch throw must not lose the record),
 * then dispatch to a UI action only when {@link shouldActOnFrame} says it is
 * live for this connection — replayed frames are recorded, never acted on.
 * Exported for wiring tests.
 */
export function routeGlobalFrame(
  event: unknown,
  connectionEpoch: number,
  handlers: {
    navigate: (payload: NavigatePayload) => boolean | void;
    acknowledgeNavigation?: (eventId: string, accepted: boolean) => void;
    launch: (payload: LaunchPayload) => void;
    browserNavigate?: (payload: BrowserNavigationPayload) => void;
    theme: ReturnType<typeof useTheme>['theme'];
  },
): void {
  recordGlobalTraceFrame(event);
  // Liveness invalidation rides the same socket: a `*_changed` domain event
  // from another device refreshes the matching surface (replay-gated +
  // debounced inside). Runs before the action gate — these are not
  // ACTION_FRAME_TYPES and must not be dropped by it.
  applyLivenessFrame(event, connectionEpoch);
  if (!shouldActOnFrame(event, connectionEpoch)) return;
  const payload =
    (event && typeof event === 'object'
      ? (event as { payload?: unknown }).payload
      : undefined) ?? {};
  switch (wireEventType(event)) {
    case 'project_launch':
      handlers.launch(payload as LaunchPayload);
      break;
    case 'app_action':
      dispatchAppAction(payload as Parameters<typeof dispatchAppAction>[0], handlers.theme);
      break;
    case 'app_open_item':
      dispatchOpenItem(payload as Parameters<typeof dispatchOpenItem>[0]);
      break;
    case 'app_navigate': {
      const eventId = event && typeof event === 'object' && typeof (event as { id?: unknown }).id === 'string'
        ? (event as { id: string }).id : undefined;
      const accepted = handlers.navigate(payload as NavigatePayload) === true;
      if (eventId) handlers.acknowledgeNavigation?.(eventId, accepted);
      break;
    }
    case 'app_clipboard':
      dispatchClipboard(payload as { text?: string; reason?: string });
      break;
    case 'browser_navigate_requested':
      // An ordinary browser client cannot perform the measured native load.
      // It must not reject the request ahead of the Mac that can.
      if (isTauri || (payload as BrowserNavigationPayload).remote_audit !== true) {
        handlers.browserNavigate?.(payload as BrowserNavigationPayload);
      }
      break;
  }
}

/** One-shot Build recovery seam invoked by each global-events connection. Kept
 * exported so reconnect wiring can be regression-tested without opening a
 * real browser WebSocket in node. */
export function hydrateHarnessOnGlobalConnection(): void {
  void useCommandCenter.getState().hydrateCodingHarness();
}

/**
 * Subscribes to the daemon's global event bus (/events WebSocket).
 * When an AppNavigate event arrives LIVE, navigates the UI to the specified
 * tab; every frame (nav or not, live or replayed) is also mirrored into the
 * trace events buffer with its real type via {@link recordGlobalTraceFrame},
 * so the Execution trace genuinely shows the running system, not just chat
 * frames. Frames from the daemon's replay-on-(re)connect buffer are recorded
 * but never acted on — see {@link shouldActOnFrame}.
 */
export function useAppNavigate() {
  const setPendingTerminalLaunch = useCommandCenter(s => s.setPendingTerminalLaunch);
  const { theme } = useTheme();

  // Keep refs so the WebSocket callback always sees latest state
  const themeRef = useRef(theme);
  themeRef.current = theme;
  const setPendingTerminalLaunchRef = useRef(setPendingTerminalLaunch);
  setPendingTerminalLaunchRef.current = setPendingTerminalLaunch;
  const browserNavigationDispatcherRef = useRef<BrowserNavigationDispatcher | null>(null);
  if (!browserNavigationDispatcherRef.current) {
    browserNavigationDispatcherRef.current = new BrowserNavigationDispatcher({
      now: () => Date.now(),
      isPending: isNavigationPending,
      canShowRemoteAudit: () => {
        const state = useCommandCenter.getState();
        return mayShowMobileRequest(state, document) && !browserHasNavigation(state);
      },
      open: (url, requestId, deadlineUnixMs) =>
        useCommandCenter.getState().openInBrowser(url, requestId, deadlineUnixMs),
      reject: async (requestId, reason) => {
        await acknowledgeNavigation(requestId, { ok: false, error: reason });
      },
    });
  }

  const navigate = dispatchNavigate;
  const navigateRef = useRef(navigate);
  navigateRef.current = navigate;

  // Agent project_launch → open a project-aware terminal in the Build tab.
  // Mirrors the human launch path: switch to the Build workspace, then queue a
  // pending launch that BuildView consumes via its TerminalManager ref
  // (createProjectTab → terminal.rs PTY). The agent never spawns the PTY itself.
  const launch = (payload: LaunchPayload) => {
    const { root_path, label, command, reason, supervised_session_id } = payload ?? {};
    if (!root_path) return;
    if (!navigateToTool('build')) return;
    setPendingTerminalLaunchRef.current({
      rootPath: root_path,
      label: label || root_path,
      command: command ?? undefined,
      supervisedSessionId: supervised_session_id ?? undefined,
    });
    if (reason) showNavigationCue(reason);
  };
  const launchRef = useRef(launch);
  launchRef.current = launch;

  useEffect(() => {
    let ws: WebSocket | null = null;
    let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
    let disposed = false;

    async function connect() {
      if (disposed) return;
      // Daemon token rides the WS query (C1/C2 auth) — await it, then re-check
      // disposal so a token load racing unmount never opens an orphan socket.
      const url = await eventsWsUrl();
      if (disposed) return;
      // Per-connection replay epoch: captured fresh on every (re)connect. The
      // daemon's server-side replay marker is authoritative when present; this
      // epoch is the fallback so unmarked frames — an older daemon's replay
      // burst, or anything emitted while we were disconnected — are recorded
      // but never acted on (see shouldActOnFrame).
      const connectionEpoch = Date.now();
      ws = new WebSocket(url);
      // The global events socket is the reconnect boundary for Build too.
      // Rehydrate the durable active harness projection once per connection;
      // spend frames remain the live path and no polling is introduced.
      hydrateHarnessOnGlobalConnection();

      ws.onmessage = (ev) => {
        try {
          routeGlobalFrame(JSON.parse(ev.data), connectionEpoch, {
            navigate: (p) => navigateRef.current(p),
            acknowledgeNavigation: (eventId, accepted) => {
              if (ws?.readyState === WebSocket.OPEN) {
                ws.send(JSON.stringify({ navigation_ack: { event_id: eventId, accepted } }));
              }
            },
            launch: (p) => launchRef.current(p),
            browserNavigate: (p) => { void browserNavigationDispatcherRef.current?.dispatch(p); },
            theme: themeRef.current,
          });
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

  // Cross-window navigation: the chat webview (a separate window with its own
  // store) can't switch workspaces directly, so its "Open Brain" button emits a
  // global Tauri event that the main window honors via the shared nav logic.
  // No replay gate here — Tauri events are direct user actions delivered once,
  // live by construction; only the daemon WS bus replays a buffer.
  useEffect(() => {
    if (!('__TAURI_INTERNALS__' in window)) return;
    let unlisten: (() => void) | undefined;
    let disposed = false;
    (async () => {
      try {
        const { listen } = await import('@tauri-apps/api/event');
        const stop = await listen<NavigatePayload>(
          'app_navigate',
          (ev) => navigateRef.current(ev.payload ?? {}),
        );
        const stopLaunch = await listen<LaunchPayload>(
          'project_launch',
          (ev) => launchRef.current(ev.payload ?? {}),
        );
        const stopAction = await listen<{ surface?: string; action?: string; reason?: string }>(
          'app_action',
          (ev) => dispatchAppAction(ev.payload ?? {}, themeRef.current),
        );
        const stopOpenItem = await listen<{ kind?: string; project_id?: string; card_id?: string; reason?: string }>(
          'app_open_item',
          (ev) => dispatchOpenItem(ev.payload ?? {}),
        );
        const stopBoth = () => { stop(); stopLaunch(); stopAction(); stopOpenItem(); };
        if (disposed) stopBoth(); else unlisten = stopBoth;
      } catch { /* not in Tauri / event API unavailable */ }
    })();
    return () => { disposed = true; unlisten?.(); };
  }, []);
}

// eslint-disable-next-line @typescript-eslint/no-explicit-any
function hasToolType(node: any, toolType: string): boolean {
  if (node?.type === 'panel') return node.tool === toolType;
  if (node?.type === 'split' && Array.isArray(node.children)) {
    return node.children.some((c: any) => hasToolType(c, toolType));
  }
  return false;
}

/** Briefly flash a navigation indicator. Uses a simple DOM toast. */
function showNavigationCue(reason: string) {
  const el = document.createElement('div');
  el.textContent = reason;
  Object.assign(el.style, {
    position: 'fixed',
    bottom: '24px',
    left: '50%',
    transform: 'translateX(-50%)',
    background: 'rgba(0, 213, 255, 0.15)',
    color: '#00D5FF', // canonical neon accent (tokens NEON_ACCENT, issue #193)
    border: '1px solid #0891B2',
    borderRadius: `${radius.md}px`,
    padding: '8px 16px',
    fontSize: `${textSize.small}px`,
    fontFamily: font.mono,
    zIndex: String(z.highlight),
    transition: `opacity ${duration.slow}ms ${ease.out}`,
    pointerEvents: 'none',
  });
  document.body.appendChild(el);
  setTimeout(() => {
    el.style.opacity = '0';
    setTimeout(() => el.remove(), 300);
  }, 3000);
}
