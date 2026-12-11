/**
 * Call-detection screens (node D1c). The SHIPPED surfaces over the real Decider and store, fed by seeded
 * facts instead of the shell: the bookmarks slot with the real `BookmarksBar` under it, the rail block, the
 * dot, the calendar's line under the real Record row, the live panel's two hints, Start pre-filled, and the
 * Settings rows. Nothing is drawn by hand except the page behind and the browser's URL row.
 * Ids are prefixed `d1-`.
 */
import { useEffect, useState, type CSSProperties, type ReactNode } from 'react';
import { FiLock, FiRotateCw, FiChevronLeft, FiChevronRight } from 'react-icons/fi';
import { concentric, font, radius, shape, space, textSize, type } from '../src/styles/tokens';
import { useTheme } from '../src/styles/useTheme';
import { useGlass } from '../src/components/common/Glass';
import { useCommandCenter } from '../src/lib/store';
import { BrowserTabs, type BrowserTab } from '../src/components/browser/BrowserTabs';
import { CHROME_GEOM } from '../src/components/browser/browserChrome';
import { BookmarksBar } from '../src/components/browser/BookmarksBar';
import { BookmarksSlot, RailOfferBlock } from '../src/components/voice/CallOfferSurfaces';
import { MeetingRecorder, type DictationSource } from '../src/components/voice/MeetingRecorder';
import { CallOfferSettings } from '../src/components/settings/CallOfferSettings';
import { H1 } from '../src/components/common/H1';
import { resetCallOfferStore, useCallDecision, useCallOfferStore } from '../src/lib/callOfferStore';
import { decide, reduce, type Action, type CalEvent } from '../src/lib/callDecider';
import { REC, Dock, base } from './real';
import { ProjectBackdrop, Shell } from './Shell';
import type { Screen } from './screens';

const MEET = 'https://meet.google.com/abc-defg-hij';
const TABS: BrowserTab[] = [
  { id: 'a', label: 'Standup - Google Meet', webviewId: 'browser-1', url: MEET, loading: false },
  { id: 'b', label: 'Acme renewal quote', webviewId: 'browser-2', url: 'https://docs.example.com/quote', loading: false },
];
const EVENT: CalEvent = {
  id: 'ev-acme', title: 'Acme renewal sync', startMs: 0, endMs: 0, callHost: 'meet.google.com', hasCallLink: true,
  people: [{ name: 'Dana Whitfield', email: 'dana@acme.example' }, { name: 'Priya Raman', email: 'priya@acme.example' }, { name: 'Marcus Lee', email: 'marcus@acme.example' }],
};

interface Scene {
  /** Which tab is in front in the Browser; null = Build is not on screen. */
  front?: 'browser-1' | 'browser-2' | null;
  event?: 'now' | 'soon';
  /** An app (Zoom) on the microphone instead of a tab. */
  app?: boolean;
  seen?: boolean;
  collapsed?: boolean;
  note?: 'declined' | 'never';
  never?: Array<{ kind: 'host' | 'app'; id: string; label: string }>;
  /** A meeting bound to the Meet tab. */
  meeting?: 'call-over' | 'tab-closed' | 'plain';
  /** Nothing is on the microphone. */
  noCall?: boolean;
}

/** Seed the store as if the facts had arrived: every action carries a time in the past, so no wait is needed. */
function seed(sc: Scene): void {
  const now = Date.now();
  const past = now - 10_000;
  resetCallOfferStore({ enabled: true, offerSeen: sc.seen ?? true, never: sc.never ?? [] });
  const actions: Action[] = [
    { type: 'tabMeta', now: past, tabs: TABS.map(t => ({ webviewId: t.webviewId!, url: t.url, title: t.label })) },
    { type: 'env', now: past, env: { buildVisible: sc.front !== null && sc.front !== undefined, activeWebviewId: sc.front ?? null, railOpen: !sc.collapsed, appFrontmost: true } },
  ];
  if (sc.event) actions.push({ type: 'calendar', now: past, events: [{ ...EVENT, startMs: sc.event === 'now' ? now - 20_000 : now + 90_000, endMs: now + 3_600_000 }] });
  if (sc.app) actions.push({ type: 'apps', now: past, apps: [{ bundleId: 'us.zoom.xos', name: 'Zoom', browser: false }] });
  else if (!sc.noCall) actions.push({ type: 'signal', now: past, webviewId: 'browser-1', mic: 'active', cam: 'none', sinceMs: past });
  let s = actions.reduce(reduce, useCallOfferStore.getState().state);
  if (sc.meeting) {
    s = reduce(s, { type: 'bind', now, binding: { kind: 'tab', webviewId: 'browser-1', host: 'meet.google.com' } });
    s = reduce(s, { type: 'env', now, env: { recorderIdle: false } });
    if (sc.meeting === 'call-over') s = reduce(s, { type: 'cleared', now, webviewId: 'browser-1', reason: 'ended' });
    if (sc.meeting === 'tab-closed') {
      s = reduce(s, { type: 'cleared', now, webviewId: 'browser-1', reason: 'closed' });
      s = reduce(s, { type: 'tabClosed', now, webviewId: 'browser-1' });
    }
  }
  if (sc.note) {
    const offer = decide(s, now).offer!;
    // A far-off clock for the note so the shot is not racing its 6 seconds.
    s = reduce(s, { type: 'dismiss', now: now + 1e8, offer });
    if (sc.note === 'never') s = reduce(s, { type: 'never', now: now + 1e8 });
  }
  useCallOfferStore.setState({ state: s, decision: decide(s, now) });
}

