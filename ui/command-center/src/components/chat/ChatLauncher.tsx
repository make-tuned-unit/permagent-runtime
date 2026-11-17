import { useEffect, useLayoutEffect, useRef, useState, useCallback } from 'react';
import { FiMessageSquare } from 'react-icons/fi';
import { duration, ease, font, radius, space, textSize, z } from '../../styles/tokens';
import { api } from '../../lib/api';
import { useTheme } from '../../styles/useTheme';
import { useCommandCenter } from '../../lib/store';
import { useGlass } from '../common/Glass';
import { Tooltip } from '../common/Tooltip';
import { Button } from '../common/Button';
import { useForumReducedMotion } from '../world/forum/useForumReducedMotion';

const isTauri = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;

// Distance from the viewport's bottom/right edges. The Browser derives the
// launcher's reserved corner from this anchor + the published size (#553).
export const CHAT_LAUNCHER_MARGIN = space.xxxl;

/** Below this window width the pill is icon-only. The labelled capsule is ~190px
 *  wide and, at 1244px, sat over Settings buttons, Finance rows and project
 *  tags (QA 2026-10-07 Q3/Q17); a 44px circle covers a quarter of that. The
 *  published size follows, so the World/Browser corner reservations stay right. */
export const CHAT_LAUNCHER_COMPACT_BELOW = 1360;

// ── B2: never cover a footer ────────────────────────────────────────────────
// The scroll-clearance mechanism below only ever finds SCROLLING regions
// under the pill — Build's cost statusline (CostStatusline.tsx) is a static
// bar pinned to the bottom of its own column, not a scroller, so it was never
// found and the floating pill sat on top of it (its border and background
// showing through the pill's glass). A footer opts in with this attribute;
// the pill then raises itself clear of the tallest visible one, rather than
// the footer having to know anything about the pill.
export const LAUNCHER_FOOTER_ATTR = 'data-pa-launcher-footer';

/** The extra distance, beyond `CHAT_LAUNCHER_MARGIN`, the pill must sit above
 *  the viewport's bottom edge to clear every visible marked footer. */
export function footerClearance(): number {
  let max = 0;
  for (const el of document.querySelectorAll(`[${LAUNCHER_FOOTER_ATTR}]`)) {
    const r = el.getBoundingClientRect();
    if (r.height <= 0 || r.width <= 0) continue; // hidden (display: none, unmounted tab)
    max = Math.max(max, window.innerHeight - r.top);
  }
  return max;
}

// ── Scroll clearance ────────────────────────────────────────────────────────
// The pill floats over every screen at z-index 9999, and nothing reserved room
// for it: on Grow → Analytics it sat on top of the last row of the EVENTS
// column, and scrolling could not reveal that row because the Grow tabpanel's
// scroll range (GrowView's `flex: 1; overflowY: auto` panel) ended exactly at
// the viewport's bottom — under the pill. Every scroll region the pill sits
// over now gets trailing clearance equal to the pill's height plus its
// margins, so scrolling to the end always lifts the last row clear of it. This is done here, by the one component that knows where the
// pill is and how big it is, instead of asking thirty-odd views to each
// remember to pad themselves for a control they do not own.

/** Set on each scroll region that currently runs under the pill. */
export const LAUNCHER_CLEARANCE_ATTR = 'data-pa-launcher-clearance';

/** Trailing room a scroll region under the pill needs: the pill's height plus
 *  the gap below it and an equal gap above it, so the last row does not butt
 *  against the pill's top edge. */
export function launcherClearance(pillHeight: number): number {
  return Math.ceil(pillHeight) + 2 * CHAT_LAUNCHER_MARGIN;
}

