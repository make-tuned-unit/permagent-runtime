import { useState, useCallback, useRef, useEffect, useImperativeHandle, forwardRef, type CSSProperties } from 'react';
import { FiPlus, FiX, FiTerminal, FiFilePlus, FiExternalLink } from 'react-icons/fi';
import { Terminal } from './Terminal';
import { useTheme } from '../../styles/useTheme';
import { registerDropZone } from '../../lib/native-drag-drop';
import { resolvePtyInjection } from './terminalDrop';
import { font, radius, textSize, alpha } from '../../styles/tokens';
import { Button } from '../common/Button';
import { GlassView } from '../common/GlassView';
import { OnGlassContext } from '../../styles/onGlass';
import { useGlass } from '../common/Glass';
import { CycleTabsButton } from '../build/CycleTabsButton';
import { nextPaneTabId, usePaneTabCycling } from '../build/paneTabCycling';
import {
  TERMINAL_STATE_KEY,
  readStoredState,
  writeStoredState,
  reconcileTabs,
  resolveActiveTabId,
  type PtySessionInfo,
} from './terminalReattach';
import { createClaimSet } from '../../lib/claimSet';
import { useCommandCenter } from '../../lib/store';
import { useWorkspaceVisible } from '../../lib/workspaceVisibility';
import { ProviderModelPicker } from '../settings/ProviderModelPicker';
import {
  CHROME_GEOM,
  CHROME_RADIUS,
  DROP_RADIUS,
  chromeBareVars,
  dangerWash,
} from './terminalChrome';

import { Tooltip } from '../common/Tooltip';
export interface TerminalManagerHandle {
  createProjectTab: (
    cwd: string,
    label: string,
    initialCommand?: string,
    supervisedSessionId?: string,
    extras?: {
      followUpInput?: string;
      growthAction?: { projectId: string; actionId: string };
      /** Second layer of the double-tab defence (see pendingLaunch.ts) — when
       *  present and already claimed by this manager, the tab is not created. */
      launchId?: string;
    },
  ) => void;
  getActiveTab: () => TerminalTab;
  /** Every tab this manager owns — used by a detached pane window to tear
   *  down all of its PTYs when the window is genuinely closed (not redocked). */
  getAllTabs: () => TerminalTab[];
  /** Kill the PTY behind a tab. Detached windows call this on real close so a
   *  closed window does not leave an orphaned shell running. */
  killTab: (sessionId: string) => Promise<void>;
}

export interface TerminalTab {
  id: string;
  label: string;
  sessionId: string | null;
  cwd?: string;
  initialCommand?: string;
  /** S2 (#428): supervised loop session id — makes the spawned PTY tee its
   *  output to the daemon's gate parser. */
  supervisedSessionId?: string;
  followUpInput?: string;
  growthAction?: { projectId: string; actionId: string };
  /** Bumped by reconciliation when this tab's PTY turned out to be dead. The
   *  pane is keyed on it, because `Terminal` sets up (spawn or reattach) once
   *  per mount: clearing `sessionId` under a mounted pane left it blank with
   *  no shell behind it (QA 2026-09-19, the tab restored after an app restart). */
  respawn?: number;
}

/** Only the Permagent interactive harness can accept a cross-provider model
 * command. Other terminal tabs own provider-specific processes. */
export function isPermagentInteractiveHarness(tab: TerminalTab | null | undefined): boolean {
  if (!tab?.sessionId) return false;
  const command = tab.initialCommand?.trim() ?? '';
  // Launches may use the bundled absolute binary path or put harmless global
  // flags before `run`; token presence is more durable than one exact string.
  return /(?:^|\/)permagent(?:\s|$)/.test(command)
    && /(?:^|\s)run(?:\s|$)/.test(command)
    && /(?:^|\s)--recipe(?:=|\s+)permagent-coding(?:\s|$)/.test(command)
    && /(?:^|\s)--interactive(?:\s|$)/.test(command);
}

let tabCounter = 0;

