/**
 * DetailModal — the reusable detail-view shell (#503).
 *
 * Scrim + centered panel + header (title, optional badge, close) + scrollable
 * body + optional footer. Click-scrim and Escape both close, focus moves into
 * the panel on open and back to the opener on close, and Tab is contained —
 * the keyboard floor lives HERE rather than in each consumer, so every modal
 * built on this shell inherits it. Mirrors the
 * ResetConfirmModal / ConfigureProviderModal inline-modal convention (no shared
 * atom existed before this). Built generic on purpose: the GoalDetailModal is
 * its first consumer, and the CRM People modal (epic slice 2) reuses the same
 * shell for entity detail.
 *
 * R12 added `placement: 'contained'`, which is what let the last hand-rolled
 * detail shell in the app — the 108-line `PersonDetailShell` drawer — become a
 * caller of this one instead of a second implementation of it.
 */

import { LAUNCHER_FOOTER_ATTR } from '../chat/ChatLauncher';
import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import type { CSSProperties, ReactNode } from 'react';
import { FiX } from 'react-icons/fi';
import { duration, ease, exitScale, font, icon, radius, shape, space, textSize, z } from '../../styles/tokens';
import { originFromTrigger } from '../../lib/motion';
import { lastTrigger } from '../../lib/lastTrigger';
import { useTheme } from '../../styles/useTheme';
import { isNativeVibrancy } from '../../lib/windowChrome';
import { useGlass } from './Glass';
import { Tooltip } from './Tooltip';
import { IconButton } from './IconButton';
import { isPopoverOpen } from './Popover';

interface Props {
  title: string;
  /** Accessible name for a panel whose visible `title` is empty (its heading
   *  lives in `headerLeft` instead); without it the dialog has no name. */
  ariaLabel?: string;
  /** Optional status pill shown next to the title (e.g. goal state). */
  badge?: { label: string; color: string; bg: string } | null;
  onClose: () => void;
  /** Pinned action row at the bottom (e.g. Cancel goal). */
  footer?: ReactNode;
  /** Panel width. The default is the house size; the four sizes that already
   *  existed in the app's hand-rolled shells are 340 (a picker), 480 (a form),
   *  720 (the decision inbox) and 1000 (a document). A shell that cannot be
   *  the size its content needs is a shell people write around. */
  width?: number | string;
  /** Panel height, for a body that must fill rather than hug (a PDF frame). */
  height?: number | string;
  /** Ahead of the title in the header — a back arrow, a breadcrumb. */
  headerLeft?: ReactNode;
  /** After the title, before the close — a meta line, a Download. */
  headerRight?: ReactNode;
  /** Overrides on the body box, for a body that draws its own surface (an
   *  image viewer's dark mat) or wants no padding of its own. */
  bodyStyle?: CSSProperties;
  /**
   * Where the panel lives, and therefore whether it is a modal at all.
   *
   * `center` — the default, and what every caller before R12 gets — is the
   * modal: a scrim over the page, the panel centred on it, focus moved in on
   * open, trapped while it is up, and handed back to the opener on close.
   *
   * `contained` is the SAME panel with the modality taken out: no scrim, no
   * focus trap, square corners, filling whatever box the caller puts it in.
   * It is for a DOCK — a detail pane pinned to the window's edge, or docked
   * into the layout beside the list it details — where the surface behind it
   * stays live and reachable. A focus trap there would be a bug and not a
   * feature: it would swallow Tab on a page the user can still see and still
   * use. The dialog role and the label stay; `aria-modal` does not, because on
   * a pane you can Tab out of it would simply be false.
   */
  placement?: 'center' | 'contained';
  /**
   * Vertical position of a `center`-placement panel within the scrim.
   *
   * `center` (the default) puts the panel's MIDDLE at the viewport's middle,
   * so any content that changes the panel's height — a disclosure expanding,
   * a row loading in — moves every control in the panel, including the one
   * still under the pointer (GM2: expanding "Show proof of work" in the goal
   * detail modal shifted Cancel/Close under a waiting click). `top` fixes the
   * panel's TOP a constant distance below the viewport's top instead, so
   * content only ever grows downward into the panel's own internal scroll
   * (`overflow: auto` on the body, already in place) and nothing already on
   * screen moves. Ignored for `placement: 'contained'`, which has no scrim to
   * center or anchor within.
   */
  align?: 'center' | 'top';
  /** Overrides on the footer row — the twin of `bodyStyle`, for a footer whose
   *  actions must wrap rather than be squeezed onto one line (a narrow dock),
   *  or that wants its own alignment. */
  footerStyle?: CSSProperties;
  /** Stop Escape here. For a modal opened from a surface that ALSO closes on
   *  Escape — Settings, Automate — where one keypress otherwise dismisses the
   *  dialog and the page behind it together. Those surfaces listen on `window`
   *  and this listens on `document`, so stopping propagation is enough. */
  stopEscapePropagation?: boolean;
  children: ReactNode;
}

