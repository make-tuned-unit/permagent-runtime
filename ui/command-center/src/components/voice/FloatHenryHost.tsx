// FloatHenryHost: main window only, beside VoiceHost. Opens and closes the
// floating Henry window for exactly as long as the owner has it open (lib/
// floatHenry getFloatOpen). Focus, window visibility, voice state, presence and
// World never change that. It owns no audio. The widget mirrors VoiceHost's
// live feed (lib/voiceHandoff) and sends commands back, applied here.
//
// Lifecycle: the native window is created on the first open and then only
// hidden and shown, so reopening is instant and nothing reloads the 3D avatar.
import { useEffect, useRef, useState } from 'react';
import { primaryToolType, useCommandCenter } from '../../lib/store';
import { getOpenOnLaunch, launchLandsInWorld } from '../../lib/openOnLaunch';
import {
  FLOAT_LABEL, FLOAT_WINDOW, createFloatWindowController, floatWanted, loadFloatPos, placeFloatWindow, setFloatOpen, useFloatOpen,
} from '../../lib/floatHenry';
import { consumeAnyFloatReady, consumeFloatChat, consumeFloatClose, consumeFloatReady } from '../../lib/voiceHandoff';
import { setFloatActive, useFloatActive, useWorldPanelOpen } from '../../lib/floatHenryState';
import { toast } from '../../lib/notifications';

// Distinguishes a widget created by this host from a stale native label left by
// a crashed/reloaded main webview. The latter must be replaced and re-readied.
let mountedReadyToken: string | null = null;
/** Resolves the close transition's wait early when the owner reopens mid-exit. */
let cancelExit: (() => void) | null = null;
const EXIT_MS = 190;
const SETTLE_MS = 300;
/** Bounded wait for World to report its panel when the owner is landing in World. */
const WORLD_HOLD_MS = 3000;
const isTauri = () => typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;

/** Reveal the (already created) widget: it takes clicks again and plays its enter. */
async function revealWidget(win?: { setIgnoreCursorEvents: (v: boolean) => Promise<void> } | null): Promise<void> {
  const target = win ?? await (await import('@tauri-apps/api/webviewWindow')).WebviewWindow.getByLabel(FLOAT_LABEL);
  // Revealing a window that still ignores the mouse would leave Henry visible
  // but click-through, so a failure here must not reveal: retry once, then fail.
  let failure: unknown;
  for (let attempt = 0; attempt < 2; attempt++) {
    try { await target?.setIgnoreCursorEvents(false); failure = undefined; break; } catch (error) {
      failure = error;
      console.warn('Floating avatar: could not make the window clickable', error);
    }
  }
  if (failure) throw failure;
  const { emit } = await import('@tauri-apps/api/event');
  await emit('henry-float-enter').catch(() => undefined);
}

/** A failed open simply stays closed: un-press the control and tell the owner. */
function failOpen(): void {
  setFloatOpen(false);
  const name = useCommandCenter.getState().agentName?.trim() || 'The assistant';
  toast(`${name} could not open on your desktop`, 'Try the desktop button again in a moment.', undefined, { tone: 'danger', force: true });
}