function createTab(cwd?: string): TerminalTab {
  tabCounter++;
  return {
    id: `tab-${Date.now()}-${tabCounter}`,
    label: `Terminal ${tabCounter}`,
    sessionId: null,
    cwd,
  };
}

// ── Module-level state persists across workspace switches (mount/unmount) ──
//
// WHY THIS IS MODULE-LEVEL (do not refactor into React state):
// When the user switches workspaces (e.g., Build → Home → Build), React
// unmounts TerminalManager entirely. If tab state lived only in React
// state, every workspace switch would kill all terminal tabs and spawn
// new PTY sessions — losing scrollback, working directory, running
// processes, and shell history. Module-level vars survive the unmount
// and restore the exact tab state on remount, reconnecting to the
// still-alive PTY sessions on the Tauri backend.
//
// Same pattern used by Browser.tsx for the same reason.
let persistedTabs: TerminalTab[] | null = null;
let persistedActiveTabId: string | null = null;

// Sessions handed to a detached pane window. That window keeps its own copy in
// its own realm, so the docked manager must never adopt one back — two panes
// writing into one PTY is a worse outcome than an orphan.
let detachedSessionIds: string[] = [];

// Second layer of the double-tab defence (see pendingLaunch.ts): BuildView
// claims a launch id first, but if it somehow reached here twice anyway (a
// second manager instance, or a caller bypassing BuildView), this manager
// refuses to open a second tab for an id it has already seen. A DEDICATED
// set — never shared with BuildView's — because both layers must be able to
// claim independently.
const projectTabLaunchClaims = createClaimSet(50);

// ── …and a DURABLE copy, because module-level state is not durable ──────────
//
// The module variables above survive a React unmount. They do not survive
// re-evaluation of the JS realm, and that is what actually happened on
// 2026-08-19: the window was minimised for ten minutes, macOS reclaimed the
// occluded WebContent process, the page came back freshly evaluated, and this
// file's `persistedTabs` was `null` again. The manager then made one empty tab,
// `Terminal` saw no `sessionId` and spawned a new shell at `$HOME`, and a live
// `claude` session — still running, still owned by the app — became reachable
// by nothing. The owner reasonably believed an hour of work was gone.
//
// So the record is mirrored into localStorage, which does survive, and the
// backend is asked what is actually running (`list_pty_sessions`) so anything
// the record still lost can be adopted rather than buried.
function storage(): Storage | null {
  try {
    return typeof localStorage === 'undefined' ? null : localStorage;
  } catch {
    return null;
  }
}

/**
 * Test-only: a genuinely cold start — module cache AND durable record cleared.
 * The durable half matters: leaving it behind would leak one case's tabs into
 * the next, which is precisely the class of confusion this record introduces.
 */
export function __resetTerminalPersistenceForTests() {
  persistedTabs = null;
  persistedActiveTabId = null;
  detachedSessionIds = [];
  projectTabLaunchClaims.reset();
  try {
    storage()?.removeItem(TERMINAL_STATE_KEY);
  } catch {
    /* no storage in this environment */
  }
}

/**
 * Test-only: drop the module-level cache the way a realm re-evaluation does,
 * WITHOUT touching the durable record. This is the shape of the reported bug —
 * the process kept its PTYs, the page forgot their ids.
 */
export function __simulateRealmReloadForTests() {
  persistedTabs = null;
  persistedActiveTabId = null;
}

interface TerminalManagerProps { initialTab?: TerminalTab | null; detached?: boolean }