/** A region that scrolls vertically and can take a trailing block. A row flex
 *  box is left alone: a trailing item there would sit BESIDE the content and
 *  stretch the row, not extend it downward. The document itself is left alone
 *  too — the shell is a fixed-height window and never scrolls.
 *
 *  A computed `overflow-y: auto` is NOT enough. CSS turns `overflow-y: visible`
 *  into `auto` whenever overflow-x is auto, so a wrapper that only scrolls
 *  sideways — the Settings egress-log table (`overflowX: 'auto'`), the Finance
 *  holdings table — reads as a vertical scroller too. Those are auto-height
 *  blocks: a trailing block inside one does not add scroll room, it makes the
 *  table 84px taller and shoves everything below it down. So the region's
 *  height must actually be limited, which shows as content taller than its box
 *  (`scrollHeight > clientHeight`). An auto-height wrapper grows to fit its
 *  content and normally never passes. It can pass for a moment, though: in real
 *  WebKit a sideways-only table wrapper reported scrollHeight 90 over
 *  clientHeight 84 on its first layout and 90/90 once settled, and the mark
 *  set in that moment then stuck, because setting an attribute is not a
 *  childList mutation and nothing re-checked it — the table stayed 84px taller.
 *  So the overflow test only nominates a region; `addsOnlyScrollRoom` decides. */
function takesClearance(el: Element): boolean {
  if (el === document.documentElement || el === document.body) return false;
  const cs = getComputedStyle(el);
  if (cs.overflowY !== 'auto' && cs.overflowY !== 'scroll') return false;
  const flexRow = cs.display.includes('flex') && !cs.flexDirection.startsWith('column');
  if (flexRow) return false;
  // 1px of slack: subpixel layout can leave scrollHeight one pixel above
  // clientHeight on a box whose content fits exactly.
  return el.scrollHeight > el.clientHeight + 1;
}

/** Mark `el` and keep the mark only if it added scroll room without resizing
 *  the region. A height-limited region keeps its box: the trailing block only
 *  lengthens what scrolls inside it. An auto-height one grows by the whole
 *  block, which is the "shoves everything below it down" failure above, so its
 *  mark comes straight back off. Both reads force a synchronous layout and
 *  nothing paints between them, so a rejected mark is never seen. */
export function addsOnlyScrollRoom(el: Element): boolean {
  const before = el.getBoundingClientRect().height;
  el.setAttribute(LAUNCHER_CLEARANCE_ATTR, '');
  if (Math.abs(el.getBoundingClientRect().height - before) <= 0.5) return true;
  el.removeAttribute(LAUNCHER_CLEARANCE_ATTR);
  return false;
}

/** Every scroll region under the pill's box — sampled at its corners and
 *  centre, because a region only has to reach part of the pill to be hidden
 *  by it. `elementsFromPoint` returns each hit's whole ancestor stack, so
 *  nested scrollers (a column inside a scrolling page) are all found. */
export function scrollersUnderPill(pill: Element): Set<Element> {
  const found = new Set<Element>();
  if (typeof document.elementsFromPoint !== 'function') return found;
  const r = pill.getBoundingClientRect();
  const points: Array<[number, number]> = [
    [r.left + 1, r.top + 1], [r.right - 1, r.top + 1],
    [r.left + 1, r.bottom - 1], [r.right - 1, r.bottom - 1],
    [r.left + r.width / 2, r.top + r.height / 2],
  ];
  for (const [x, y] of points) {
    for (const el of document.elementsFromPoint(x, y)) {
      if (el === pill || pill.contains(el)) continue;
      if (takesClearance(el)) found.add(el);
    }
  }
  return found;
}

