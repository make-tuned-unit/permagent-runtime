// NotificationHost (#618) — the bell, the tray, and transient toasts.
// Mounted once at App root. Every item is a real daemon event (see
// lib/notifications.ts); clicking one deep-links to its surface.

import { useEffect, useState, type CSSProperties } from 'react';
import {
  useNotifications,
  markAllRead,
  markRead,
  setTrayOpen,
  useTrayOpen,
  activateNotificationDestination,
  type AppNotification,
} from '../../lib/notifications';
import { useCommandCenter } from '../../lib/store';
import { font, radius, shape, space, textSize, type, z } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { ShapeInsetContext, useConcentricRadius, useGlass } from '../common/Glass';
import { ListRow } from '../common/ListRow';
import { Button } from '../common/Button';
import { ToastCard } from './Toast';
import { useDecisions } from '../dashboard/decisions/useDecisions';
import { summarizeDecisions } from '../dashboard/decisions/summary';
import { trayDecisionState, trayIsQuiet, type TrayDecisionState } from './trayAttention';
import { listenOutsideClick } from '../../lib/outsideClick';
import { Presence } from '../common/Presence';

const TOAST_MS = 6000;
/** Never more than this many stacked at once — a wall of toasts is its own
 *  kind of noise. */
const MAX_TOASTS = 3;

/** Gap between the rail's edge and the tray. */
const TRAY_GAP = 8;
/** Used until the rail can be measured (and if it ever cannot be found). */
const RAIL_FALLBACK_LEFT = 84;
/** Fallback bottom anchor if the Bell row is not mounted or has zero rect (e.g. JSDOM). */
const BELL_FALLBACK_BOTTOM = 96;