async function openWidget(stillWanted: () => boolean): Promise<void> {
  const { WebviewWindow } = await import('@tauri-apps/api/webviewWindow');
  const existing = await WebviewWindow.getByLabel(FLOAT_LABEL);
  if (existing) {
    if (mountedReadyToken) {
      // Created earlier in this session: bring it back, no rebuild or reload.
      if (!stillWanted()) return;
      await revealWidget(existing);
      await existing.show();
      return;
    }
    await existing.close().catch(() => undefined);
  }
  const savedPos = loadFloatPos();
  const { getCurrentWindow } = await import('@tauri-apps/api/window');
  const w = getCurrentWindow();
  const { availableMonitors, currentMonitor } = await import('@tauri-apps/api/window');
  const [monitors, activeMonitor, p, s, f] = await Promise.all([
    availableMonitors().catch(() => []), currentMonitor().catch(() => null),
    w.outerPosition(), w.outerSize(), w.scaleFactor(),
  ]);
  // Window builders take logical desktop coordinates. Preserve the old
  // first-open placement near the main window, but clamp it to the active
  // display's work area before creating the hidden, non-activating widget.
  const initialLogical = { x: p.x / f + s.width / f - (FLOAT_WINDOW.width + 40), y: p.y / f + s.height / f - (FLOAT_WINDOW.height + 40) };
  const placement = placeFloatWindow(savedPos, monitors, activeMonitor, FLOAT_WINDOW.width, FLOAT_WINDOW.height, initialLogical);
  const pos = placement ?? initialLogical;
  const readyToken = `${Date.now()}-${Math.random().toString(36).slice(2)}`;
  const win = new WebviewWindow(FLOAT_LABEL, {
    url: `index.html?view=float&readyToken=${encodeURIComponent(readyToken)}`,
    title: useCommandCenter.getState().agentName,
    ...FLOAT_WINDOW,
    // Options take logical desktop points; persisted positions are physical.
    x: pos.x,
    y: pos.y,
  });
  await new Promise<void>((resolve, reject) => {
    void win.once('tauri://created', () => resolve());
    void win.once('tauri://error', e => reject(e.payload));
  });
  // The builder path cannot be trusted with transparency (chrome.rs): clear the
  // NSWindow fill so only Henry's silhouette shows.
  const { invoke } = await import('@tauri-apps/api/core');
  try {
    await invoke('make_window_transparent_cmd', { windowLabel: FLOAT_LABEL });
  } catch (error) {
    await win.close().catch(() => undefined);
    throw error;
  }
  // Until revealed the transparent window must not swallow clicks meant for
  // the apps beneath it.
  await win.setIgnoreCursorEvents(true).catch(() => undefined);
  // Native creation only means a blank webview exists. The widget keeps itself
  // invisible and announces this token once its first frame is drawn (or its
  // fallback is ready), so the owner never sees an empty window.
  const deadline = Date.now() + 8_000;
  while (Date.now() < deadline) {
    if (consumeFloatReady(readyToken)) {
      mountedReadyToken = readyToken;
      // The widget is ready but still invisible. Reveal it only if the owner
      // still wants it now; otherwise it stays unrevealed and the controller's
      // pending close hides the native window, unseen.
      if (stillWanted()) await revealWidget(win);
      return;
    }
    await new Promise(resolve => window.setTimeout(resolve, 75));
  }
  await win.close().catch(() => undefined);
  throw new Error('The floating avatar did not become ready in time');
}

async function closeWidget(): Promise<void> {
  const { WebviewWindow } = await import('@tauri-apps/api/webviewWindow');
  const win = await WebviewWindow.getByLabel(FLOAT_LABEL);
  if (!win) { mountedReadyToken = null; return; }
  // Let the widget perform its opacity/scale exit and pause its render loop,
  // then hide the native window (kept alive for the next open). If the owner
  // reopens during the exit the wait ends early and the window stays up.
  const { emit } = await import('@tauri-apps/api/event');
  await emit('henry-float-exit').catch(() => undefined);
  // A chat request sent just before hiding must not replay on the next show.
  consumeFloatChat();
  const interrupted = await new Promise<boolean>(resolve => {
    const timer = window.setTimeout(() => { cancelExit = null; resolve(false); }, EXIT_MS);
    cancelExit = () => { window.clearTimeout(timer); cancelExit = null; resolve(true); };
  });
  if (interrupted) return;
  await win.hide();
}

async function bringMainForward(): Promise<void> {
  const { getCurrentWindow } = await import('@tauri-apps/api/window');
  const w = getCurrentWindow();
  await w.show();
  await w.unminimize();
  await w.setFocus();
}

