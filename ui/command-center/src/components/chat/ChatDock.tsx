// ChatDock — the right-side sidebar chat (2026-07-11 UX ruling, research-
// validated: dock-first, detach-on-demand — the pattern VS Code/Cursor/Notion
// AI converged on). Chat opens here by default; a detach button promotes it to
// the standalone window (the previous behavior). Small screens get a full-width
// sheet instead of a fixed panel.
//
// Reuses ChatView (the same component the detached window renders), so the two
// modes are the same chat, not two implementations.

import { Suspense, useCallback, useEffect, useRef, useState, type CSSProperties, type PointerEvent as ReactPointerEvent, type KeyboardEvent as ReactKeyboardEvent } from 'react';
import { FiExternalLink, FiVolume2, FiVolumeX, FiX } from 'react-icons/fi';
import { Button } from '../common/Button';
import { hardScrollEdgeSurface, VIEW_HEADER_MIN_HEIGHT, VIEW_HEADER_PADDING_Y } from '../common/ViewHeader';
import { useVoiceSurface } from '../../lib/voiceSurfaces';
import { FloatHenryToggle } from '../voice/FloatHenryToggle';
import { LazyChatView } from './lazyChat';
import { PanelLoading } from '../common/lazyPanel';
import { ErrorBoundary } from '../common/ErrorBoundary';
import { useCommandCenter } from '../../lib/store';
import { useFloatActive } from '../../lib/floatHenryState';
import { createChatWindow } from '../../lib/chatWindow';
import { CHAT_DRAFT_FINAL, CHAT_DRAFT_FINAL_ACK, CHAT_DRAFT_SYNC, applyFinalDraft, decodeDraftFiles, isStaleDraftSync, type DraftFinal, type DraftSync } from '../../lib/chatDraftHandoff';
import { CHAT_SETUP_INTENT_EVENT, receiveChatSetupIntentChange, type ChatSetupIntentChange } from '../../lib/wizardIntent';
import { useTheme } from '../../styles/useTheme';
import { setSpeakReplies, useSpeakReplies } from '../../lib/speakReplies';
import { duration, ease, focusRing, font, radius, space, z, textSize } from '../../styles/tokens';
import { animateSpring, releaseVelocity, rubberBandClamp, type SpringHandle } from '../../lib/motion';

import { Tooltip } from '../common/Tooltip';
import { useForumReducedMotion } from '../world/forum/useForumReducedMotion';
export const CHAT_DOCK_WIDTH = 384;
export const CHAT_DOCK_COMPACT_BELOW = 1200;

/**
 * The dock is draggable between these, and the range is the point.
 *
 * 384 was a fixed number with no way to argue with it: too narrow for a code
 * block, too wide on a 1280px window where it took a third of the screen. The
 * floor is the width below which a message bubble stops being readable; the
 * ceiling is where the dock starts being the app rather than a panel beside it.
 *
 * The ceiling is RELATIVE to the window. It used to be a flat 560px, which on a
 * 2560px window capped the chat at 22% of the screen while the pane beside it
 * sat mostly empty (dagK walk, 2026-09-24). Half the window is where the dock
 * stops being a panel beside the app; 960px is where a transcript stops gaining
 * anything from more width (bubbles hold their own reading measure).
 */
/** The length rule 10's rubber band resists over when the dock is dragged past an end. */
const RUBBER_DIM_PX = 160;
export const CHAT_DOCK_MIN_WIDTH = 320;
export const CHAT_DOCK_MAX_FRACTION = 0.5;
export const CHAT_DOCK_MAX_CEILING = 960;

const WIDTH_KEY = 'permagent-chat-dock-width';

/** Keyboard resize step for the separator (Left/Right arrows). */
const WIDTH_STEP = space.md;

function viewportWidth(): number {
  return typeof window !== 'undefined' && window.innerWidth > 0 ? window.innerWidth : 0;
}

/** The widest the dock may be in a window this wide. Never below the floor, so
 *  a small window still gets a usable (if dominant) dock rather than none. */
export function dockMaxWidth(viewport: number = viewportWidth()): number {
  const relative = viewport > 0 ? Math.round(viewport * CHAT_DOCK_MAX_FRACTION) : CHAT_DOCK_MAX_CEILING;
  return Math.max(CHAT_DOCK_MIN_WIDTH, Math.min(CHAT_DOCK_MAX_CEILING, relative));
}

