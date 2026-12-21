import { installCursorLight } from './components/common/cursorLight';
import { VoicePresence } from './components/voice/VoicePresence';
import { installDetailsFallback } from './lib/detailsFallback';
import { Suspense, useEffect, useState, useCallback, useRef } from 'react';
import { useCommandCenter, navigateToTool } from './lib/store';
import { useTheme } from './styles/useTheme';
import { space, textSize } from './styles/tokens';
import { Sidebar } from './components/sidebar/Sidebar';
import { FiMenu } from 'react-icons/fi';
import './components/sidebar/browserNavigation.css';
import { isHistoryTab, type HistoryTabKey } from './components/history/historyTabs';
import { lazyPanel, PanelLoading } from './components/common/lazyPanel';
import { WorkspaceRenderer } from './components/workspaces/WorkspaceRenderer';
import { WorkspaceSaveErrorChip } from './components/workspaces/WorkspaceSaveErrorChip';
import { DetailModal } from './components/common/DetailModal';
import { ErrorBoundary } from './components/common/ErrorBoundary';
import { BootScreen } from './components/splash/BootScreen';
import { ChatLauncher } from './components/chat/ChatLauncher';
import { ChatDock } from './components/chat/ChatDock';
import { VoiceHost } from './components/voice/VoiceHost';
import { FloatHenryHost } from './components/voice/FloatHenryHost';
import { VoiceConfirmCard } from './components/voice/VoiceConfirmCard';
import { NotificationHost } from './components/notifications/NotificationHost';
import { VersionSkewBanner } from './components/version/VersionSkewBanner';
import { StateBlock } from './components/common/StateBlock';
import { useAppNavigate } from './hooks/useAppNavigate';
import { HenryFollowProvider, FollowHenryBar } from './components/dashboard/HenryFollow';
import { applyOpenOnLaunch, getOpenOnLaunch } from './lib/openOnLaunch';
import { useVersionSkew } from './hooks/useVersionSkew';
import { useDictationReadiness } from './lib/dictationReadiness';
import { Button } from './components/common/Button';
import { onRepaintRegain, forceCompositorRepaint } from './lib/repaintOnRegain';
import { clearPageBackgroundForVibrancy, NATIVE_WINDOW_IS_OPAQUE, TITLEBAR_HEIGHT } from './lib/windowChrome';
import { initReduceTransparencyBridge } from './styles/reduceTransparency';
import { initWindowFocusBridge } from './styles/windowFocus';
import { useTextSizeShortcuts } from './hooks/useTextSizeShortcuts';

const WizardShell = lazyPanel(async () => ({ default: (await import('./components/wizard/WizardShell')).WizardShell }));
const GoalDetailModalHost = lazyPanel(async () => ({ default: (await import('./components/goals/GoalDetailModal')).GoalDetailModalHost }));
const PersonDetailModalHost = lazyPanel(async () => ({ default: (await import('./components/projects/PersonDetailModal')).PersonDetailModalHost }));

// A pending or failed editor must not take up space in the main layout.
function RecordEditor({ title, close, children }: { title: string; close: () => void; children: React.ReactNode }) {
  const dialog = (body: React.ReactNode) => <DetailModal title={title} onClose={close}>{body}</DetailModal>;
  return <ErrorBoundary surface={title} wrapError={dialog}>
    <Suspense fallback={dialog(<PanelLoading name={title} />)}>{children}</Suspense>
  </ErrorBoundary>;
}

// Do not import either editor on a normal launch. People owns its own
// detail view when there is no associated project.
function RecordDetails() {
  const goal = useCommandCenter(s => !!s.goalDetail);
  const person = useCommandCenter(s => s.personDetail?.projectId != null);
  return <>
    {goal && <RecordEditor title="Goal details" close={useCommandCenter.getState().closeGoalDetail}>
      <GoalDetailModalHost />
    </RecordEditor>}
    {person && <RecordEditor title="Contact details" close={useCommandCenter.getState().closePersonDetail}>
      <PersonDetailModalHost />
    </RecordEditor>}
  </>;
}