export function FloatHenryHost() {
  const controller = useRef<ReturnType<typeof createFloatWindowController> | null>(null);
  if (!controller.current) {
    controller.current = createFloatWindowController({
      open: openWidget, close: closeWidget, active: setFloatActive,
      // A failed open simply stays closed: the control un-presses.
      openFailed: failOpen,
    });
  }

  // Inputs: the owner's choice, and whether World is on screen (World has its
  // own Henry, so the floating one steps aside). Never focus, blur, window
  // visibility, voice state or presence. Browser dev has no native window.
  const open = useFloatOpen();
  const worldPanel = useWorldPanelOpen();
  // Hold the first open until workspaces have loaded, so we know whether the
  // owner lands in World before anything shows (and the avatar never flashes
  // in and out on launch). A short settle lets World report its panel.
  const workspacesLoaded = useCommandCenter(s => s.workspacesLoaded);
  const [settled, setSettled] = useState(false);
  // Landing in World: treat World as open until ForumView/WorldView reports
  // (it fades in later than the first frame), with a bounded fallback.
  const holdForWorld = useRef(false);
  useEffect(() => {
    if (!workspacesLoaded) return;
    // Decided once, from where the app will actually land after the launch
    // preference is applied, not from the stored active workspace.
    const state = useCommandCenter.getState();
    const toolOf = (id: string) => {
      const ws = state.workspaces.find(w => w.id === id);
      return ws ? primaryToolType(ws.layoutJson) : null;
    };
    const lands = launchLandsInWorld(getOpenOnLaunch(), state, toolOf);
    holdForWorld.current = lands;
    const id = window.setTimeout(() => setSettled(true), lands ? WORLD_HOLD_MS : SETTLE_MS);
    return () => window.clearTimeout(id);
  }, [workspacesLoaded]);
  useEffect(() => { if (holdForWorld.current && worldPanel) setSettled(true); }, [worldPanel]);
  const wanted = settled && floatWanted(open, worldPanel);
  const wantedNow = useRef(false);
  wantedNow.current = wanted;
  useEffect(() => {
    if (!isTauri()) return;
    if (wanted) cancelExit?.();
    void controller.current?.setWanted(wanted);
  }, [wanted]);
  useEffect(() => () => { void controller.current?.dispose(); }, []);

  // Commands from the widget: open the chat, or close Henry. The storage event
  // delivers them at once where the webview supports it; the 300 ms poll is
  // the safety net, because WKWebView does not reliably deliver `storage`
  // events across separate windows (lib/voiceHandoff, 2026-07-29).
  const widgetUp = useFloatActive();
  useEffect(() => {
    if (!widgetUp) return;
    const drain = () => {
      // A widget that reloaded (or lost its enter) announces ready again:
      // answer while the avatar is wanted and visible.
      if (consumeAnyFloatReady()) {
        // In the controller's queue so a close can never interleave, and
        // re-checked at run time against what the owner wants now.
        void controller.current?.enqueue(async () => {
          if (!wantedNow.current) return;
          try { await revealWidget(); } catch { failOpen(); }
        });
      }
      if (consumeFloatClose()) setFloatOpen(false);
      if (!consumeFloatChat()) return;
      // Bring Permagent forward to text chat. A FAULTED voice orb is exited
      // first so the composer is not trapped behind it; a healthy live call is
      // left running (the orb is then the surface; click it to end the call).
      // The presence phase is left to World: it alone dispatches `returned`.
      const store = useCommandCenter.getState();
      if (store.voiceConversation?.state === 'error') store.voiceConversation.exit();
      void bringMainForward().catch(() => { /* non-tauri */ });
      store.openChatDock();
    };
    const id = setInterval(drain, 300);
    window.addEventListener('storage', drain);
    return () => { clearInterval(id); window.removeEventListener('storage', drain); };
  }, [widgetUp]);
  return null;
}