export function NotificationHost() {
  const { colors } = useTheme();
  // The reference conversion for the glass tokens.
  //
  // A toast and the tray are the clearest case Apple's layer rule has: both
  // float above whatever screen happens to be underneath, belong to no view,
  // and are gone in six seconds. Nothing about them is content. They were
  // already reaching for the material — `blur(24px) saturate(140%)` over an
  // opaque `colors.surface`, so the blur never showed — and this makes it real
  // rather than adding it.
  //
  // `glass` and not `glassHi`: both are small surfaces (320/300px), and the
  // more opaque step is for sidebar-scale glass.
  const glass = useGlass('glass');
  const { items } = useNotifications();
  const open = useTrayOpen();
  const [toastIds, setToastIds] = useState<string[]>([]);
  const pushBrowserOverlay = useCommandCenter((s) => s.pushBrowserOverlay);
  const popBrowserOverlay = useCommandCenter((s) => s.popBrowserOverlay);

  // Newest item becomes a transient toast (skip when the tray is open).
  // Each toast owns its own dismiss timer now (`ToastCard`), so an arrival
  // never has to reach into a sibling's countdown — the old bug this
  // replaced was exactly that: a shared effect-cleanup that cancelled the
  // PREVIOUS toast's timer whenever a new one arrived, leaving it on screen
  // forever with no way to dismiss it.
  const newestId = items[0]?.id;
  useEffect(() => {
    if (!newestId || (open && !items[0]?.action)) return;
    setToastIds((prev) => (prev.includes(newestId) ? prev : [newestId, ...prev].slice(0, MAX_TOASTS)));
  }, [newestId, open]);

  // The toast IS the browser-overlay-hiding case `pushBrowserOverlay` exists
  // for: the native browser webview composites above every DOM layer
  // regardless of z-index (the "corner-cede trap" — see MeetingRecorder's
  // picker and ProjectChip's popover for the same fix), so a toast that lands
  // while the in-app browser is full-bleed would otherwise render invisibly
  // underneath it. `lib/notifications.ts` flagged this exact gap when the
  // download toast shipped; this closes it for every toast, not just that
  // kind. The tray gets the same treatment — it can sit open indefinitely
  // over whatever workspace is showing, browser included.
  const hasToasts = toastIds.length > 0;
  useEffect(() => {
    if (!hasToasts) return;
    pushBrowserOverlay();
    return () => popBrowserOverlay();
  }, [hasToasts, pushBrowserOverlay, popBrowserOverlay]);
  useEffect(() => {
    if (!open) return;
    pushBrowserOverlay();
    return () => popBrowserOverlay();
  }, [open, pushBrowserOverlay, popBrowserOverlay]);

  // Called by a ToastCard once its own exit spring has finished playing.
  const dismissToast = (id: string) =>
    setToastIds((prev) => prev.filter((tid) => tid !== id));

  const activate = (n: AppNotification): boolean => {
    // A custom action (e.g. "note saved" → the exact note) wins; a notification
    // carrying a link (e.g. a Watcher nudge's source article) opens it in the
    // in-app browser on the Build tab; otherwise fall back to the target tab.
    const activated = activateNotificationDestination(n);
    // A destination missing from the user's workspace layouts is a failed
    // route, not an acknowledged notification. Keep the tray open and item
    // unread so its destination can be retried after the layout is restored.
    if (!activated) return false;
    setTrayOpen(false);
    markRead(n.id);
    return true;
  };

  // Click-away dismissal: a click outside the tray (and outside the bell
  // row, whose own toggle handles those clicks) closes without acknowledging
  // unseen items. On the click, not the press (C6, WCAG 2.5.2).
  useEffect(() => {
    if (!open) return;
    return listenOutsideClick(
      t => Boolean((t instanceof Element ? t : t.parentElement)?.closest('[data-notifications-ui]')),
      () => setTrayOpen(false),
    );
  }, [open]);

  // Anchor the tray dynamically to both the sidebar rail's right edge and the
  // Bell button's live vertical rect, clamped to the viewport so it tracks
  // rail collapse, window resizes, and transient rail banners (e.g. call offers).
  const [trayPos, setTrayPos] = useState({ left: RAIL_FALLBACK_LEFT, bottom: BELL_FALLBACK_BOTTOM });
  useEffect(() => {
    if (!open) return;
    const place = () => {
      const rail = document.querySelector('[data-pa-rail]');
      const right = rail?.getBoundingClientRect().right;
      const left = right && right > 0 ? Math.round(right) + TRAY_GAP : RAIL_FALLBACK_LEFT;

      const bell = document.querySelector('[data-pa-notification-bell]');
      const bellRect = bell?.getBoundingClientRect();
      let bottom = BELL_FALLBACK_BOTTOM;
      if (bellRect && bellRect.height > 0 && window.innerHeight > 0) {
        const aligned = Math.round(window.innerHeight - bellRect.bottom);
        const maxBottom = Math.max(space.lg, window.innerHeight - 160);
        bottom = Math.max(space.lg, Math.min(maxBottom, aligned));
      }
      setTrayPos({ left, bottom });
    };
    place();
    window.addEventListener('resize', place);
    return () => window.removeEventListener('resize', place);
  }, [open]);

  const toasts = items.filter((i) => toastIds.includes(i.id));

  return (
    <>
      {/* Tray — anchored bottom-left, beside the sidebar's Notifications row
          (which sits just above Settings). */}
      <Presence show={open}>
<div data-notifications-ui style={{
          // Rule 1: the tray grows from the sidebar row it is anchored beside.
          ['--pa-origin' as string]: 'bottom left',
          position: 'fixed', bottom: trayPos.bottom, left: trayPos.left, zIndex: z.tray, width: 320,
          maxHeight: '60vh', overflowY: 'auto',
          ...glass,
          // X1: the tray is the same floating-glass class as a toast and takes
          // the toast's treatment (R1-D2, C0, R1-L5): the popover corner
          // (a small text-bearing floating panel), no cyan border drawn over
          // the tier's own rim (transparent, so the box keeps its 1px), and
          // the tier's one shadow — elevationFloating stacked under it was a
          // second ambient doing the same job.
          border: '1px solid transparent', borderRadius: shape.popover,
          boxShadow: glass.boxShadow,
          padding: space.md,
        }}>
          <ShapeInsetContext.Provider value={{ radius: shape.popover, padding: space.md }}>
          <div style={{
            display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: space.md,
            padding: `${space.xs}px ${space.lg}px ${space.md}px`,
          }}>
            <span style={{ ...type.label, color: colors.textMutedOnGlass }}>Notifications</span>
            {items.some(n => !n.read) && (
              <Button colors={colors} variant="ghost" size="small" onClick={markAllRead}>Mark all read</Button>
            )}
          </div>
          {/* The Decision Inbox's own count. The rows below are only the live
              pings since launch, so they alone can't say "nothing needs you"
              (QA 2026-09-24: "all quiet" over 23 pending decisions). */}
          <TrayDecisions itemCount={items.length} />
          {items.map((n) => (
            /* X1: a ListRow with its own three-line body (title, body,
               timestamp): the row recipe's instant hover over the unread
               wash, its press fill and inset ring. The corner reads the
               tray's (16 − 8 = 8, the radius.md it was drawn with). Text on
               the glass in the on-glass inks. */
            <ListRow
              key={n.id}
              variant="plain"
              onOpen={() => activate(n)}
              style={{
                '--pa-row-bg': n.read ? 'transparent' : colors.cyanSoft,
                padding: `${space.md}px ${space.lg}px`, marginBottom: space.xxs,
                color: colors.text,
              } as CSSProperties}
            >
              <div style={{ fontFamily: font.body, fontSize: textSize.caption, fontWeight: 600 }}>{n.title}</div>
              {n.body && (
                <div style={{ fontSize: textSize.micro, color: colors.textMutedOnGlass, marginTop: space.xxs, lineHeight: 1.4 }}>{n.body}</div>
              )}
              <div style={{ fontFamily: font.mono, fontSize: textSize.caption1, color: colors.textMutedOnGlass, marginTop: space.xxs }}>
                {new Date(n.ts).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })}
              </div>
            </ListRow>
          ))}
          </ShapeInsetContext.Provider>
        </div>