const SettingsView = lazyPanel(async () => ({ default: (await import('./components/settings/SettingsView')).SettingsView }));
const MeetingsView = lazyPanel(async () => ({ default: (await import('./components/meetings/MeetingsView')).MeetingsView }));
const HistoryView = lazyPanel(async () => ({ default: (await import('./components/history/HistoryView')).HistoryView }));
const SkillsPanel = lazyPanel(async () => ({ default: (await import('./components/skills/SkillsPanel')).SkillsPanel }));

// Re-exported: the startup classifier lives with the connect loop's helpers.
export { classifyStartupConfig } from './lib/startupConfig';

function WorkspaceSurface({ id, visible }: { id: string; visible: boolean }) {
  const [visited, setVisited] = useState(visible);
  useEffect(() => {
    if (visible) setVisited(true);
  }, [visible]);

  // A terminal or browser keeps its session after the first visit. Before
  // that visit there is no session to preserve or reason to start its tools.
  if (!visible && !visited) return null;
  return (
    <div className="absolute inset-0" style={{ display: visible ? 'block' : 'none' }}>
      <ErrorBoundary surface="the workspace">
        <WorkspaceRenderer workspaceId={id} visible={visible} />
      </ErrorBoundary>
    </div>
  );
}

export function MainContent() {
  const activePanel = useCommandCenter(s => s.activePanel);
  const activeWorkspaceId = useCommandCenter(s => s.activeWorkspaceId);
  const workspaces = useCommandCenter(s => s.workspaces);
  const workspacesLoaded = useCommandCenter(s => s.workspacesLoaded);
  const workspacesError = useCommandCenter(s => s.workspacesError);
  const loadWorkspaces = useCommandCenter(s => s.loadWorkspaces);

  const showSettings = activePanel === 'settings';
  // Skills Library renders as a labeled overlay so accepting a skill proposal
  // — which sets activePanel:'skills' — lands on a real surface instead of a
  // blank/unchanged screen. Also the target of navigate_app("Skills").
  const showSkills = activePanel === 'skills';
  // History — Sessions, Downloads, Activity, Spend. The old Console overlay
  // was retired into Settings by the 2026-08 ruling because there was nowhere
  // else to put it; #1177 made the four one component, and this is the half
  // that finishes the move: a record of what your agent did is not a setting,
  // and it should not cost a trip through a configuration screen to read one.
  // The segment comes from the deep link's own section key (`pendingSettings
  // Section`), so "Settings → Spend" still opens Spend and not Sessions.
  const showHistory = activePanel === 'history';
  const showMeetings = activePanel === 'meetings';
  const pendingSection = useCommandCenter(s => s.pendingSettingsSection);
  const setPendingSection = useCommandCenter(s => s.setPendingSettingsSection);
  const setActivePanel = useCommandCenter(s => s.setActivePanel);

  // The deep link's segment, consumed ONCE — the same contract SettingsView
  // has always had with `pendingSettingsSection`. Consuming it matters here
  // for a reason that only shows up on the second visit: nothing else clears
  // the key now that History is not a Settings pane, so a stale "spend" would
  // make every later trip to History open on Spend. Holding the segment in
  // state after that is deliberate — coming back to History where you left it
  // is what the Settings pane did, and what a destination should do.
  const [historyTab, setHistoryTab] = useState<HistoryTabKey>('sessions');
  // Motion rule 5: every <details> animates, via CSS where the engine can and via
  // one document listener where it cannot (lib/detailsFallback.ts).
  useEffect(() => installDetailsFallback(), []);
  useEffect(() => {
    if (!showHistory || !isHistoryTab(pendingSection)) return;
    setHistoryTab(pendingSection);
    setPendingSection(null);
  }, [showHistory, pendingSection, setPendingSection]);

  if (!workspacesLoaded) {
    return (
      <div className="flex h-full items-center justify-center text-dark-muted text-xs font-mono">
        Loading workspaces...
      </div>
    );
  }

  if (!activeWorkspaceId && !showSettings && !showSkills && !showHistory && !showMeetings) {
    if (workspacesError) {
      return (
        <StateBlock
          tone="error"
          title="Couldn't load workspaces."
          detail="The daemon did not return the workspace list. This is a connection problem, not an empty workspace list."
          onRetry={() => { void loadWorkspaces(); }}
        />
      );
    }
    return <StateBlock tone="empty" title="No workspaces available" detail="Create a workspace to get started." />;
  }

  return (
    <div className="h-full w-full relative">
      {(showSettings || showSkills || showHistory || showMeetings) && (
        <div className="absolute inset-0 z-10">
          <ErrorBoundary key={activePanel} surface={activePanel}>
            <Suspense fallback={<PanelLoading name={activePanel} />}>
              {showSettings && <SettingsView />}
              {showSkills && <SkillsPanel onClose={() => setActivePanel('chat')} />}
              {showHistory && <HistoryView initialTab={isHistoryTab(pendingSection) ? pendingSection : historyTab} />}
              {showMeetings && <MeetingsView />}
            </Suspense>
          </ErrorBoundary>
        </div>
      )}
      {workspaces.map(ws => (
        <WorkspaceSurface
          key={ws.id}
          id={ws.id}
          visible={!showSettings && !showSkills && !showHistory && !showMeetings && ws.id === activeWorkspaceId}
        />
      ))}
    </div>
  );
}