/** The wide preset the grab edge's double-click toggles to: as wide as this
 *  window allows. */
export function dockWideWidth(viewport: number = viewportWidth()): number {
  return dockMaxWidth(viewport);
}

export function clampDockWidth(px: number, max: number = dockMaxWidth()): number {
  if (!Number.isFinite(px)) return Math.min(CHAT_DOCK_WIDTH, max);
  return Math.min(max, Math.max(CHAT_DOCK_MIN_WIDTH, Math.round(px)));
}

/** The persisted width, clamped to THIS window — a hand-edited or stale value,
 *  or one saved on a bigger display, can't wedge the dock at 40px or push it
 *  past half the window. */
export function readDockWidth(): number {
  try {
    const raw = localStorage.getItem(WIDTH_KEY);
    if (raw === null) return clampDockWidth(CHAT_DOCK_WIDTH);
    return clampDockWidth(Number(raw));
  } catch {
    return clampDockWidth(CHAT_DOCK_WIDTH);
  }
}

function writeDockWidth(px: number) {
  try { localStorage.setItem(WIDTH_KEY, String(px)); } catch { /* private mode */ }
}

const isTauri = () => typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;

export function ChatDock() {
  const { colors } = useTheme();
  const reduceMotion = useForumReducedMotion();
  const [keyboardInput, setKeyboardInput] = useState(false);
  const immediate = reduceMotion || keyboardInput;
  const [compact, setCompact] = useState(() => viewportWidth() < CHAT_DOCK_COMPACT_BELOW);
  const open = useCommandCenter((s) => s.chatDockOpen);
  const closeChatDock = useCommandCenter((s) => s.closeChatDock);
  const chatWindowOpen = useCommandCenter((s) => s.chatWindowOpen);
  const worldConversationActive = useCommandCenter((s) => s.worldConversationActive);
  const voiceConversation = useCommandCenter((s) => s.voiceConversation);
  const floatShown = useFloatActive();
  const finalDraftRevisions = useRef(new Map<string, number>());
  const [narrow, setNarrow] = useState(
    typeof window !== 'undefined' && window.innerWidth < 640,
  );
  // The ceiling follows the window, so it is state, recomputed on resize.
  const [maxWidth, setMaxWidth] = useState(() => dockMaxWidth());

  useEffect(() => {
    const onResize = () => {
      setNarrow(window.innerWidth < 640);
      setCompact(window.innerWidth < CHAT_DOCK_COMPACT_BELOW);
      setMaxWidth(dockMaxWidth());
    };
    window.addEventListener('resize', onResize);
    return () => window.removeEventListener('resize', onResize);
  }, []);

  // Input modality is tracked even while closed, so a keyboard-open has no
  // delayed width reveal. Keyboard resize is immediate for the same reason.
  useEffect(() => {
    const key = () => setKeyboardInput(true);
    const pointer = () => setKeyboardInput(false);
    document.addEventListener('keydown', key, true);
    document.addEventListener('pointerdown', pointer, true);
    return () => { document.removeEventListener('keydown', key, true); document.removeEventListener('pointerdown', pointer, true); };
  }, []);

  useEffect(() => {
    if (!isTauri() || new URLSearchParams(window.location.search).get('view') === 'chat') return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    void import('@tauri-apps/api/event')
      .then(({ listen }) => listen<ChatSetupIntentChange>(CHAT_SETUP_INTENT_EVENT, event => {
        receiveChatSetupIntentChange(event.payload);
      }))
      .then(fn => { if (disposed) fn(); else unlisten = fn; })
      .catch(() => {});
    return () => { disposed = true; unlisten?.(); };
  }, []);

  // The detached webview has its own store. Keep the main window's draft in
  // step so closing the pop-out can restore text and attachments in the dock.
  useEffect(() => {
    if (!isTauri() || new URLSearchParams(window.location.search).get('view') === 'chat') return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    const lastFiles = new Map<string, number>();
    void import('@tauri-apps/api/event').then(({ listen }) => listen<DraftSync>(CHAT_DRAFT_SYNC, event => {
      if (event.payload.source && isStaleDraftSync(event.payload, finalDraftRevisions.current.get(event.payload.source))) return;
      if (event.payload.text !== undefined) useCommandCenter.getState().setChatDraft({ text: event.payload.text });
      if (event.payload.files !== undefined) {
        const { source, fileRevision } = event.payload;
        if (source && fileRevision !== undefined) {
          if (fileRevision <= (lastFiles.get(source) ?? 0)) return;
          lastFiles.set(source, fileRevision);
        }
        try { useCommandCenter.getState().setChatDraft({ files: decodeDraftFiles(event.payload.files) }); } catch { /* keep last valid draft */ }
      }
    })).then(fn => { if (disposed) fn(); else unlisten = fn; }).catch(error => { console.error('draft sync listener failed', error); });
    return () => { disposed = true; unlisten?.(); };
  }, []);

  useEffect(() => {
    if (!isTauri() || new URLSearchParams(window.location.search).get('view') === 'chat') return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    void import('@tauri-apps/api/event').then(({ listen, emitTo }) =>
      listen<DraftFinal>(CHAT_DRAFT_FINAL, event => {
        const payload = event.payload;
        if (!payload || typeof payload.id !== 'string' || typeof payload.source !== 'string') return;
        try {
          applyFinalDraft(payload,
            draft => useCommandCenter.getState().setChatDraft(draft),
            () => useCommandCenter.setState({ chatReturnPending: true }));
          finalDraftRevisions.current.set(payload.source, payload.revision);
          void emitTo('chat', CHAT_DRAFT_FINAL_ACK, { id: payload.id, ok: true }).catch(() => {});
        } catch {
          void emitTo('chat', CHAT_DRAFT_FINAL_ACK, { id: payload.id, ok: false }).catch(() => {});
        }
      }),
    ).then(fn => { if (disposed) fn(); else unlisten = fn; }).catch(error => { console.error('draft final listener failed', error); });
    return () => { disposed = true; unlisten?.(); };
  }, []);

  // ── Width, and the drag that sets it ──
  //
  // The dock's width is not published anywhere and does not need to be: wide,
  // the dock is a flex SIBLING of <main> (App.tsx:311-317), so widening it
  // narrows <main>, which narrows the browser pane's container, which fires the
  // ResizeObserver that Browser.tsx:480 hangs on that container and calls
  // syncBounds. The native webview follows the layout because it is driven by
  // the layout — see the comment at Browser.tsx:401-404, which already relies
  // on exactly this ("the container rect ALREADY excludes it").
  const [preferredWidth, setWidth] = useState(readDockWidth);
  const [dragging, setDragging] = useState(false);
  // Shrinking the window clamps what is DRAWN, not what is remembered: the
  // stored preference is left alone, so growing the window back restores it.
  // Rule 10: while the pointer owns the width it may run past either end and
  // resists (see ResizeEdge); at rest it is always inside [min, max].
  const width = compact ? CHAT_DOCK_MIN_WIDTH
    : dragging ? Math.max(CHAT_DOCK_MIN_WIDTH - RUBBER_DIM_PX, preferredWidth)
    : Math.min(preferredWidth, maxWidth);

  // ── Open/close motion (D9: spring, under 500ms, reduce-motion honored) ──
  //
  // `entered` drives the outer clip width; the INNER panel keeps its full
  // width throughout, so the transcript never reflows during the animation —
  // it slides out from behind a shrinking clip instead of being re-laid-out
  // twenty times in 320ms. `closing` keeps the DOM alive for the exit; the
  // store flag has already flipped, so everything that reacts to
  // `chatDockOpen` (voice teardown, the launcher pill, the meeting panel's
  // dock slot) reacts immediately and only the pixels lag.
  const [entered, setEntered] = useState(false);
  const [closing, setClosing] = useState(false);
  const wasOpen = useRef(false);
  useEffect(() => {
    const was = wasOpen.current;
    wasOpen.current = open;
    if (open) {
      setClosing(false);
      if (was || immediate) { setEntered(true); return; }
      setEntered(false);
      const id = requestAnimationFrame(() => setEntered(true));
      return () => cancelAnimationFrame(id);
    }
    setEntered(false);
    if (!was || immediate) { setClosing(false); return; }
    setClosing(true);
    const t = setTimeout(() => setClosing(false), duration.smooth);
    return () => clearTimeout(t);
  }, [open, immediate]);

  const commitWidth = useCallback((px: number) => {
    const w = clampDockWidth(px, maxWidth);
    setWidth(w);
    writeDockWidth(w);
  }, [maxWidth]);

  // The release spring is OWNED HERE, not by ResizeEdge: that component unmounts
  // when the window drops under 1200 px or the dock closes, and a spring tied to
  // it would be cancelled mid-flight and strand `dragging` and an unclamped width.
  const spring = useRef<SpringHandle | null>(null);
  const grab = useCallback(() => { spring.current?.cancel(); spring.current = null; }, []);
  const settle = useCallback((from: number, target: number, velocity: number) => {
    spring.current?.cancel();
    spring.current = animateSpring(from, target, velocity, (x, done) => {
      setWidth(Math.round(x));
      if (done) { spring.current = null; setDragging(false); commitWidth(target); }
    });
  }, [commitWidth]);
  useEffect(() => () => { spring.current?.cancel(); }, []);

  if (!open && !closing) return null;

  const endVoiceOnClose = !!voiceConversation
    && (voiceConversation.state === 'error' || (!chatWindowOpen && !worldConversationActive && !floatShown));

  // Closing the dock closes the CONVERSATION too — but only when the dock is
  // the LAST chat surface. The popped-out window is also a surface (ChatView
  // already yields to it with the same predicate); killing the conversation
  // while it is open muted voice in the window the user was still using.
  // With the last surface gone there is nowhere honest to show the orb, and
  // leaving the mic hot behind a closed UI is worse than ending cleanly.
  const closeChat = () => {
    const { voiceConversation, chatWindowOpen, worldConversationActive } = useCommandCenter.getState();
    if (voiceConversation?.state === 'error' || (!chatWindowOpen && !worldConversationActive && !floatShown)) {
      voiceConversation?.exit();
    }
    closeChatDock();
    requestAnimationFrame(() => document.querySelector<HTMLButtonElement>('[data-chat-launcher]')?.focus());
  };

  return (
    <div
      data-testid="chat-dock"
      data-compact={compact}
      onKeyDown={e => {
        if (e.key !== 'Escape' || e.defaultPrevented || document.querySelector('[aria-modal="true"], [role="menu"], [role="listbox"]')) return;
        e.preventDefault(); e.stopPropagation(); closeChat();
      }}
      style={{
        // Wide: a real flex sibling of <main>, so the content beside it shrinks
        // instead of being covered. Narrow (<640): a full-width overlay sheet,
        // where there is no room to sit alongside anything.
        ...(narrow
          ? { position: 'fixed' as const, top: 0, right: 0, bottom: 0, width: '100%', zIndex: z.dock }
          : { position: 'relative' as const, width: entered ? width : 0, flexShrink: 0, height: '100%' }),
        overflow: 'hidden',
        // A width transition IS a layout animation, so it is deliberately the
        // only one, it is off while the pointer owns the width, and it is off
        // entirely under Reduce Motion.
        transition: dragging || immediate
          ? 'none'
          : narrow
            ? `transform ${duration.smooth}ms ${ease.smooth}`
            : `width ${duration.smooth}ms ${ease.smooth}`,
        ...(narrow ? { transform: entered ? 'translateX(0)' : 'translateX(100%)' } : null),
      }}
    >
      <div
        className="pa-chat-dock"
        style={{
          position: 'relative',
          width: narrow ? '100%' : width,
          height: '100%',
          display: 'flex',
          flexDirection: 'column',
          // Opaque, and the blur is gone rather than made real (D1). The dock is
          // a content pane, not floating chrome: wide, it is a flex sibling of
          // <main> that SHRINKS the content beside it, so there is nothing
          // behind it to refract; narrow, it is a full-width sheet, and a
          // surface that covers the screen is the most opaque case there is.
          // What it contains — a transcript of message bubbles — is content by
          // Apple's own list.
          background: colors.surface,
          // A neutral hairline, not the cyan `borderHi`: this edge separates two
          // panes, and a tinted line on a non-action is decoration standing in
          // for hierarchy (D13) as well as a second tint competing with the
          // one action allowed to carry one (D8).
          borderLeft: `1px solid ${colors.border}`,
          // Wide, the dock floats over nothing — it takes its own column, so a
          // drop shadow would be elevation with nothing to be elevated above
          // (D13). Narrow, it really is a sheet over the content, and there the
          // theme's own floating elevation is the honest answer.
          ...(narrow ? { boxShadow: colors.elevationFloating } : null),
        }}
      >
        <DockVoiceSurface />
        {!narrow && !compact && (
          <ResizeEdge
            width={width}
            maxWidth={maxWidth}
            dragging={dragging}
            setDragging={setDragging}
            onWidth={setWidth}
            onCommit={commitWidth}
            onSettle={settle}
            onGrab={grab}
          />
        )}

        {/* Dock header — detach + close.
            D11: on macOS the boundary under pinned chrome is the HARD scroll
            edge — "a linear, nearly opaque boundary between pinned controls and
            scrolling content", not a soft gradient. `hardScrollEdgeSurface`
            (ViewHeader.tsx) is that opaque fill; the transcript scrolls under
            it, and the border below is the one hairline that completes the
            boundary — everything else here is spacing (D13). This header
            isn't built from <ViewHeader> (no title/subtitle, just a label and
            controls), so it takes the mechanic as a standalone style fragment
            rather than the whole component. */}
        <div
          className="pa-chat-dock-header"
          style={{
            display: 'flex',
            flexWrap: 'wrap',
            alignItems: 'center',
            gap: space.md,
            // Same reserved height and vertical padding as <ViewHeader>, so the
            // dock's bar lines up with the view header beside it instead of
            // sitting a few pixels shorter (the two read as one bar).
            padding: `${VIEW_HEADER_PADDING_Y}px ${space.xl}px`,
            minHeight: VIEW_HEADER_MIN_HEIGHT,
            boxSizing: 'border-box',
            borderBottom: `1px solid ${colors.border}`,
            flexShrink: 0,
            ...hardScrollEdgeSurface(colors.surface),
          }}
        >
          <span style={{ fontFamily: font.mono, fontSize: textSize.micro, color: colors.textDim }}>
            Chat
          </span>
          <div style={{ flex: 1 }} />
          {/* Speak replies (#18) — the agent voices completed replies; this is
              the mute. Voice-first onboarding flips it on; the pref persists. */}
          <SpeakToggle />
          <FloatHenryToggle variant="icon" />
          {isTauri() && <DetachButton />}
          <Tooltip content={endVoiceOnClose ? 'Close chat and end voice' : 'Close chat'}>
            <Button size="legacy"
              colors={colors}
              onClick={closeChat}
              aria-label={endVoiceOnClose ? 'Close chat and end voice' : 'Close chat'}
              variant="ghost"
              flashSuccess={false}
            >
              <span style={{ display: 'inline-flex', alignItems: 'center', gap: space.xs }}><FiX size={14} />{endVoiceOnClose ? ' Close & end voice' : ' Close'}</span>
            </Button>
          </Tooltip>
        </div>

        {/* The chat itself — same component as the detached window */}
        <div style={{ flex: 1, minHeight: 0 }}>
          <ErrorBoundary surface="chat">
            <Suspense fallback={<PanelLoading name="chat" />}><LazyChatView /></Suspense>
          </ErrorBoundary>
        </div>
      </div>
    </div>
  );
}

