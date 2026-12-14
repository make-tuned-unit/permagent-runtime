// FloatHenryHost: main window only, beside VoiceHost. Opens and closes the
// floating Henry window from the live voice state; it owns no audio. The
// widget mirrors VoiceHost's live feed (lib/voiceHandoff) and sends commands
// back, which are applied here.
import { useEffect, useRef, useState } from 'react';
import { useCommandCenter } from '../../lib/store';
import {
  FLOAT_LABEL, FLOAT_WINDOW, createFloatWindowController, getFloatMode, loadFloatPos, placeFloatWindow, shouldFloat, observesWorldForVoiceSession, setFloatMode, type FloatMode,
} from '../../lib/floatHenry';
import { consumeFloatChat, consumeFloatPin, consumeFloatUnpin, consumeFloatReady } from '../../lib/voiceHandoff';
import { setFloatActive, useWorldSurfaceVisible } from '../../lib/floatHenryState';

// Distinguishes a widget opened by this host from a stale native label left by
// a crashed/reloaded main webview. The latter must be replaced and re-readied.
let mountedReadyToken: string | null = null;

async function openWidget(): Promise<void> {
  const { WebviewWindow } = await import('@tauri-apps/api/webviewWindow');
  const existing = await WebviewWindow.getByLabel(FLOAT_LABEL);
  if (existing) {
    if (mountedReadyToken) return;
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
  // Native creation only means a blank webview exists. Wait for the child to
  // commit its usable avatar/fallback and controls before hiding the in-app orb.
  const deadline = Date.now() + 5_000;
  while (Date.now() < deadline) {
    if (consumeFloatReady(readyToken)) { mountedReadyToken = readyToken; return; }
    await new Promise(resolve => window.setTimeout(resolve, 75));
  }
  await win.close().catch(() => undefined);
  throw new Error('The floating avatar did not become ready in time');
}

async function closeWidget(): Promise<void> {
  const { WebviewWindow } = await import('@tauri-apps/api/webviewWindow');
  const win = await WebviewWindow.getByLabel(FLOAT_LABEL);
  if (win) {
    // Let the widget perform its prescribed opacity/scale exit before native close.
    const { emit } = await import('@tauri-apps/api/event');
    await emit('henry-float-exit').catch(() => undefined);
    await new Promise(resolve => window.setTimeout(resolve, 190));
  }
  try { await win?.close(); } finally { mountedReadyToken = null; }
}

async function bringMainForward(): Promise<void> {
  const { getCurrentWindow } = await import('@tauri-apps/api/window');
  const w = getCurrentWindow();
  await w.show();
  await w.unminimize();
  await w.setFocus();
}

export function FloatHenryHost() {
  const engine = useCommandCenter(s => s.voiceEngine);
  const phase = useCommandCenter(s => s.voicePresence?.phase ?? 'world_seated');
  const worldVisible = useWorldSurfaceVisible();
  const voiceLive = !!engine && (engine.handsFree || !['idle', 'error'].includes(engine.state));
  const worldSession = useRef(false);
  if (!voiceLive) worldSession.current = false;
  else if (observesWorldForVoiceSession(voiceLive, worldVisible)) worldSession.current = true;
  const [hidden, setHidden] = useState(document.visibilityState === 'hidden' || !document.hasFocus());
  const [mode, setMode] = useState<FloatMode>(getFloatMode());
  const enabled = mode !== 'off';
  const controller = useRef<ReturnType<typeof createFloatWindowController> | null>(null);
  if (!controller.current) controller.current = createFloatWindowController({ open: openWidget, close: closeWidget, active: setFloatActive });

  useEffect(() => {
    const onVis = () => setHidden(document.visibilityState === 'hidden' || !document.hasFocus());
    const onFocus = () => setHidden(document.visibilityState === 'hidden' || !document.hasFocus());
    const onStorage = () => setMode(getFloatMode());
    document.addEventListener('visibilitychange', onVis);
    window.addEventListener('focus', onFocus);
    window.addEventListener('blur', onFocus);
    window.addEventListener('permagent-float-setting', onStorage);
    return () => {
      document.removeEventListener('visibilitychange', onVis);
      window.removeEventListener('focus', onFocus);
      window.removeEventListener('blur', onFocus);
      window.removeEventListener('permagent-float-setting', onStorage);
    };
  }, []);

  const want = shouldFloat({ enabled, mode, voiceLive, phase, windowHidden: hidden, worldVisible, worldSession: worldSession.current });
  useEffect(() => {
    void controller.current?.setWanted(want);
  }, [want]);
  useEffect(() => () => {
    void controller.current?.dispose();
  }, []);

  // Commands from the widget: bring Permagent forward (Henry floats back in).
  useEffect(() => {
    const id = setInterval(() => {
      if (consumeFloatPin()) { setFloatMode('pinned'); setMode('pinned'); window.dispatchEvent(new Event('permagent-float-setting')); }
      if (consumeFloatUnpin()) { setFloatMode('voice-only'); setMode('voice-only'); window.dispatchEvent(new Event('permagent-float-setting')); }
      if (!consumeFloatChat()) return;
      // Bring Permagent forward to text chat. A FAULTED voice orb is exited
      // first so the composer is not trapped behind it; a healthy live call is
      // left running (the orb is then the surface; click it to end the call).
      // The presence phase is left to
      // World: it alone dispatches `returned`, so nothing sticks mid-return.
      const store = useCommandCenter.getState();
      if (store.voiceConversation?.state === 'error') store.voiceConversation.exit();
      void bringMainForward().catch(() => { /* non-tauri */ });
      store.openChatDock();
    }, 300);
    return () => clearInterval(id);
  }, []);
  return null;
}