function BrowserNavigation() {
  const { colors } = useTheme();
  const workspace = useCommandCenter(s => s.workspaces.find(ws => ws.id === s.activeWorkspaceId)?.name);
  const panel = useCommandCenter(s => s.activePanel);
  const [expanded, setExpanded] = useState(false);
  const trigger = useRef<HTMLButtonElement>(null);
  const close = useCallback(() => {
    setExpanded(false);
    if (trigger.current?.offsetParent) trigger.current.focus();
  }, []);
  useEffect(() => {
    // Panels opened through a nested control (for example the meeting library)
    // use the same navigation as workspace buttons.
    setExpanded(false);
  }, [workspace, panel]);
  const section = panel === 'settings' ? 'Settings' : panel === 'history' ? 'History'
    : panel === 'meetings' ? 'Meetings' : panel === 'skills' ? 'Skills' : workspace;
  return (
    <nav aria-label="Workspace navigation" className="pa-browser-navigation"
      data-expanded={expanded}
      onKeyDown={event => { if (expanded && event.key === 'Escape' && !event.defaultPrevented) close(); }}>
      <div className="pa-browser-nav-bar" style={{ color: colors.text, background: colors.surface, borderColor: colors.border }}>
        <Button ref={trigger} colors={colors} size="regular" variant="bare" aria-expanded={expanded}
          aria-controls="browser-workspace-list" onClick={() => setExpanded(value => !value)}>
          <FiMenu aria-hidden="true" /> Navigation
        </Button>
        <span>{section}</span>
      </div>
      <div id="browser-workspace-list" className="pa-browser-nav-list">
        <Sidebar expandedNavigation={expanded} onNavigate={close} />
      </div>
    </nav>
  );
}