/**
 * The grab edge.
 *
 * Pointer-driven and pointer-captured, so a fast drag that outruns the cursor
 * keeps receiving moves instead of dropping the gesture the moment it leaves
 * the 12px strip. It is also a real `separator` with arrow-key steps: a resize
 * that only a mouse can perform is one a keyboard user simply does not have.
 *
 * Double-click toggles between the default width and the wide preset, the
 * standard gesture on a split-pane seam (Finder, VS Code, Xcode).
 */
function ResizeEdge({
  width,
  maxWidth,
  dragging,
  setDragging,
  onWidth,
  onCommit,
  onSettle,
  onGrab,
}: {
  width: number;
  maxWidth: number;
  dragging: boolean;
  setDragging: (v: boolean) => void;
  onWidth: (px: number) => void;
  onCommit: (px: number) => void;
  /** Spring from a dragged-out width to the clamped one (owned by ChatDock). */
  onSettle: (from: number, target: number, velocity: number) => void;
  /** A new grab takes over from a spring still running. */
  onGrab: () => void;
}) {
  const { colors, reduceMotion } = useTheme();
  const [hovered, setHovered] = useState(false);
  const [focused, setFocused] = useState(false);
  // R2 (pre-existing): KEYBOARD focus has its own look, distinct from hover.
  const [focusVisible, setFocusVisible] = useState(false);
  const drag = useRef<{
    id: number; startX: number; startWidth: number;
    last?: { pos: number; t: number }; prev?: { pos: number; t: number };
  } | null>(null);

  const onPointerDown = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    e.preventDefault();
    // Grabbing it mid-spring takes over: the spring stops, its pending commit never fires.
    onGrab();
    drag.current = { id: e.pointerId, startX: e.clientX, startWidth: width };
    e.currentTarget.setPointerCapture?.(e.pointerId);
    setDragging(true);
  };

  // The gesture can end without a pointerup: the edge unmounts (window under
  // 1200 px, dock closed) or the browser takes the capture away. Finish it the
  // way a release would, so `dragging` and an out-of-range width never stick.
  const live = useRef({ maxWidth, onSettle, onCommit, setDragging });
  live.current = { maxWidth, onSettle, onCommit, setDragging };
  const abort = useCallback(() => {
    const d = drag.current;
    if (!d) return;
    drag.current = null;
    const { maxWidth: max, onSettle: settleTo, onCommit: commit, setDragging: setDrag } = live.current;
    const from = d.last?.pos ?? d.startWidth;
    const target = clampDockWidth(from, max);
    if (from === target) { setDrag(false); commit(target); return; }
    settleTo(from, target, 0);
  }, []);
  useEffect(() => abort, [abort]);

  const onPointerMove = (e: ReactPointerEvent<HTMLDivElement>) => {
    const d = drag.current;
    if (!d || d.id !== e.pointerId) return;
    // Dragging LEFT widens the dock — it lives on the right edge of the window.
    // Rule 10: past either end it resists (rubber band) instead of hard-stopping.
    const raw = d.startWidth + (d.startX - e.clientX);
    const live = Math.round(rubberBandClamp(raw, CHAT_DOCK_MIN_WIDTH, maxWidth, RUBBER_DIM_PX));
    d.prev = d.last;
    d.last = { pos: live, t: e.timeStamp };
    onWidth(live);
  };

  const endDrag = (e: ReactPointerEvent<HTMLDivElement>) => {
    const d = drag.current;
    if (!d) return;
    drag.current = null;
    e.currentTarget.releasePointerCapture?.(e.pointerId);
    const target = clampDockWidth(d.startWidth + (d.startX - e.clientX), maxWidth);
    const from = d.last?.pos ?? target;
    if (reduceMotion || from === target) {
      setDragging(false);
      onCommit(target);
      return;
    }
    // Rule 9: released past an end, it springs back carrying the release velocity
    // (the dock stays `dragging`, so no CSS transition fights the spring).
    const v = d.last ? releaseVelocity(d.prev ?? null, d.last, e.timeStamp) : 0;
    onSettle(from, target, v);
  };

  const onKeyDown = (e: ReactKeyboardEvent<HTMLDivElement>) => {
    const delta = e.key === 'ArrowLeft' ? WIDTH_STEP : e.key === 'ArrowRight' ? -WIDTH_STEP : 0;
    if (!delta) return;
    e.preventDefault();
    onCommit(width + delta);
  };

  const onDoubleClick = () => {
    const wide = Math.min(dockWideWidth(), maxWidth);
    const standard = Math.min(CHAT_DOCK_WIDTH, maxWidth);
    // At (or within a pixel of) the wide preset ⇒ back to the default; from
    // anywhere else, including a hand-dragged width, go wide.
    onCommit(Math.abs(width - wide) <= 1 ? standard : wide);
  };

  // A pointer user gets the rule on hover; a keyboard user gets the same rule
  // on focus, because a resize that can only be SEEN with a mouse is the same
  // omission as one that can only be performed with one. The rule is a text
  // tone, not a fill tone: `fillHover` is a 7% wash, which on a 2px line is
  // invisible — the edge could not be found by eye (dagK walk, 2026-09-24).
  const lit = dragging || hovered || focused;
  const fill = dragging ? colors.textMuted : lit ? colors.textDim : 'transparent';
  // A real tab stop needs a focus state that is not just "hovered": with
  // keyboard focus the seam is the focus ring — the ring's colour at the
  // ring's width — so a keyboard user can tell "focused" from "pointed at".
  const keyboardFocus = focusVisible && !dragging;
  return (
    <div
      role="separator"
      aria-orientation="vertical"
      aria-label="Resize the chat panel"
      aria-valuenow={width}
      aria-valuemin={CHAT_DOCK_MIN_WIDTH}
      aria-valuemax={maxWidth}
      tabIndex={0}
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={endDrag}
      onPointerCancel={endDrag}
      onLostPointerCapture={abort}
      onKeyDown={onKeyDown}
      onDoubleClick={onDoubleClick}
      onFocus={e => {
        setFocused(true);
        let visible = true;
        try { visible = e.currentTarget.matches(':focus-visible'); } catch { /* no :focus-visible: treat as keyboard */ }
        setFocusVisible(visible);
      }}
      onBlur={() => { setFocused(false); setFocusVisible(false); }}
      onMouseEnter={() => setHovered(true)}
      onMouseLeave={() => setHovered(false)}
      style={{
        position: 'absolute',
        left: 0,
        top: 0,
        bottom: 0,
        width: space.xl,
        cursor: 'col-resize',
        zIndex: 2,
        // The hit area is 12px; what LIGHTS is a 2px rule on the seam, so the
        // affordance reads as the edge itself rather than as a stripe beside it.
        display: 'flex',
        justifyContent: 'flex-start',
        alignItems: 'center',
        touchAction: 'none',
        outline: 'none',
      }}
    >
      <div
        aria-hidden
        data-dock-seam
        data-focus-visible={keyboardFocus ? 'true' : undefined}
        style={{
          width: keyboardFocus ? focusRing.width : space.xxs,
          height: '100%',
          borderRadius: radius.pill,
          background: keyboardFocus ? colors.focusRing : fill,
          transition: reduceMotion ? 'none' : `background ${duration.fast}ms ${ease.out}`,
        }}
      />
      {/* The grip: always faintly present mid-edge so the handle can be found
          without hunting for it, brighter while the edge is live. */}
      <div
        aria-hidden
        data-dock-grip
        style={{
          position: 'absolute',
          left: space.xs,
          top: '50%',
          transform: 'translateY(-50%)',
          width: space.xs,
          height: space.huge + space.md,
          borderRadius: radius.pill,
          background: lit ? colors.textMuted : colors.border,
          transition: reduceMotion ? 'none' : `background ${duration.fast}ms ${ease.out}`,
        }}
      />
    </div>
  );
}