</Presence>

      {/* Toasts. Each card owns its own spring in/out, hover-pause and
          Escape-dismiss (`ToastCard`) — this is just the stack: newest on
          top, a fixed gap between cards, nothing else. */}
      <div style={{
        // Top-right (2026-07-27): the bottom-right corner belongs to the
        // Chat-with-Henry pill, which was overlapping toasts.
        position: 'fixed', top: 40, right: 14, zIndex: z.toast,
        display: 'flex', flexDirection: 'column', gap: space.md, pointerEvents: 'none',
      }}>
        {toasts.map((n) => (
          <ToastCard key={n.id} notification={n} ttlMs={TOAST_MS} onDismiss={dismissToast} onActivate={activate} />
        ))}
      </div>
    </>
  );
}

/**
 * The tray's Decision Inbox row. Mounted only while the tray is open, so the
 * decisions read (poll + /events refresh) runs only while someone is looking.
 * It opens Home's Decision Review — the same `openDecisionInbox` entry point
 * Settings and Model Review use — rather than a second inbox.
 */
function TrayDecisions({ itemCount }: { itemCount: number }) {
  const { colors } = useTheme();
  const rowRadius = useConcentricRadius(radius.md);
  const inbox = useDecisions();
  const agentName = useCommandCenter((s) => s.agentName);
  const openDecisionInbox = useCommandCenter((s) => s.openDecisionInbox);
  const [linkNote, setLinkNote] = useState<string | null>(null);
  const state: TrayDecisionState = trayDecisionState(summarizeDecisions(inbox.data, agentName), inbox.error);

  const note = (text: string) => (
    <div style={{ padding: `${space.lg}px ${space.lg}px ${space.xl}px`, fontSize: textSize.caption, color: colors.textMutedOnGlass }}>
      {text}
    </div>
  );

  if (trayIsQuiet(itemCount, state)) return note('Nothing needs you — all quiet.');
  if (state.kind === 'checking') return itemCount === 0 ? note('Checking the Decision Inbox…') : null;
  if (state.kind === 'unknown') {
    return note(itemCount === 0
      ? "No new notifications. Couldn't read the Decision Inbox."
      : "Couldn't read the Decision Inbox.");
  }
  if (state.kind !== 'waiting') return null;

  const open = () => {
    if (openDecisionInbox()) {
      setTrayOpen(false);
    } else {
      setLinkNote('Decision Review is on Home, and no workspace holds Home.');
    }
  };

  return (
    <div data-testid="tray-decisions" style={{
      padding: `${space.md}px ${space.lg}px`, marginBottom: space.xs,
      borderRadius: rowRadius, background: colors.cyanSoft,
    }}>
      <div style={{ fontFamily: font.body, fontSize: textSize.caption, fontWeight: 600, color: colors.text }}>
        {state.headline}
      </div>
      {state.detail && (
        <div style={{ fontSize: textSize.micro, color: colors.textMutedOnGlass, marginTop: space.xxs, lineHeight: 1.4 }}>
          {state.detail}
        </div>
      )}
      <Button size="small"
        colors={colors}
        variant="bare"
        onClick={open}
        flashSuccess={false}
        style={{
          '--pa-btn-fg': colors.accentText,
          '--pa-btn-bg-hover': 'transparent',
          '--pa-btn-pad': '0',
          '--pa-btn-weight': 600,
          marginTop: space.sm,
          fontFamily: font.body,
          fontSize: textSize.micro,
        } as CSSProperties}
      >
        Open Decisions on Home →
      </Button>
      {linkNote && (
        <div style={{ fontSize: textSize.micro, color: colors.dangerOnGlass, marginTop: space.xs }}>{linkNote}</div>
      )}
    </div>
  );
}