/** Everything inside the panel a keyboard can land on. Order is DOM order,
 *  which is the tab order for everything this shell contains. */
const FOCUSABLE = [
  'a[href]', 'button', 'textarea', 'input', 'select', '[tabindex]',
].map(selector => selector + ':not([disabled]):not([tabindex="-1"])').join(',');

/** `align: 'top'`'s fixed distance from the viewport's top edge — composed
 *  from the space scale (3 × `huge`) rather than a bare px literal. */
const TOP_ANCHOR_OFFSET = space.huge * 3;

export function DetailModal({
  title, ariaLabel, badge, onClose, footer, children,
  width = 'min(560px, 92vw)', height, headerLeft, headerRight, bodyStyle, footerStyle,
  placement = 'center', align = 'center', stopEscapePropagation,
}: Props) {
  const { colors, reduceMotion } = useTheme();
  // A floating modal over the native material wears the PANEL glass tier (its
  // rim is the tier's; the veil behind it dims the page). Elsewhere (a phone, a
  // remote browser) and for a docked pane it stays the opaque surface.
  const panelGlass = useGlass('panel');
  const panelRef = useRef<HTMLDivElement>(null);
  // React applies child autoFocus during commit, before either parent effect.
  // Keep the previous focus for those dialogs, including under StrictMode.
  const [focusBeforeMount] = useState(() => typeof document === 'undefined'
    ? null : document.activeElement as HTMLElement | null);
  const bodyRef = useRef<HTMLDivElement>(null);
  const titleRef = useRef<HTMLSpanElement>(null);
  const titleId = useId();
  const modal = placement === 'center';
  // Over the native material the panel glass lets page text show through the
  // header, body and footer. Each band wears the modal veil (glassPlanes.ts):
  // a near-solid plane, fully solid under Reduce Transparency.
  const textBand: CSSProperties = modal && isNativeVibrancy() ? { background: 'var(--glass-modal-veil)' } : {};

  // GM5/R3: whether the 2-line clamp below is actually cutting text off —
  // the ONLY condition under which the title gets a Tooltip at all. Re-checked
  // on every title change and on the title box's own resize (a narrower panel,
  // a header gaining/losing headerLeft/headerRight neighbours).
  const [titleClamped, setTitleClamped] = useState(false);
  useEffect(() => {
    const el = titleRef.current;
    if (!el) return;
    const measureTitle = () => {
      // 1px of slack, same reasoning as the scroll-edge measurement below.
      const clamped = el.scrollHeight - el.clientHeight > 1;
      setTitleClamped(prev => (prev === clamped ? prev : clamped));
    };
    measureTitle();
    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(measureTitle);
    observer.observe(el);
    return () => observer.disconnect();
    // `titleClamped` is a dep, not just `title`: it flips the rendered node at
    // this ref from a bare `<span>` to a `<Tooltip>`-wrapped clone (below) —
    // a type change at that JSX slot, so React unmounts the old span and
    // mounts a new one. Without re-running here, the observer above keeps
    // watching the now-detached original node forever, and a later resize
    // that would un-clamp the title is never seen again.
  }, [title, titleClamped]);
  const titleEl = (
    <span
      id={titleId}
      ref={titleRef}
      // Focusable only when a Tooltip is actually wrapping it (clamped) —
      // hoverable/focusable there, but tabIndex={-1} keeps it OUT of the Tab
      // order (the FOCUSABLE trap above explicitly excludes
      // `[tabindex="-1"]`), so this never reorders the panel's real controls.
      // A short, unclamped title needs no tab stop at all.
      tabIndex={titleClamped ? -1 : undefined}
      style={{
        fontFamily: font.display, fontSize: textSize.body, fontWeight: 600,
        color: colors.text, flex: 1, minWidth: 0,
        overflow: 'hidden', wordBreak: 'break-word',
        display: '-webkit-box',
        WebkitLineClamp: 2,
        WebkitBoxOrient: 'vertical',
      } as CSSProperties}
    >
      {title}
    </span>
  );

  /**
   * Hard scroll edges (D11), for the two bars this shell pins.
   *
   * The header's rule and the footer's rule were drawn unconditionally, which
   * is decoration: on a body that fits, they separate a bar from nothing.
   * Apple's `hard` edge — the macOS default, as against iOS's `soft` fade —
   * appears exactly when content is passing under a floating bar, and this is
   * the shell every detail view in the app is built on, so it is the one place
   * worth teaching the rule.
   */
  const [edges, setEdges] = useState({ top: false, bottom: false });
  const measure = useCallback(() => {
    const el = bodyRef.current;
    if (!el) return;
    const top = el.scrollTop > 0;
    // 1px of slack: a fractional scrollHeight is normal after a zoom or a
    // subpixel layout, and must not read as "there is more below".
    const bottom = el.scrollHeight - el.scrollTop - el.clientHeight > 1;
    setEdges(prev => (prev.top === top && prev.bottom === bottom ? prev : { top, bottom }));
  }, []);
  // No dependency array on purpose: the body's content changes shape without
  // this component's props changing (a section loads, a form opens), and the
  // edges have to follow it. `measure` is a no-op when nothing moved, so this
  // settles in one extra render rather than looping.
  useEffect(measure);
  const edge = (on: boolean) => ({
    borderColor: on ? colors.border : 'transparent',
    transition: reduceMotion ? 'none' : `border-color ${duration.fast}ms ${ease.out}`,
  });

  // Rule 1: the modal grows from the control that opened it, not from a
  // default centre. Set before paint so the first frame already has it.
  useLayoutEffect(() => {
    if (!modal) return;
    const panel = panelRef.current;
    // The control the user pressed, not document.activeElement (WebKit does not
    // focus a button on click, and an autofocused child has already taken focus).
    const opener = lastTrigger() ?? (document.activeElement as HTMLElement | null);
    if (!panel || !opener || opener === document.body || panel.contains(opener)) return;
    const origin = originFromTrigger(opener.getBoundingClientRect(), panel.getBoundingClientRect());
    if (origin) panel.style.setProperty('--pa-origin', origin);
  }, [modal]);

  // Focus goes in on open and comes back out on close. Without the first, a
  // keyboard user's focus is still on the page behind the scrim when the dialog
  // appears; without the second, closing drops them at the top of the document
  // rather than at the control they opened it from.
  useEffect(() => {
    // A dock is not modal: it opens beside a page the user is still working in,
    // so pulling focus into it — and pushing focus back out on close — would
    // take the caret out of whatever they were actually doing.
    if (!modal) return;
    const panel = panelRef.current;
    const opener = panel?.contains(document.activeElement) ? focusBeforeMount
      : document.activeElement as HTMLElement | null;
    // A consumer that autofocuses its own field has already made the better
    // choice — don't take it back.
    // Focus already inside a popover that belongs to this modal stays there.
    if (panel && !panel.contains(document.activeElement) && !document.activeElement?.closest('[data-popover]')) {
      // Coordinator finding: focusing the bare panel (a <div tabindex="-1">,
      // not a naturally focusable element) makes Chromium's :focus-visible
      // heuristic assume the focus MUST be keyboard/assistive-tech-driven —
      // it shows the ring even when the modal was opened with a mouse click,
      // reading as a thick cyan glow around the whole dialog (anti-slop #8).
      // A real, ordinarily-focusable control (the close button, almost always
      // the first FOCUSABLE match) inherits the browser's actual current
      // input modality instead, so a pointer-opened modal shows no ring and
      // a keyboard-opened one still does. `panel.focus()` is the fallback for
      // the near-impossible case of a modal with no footer AND no headerRight
      // AND (somehow) no close button in the DOM.
      const first = panel.querySelector<HTMLElement>(FOCUSABLE);
      (first ?? panel).focus();
    }
    return () => {
      if (document.activeElement === document.body || panel?.contains(document.activeElement)) opener?.focus?.();
    };
  }, [modal, focusBeforeMount]);

  useEffect(() => {
    const handleKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        // A popover or menu open over this modal takes the Escape (H1).
        if (isPopoverOpen()) return;
        if (stopEscapePropagation) e.stopPropagation();
        onClose();
        return;
      }
      if (e.key !== 'Tab' || !modal) return;
      // A popover inside this modal already took this Tab (R2-M2: it closed
      // and put focus back on its anchor) — don't move focus a second time.
      if (e.defaultPrevented) return;

      // Tab containment. A modal that lets focus walk out to the page behind it
      // is operating a screen the user cannot see. A DOCK is the opposite case:
      // the page beside it is visible and live, so Tab has to be able to leave.
      const panel = panelRef.current;
      if (!panel) return;
      const items = Array.from(panel.querySelectorAll<HTMLElement>(FOCUSABLE));
      const active = document.activeElement;
      // Focus inside a popover opened FROM this modal is inside the modal.
      if (active?.closest('[data-popover]')) return;
      if (items.length === 0 || !panel.contains(active)) {
        e.preventDefault();
        (items[0] ?? panel).focus();
        return;
      }
      const first = items[0];
      const last = items[items.length - 1];
      if (e.shiftKey && active === first) { e.preventDefault(); last.focus(); }
      else if (!e.shiftKey && active === last) { e.preventDefault(); first.focus(); }
    };
    document.addEventListener('keydown', handleKey);
    return () => document.removeEventListener('keydown', handleKey);
  }, [onClose, stopEscapePropagation, modal]);

  /*
   * Exit (B8). React removes the modal the moment its owner stops rendering
   * it, so there is nothing left to animate — modals appeared with
   * pa-modal-in and vanished. The exit is therefore played on a SNAPSHOT:
   * as the shell unmounts (layout-effect cleanup runs before React detaches
   * the nodes) it clones the scrim and panel, strips everything a test or an
   * assistive technology could find (ids, roles, aria-*, test ids; inert,
   * aria-hidden, no pointer events), puts the clone where the modal was, and
   * fades it out with the Web Animations API — opacity on the scrim, a
   * 0.98 scale on the panel, --pa-dur-base 200ms ease-in (spec §4.2 "sheet
   * out 200ms ease-in"). `onClose` stays synchronous for every caller.
   *
   * Skipped under Reduce Motion, for docks, and wherever WAAPI is missing
   * (jsdom), so no test sees a ghost. Embedded frames, video and canvases
   * are replaced by empty boxes in the clone so a PDF is not reloaded for
   * 200ms of fade.
   */
  const scrimRef = useRef<HTMLDivElement>(null);
  const reduceMotionRef = useRef(reduceMotion);
  reduceMotionRef.current = reduceMotion;
  useLayoutEffect(() => {
    if (!modal) return;
    return () => {
      const scrim = scrimRef.current;
      if (!scrim || reduceMotionRef.current || typeof scrim.animate !== 'function') return;
      // H3: read scroll positions now, while the real nodes are attached —
      // a clone starts every scroller at the top, so the body jumped.
      const scrolled = [scrim, ...Array.from(scrim.querySelectorAll<HTMLElement>('*'))]
        .map((el, i) => ({ i, top: el.scrollTop, left: el.scrollLeft }))
        .filter(p => p.top > 0 || p.left > 0);
      const ghost = scrim.cloneNode(true) as HTMLElement;
      for (const el of [ghost, ...Array.from(ghost.querySelectorAll<HTMLElement>('*'))]) {
        for (const attr of Array.from(el.attributes)) {
          if (attr.name === 'id' || attr.name === 'role' || attr.name === 'tabindex'
            || attr.name.startsWith('aria-') || attr.name.startsWith('data-')) el.removeAttribute(attr.name);
        }
      }
      // R2-L: a clone copies every field's CURRENT value (cloning steps
      // propagate it), so a provider's API key would sit in the fading ghost
      // and its DOM. Blank them all — value property and attribute.
      for (const field of Array.from(ghost.querySelectorAll<HTMLInputElement | HTMLTextAreaElement>('input, textarea'))) {
        field.removeAttribute('value');
        field.value = '';
        if (field instanceof HTMLTextAreaElement) field.textContent = '';
      }
      for (const media of Array.from(ghost.querySelectorAll<HTMLElement>('iframe, video, audio, canvas, object, embed'))) {
        const box = document.createElement('div');
        box.style.cssText = media.style.cssText;
        media.replaceWith(box);
      }
      ghost.setAttribute('aria-hidden', 'true');
      ghost.setAttribute('inert', '');
      // H3: no replayed entrance animations inside the clone (index.css
      // [data-pa-ghost]), and BELOW the modal layer, so a dialog opened in the
      // same moment sits on top of the ghost, not under it.
      ghost.setAttribute('data-pa-ghost', '');
      ghost.style.pointerEvents = 'none';
      ghost.style.zIndex = String(z.modal - 1);
      ghost.classList.remove('pa-scrim-in');
      const ghostPanel = ghost.firstElementChild as HTMLElement | null;
      ghostPanel?.classList.remove('pa-modal-in');
      // The exit keeps the entrance's origin (the class that applied it is gone).
      if (ghostPanel) ghostPanel.style.transformOrigin = 'var(--pa-origin, center)';
      // StrictMode (main.tsx) runs this cleanup once at MOUNT in development
      // and re-runs the effect on the same nodes; only a real unmount leaves
      // the scrim detached, so the ghost is appended only then.
      queueMicrotask(() => {
        if (scrim.isConnected) return;
        document.body.appendChild(ghost);
        const nodes = [ghost, ...Array.from(ghost.querySelectorAll<HTMLElement>('*'))];
        for (const p of scrolled) { const n = nodes[p.i]; if (n) { n.scrollTop = p.top; n.scrollLeft = p.left; } }
        const timing = { duration: duration.base, easing: ease.in, fill: 'forwards' as const };
        const runs = [ghost.animate([{ opacity: 1 }, { opacity: 0 }], timing)];
        if (ghostPanel) runs.push(ghostPanel.animate([{ transform: 'scale(1)' }, { transform: `scale(${exitScale})` }], timing));
        const done = () => ghost.remove();
        Promise.all(runs.map(r => r.finished)).then(done, done);
        setTimeout(done, duration.base + 100);
      });
    };
  }, [modal]);

  const panel = (
      <div
        ref={panelRef}
        role="dialog"
        aria-modal={modal || undefined}
        aria-labelledby={title ? titleId : undefined}
        aria-label={title ? undefined : ariaLabel}
        tabIndex={-1}
        onClick={e => e.stopPropagation()}
        // R8 item 6: scale-from-origin entrance for the modal case only — a
        // `contained` dock sits inline in the layout it opened from and has
        // no "origin" to pop out of; popping it would read as the layout
        // itself glitching rather than as a control appearing.
        className={modal ? 'pa-modal-in' : undefined}
        style={{
          ...(modal
            // An explicit height is the cap too, or the default 86vh silently
            // shortens a viewer that asked for more. `top` anchoring reserves
            // the same gap below the panel as above it (TOP_ANCHOR_OFFSET on
            // both sides) instead of the vh-relative 86vh a centred panel uses.
            ? {
              width, height,
              maxHeight: height ?? (align === 'top' ? `calc(100vh - ${TOP_ANCHOR_OFFSET * 2}px)` : '86vh'),
              marginTop: align === 'top' ? TOP_ANCHOR_OFFSET : undefined,
              // B8: the sheet corner (spec §2.3, 24) — was radius.lg 12.
              borderRadius: shape.sheet,
              // L5: no border — the sheet shadow's own 0.5px ring is the edge
              // (a border beside it drew a doubled outline).
            }
            // A dock fills the box the caller gave it and meets the window
            // edge, so it has no corner of its own to round and only the one
            // edge to draw.
            : { width: '100%', height: '100%', borderLeft: `1px solid ${colors.border}` }),
          background: colors.surface,
          // B8: a modal floats, so it takes the sheet elevation (spec §2.4
          // shadow-sheet = elevationFloating), not the content card's
          // contact shadow; a dock sits in the layout and casts none.
          boxShadow: modal ? [colors.elevationFloating, colors.cardHighlight].filter(Boolean).join(', ') : 'none',
          ...(modal && isNativeVibrancy()
            ? { ...panelGlass, boxShadow: [panelGlass.boxShadow, colors.elevationFloating].filter(Boolean).join(', ') }
            : null),
          overflow: 'hidden',
          display: 'flex', flexDirection: 'column',
        }}
      >
        {/* Header */}
        <div style={{
          display: 'flex', alignItems: 'center', gap: space.lg,
          // B8: token padding (was the off-scale '14px 18px'). 16 at the
          // sides is what makes a medium control in the corner concentric:
          // 24 − 16 = 8 = shape.control (spec §2.3 example 2).
          // M5: 16 all round with a MEDIUM close button (24px, radius 8):
          // in the sheet's corner that is concentric — 24 − 16 = 8.
          padding: `${space.xxl}px`, flexShrink: 0,
          borderBottom: '1px solid', ...edge(edges.top),
          ...textBand,
        }}>
          {headerLeft}
          {/* GM5/R3: at most 2 lines (a clamp, not unlimited wrap) — the brief
              and R3 both say 2, not 1; a single-line ellipsis silently loses
              MORE of a long title than a reader can recover from a tooltip
              alone. Past 2 lines it still clips, with the full text on
              hover/focus via Tooltip (never the native HTML attribute this
              primitive replaces) — but ONLY when the title is actually
              clamped: a short title gets no tooltip at all, which would be
              pure noise on every other modal in the app. */}
          {titleClamped ? <Tooltip content={title}>{titleEl}</Tooltip> : titleEl}
          {badge && (
            <span style={{
              // R1-D1: no uppercase, no tracking.
              fontFamily: font.body, fontSize: textSize.micro, fontWeight: 600,
              borderRadius: radius.pill, padding: `${space.xxs}px ${space.md}px`,
              flexShrink: 0, color: badge.color, background: badge.bg,
            }}>
              {badge.label}
            </span>
          )}
          {headerRight}
          <Tooltip content="Close">
            {/* B8: the shared IconButton — hover, press, focus ring and a
                required name, at the 28px hit target (spec §2.2), instead of
                a raw .pa-btn with a 4px pad. */}
            <IconButton colors={colors} label="Close" onClick={onClose} size="regular">
              <FiX size={icon.md} />
            </IconButton>
          </Tooltip>
        </div>

        {/* Body */}
        <div
          ref={bodyRef}
          onScroll={measure}
          style={{ overflow: 'auto', overscrollBehavior: 'contain', padding: `${space.xxl}px`, flex: 1, ...textBand, ...bodyStyle }}
        >
          {children}
        </div>

        {/* Footer */}
        {footer && (
          // A docked (contained) panel ends at the window's bottom-right corner,
          // exactly where the floating chat pill sits — it covered "Merge into…"
          // in the person panel. Opt the footer in so the pill rises clear of it.
          <div {...(modal ? {} : { [LAUNCHER_FOOTER_ATTR]: '' })} style={{
            padding: `${space.xl}px ${space.xxl}px`, flexShrink: 0,
            borderTop: '1px solid', ...edge(edges.bottom),
            display: 'flex', alignItems: 'center', gap: space.lg, justifyContent: 'flex-end',
            ...textBand,
            ...footerStyle,
          }}>
            {footer}
          </div>
        )}
      </div>
  );

  // A dock has no scrim, and so no click-outside: there is no "outside" to
  // click when the surface beside it is the thing being worked on.
  if (!modal) return panel;

  // Portaled to <body>: a `position: fixed` overlay is only viewport-fixed
  // while no ancestor has a transform, filter or containment — and a dashboard
  // card has one, so a modal opened from a card was trapped in and clipped to
  // that card (the Decision Inbox reviewed 20 decisions inside a 400px box).
  // Theme variables live on :root, so nothing is lost by leaving the tree;
  // React events still bubble through the React tree, not the DOM.
  return createPortal(
    <div
      ref={scrimRef}
      onClick={onClose}
      // R8 item 6: scale-from-origin + fade in, faster out. The scrim fades
      // in behind it; both are CSS keyframes (`index.css`), so they inherit
      // the app-wide Reduce Motion collapse with no extra branch here.
      className="pa-scrim-in"
      style={{
        position: 'fixed', inset: 0, zIndex: z.modal,
        // `veil` is the token for exactly this layer — the thing glass would
        // sit on — and it is theme-aware, which a flat 50% black is not: on the
        // silver theme it reads as a blackout rather than as a recede.
        background: colors.veil,
        display: 'flex', alignItems: align === 'top' ? 'flex-start' : 'center', justifyContent: 'center',
      }}
    >
      {panel}
    </div>,
    document.body,
  );
}