function DetachButton() {
  const { colors, theme } = useTheme();
  return (
    <Tooltip content="Open chat in its own window">
      <Button size="legacy"
        colors={colors}
        onClick={async () => {
          if (!isTauri()) return true;
          await createChatWindow(theme);
          return true;
        }}
        aria-label="Open chat in its own window"
        style={iconBtn(colors)}
      >
        {/* detach / pop-out glyph */}
        <FiExternalLink size={14} />
      </Button>
    </Tooltip>
  );
}

/** While the dock is on screen its composer mic and orb are the voice controls. */
function DockVoiceSurface() { useVoiceSurface(); return null; }

function SpeakToggle() {
  const { colors } = useTheme();
  const speaking = useSpeakReplies();
  const label = speaking ? 'Mute — replies go back to text only' : 'Speak replies aloud';
  return (
    <Tooltip content={label}>
      <Button size="legacy"
        colors={colors}
        onClick={() => setSpeakReplies(!speaking)}
        aria-label={label}
        style={{ ...iconBtn(colors), '--pa-btn-fg': speaking ? colors.accentText : colors.textMuted } as CSSProperties}
      >
        {speaking ? (
          <FiVolume2 size={14} />
        ) : (
          <FiVolumeX size={14} />
        )}
      </Button>
    </Tooltip>
  );
}

/** The dock header's square icon affordances. The look rides the `--pa-btn-*`
 *  custom properties rather than inline `color`/`background`/`border`, because
 *  an inline declaration outranks `.pa-btn:hover` and would silently kill the
 *  hover/press states the primitive exists to provide. */
function iconBtn(colors: ReturnType<typeof useTheme>['colors']): CSSProperties {
  return {
    '--pa-btn-bg': 'transparent',
    '--pa-btn-fg': colors.textMuted,
    '--pa-btn-border': colors.border,
    '--pa-btn-fg-hover': colors.text,
    '--pa-btn-pad': '0',
    '--pa-btn-radius': `${radius.sm}px`,
    width: 28,
    height: 28,
  } as CSSProperties;
}