function App() {
  const loadWorkspaces = useCommandCenter(s => s.loadWorkspaces);
  const loadSkills = useCommandCenter(s => s.loadSkills);
  const setActivePanel = useCommandCenter(s => s.setActivePanel);
  const activePanel = useCommandCenter(s => s.activePanel);
  const { colors, gradient, density, theme, themePref } = useTheme();

  // One-time native window setup.
  //
  // The `setTitleBarStyle('overlay')` call that used to live here is GONE, and
  // its absence is the fix, not an omission. `titleBarStyle` is now declared in
  // tauri.conf.json alongside `hiddenTitle` and `trafficLightPosition` — the
  // only path that applies a traffic-light position at all while the `unstable`
  // cargo feature is on (A1a spike, see src-tauri/src/chrome.rs). Setting the
  // style from JS mutates the NSWindow's style mask, which rebuilds the frame
  // view and snaps the window controls back to AppKit's (9, 9): the app was
  // asking, once per launch, for exactly the reset the re-inset exists to undo.
  //
  // enable_media_capture_cmd stays: it reaches into the live WKWebView's
  // configuration through a private API and has to happen after mount.
  useEffect(() => {
    if (!('__TAURI_INTERNALS__' in window)) return;
    (async () => {
      try {
        const { invoke } = await import('@tauri-apps/api/core');
        await invoke('enable_media_capture_cmd');
      } catch { /* voice mic capture unavailable — graceful */ }
    })();
  }, []);

  // Clear the page backgrounds so the native sidebar material can show through
  // the rail. Main window, inside Tauri only: a browser tab or an opaque
  // runtime window would show a bare white page instead. See windowChrome.ts.
  useEffect(() => {
    return clearPageBackgroundForVibrancy();
  }, []);

  // Reduce Transparency is read natively (WebKit has no media query for it),
  // and every surface — not only the ones that happen to mount `<Glass>` —
  // has to honour it, so the bridge starts with the app rather than with the
  // first glass surface. Idempotent; `useGlass` still calls it too.
  useEffect(() => { initReduceTransparencyBridge(); }, []);
  // Window focus -> <html data-inactive> (X3): inactive-window styling.
  useEffect(() => initWindowFocusBridge(), []);
  useEffect(() => installCursorLight(), []);
  // ⌘+ / ⌘− / ⌘0: text size (C7). The browser pane keeps the keys for its
  // own page zoom only while focus is in it (M2) — not merely while visible.
  useTextSizeShortcuts(() => Boolean((document.activeElement as Element | null)?.closest?.('[data-browser-pane]')));

  // Colour only — the part that genuinely tracks the theme.
  useEffect(() => {
    if (!('__TAURI_INTERNALS__' in window)) return;
    (async () => {
      try {
        const { getCurrentWindow } = await import('@tauri-apps/api/window');
        const win = getCurrentWindow();
        // `null` hands the decision back to macOS. tao's set_theme sets the
        // APPLICATION-wide NSAppearance, so pinning it to a concrete value
        // under a "System" preference would fight the OS on every light/dark
        // flip instead of following it.
        await win.setTheme(themePref === 'system' ? null : theme === 'silver' ? 'light' : 'dark');
        // The NSWindow's own fill, which shows only in the frames between a
        // resize and the webview repainting it. It is CONDITIONAL on the
        // window being opaque — and since 2026-09-19 it is not (windowChrome.ts
        // `NATIVE_WINDOW_IS_OPAQUE = false`): the main window is transparent
        // with macOS's `sidebar` material behind the rail, a cost A1a measured
        // at ~+6 points of whole-GPU at idle (0.12% -> 6.1%) and the user
        // accepted. This paint would bury that material, so it stays off while
        // the flag is false; the named flag is what keeps the two in step.
        if (NATIVE_WINDOW_IS_OPAQUE) await win.setBackgroundColor(gradient.shell);
      } catch { /* older Tauri or permission not available */ }
    })();
  }, [theme, themePref, gradient.shell]);

  const [phase, setPhase] = useState<'loading' | 'unavailable' | 'wizard' | 'app'>('loading');

  const desktopWindow = '__TAURI_INTERNALS__' in window;
  const dictationReadiness = useDictationReadiness(phase === 'app' && desktopWindow);
  // Transcription only matters when recording; the banner must not nag on every
  // view for the whole session, so it can be dismissed (the Record sheet keeps
  // its own message and retry).
  const [dictationBannerDismissed, setDictationBannerDismissed] = useState(false);

  // Subscribe to AppNavigate events from the agent
  useAppNavigate();

  // Throttle-immune render self-heal (Phase 2.5 S1). On focus/visibility
  // regain, force the shell to repaint so React surfaces that froze under
  // macOS occlusion throttling (sidebar blanks in fullscreen #517) recover
  // immediately instead of waiting for an interaction. Terminals self-heal
  // their own xterm renderer via the same regain hook.
  const shellRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    return onRepaintRegain(() => {
      if (shellRef.current) forceCompositorRepaint(shellRef.current);
    });
  }, []);

  // App↔daemon version-skew detection — only once we're in the running app.
  const versionSkew = useVersionSkew(phase === 'app');

  // BootScreen owns the one connect/retry loop. Stable callbacks: an inline
  // arrow here would restart that loop on every App render.
  const onBootReady = useCallback((route: 'app' | 'wizard') => setPhase(route), []);
  const onBootMalformed = useCallback(() => setPhase('unavailable'), []);

  useEffect(() => {
    if (phase === 'app') {
      loadWorkspaces();
      loadSkills();
    }
  }, [phase, loadWorkspaces, loadSkills]);

  // Reset activePanel from 'settings' when workspace loads
  // so workspaces render by default
  useEffect(() => {
    setActivePanel('chat');
  }, [setActivePanel]);

  // "Open on launch" (Settings → Preferences, LIVE): once workspaces have
  // loaded, land on the user's chosen destination: Home by default,
  // the persisted last workspace on 'last'. Applied exactly once per launch.
  const workspacesLoaded = useCommandCenter(s => s.workspacesLoaded);
  const launchApplied = useRef(false);
  const launchWorkspaces = useCommandCenter(s => s.workspaces);
  const launchActiveId = useCommandCenter(s => s.activeWorkspaceId);
  const switchWorkspace = useCommandCenter(s => s.switchWorkspace);
  useEffect(() => {
    if (phase !== 'app' || !workspacesLoaded || launchApplied.current) return;
    launchApplied.current = true;
    applyOpenOnLaunch(getOpenOnLaunch(), { workspaces: launchWorkspaces, activeWorkspaceId: launchActiveId }, { switchWorkspace, navigateToTool });
  }, [phase, workspacesLoaded, launchWorkspaces, launchActiveId, switchWorkspace]);

  // Cmd+, opens settings (macOS convention)
  useEffect(() => {
    const handler = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key === ',' && !e.defaultPrevented && !e.isComposing
          && !document.querySelector('[aria-modal="true"]')) {
        e.preventDefault();
        setActivePanel(activePanel === 'settings' ? 'chat' : 'settings');
      }
    };
    window.addEventListener('keydown', handler);
    return () => window.removeEventListener('keydown', handler);
  }, [setActivePanel, activePanel]);

  if (phase === 'loading') {
    return <BootScreen onReady={onBootReady} onMalformed={onBootMalformed} />;
  }

  if (phase === 'unavailable') {
    return (
      <div style={{ background: gradient.shell, width: '100vw', height: '100vh', paddingTop: TITLEBAR_HEIGHT }}>
        <StateBlock
          tone="error"
          title="Permagent's settings returned an invalid configuration."
          detail="The background service answered, but its startup configuration was not valid, so setup was not opened over it. This is not a first-run state. Try again, or check ~/.permagent/config.yaml."
          onRetry={() => setPhase('loading')}
        />
      </div>
    );
  }

  if (phase === 'wizard') {
    return <ErrorBoundary surface="setup">
      <Suspense fallback={<PanelLoading name="setup" />}>
        <WizardShell onComplete={() => setPhase('app')} />
      </Suspense>
    </ErrorBoundary>;
  }

  return (
    <div ref={shellRef} className={`flex h-screen density-${density} ${'__TAURI_INTERNALS__' in window ? '' : 'pa-browser-shell'}`} style={{ background: NATIVE_WINDOW_IS_OPAQUE ? gradient.shell : 'transparent' }}>
      {/* THE SILHOUETTE. The rail is the outer flex child and runs the FULL
          height of the window — from under the traffic lights to the bottom
          edge — which is what makes the window read as a Tahoe app rather than
          as a web page with a coloured strip on top. It replaced a 28px band
          that spanned the whole width: that band put a horizontal seam across
          the window at the one place macOS expects a continuous vertical one,
          and it left the rail starting 28px down from a corner the OS had
          already rounded.

          The rail owns the traffic lights' band (Sidebar draws its own drag
          region at the top); the content column below owns the rest of the
          band as a drag region of its own, so the whole titlebar is draggable
          without either side reaching into the other.

          The native browser/terminal webviews need NOTHING here. Their bounds
          come from `getBoundingClientRect()` on their container
          (`Browser.tsx` `syncBounds`), so moving <main> right by the rail's
          width and down by the titlebar's height is subtraction they already
          do — the rect they publish simply arrives correct. That is why this
          change does not touch the bounds pump, which lane R14 is restyling. */}
      {'__TAURI_INTERNALS__' in window ? <Sidebar /> : <BrowserNavigation />}
      {/* THE INSET CANVAS (Liquid Glass facelift, phase 1). Over the native
          material the column is TRANSPARENT and the content sits as a rounded
          plane inset `GLASS_INSET` from the right, top and bottom window edges
          (index.css `.pa-canvas-col` / `.pa-canvas`), so the material frames
          the content instead of hiding behind it. Without `html.native-vibrancy`
          (a phone or a remote browser loading this same bundle) the column
          paints the opaque canvas colour and nothing is inset. The top gutter
          is the drag strip; the 40px band the content used to start below is
          gone while the window is transparent. */}
      <div className="pa-canvas-col flex flex-col flex-1 min-w-0">
        <div className="pa-titlebar-spacer" data-tauri-drag-region />
        <div className="pa-canvas flex flex-col flex-1 min-h-0">
        <HenryFollowProvider enabled={desktopWindow}>
        <VersionSkewBanner skew={versionSkew} />
        <FollowHenryBar />
        {desktopWindow && (dictationReadiness.status === 'unavailable' || dictationReadiness.status === 'error') && !dictationBannerDismissed && (
          <div role="status" className="pa-transcription-notice" style={{ padding: `${space.md}px ${space.xxl}px`, color: colors.text, background: colors.surface, fontSize: textSize.caption, display: 'flex', gap: space.xl, alignItems: 'center' }}>
            <span style={{ flex: 1 }}>{dictationReadiness.message}</span>
            <Button colors={colors} size="regular" onClick={dictationReadiness.retry}>Retry transcription setup</Button>
            <Button colors={colors} size="regular" onClick={() => setDictationBannerDismissed(true)}>Dismiss</Button>
          </div>
        )}
        <div className="flex flex-1 min-h-0">
          <main className="flex-1 min-w-0 overflow-hidden relative">
            <MainContent />
          </main>
          <ChatLauncher />
          <ChatDock />
        </div>
        </HenryFollowProvider>
        </div>
      </div>
      <RecordDetails />
      <NotificationHost />
      <WorkspaceSaveErrorChip />
      {/* Per-window voice engine — survives dock close/detach/view switches. */}
      <VoiceHost />
      <FloatHenryHost />
      <VoicePresence />
      <VoiceConfirmCard />
      <VoiceConversationFallback />
    </div>
  );
}

// The orb lives INSIDE a chat surface — the dock (ChatView) or the detached
// window's mirror — never as a standalone takeover of the whole app.
//
// There used to be a full-window fallback here for "conversation live but no
// chat surface open". It made closing the sidebar explode the orb across the
// entire app, which reads as a bug rather than a feature. Closing the last
// chat surface now ends the conversation (see ChatDock), so this state cannot
// arise and the takeover has nowhere to leak to.
function VoiceConversationFallback() {
  return null;
}


export default App;