/** Seeds once, before the first paint, and again if the scene changes. */
function useSeed(sc: Scene): void {
  useState(() => { seed(sc); return true; });
  // The rail's own facts (wide/narrow, in front) come from Sidebar in the app; here the scene says them.
  useEffect(() => { useCallOfferStore.getState().patchEnv({ railOpen: !sc.collapsed, railFits: true }); }, [sc.collapsed]);
}

// ── The page behind: the Build tab's browser ────────────────────────────────

function UrlRow({ url }: { url: string }) {
  const { colors } = useTheme();
  const nav = (icon: ReactNode) => <span aria-hidden style={{ display: 'inline-flex', padding: CHROME_GEOM.navIconPad, color: colors.textMuted }}>{icon}</span>;
  return (
    <div aria-hidden style={{ display: 'flex', alignItems: 'center', gap: CHROME_GEOM.toolbarGap, padding: `${CHROME_GEOM.toolbarPadY}px ${CHROME_GEOM.toolbarPadX}px`, borderBottom: `1px solid ${colors.border}` }}>
      <div style={{ display: 'flex', gap: CHROME_GEOM.bookmarksGap }}>{nav(<FiChevronLeft size={14} />)}{nav(<FiChevronRight size={14} />)}{nav(<FiRotateCw size={13} />)}</div>
      <div style={{ flex: 1, display: 'flex', alignItems: 'center', gap: space.md, height: 28, padding: `0 ${space.xl}px`, borderRadius: radius.sm, background: colors.inputBg, border: `1px solid ${colors.border}`, fontFamily: font.mono, fontSize: textSize.micro, color: colors.text }}>
        <FiLock size={11} style={{ color: colors.textMuted }} />{url.replace(/^https:\/\//, '')}
      </div>
    </div>
  );
}

function CallPage({ tab }: { tab: BrowserTab }) {
  const { colors } = useTheme();
  const meet = tab.id === 'a';
  const tile = (n: string, w = 1): CSSProperties => ({ flex: w, borderRadius: shape.card, background: colors.surface, border: `1px solid ${colors.border}`, display: 'flex', alignItems: 'flex-end', padding: space.xl, fontSize: textSize.small, color: colors.textMuted, minHeight: 0 });
  return (
    <div aria-hidden style={{ flex: 1, minHeight: 0, background: colors.bg, padding: space.huge, display: 'flex', flexDirection: 'column', gap: space.xxl }}>
      {meet ? (
        <>
          <div style={{ ...type.title, color: colors.text }}>Ready to join?</div>
          <div style={{ display: 'flex', gap: space.xxl, flex: 1, minHeight: 0 }}>
            <div style={tile('You', 2)}>You</div>
            <div style={{ ...tile('', 1), flexDirection: 'column', justifyContent: 'center', alignItems: 'flex-start', gap: space.md, color: colors.text }}>
              <div style={{ ...type.heading }}>Standup</div>
              <div style={{ color: colors.textMuted }}>Dana and 2 others are in this call</div>
            </div>
          </div>
        </>
      ) : (
        <>
          <div style={{ ...type.title, color: colors.text }}>Renewal quote, 12 months</div>
          <div style={{ ...tile('', 1), alignItems: 'flex-start', flexDirection: 'column', gap: space.md }}>
            <span style={{ color: colors.text }}>Reporting add-on: pilot in January</span>
            <span>Seat price unchanged for twelve months</span>
          </div>
        </>
      )}
    </div>
  );
}

/** The Browser's own chrome stack and content, from the shipped parts. `BookmarksBar` reads its (stubbed) list. */
function BuildBrowser({ front }: { front: 'browser-1' | 'browser-2' }) {
  const { colors } = useTheme();
  const chromeGlass = useGlass('bar');
  const callGlyphs = useCallDecision().glyphs;
  const active = TABS.find(t => t.webviewId === front)!;
  return (
    <div style={{ display: 'flex', flexDirection: 'column', flex: 1, minHeight: 0, background: colors.bg }}>
      <div style={{ ...chromeGlass, borderRadius: concentric(radius.glass, radius.glass) }}>
        <BrowserTabs tabs={TABS} activeTabId={active.id} closingTabId={null} onSelectTab={() => {}} onCloseTab={() => {}} onNewTab={() => {}} onCycleTab={() => {}} callGlyphs={callGlyphs} />
        <UrlRow url={active.url} />
        <BookmarksSlot>
          <BookmarksBar currentUrl={active.url} currentTitle={active.label} openTabs={TABS} onNavigate={() => {}} onOpenInNewTab={async () => {}} />
        </BookmarksSlot>
      </div>
      <CallPage tab={active} />
    </div>
  );
}

// ── Scenes ──────────────────────────────────────────────────────────────────

const noop = () => {};
const stable = new Map<string, DictationSource>();
function dictation(key: string, over: Record<string, unknown>): DictationSource {
  if (!stable.has(key)) { const v = base({ ...over }); stable.set(key, (() => v) as unknown as DictationSource); }
  return stable.get(key)!;
}

function Scene({ sc, id, children }: { sc: Scene; id: string; children?: ReactNode }) {
  useSeed(sc);
  useEffect(() => { useCommandCenter.setState({ currentProjectId: 'acme', chatDockOpen: Boolean(sc.meeting) }); }, [sc.meeting]);
  const docked = Boolean(sc.meeting);
  const idleDictation = dictation(`idle-${id}`, { state: 'idle', meetingTitle: '', attendees: [], elapsedSeconds: 0 });
  const liveDictation = dictation(`live-${id}`, { ...REC, meetingTitle: 'Standup', attendees: [] });
  const recorder = <MeetingRecorder open={!sc.collapsed} dictation={docked ? liveDictation : idleDictation} />;
  const content = sc.front ? <BuildBrowser front={sc.front} /> : docked ? null : <ProjectBackdrop />;
  return (
    <Shell at={sc.front ? 'build' : 'projects'} collapsed={sc.collapsed} recordSlot={recorder} aboveRecord={<RailOfferBlock open={!sc.collapsed} />}>
      {docked ? (
        <Dock><div id="meeting-dock-slot" style={{ flex: '0 0 auto' }} /></Dock>
      ) : content}
      {children}
    </Shell>
  );
}

/** Presses Take notes once it is on screen, as the owner would; Start opens, nothing starts. */
function PressTakeNotes({ via }: { via: 'rail' | 'tab' }) {
  useEffect(() => {
    const t = setTimeout(() => {
      const sel = via === 'tab' ? '[data-surface-kind="tab-strip"] .pa-btn--primary' : '[data-surface-kind="rail-block"] .pa-btn--primary';
      document.querySelector<HTMLButtonElement>(sel)?.click();
    }, 350);
    return () => clearTimeout(t);
  }, [via]);
  return null;
}

const S = (name: string, sc: Scene, extra?: ReactNode): Screen => ({ name, render: () => <Scene sc={sc} id={name}>{extra}</Scene> });

export const BUILT_D1: Record<string, Screen> = {
  'd1-tab-offer': S('D1. Offer on the calling tab (first offer ever)', { front: 'browser-1', seen: false }),
  'd1-tab-offer-calendar': S('D1. Offer on the calling tab, named by the calendar', { front: 'browser-1', event: 'now' }),
  'd1-tab-declined': S('D1. Declined note on the strip', { front: 'browser-1', note: 'declined' }),
  'd1-tab-never': S('D1. "Never for" confirmed on the strip', { front: 'browser-1', note: 'never' }),
  'd1-tab-idle': S('D1. Bookmarks row back (no call)', { front: 'browser-2', noCall: true }),
  'd1-rail-block': S('D1. Rail block, call in another tab', { front: 'browser-2' }),
  'd1-rail-block-app': S('D1. Rail block, Zoom', { app: true }),
  'd1-rail-block-declined': S('D1. Rail block, declined note', { app: true, note: 'declined' }),
  'd1-rail-dot': S('D1. Collapsed rail, dot on Record', { app: true, collapsed: true }),
  'd1-calendar-line': S('D1. Calendar line under Record', { event: 'soon', noCall: true }),
  'd1-call-over': S('D1. In the call: the call looks over', { meeting: 'call-over' }),
  'd1-countdown': S('D1. In the call: the call tab was closed', { meeting: 'tab-closed' }),
  'd1-bound-label': S('D1. In the call: bound to a tab (quiet label)', { meeting: 'plain' }),
  'd1-start-rail': S('D1. Start from the rail block, pre-filled', { app: true }, <PressTakeNotes via="rail" />),
  'd1-start-tab': S('D1. Start from the tab strip, pre-filled', { front: 'browser-1', event: 'now' }, <PressTakeNotes via="tab" />),
  'd1-settings': {
    name: 'D1. Settings, Meetings',
    render: () => {
      useState(() => { resetCallOfferStore({ enabled: true, offerSeen: true, never: [{ kind: 'host', id: 'meet.google.com', label: 'meet.google.com' }, { kind: 'app', id: 'us.zoom.xos', label: 'Zoom' }] }); return true; });
      return (
        <Shell at="projects" collapsed={false}>
          <div data-surface="settings" style={{ padding: `${space.huge}px ${space.huge * 2}px`, maxWidth: 760 }}>
            <H1 sub="Defaults that follow you across sessions. Changes saved locally.">Preferences</H1>
            <CallOfferSettings />
          </div>
        </Shell>
      );
    },
  },
};

export { noop };