export function ChatLauncher() {
  const { colors } = useTheme();
  const reduceMotion = useForumReducedMotion();
  // R1-M8: a floating control with no body copy — the control tier (12px
  // blur; spec §2.5), not the 24px panel tier.
  const glass = useGlass('control');
  const [agentName, setAgentName] = useState('Agent');
  // Store-tracked (not local): createChatWindow sets it on EVERY open path
  // (dock-detach, drop handler, navigate) — local state only learned about
  // opens made through this button, leaving the pill visible over a chat
  // window detached from the dock.
  const chatWindowOpen = useCommandCenter(s => s.chatWindowOpen);
  const setChatWindowOpen = useCommandCenter(s => s.setChatWindowOpen);
  const chatDockOpen = useCommandCenter(s => s.chatDockOpen);
  const [hovered, setHovered] = useState(false);
  const [pressed, setPressed] = useState(false);
  const setChatLauncherSize = useCommandCenter(s => s.setChatLauncherSize);
  const buttonRef = useRef<HTMLButtonElement>(null);
  const [pillHeight, setPillHeight] = useState<number | null>(null);
  const [footerInset, setFooterInset] = useState(0);
  const visible = !(chatWindowOpen || chatDockOpen);
  const [compact, setCompact] = useState(
    () => typeof window !== 'undefined' && window.innerWidth < CHAT_LAUNCHER_COMPACT_BELOW,
  );
  useEffect(() => {
    const onResize = () => setCompact(window.innerWidth < CHAT_LAUNCHER_COMPACT_BELOW);
    window.addEventListener('resize', onResize);
    return () => window.removeEventListener('resize', onResize);
  }, []);

  // Publish the pill's measured size so the Browser can subtract its corner
  // from the native webview bounds (#553). ResizeObserver fires only on real
  // layout changes (e.g. the agent name loading) — no polling.
  useLayoutEffect(() => {
    const el = buttonRef.current;
    if (chatWindowOpen || chatDockOpen || !el) {
      setChatLauncherSize(null);
      return;
    }
    const publish = () => {
      const r = el.getBoundingClientRect();
      setChatLauncherSize({ width: r.width, height: r.height, ...(footerInset > 0 ? { bottomInset: footerInset } : {}) });
      setPillHeight(r.height);
    };
    publish();
    const observer = new ResizeObserver(publish);
    observer.observe(el);
    return () => {
      observer.disconnect();
      setChatLauncherSize(null);
    };
  }, [chatWindowOpen, chatDockOpen, setChatLauncherSize, footerInset]);

  // B2: track the tallest visible marked footer so the pill can sit clear of
  // it. Recomputed on the same triggers as the scroll-clearance pass below
  // (DOM changes, resize) plus its own ResizeObserver on each marked footer —
  // CostStatusline's own width changes with the pill's width (their inset
  // math is circular by one frame, which settles immediately since neither
  // side's height depends on the other's).
  useEffect(() => {
    if (!visible) { setFooterInset(0); return; }
    const recompute = () => setFooterInset(prev => {
      const next = footerClearance();
      return prev === next ? prev : next;
    });
    recompute();
    const observer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(recompute);
    for (const el of document.querySelectorAll(`[${LAUNCHER_FOOTER_ATTR}]`)) observer?.observe(el);
    const mutationObserver = typeof MutationObserver === 'undefined' ? null : new MutationObserver(() => {
      recompute();
      observer?.disconnect();
      for (const el of document.querySelectorAll(`[${LAUNCHER_FOOTER_ATTR}]`)) observer?.observe(el);
    });
    mutationObserver?.observe(document.body, { childList: true, subtree: true });
    window.addEventListener('resize', recompute);
    return () => {
      observer?.disconnect();
      mutationObserver?.disconnect();
      window.removeEventListener('resize', recompute);
    };
  }, [visible]);

  // Mark the scroll regions under the pill (see `scrollersUnderPill`). Re-run
  // when the DOM under it changes — switching tabs swaps the whole view, and a
  // view's scroll region mounts after its data loads — when the window
  // resizes, and on every scroll anywhere. Scroll matters on its own: a nested
  // scroller that scrolls up under the pill needs room at once, and one that
  // scrolls away must let it go, not wait for some unrelated re-render (a
  // streamed chat token, a clock tick) to move the page at a random moment.
  // Scroll events do not bubble, so the listener captures at the document to
  // hear every nested scroller. Coalesced to one pass per frame; the marking
  // itself only adds a pseudo-element, which is not a childList mutation, so
  // it cannot loop.
  // Every mark is removed when the pill hides (chat open) or unmounts, so a
  // hidden pill reserves nothing.
  useEffect(() => {
    const pill = buttonRef.current;
    if (!visible || !pill) return;
    const marked = new Set<Element>();
    let frame = 0;
    const sync = () => {
      frame = 0;
      const next = scrollersUnderPill(pill);
      for (const el of marked) {
        if (!next.has(el)) { el.removeAttribute(LAUNCHER_CLEARANCE_ATTR); marked.delete(el); }
      }
      for (const el of next) {
        if (!marked.has(el) && addsOnlyScrollRoom(el)) marked.add(el);
      }
    };
    const schedule = () => {
      if (frame) return;
      if (typeof requestAnimationFrame === 'function') frame = requestAnimationFrame(sync);
      else sync();
    };
    sync();
    const observer = typeof MutationObserver === 'function' ? new MutationObserver(schedule) : null;
    observer?.observe(document.body, { childList: true, subtree: true });
    window.addEventListener('resize', schedule);
    document.addEventListener('scroll', schedule, { capture: true, passive: true });
    return () => {
      if (frame && typeof cancelAnimationFrame === 'function') cancelAnimationFrame(frame);
      observer?.disconnect();
      window.removeEventListener('resize', schedule);
      document.removeEventListener('scroll', schedule, { capture: true });
      for (const el of marked) el.removeAttribute(LAUNCHER_CLEARANCE_ATTR);
      marked.clear();
    };
  }, [visible]);

  // #629 multi-client liveness: identityRev bumps when `identity_changed`
  // arrives on /events, so a persona rename on another device relabels the
  // launcher pill without a reload.
  const identityRev = useCommandCenter(s => s.identityRev);
  useEffect(() => {
    api.getIdentity().then(id => setAgentName(id.first_name)).catch(() => {});
  }, [identityRev]);

  // Track the chat window's existence directly, not just via the flag-setting
  // code paths: check on mount (main-window reload), and re-check whenever ANY
  // window is created (`tauri://window-created` fires app-wide) — so the pill
  // hides even for creation paths the store flag misses.
  useEffect(() => {
    if (!isTauri) return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    const check = async () => {
      try {
        const { WebviewWindow } = await import('@tauri-apps/api/webviewWindow');
        const existing = await WebviewWindow.getByLabel('chat');
        if (!disposed && existing) setChatWindowOpen(true);
      } catch { /* ignore */ }
    };
    void check();
    (async () => {
      try {
        const { listen } = await import('@tauri-apps/api/event');
        const un = await listen('tauri://window-created', () => void check());
        if (disposed) un(); else unlisten = un;
      } catch { /* ignore */ }
    })();
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [setChatWindowOpen]);

  // React to the chat window going away — by OBSERVING it, never by
  // intercepting its close.
  //
  // This used to call `existing.onCloseRequested(...)`. That is a trap: Tauri
  // core calls `api.prevent_close()` whenever ANY js listener is registered for
  // `tauri://close-requested` on that window (manager/window.rs), so merely
  // watching the close suppressed the native one — the window then survived
  // unless some JS path called destroy(), and when that didn't land the X
  // stopped working entirely. `tauri://destroyed` fires AFTER the window is
  // already gone and carries no such veto, so it is safe to listen for.
  //
  // The poll is the backstop: it also covers a crash or force-quit, and it
  // guarantees the sidebar comes back even if the destroyed event is missed
  // while the webview is being torn down.
  useEffect(() => {
    if (!isTauri || !chatWindowOpen) return;
    let unlisten: (() => void) | undefined;
    let disposed = false;
    let poll: ReturnType<typeof setInterval> | undefined;

    const markGone = () => {
      if (disposed) return;
      disposed = true; // idempotent: event and poll race, only one may win
      setChatWindowOpen(false);
      if (useCommandCenter.getState().chatReturnPending) {
        useCommandCenter.setState({ chatReturnPending: false });
        useCommandCenter.getState().openChatDock();
      }
    };

    (async () => {
      try {
        const { WebviewWindow } = await import('@tauri-apps/api/webviewWindow');
        const { TauriEvent } = await import('@tauri-apps/api/event');
        // Window creation is fire-and-forget: right after createChatWindow()
        // the label may not exist YET. Marking gone on the first null flipped
        // chatWindowOpen false mid-creation, which VoiceHost answered by
        // re-opening the dock — dock AND window open, the bug-2 precondition.
        // Only a window we have actually observed can be declared gone; the
        // window-created listener (below) re-arms this effect for late birth.
        const existing = await WebviewWindow.getByLabel('chat');
        if (existing) {
          const un = await existing.listen(TauriEvent.WINDOW_DESTROYED, markGone);
          if (disposed) un(); else unlisten = un;
        }
        let seen = existing !== null;
        let misses = 0;
        poll = setInterval(() => {
          void WebviewWindow.getByLabel('chat')
            .then(w => {
              if (w) { seen = true; misses = 0; return; }
              // Unseen window: allow ~3s of creation grace before giving up.
              misses += 1;
              if (seen || misses >= 6) markGone();
            })
            .catch(() => {});
        }, 500);
      } catch {
        markGone();
      }
    })();

    return () => {
      disposed = true;
      if (poll) clearInterval(poll);
      unlisten?.();
    };
  }, [chatWindowOpen, setChatWindowOpen]);

  // While the chat window is open, re-assert its stacking just above the main
  // window whenever the main window gains focus. The chat window is independent
  // (not a child of main — so it can fullscreen/tile and doesn't move with main),
  // so the native `raise_chat_above_main` command re-orders it above main without
  // stealing focus, keeping it above main's browser child-webview (#461/#477).
  useEffect(() => {
    if (!isTauri || !chatWindowOpen) return;
    let unlisten: (() => void) | undefined;
    (async () => {
      try {
        const { getCurrentWindow } = await import('@tauri-apps/api/window');
        const { invoke } = await import('@tauri-apps/api/core');
        unlisten = await getCurrentWindow().onFocusChanged(({ payload: focused }) => {
          if (focused) invoke('raise_chat_above_main').catch(() => {});
        });
      } catch { /* non-Tauri or unavailable — graceful */ }
    })();
    return () => { unlisten?.(); };
  }, [chatWindowOpen]);

  const openChatDock = useCommandCenter(s => s.openChatDock);
  const openChatWindow = useCallback(async () => {
    // Dock-first (2026-07-11): the pill opens the right-side sidebar. If the
    // user has already DETACHED chat to its own window, focus that instead.
    if (!isTauri) {
      openChatDock();
      return;
    }
    try {
      const { WebviewWindow } = await import('@tauri-apps/api/webviewWindow');

      const existing = await WebviewWindow.getByLabel('chat');
      if (existing) {
        await existing.show();
        // The chat window is independent; the main-window focus listener
        // re-asserts its stacking above main (see the onFocusChanged effect and
        // main.rs). Opening it is an explicit user action, so focus it now.
        await existing.setFocus();
        setChatWindowOpen(true);
        return;
      }

      // No detached window → open the dock (the new default surface).
      openChatDock();
    } catch (e) {
      console.error('Failed to open chat:', e);
      openChatDock();
    }
  }, [openChatDock, setChatWindowOpen]);

  // Hide whenever chat is already showing — in the detached window OR in the
  // dock. Dock-first made the dock the default surface, but the pill still only
  // checked the window, so it stayed on screen over an open chat.
  if (!visible) return null;

  // The pointer ladder as FILL, not as a second material (D2/D10). The glass
  // token already supplies the surface; hover and press add the theme's own
  // neutral ink on top of it as an extra background layer, which is the one
  // way to lighten a translucent fill without stacking a second
  // `backdrop-filter` on it. `fillHover`/`fillActive` carry the theme's ink, so
  // the same token reads as a lift on the void and as a shade on the pearl.
  const lift = pressed ? colors.fillActive : hovered ? colors.fillHover : null;
  // `glass.background` is always set by `glassSurface()` — translucent normally,
  // the theme's flat surface under Reduce Transparency — but it is typed
  // optional, and a stray `undefined` in a background list would drop the fill
  // entirely rather than fail loudly.
  const base = glass.background ?? colors.surface;
  const background = lift ? `linear-gradient(0deg, ${lift}, ${lift}), ${base}` : base;

  // The clearance itself: a trailing block on each marked region. `flex: none`
  // keeps a column flex box from shrinking it away; `grid-column: 1 / -1` makes
  // it a full-width row of its own in a multi-column grid instead of taking a
  // cell. Until the pill has been measured, the pill's rendered height at the
  // default type size stands in.
  const clearance = launcherClearance(pillHeight ?? 44);
  const clearanceRule =
    `[${LAUNCHER_CLEARANCE_ATTR}]::after{content:'';display:block;flex:none;` +
    `grid-column:1/-1;height:${clearance}px;pointer-events:none;}`;

  return (
    <>
    <style data-testid="chat-launcher-clearance">{clearanceRule}</style>
    <Tooltip content={`Chat with ${agentName}`} disabled={!compact} placement="left">
    <Button
      colors={colors}
      flashSuccess={false}
      data-chat-launcher=""
      ref={buttonRef}
      aria-label={`Chat with ${agentName}`}
      onClick={openChatWindow}
      onMouseEnter={() => setHovered(true)}
      onMouseLeave={() => { setHovered(false); setPressed(false); }}
      onMouseDown={() => setPressed(true)}
      onMouseUp={() => setPressed(false)}
      style={{
      position: 'fixed', bottom: CHAT_LAUNCHER_MARGIN + footerInset, right: CHAT_LAUNCHER_MARGIN, zIndex: z.launcher,
      display: 'flex', alignItems: 'center', gap: space.lg,
      padding: compact ? `${space.xl}px` : `${space.xl}px ${space.xxxl}px`,
      // Capsule, and it is the one control in the app that has earned one:
      // Tahoe rounds LARGE and extra-large prominent controls into capsules and
      // keeps dense ones as rounded rectangles (D5). This is the single
      // most prominent floating action on every screen.
      borderRadius: radius.pill,
      // Real glass. A fixed pill at z-index 9999 that hovers over every screen
      // in the app is the floating control layer by definition, and it is
      // small — so the default `glass`, not the sidebar-weight `glassHi`.
      // It was already asking for blur(16px) over an opaque fill.
      ...glass,
      background,
      border: `1px solid ${hovered ? colors.cyan : colors.borderHi}`,
      color: colors.accentText, cursor: 'pointer',
      fontFamily: font.body, fontSize: textSize.small, fontWeight: 600,
      // ONE ambient shadow, the glass token's own. It was stacked with
      // `colors.cardShadow`, which is a second ambient plus a second hairline
      // over the rim the material already draws — two shadows doing one job
      // (D13, and Apple.com ships exactly one drop shadow in its whole system).
      boxShadow: glass.boxShadow,
      // Physicality, not a colour swap (D10): lift on hover, settle on press.
      transform: pressed ? 'scale(0.97)' : hovered ? 'translateY(-2px)' : 'translateY(0)',
      // Springs, and named properties rather than `all` — `all` would also
      // animate the padding and border the store's published size is measured
      // from. `snappy` (bounce 0.15, 240ms) is the control-state-change spring;
      // `smooth` carries the border tint. Both under Apple's 500ms ceiling.
      //
      // The FILL is deliberately not in this list. A layered gradient cannot
      // interpolate, so naming it would be a transition that silently does
      // nothing — and an instant highlight under the pointer with the give
      // animated is what a Mac control actually does.
      transition: reduceMotion
        ? 'none'
        : `transform ${duration.fast}ms ${ease.out}, border-color ${duration.fast}ms ${ease.out}`,
    }}>
      <FiMessageSquare size={16} />
      {!compact && <>Chat with {agentName}</>}
    </Button>
    </Tooltip>
    </>
  );
}