export const TerminalManager = forwardRef<TerminalManagerHandle, TerminalManagerProps>(function TerminalManager({ initialTab, detached = false }, ref) {
  const { colors } = useTheme();
  // One glass plane for the tab strip (D1/D3). Children use fillHover/fillActive,
  // never a second backdrop-filter (D2). Material via useGlass — never a
  // hand-rolled backdropFilter (D7).
  // R1-M8: the tab strip is a toolbar band — bar tier.
  const chromeGlass = useGlass('bar');
  // Read the durable record ONCE, during the render phase, the same way the
  // module cache is read — a later effect would be too late, because `Terminal`
  // spawns on its own mount.
  const storedRef = useRef<ReturnType<typeof readStoredState> | undefined>(undefined);
  if (storedRef.current === undefined) {
    storedRef.current = detached || initialTab ? null : readStoredState(storage());
  }
  const stored = storedRef.current;

  // A COLD start: neither the module cache nor the durable record knows
  // anything. That is exactly the state a re-evaluated realm comes back in, and
  // the only state in which an unclaimed live PTY means "the UI forgot me".
  // Start with NO tabs so nothing spawns before the backend has been asked; the
  // reconcile effect below fills the pane a tick later. Every other path keeps
  // its tabs immediately, so an ordinary pane toggle is unchanged.
  //
  // Only when there IS a backend to ask. Without the Tauri bridge (a browser
  // preview, a unit test) there is no question to wait for and no PTY to
  // collide with, so deferring would just be an empty pane for no reason.
  const coldRef = useRef<boolean | undefined>(undefined);
  if (coldRef.current === undefined) {
    const hasBridge = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
    coldRef.current = hasBridge && !detached && !initialTab && !persistedTabs && !stored;
  }
  const coldStart = coldRef.current;

  const [tabs, setTabs] = useState<TerminalTab[]>(() => {
    if (initialTab) return [initialTab];
    if (!detached && persistedTabs) return persistedTabs;
    if (stored) return stored.tabs;
    return coldStart ? [] : [createTab()];
  });
  const [activeTabId, setActiveTabId] = useState<string>(() => {
    return (
      initialTab?.id ||
      (!detached ? persistedActiveTabId || stored?.activeTabId : null) ||
      tabs[0]?.id ||
      ''
    );
  });
  const [closingTabId, setClosingTabId] = useState<string | null>(null);
  // Drop-to-CC-terminal (#557): visual state while a file is dragged over the pane.
  const [dropActive, setDropActive] = useState(false);
  // The model selection itself now lives in the store (the user 2026-09-18: put
  // the picker "on the bottom bar with the costs"). What stays here is the
  // part only the terminal can do: knowing WHICH tab is a switchable harness,
  // and reading the CLI's confirmation out of the PTY stream.
  const harnessModelRequest = useCommandCenter(s => s.harnessModelRequest);
  const harnessModelSelections = useCommandCenter(s => s.harnessModelSelections);
  const setHarnessModelSession = useCommandCenter(s => s.setHarnessModelSession);
  const requestHarnessModel = useCommandCenter(s => s.requestHarnessModel);
  const modelOutputTail = useRef<Record<string, string>>({});
  const rootRef = useRef<HTMLDivElement>(null);
  const killPtyRef = useRef<(sessionId: string) => Promise<void>>();

  if (!killPtyRef.current) {
    killPtyRef.current = async (sessionId: string) => {
      try {
        const { invoke } = await import('@tauri-apps/api/core');
        await invoke('kill_pty', { sessionId });
      } catch {
        // ignore
      }
    };
  }

  const activeTabIdRef = useRef(activeTabId);
  activeTabIdRef.current = activeTabId;
  const tabsRef = useRef(tabs);
  tabsRef.current = tabs;
  const activeTab = tabs.find(tab => tab.id === activeTabId) ?? tabs[0] ?? null;
  const canSwitchTerminalModel = isPermagentInteractiveHarness(activeTab);
  const harnessModelSessionId = canSwitchTerminalModel ? activeTab?.sessionId ?? null : null;

  // Publish the switchable session so a picker anywhere in this window — the
  // Build statusline, or this strip when detached — can target it, and so it
  // can honestly report that there is nothing to switch when it is null.
  useEffect(() => {
    setHarnessModelSession(harnessModelSessionId);
    return () => {
      // Clear only what THIS instance published. A pane toggle remounts the
      // manager, and the new instance can register before the old one's
      // cleanup runs (same commit-order hazard as the tab persistence below),
      // so a blind clear would erase a live registration.
      if (useCommandCenter.getState().harnessModelSessionId === harnessModelSessionId) {
        setHarnessModelSession(null);
      }
    };
  }, [harnessModelSessionId, setHarnessModelSession]);

  // Each request opens a fresh listening window on the PTY. Without this the
  // 800-char tail could still hold the PREVIOUS switch's confirmation and
  // match it again, confirming a switch that never happened.
  useEffect(() => {
    if (harnessModelRequest) modelOutputTail.current[harnessModelRequest.sessionId] = '';
  }, [harnessModelRequest]);

  const handleTerminalModelOutput = useCallback((sessionId: string, data: string) => {
    const request = useCommandCenter.getState().harnessModelRequest;
    if (!request || request.sessionId !== sessionId) return;
    const previous = modelOutputTail.current[sessionId] ?? '';
    const plain = `${previous}${data}`
      .replace(/\x1B(?:[@-_][0-?]*[ -/]*[@-~]|\][^\x07]*(?:\x07|\x1B\\))/g, '')
      .slice(-800);
    modelOutputTail.current[sessionId] = plain;
    const confirmation = `Harness model switched for this session only: ${request.provider}/${request.model}.`;
    if (!plain.includes(confirmation)) return;
    useCommandCenter.getState().confirmHarnessModel(sessionId, {
      provider: request.provider,
      model: request.model,
    });
  }, []);

  const cycleTabs = useCallback((backwards = false) => {
    const nextId = nextPaneTabId(
      tabsRef.current.map(tab => tab.id),
      activeTabIdRef.current,
      backwards,
    );
    if (nextId) setActiveTabId(nextId);
  }, []);
  const selectPane = usePaneTabCycling('terminal', rootRef, cycleTabs);

  // Persist state CONTINUOUSLY, not only on unmount. A pane toggle in
  // BuildView remounts this manager in a SINGLE React commit (the Group's key
  // changes), and React runs the NEW instance's useState initializer during
  // the render phase — BEFORE the old instance's cleanup runs in the commit
  // phase. An unmount-only persist therefore handed the new instance stale
  // (or null) state: a fresh single tab over still-live PTYs, with the real
  // tabs only reappearing on the NEXT remount (reported 2026-08-06). Keeping
  // the module vars current on every change makes the initializer read the
  // truth no matter how the remount is scheduled.
  useEffect(() => {
    if (detached) return;
    persistedTabs = tabs;
    persistedActiveTabId = activeTabId;
    // …and durably, so the ids outlive the realm that is holding them.
    // Deliberately skipped while the cold start is still empty: writing `[]`
    // would erase the very record the next reload needs.
    if (tabs.length > 0) {
      writeStoredState(storage(), { tabs, activeTabId, detachedSessionIds });
    }
  }, [tabs, activeTabId, detached]);

  // ── Reconcile against the PTYs that actually exist ────────────────────────
  //
  // Runs once per mount. Two jobs, both of which used to be impossible because
  // nothing could ask the backend anything:
  //
  //   * a tab whose session has exited loses its id, so it gets a working shell
  //     instead of a pane wired to a session that is not there;
  //   * on a cold start, a live session no tab claims is ADOPTED — that is the
  //     session the user was working in, and burying it under a fresh shell is
  //     the reported bug.
  //
  // A FAILED listing changes nothing. Treating "I could not ask" as "nothing is
  // running" would clear every id and respawn every shell.
  useEffect(() => {
    if (detached || !('__TAURI_INTERNALS__' in window)) return;
    let cancelled = false;
    (async () => {
      let live: PtySessionInfo[] = [];
      let listed = false;
      try {
        const { invoke } = await import('@tauri-apps/api/core');
        live = (await invoke('list_pty_sessions')) as PtySessionInfo[];
        listed = Array.isArray(live);
      } catch {
        listed = false;
      }
      if (cancelled) return;
      setTabs(prev => {
        const next = reconcileTabs({
          tabs: prev,
          live: listed ? live : [],
          listed,
          adopt: coldStart,
          detachedSessionIds,
          makeTab: () => createTab(),
        });
        setActiveTabId(id => resolveActiveTabId(next, id || null));
        return next;
      });
    })();
    return () => {
      cancelled = true;
    };
  }, [detached, coldStart]);

  useEffect(() => {
    if (detached || !('__TAURI_INTERNALS__' in window)) return;
    let unlisten: (() => void) | undefined;
    import('@tauri-apps/api/event').then(({ listen }) => listen<{ kind: string; tab: TerminalTab }>('pane_redock', e => {
      if (e.payload.kind !== 'terminal') return;
      const sid = e.payload.tab.sessionId;
      if (sid) detachedSessionIds = detachedSessionIds.filter(id => id !== sid);
      setTabs(prev => [...prev.filter(t => t.id !== e.payload.tab.id), e.payload.tab]);
      setActiveTabId(e.payload.tab.id);
    })).then(fn => { unlisten = fn; });
    return () => unlisten?.();
  }, [detached]);

  // Drop-to-CC-terminal (#557): inject a dropped file's path into the PTY of the
  // active tab's session as if typed — a running Claude Code session then
  // receives the path in its input (no newline; the path is inserted, not
  // submitted). Depends on the scoped drop routing from #550: this zone claims
  // drops over its own bounds at a higher priority than the app-level chat zone.
  const injectPaths = useCallback(async (paths: string[]) => {
    const target = resolvePtyInjection(tabsRef.current, activeTabIdRef.current, paths);
    if (!target) return; // no live session, or nothing to inject
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      await invoke('write_to_pty', { sessionId: target.sessionId, data: target.data });
    } catch (err) {
      console.error('[terminal] drop-to-CC path injection failed:', err);
    }
  }, []);

  useEffect(() => {
    return registerDropZone({
      id: 'build-terminal',
      getElement: () => rootRef.current,
      priority: 10, // win over the window-wide chat fallback (#550)
      onEnter: () => setDropActive(true),
      onLeave: () => setDropActive(false),
      onDrop: (paths) => {
        setDropActive(false);
        void injectPaths(paths);
      },
    });
  }, [injectPaths]);

  const handleNewTab = useCallback(() => {
    const tab = createTab();
    setTabs(prev => [...prev, tab]);
    setActiveTabId(tab.id);
  }, []);

  // The close affordance is its own real, sibling `<button>` (not nested
  // inside the tab's own control) — it stops its own propagation, so
  // nothing here needs a mouse event to do it too.
  const handleCloseTab = useCallback((tabId: string) => {
    setClosingTabId(prev => {
      if (prev === tabId) {
        setTabs(prevTabs => {
          const tab = prevTabs.find(t => t.id === tabId);
          if (tab?.sessionId) {
            killPtyRef.current?.(tab.sessionId);
          }
          const next = prevTabs.filter(t => t.id !== tabId);
          if (next.length === 0) {
            const newTab = createTab();
            setActiveTabId(newTab.id);
            return [newTab];
          }
          if (tabId === activeTabIdRef.current) {
            const idx = prevTabs.findIndex(t => t.id === tabId);
            const nextActive = next[Math.min(idx, next.length - 1)];
            setActiveTabId(nextActive.id);
          }
          return next;
        });
        return null;
      }
      setTimeout(() => setClosingTabId(p => p === tabId ? null : p), 2000);
      return tabId;
    });
  }, []);

  const handleSessionSpawned = useCallback((tabId: string, sessionId: string) => {
    setTabs(prev =>
      prev.map(t => t.id === tabId ? { ...t, sessionId } : t)
    );
  }, []);

  const handleTitleChange = useCallback((tabId: string, title: string) => {
    setTabs(prev => {
      let label = title.trim();
      const pathMatch = label.match(/[~\/]([^:]+)$/);
      if (pathMatch) {
        // Title contains a path — extract last segment as folder name
        const segments = pathMatch[1].split('/').filter(Boolean);
        label = segments[segments.length - 1] || label;
      } else if (label === 'zsh' || label === 'bash' || label === 'sh' || !label) {
        // Shell name — only use if tab has no label yet
        const tab = prev.find(t => t.id === tabId);
        if (tab && tab.cwd) return prev;
        label = 'Terminal';
      } else {
        // Process names like "Claude Code" — don't overwrite
        return prev;
      }
      return prev.map(t => t.id === tabId ? { ...t, label } : t);
    });
  }, []);

  const handleCwdChange = useCallback((tabId: string, cwdPath: string) => {
    // cwdPath is like "/Users/you/dev/Canon" — extract last segment
    const segments = cwdPath.split('/').filter(Boolean);
    const folder = segments[segments.length - 1] || 'Terminal';
    setTabs(prev =>
      prev.map(t => t.id === tabId ? { ...t, label: folder, cwd: cwdPath } : t)
    );
  }, []);

  const createProjectTab = useCallback((
    cwd: string,
    label: string,
    initialCommand?: string,
    supervisedSessionId?: string,
    extras?: {
      followUpInput?: string;
      growthAction?: { projectId: string; actionId: string };
      launchId?: string;
    },
  ) => {
    // Second-layer guard (see pendingLaunch.ts) — BuildView already claims
    // the id before calling here; this refuses a duplicate call for the same
    // id regardless of how it arrived.
    if (extras?.launchId && !projectTabLaunchClaims.claim(extras.launchId)) return;
    const tab: TerminalTab = {
      ...createTab(cwd),
      label,
      initialCommand,
      supervisedSessionId,
      followUpInput: extras?.followUpInput,
      growthAction: extras?.growthAction,
    };
    setTabs(prev => [...prev, tab]);
    setActiveTabId(tab.id);
  }, []);

  useImperativeHandle(ref, () => ({
    createProjectTab,
    getActiveTab: () => tabsRef.current.find(t => t.id === activeTabIdRef.current) || tabsRef.current[0],
    getAllTabs: () => tabsRef.current,
    killTab: async (sessionId: string) => { await killPtyRef.current?.(sessionId); },
  }), [createProjectTab]);

  // Returns whether the pop-out actually happened: this is a `Button` onClick,
  // and the primitive ticks on a resolved promise unless it resolves `false`.
  // The catch below swallows its own error, so without this a failed pop-out
  // would confirm itself.
  const popOutActive = useCallback(async () => {
    const tab = tabsRef.current.find(t => t.id === activeTabIdRef.current);
    if (!tab || detached) return false;
    try {
      const { createPaneWindow } = await import('../../lib/paneWindows');
      await createPaneWindow('terminal', tab);
      // The pane window owns this session now. Remember that, or a cold start
      // here would adopt it back and wire two panes to one PTY.
      if (tab.sessionId && !detachedSessionIds.includes(tab.sessionId)) {
        detachedSessionIds = [...detachedSessionIds, tab.sessionId];
      }
      setTabs(prev => {
        const next = prev.filter(t => t.id !== tab.id);
        if (next.length) { setActiveTabId(next[0].id); return next; }
        const replacement = createTab();
        setActiveTabId(replacement.id);
        return [replacement];
      });
      return true;
    } catch (err) { console.error('[terminal] pop-out failed:', err); return false; }
  }, [detached]);

  const workspaceVisible = useWorkspaceVisible();
  useEffect(() => {
    if (!workspaceVisible) return;
    const handler = (e: KeyboardEvent) => {
      if (!detached && !rootRef.current?.contains(document.activeElement)) return;
      if (e.metaKey || e.ctrlKey) {
        if (e.key === 't') {
          e.preventDefault();
          handleNewTab();
        } else if (e.key === 'w') {
          e.preventDefault();
          handleCloseTab(activeTabIdRef.current);
        }
      }
    };
    window.addEventListener('keydown', handler);
    return () => window.removeEventListener('keydown', handler);
  }, [workspaceVisible, detached, handleNewTab, handleCloseTab]);

  /** Trailing glyphs: ink only on the shared glass plane (D2/D3). */
  const railIcon = (hover: string, padX: number): CSSProperties => ({
    ...chromeBareVars(colors, {
      fg: colors.textMuted,
      fgHover: hover,
      pad: `${CHROME_GEOM.railPadY}px ${padX}px`,
      radiusPx: 0,
    }),
    '--pa-btn-bg-hover': 'transparent',
    '--pa-btn-bg-active': 'transparent',
  } as CSSProperties);

  return (
    <GlassView ref={rootRef} onFocusCapture={selectPane} className="relative flex h-full flex-col">
      {/* Drop-to-CC-terminal overlay (#557): shown while a file is dragged over
          the pane. pointer-events-none so it never intercepts the native drop.
          Opaque elevated veil over content — not a second glass plane (D2). */}
      {dropActive && (
        <div
          className="absolute inset-0 z-40 flex flex-col items-center justify-center pointer-events-none"
          style={{
            margin: CHROME_GEOM.dropMargin,
            borderRadius: DROP_RADIUS,
            backgroundColor: colors.bg,
            opacity: 0.93,
            border: `2px dashed ${alpha(colors.cyan, 0.502)}`,
          }}
        >
          <FiFilePlus size={32} className="mb-2" style={{ color: alpha(colors.accentText, 0.6) }} />
          <span className="text-sm" style={{ fontFamily: font.mono, color: alpha(colors.accentText, 0.8) }}>
            Drop to add file path to the terminal
          </span>
        </div>
      )}
      {/* Tab strip — ONE glass plane (D1/D3). Hard scroll edge on the overflow
          strip (D11), not a soft mask. Geometry frozen in CHROME_GEOM so the
          PTY leftover under this row cannot drift. */}
      <div
        className="flex items-center"
        style={{
          ...chromeGlass,
          borderRadius: CHROME_RADIUS,
          borderBottom: `1px solid ${colors.border}`,
        }}
      >
        <div className="flex flex-1 items-center overflow-x-auto">
          {tabs.map(tab => {
            const isActive = tab.id === activeTabId;
            return (
            // Selection and removal are separate sibling buttons.
            <div
                key={tab.id}
                className="pa-btn group shrink-0"
                style={{
                  ...chromeBareVars(colors, {
                    bg: isActive ? colors.fillSubtle : 'transparent',
                    fg: isActive ? colors.cyan : colors.textMuted,
                    fgHover: isActive ? colors.cyan : colors.text,
                    pad: `${CHROME_GEOM.tabPadY}px ${CHROME_GEOM.tabPadX}px`,
                    radiusPx: 0,
                  }),
                  // Active tab keeps its resting fill on hover/press — the fill
                  // ladder only lifts inactive tabs (D10 on glass).
                  ...(isActive
                    ? {
                        '--pa-btn-bg-hover': colors.fillSubtle,
                        '--pa-btn-bg-active': colors.fillSubtle,
                      }
                    : null),
                  // `.pa-btn` carries a border on all four edges; a tab has one
                  // only on its right. Widths here, colour still from the vars
                  // above, so the hover rule keeps working.
                  borderWidth: '0 1px 0 0',
                  borderColor: colors.border,
                  fontFamily: font.mono,
                  fontSize: textSize.micro,
                  gap: CHROME_GEOM.tabGap,
                } as CSSProperties}
              >
                <Button size="legacy" colors={colors} variant="bare" aria-label={`Switch to terminal tab: ${tab.label}`} onClick={() => setActiveTabId(tab.id)} style={{ ...chromeBareVars(colors, { pad: '0', radiusPx: 0 }), gap: CHROME_GEOM.tabGap, minWidth: 0 }}>
                <FiTerminal size={11} />
                <span className="truncate max-w-[140px]">{tab.label}</span>
                </Button>
                <Button size="legacy"
                  colors={colors}
                  variant="bare"
                  type="button"
                  aria-label={`Close terminal tab: ${tab.label}`}
                  onClick={(e) => { e.stopPropagation(); handleCloseTab(tab.id); }}
                  className={`ml-1 ${closingTabId === tab.id ? '' : 'opacity-0 group-hover:opacity-100 focus-visible:opacity-100'}`}
                  style={{
                    '--pa-btn-pad': '2px',
                    '--pa-btn-radius': `${radius.xs}px`,
                    '--pa-btn-bg': closingTabId === tab.id ? dangerWash(colors) : 'transparent',
                    '--pa-btn-fg': closingTabId === tab.id ? colors.danger : colors.textMuted,
                    '--pa-btn-bg-hover': closingTabId === tab.id ? dangerWash(colors) : colors.fillHover,
                  } as CSSProperties}
                >
                  <FiX size={10} />
                </Button>
              </div>
            );
          })}
        </div>
        <CycleTabsButton pane="terminal" onCycle={() => cycleTabs()} />
        {/* The user 2026-09-18: "It would make sense for it to be on the bottom
            bar with the costs." In the docked Build tab the picker now lives
            on CostStatusline, beside the money it spends, so this strip does
            not render a second one — one concept, one place. A DETACHED pane
            window is its own realm with no statusline in it, so it keeps the
            picker here rather than losing model switching entirely. The two
            are never on screen at once, and both read and write the same
            store selection, so they cannot disagree. */}
        {detached && canSwitchTerminalModel && harnessModelSessionId && (
          <div className="flex items-center gap-1 px-1" data-testid="terminal-model-control">
            <div style={{ width: 220, maxWidth: '35vw' }}>
              <ProviderModelPicker
                value={harnessModelSelections[harnessModelSessionId] ?? { provider: null, model: null }}
                onChange={(value) => { void requestHarnessModel(value); }}
                compact
                aria-label="Choose terminal provider and model"
              />
            </div>
            {harnessModelRequest?.sessionId === harnessModelSessionId && (
              <span aria-live="polite" style={{ color: colors.textDim, fontFamily: font.mono, fontSize: textSize.micro, whiteSpace: 'nowrap' }}>
                requested {harnessModelRequest.provider}/{harnessModelRequest.model}
              </span>
            )}
          </div>
        )}
        {!detached && (
          <Tooltip content="Pop out active terminal">
            <Button size="legacy"
              colors={colors}
              variant="bare"
              onClick={popOutActive}
              aria-label="Pop out active terminal"
              style={railIcon(colors.cyan, CHROME_GEOM.popOutPadX)}
            >
              <FiExternalLink size={13} />
            </Button>
          </Tooltip>
        )}
        <Tooltip content="New terminal (Cmd+T)">
          <Button size="legacy"
            colors={colors}
            variant="bare"
            onClick={handleNewTab}
            aria-label="New terminal"
            style={railIcon(colors.cyan, CHROME_GEOM.newTabPadX)}
          >
            <FiPlus size={13} />
          </Button>
        </Tooltip>
      </div>

      {/* PTY content layer — opaque theme bg; never glass (D1). Absolute
          children + flex-1 leftover are the rect fitVisibleTerminal measures;
          do not pad this wrapper. */}
      <OnGlassContext.Provider value={false}>
      <div className="flex-1 min-h-0 relative" style={{ backgroundColor: colors.bg }}>
        {tabs.map(tab => (
          <div
            key={`${tab.id}:${tab.respawn ?? 0}`}
            className="absolute inset-0"
            style={{ display: tab.id === activeTabId ? 'block' : 'none' }}
          >
            <Terminal
              sessionId={tab.sessionId}
              onSessionSpawned={(sid) => handleSessionSpawned(tab.id, sid)}
              onTitleChange={(title) => handleTitleChange(tab.id, title)}
              onCwdChange={(cwd) => handleCwdChange(tab.id, cwd)}
              onPtyData={(data) => tab.sessionId && handleTerminalModelOutput(tab.sessionId, data)}
              cwd={tab.cwd}
              initialCommand={tab.initialCommand}
              supervisedSessionId={tab.supervisedSessionId}
              followUpInput={tab.followUpInput}
              onFollowUpSettled={() => setTabs(prev => prev.map(t => (
                t.id === tab.id ? { ...t, followUpInput: undefined } : t
              )))}
              growthAction={tab.growthAction}
              isVisible={tab.id === activeTabId}
            />
          </div>
        ))}
      </div>
      </OnGlassContext.Provider>
    </GlassView>
  );
});
