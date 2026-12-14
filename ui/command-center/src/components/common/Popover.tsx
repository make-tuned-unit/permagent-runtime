/**
 * Popover and Menu (Liquid Glass phase 2, step B7).
 *
 * Six hand-rolled popovers used five surface recipes, z-indexes from 10 to
 * 100, and none of them animated in or out (UI audit §4.3). This is the one:
 *
 *   - portalled to <body> at `z.popover` (above modals, so a menu opened in a
 *     dialog is not hidden by it), positioned from the anchor's rect, flipped
 *     above it when there is no room below, clamped into the viewport;
 *   - the `panel` glass tier (menus and popovers carry text — spec §1.3), with
 *     `shape.menu` (12) for menus and `shape.popover` (16) for popovers, and
 *     the concentric radius handed to its rows;
 *   - it "morphs out of the button": scale `enterScale` (0.97) -> 1, origin at the anchor's centre (`--pa-origin`) + fade from the anchor's
 *     side on the snappy spring, and LEAVES (opacity + scale 0.98, 150ms
 *     ease-in) instead of vanishing — it stays mounted for the exit (spec
 *     §4.2). Reduce Motion: no scale, no delay;
 *   - Escape and an outside press close it and return focus to the anchor;
 *     focus moves into it on open — to `[data-autofocus]` if a caller marks
 *     one, else the first control that is not destructive (R2-M3: a menu
 *     never opens with its highlight on "Delete"), else the panel itself;
 *   - Tab or Shift+Tab that would leave the panel closes it and puts focus
 *     back on the anchor (R2-M2), instead of letting focus walk on to
 *     whatever follows the portal at the end of <body>.
 *
 * `Menu` adds role="menu", ↑/↓/Home/End between enabled items, and the macOS
 * highlight: hover and keyboard focus are the SAME instant accent fill
 * (spec §6.10) — the highlight is the focus indicator, so no second ring.
 */

import {
  createContext, useCallback, useContext, useEffect, useId, useLayoutEffect, useRef, useState,
} from 'react';
import type { CSSProperties, KeyboardEvent as ReactKeyboardEvent, ReactNode, RefObject } from 'react';
import { createPortal } from 'react-dom';

import {
  CONCENTRIC_MIN, concentric, duration, font, metrics, shape, space, textSize, z,
} from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { ShapeInsetContext, glassSurface } from './Glass';
import { listenOutsideClick } from '../../lib/outsideClick';

export type PopoverPlacement = 'bottom-start' | 'bottom-end' | 'top-start' | 'top-end' | 'right-start' | 'right-end';

export interface PopoverProps {
  open: boolean;
  onClose: () => void;
  /** The control that opened it: position comes from its rect, focus returns to it. */
  anchorRef: RefObject<HTMLElement>;
  placement?: PopoverPlacement;
  /** `menu` = shape.menu, tighter padding; `popover` = shape.popover. */
  kind?: 'popover' | 'menu';
  role?: 'dialog' | 'menu' | 'listbox';
  label?: string;
  minWidth?: number;
  children: ReactNode;
  /** Ref to the panel, for callers that manage focus inside it. */
  panelRef?: RefObject<HTMLDivElement>;
  onKeyDown?: (e: ReactKeyboardEvent<HTMLDivElement>) => void;
  /** `panel`: focus the panel itself on open (R2-M3) — for a popover whose
   *  first control would be the wrong first stop (EventPopover's Close pops
   *  its tooltip on every open). Default `auto`: see initialFocus(). */
  initialFocus?: 'auto' | 'panel';
  /** Layer override, for a popover opened from a surface above `z.popover` (the meeting panel). */
  zIndex?: number;
  /** A menu opening upward stops below this element (the surface's heading). */
  stopBelowRef?: RefObject<HTMLElement>;
  'data-testid'?: string;
}

/**
 * The open popovers, innermost last. Only the top one answers Escape, and
 * other Escape listeners (DetailModal, the World HUD, the recorder picker)
 * stand down while any is open — one keypress closes one layer.
 */
const openStack: symbol[] = [];
export function isPopoverOpen(): boolean { return openStack.length > 0; }

/** What a focusable control inside a popover looks like. */
const FOCUSABLE = [
  'a[href]', 'button:not([disabled])', 'textarea:not([disabled])', 'input:not([disabled])',
  'select:not([disabled])', '[tabindex]:not([tabindex="-1"])', '[role="menuitem"]:not([aria-disabled="true"])',
].join(',');

/** Never the first focus on open (R2-M3): destructive menu items carry
 *  data-destructive, and a caller can mark any other mutating control (a
 *  "New session" that switches the current chat) with data-no-autofocus. */
const NOT_INITIAL = ':not([data-destructive="true"]):not([data-no-autofocus])';

/** The first focus when a popover opens (R2-M3). React never renders an
 *  `autofocus` attribute, so a caller's choice is `data-autofocus`. */
function initialFocus(panel: HTMLElement, role: string): HTMLElement | null {
  const marked = panel.querySelector<HTMLElement>('[data-autofocus]');
  if (marked) return marked;
  if (role === 'menu') {
    // A radio menu opens on its checked item (the current choice).
    return panel.querySelector<HTMLElement>('.pa-menuitem[aria-checked="true"]:not([aria-disabled="true"])')
      ?? panel.querySelector<HTMLElement>(`.pa-menuitem:not([aria-disabled="true"])${NOT_INITIAL}`);
  }
  for (const el of Array.from(panel.querySelectorAll<HTMLElement>(FOCUSABLE))) {
    if (el.matches(`*${NOT_INITIAL}`)) return el;
  }
  return null;
}

/** Gap between anchor and panel, and the viewport margin it keeps. */
const GAP = space.sm;
const MARGIN = space.md;

interface Pos { top: number; left: number; origin: string; /** Rule 1: a point on the panel's near edge, under the anchor's centre. */ point: string; /** Set when a menu is held below `minTop`: its body scrolls instead of reaching the anchor. */ maxHeight?: number; /** The side an above/below placement took (kept while open). */ side?: 'top' | 'bottom' }

/** Rule 1 for beside placements: the panel's left edge, level with the anchor's centre. */
function besidePoint(anchor: DOMRect, top: number, height: number): string {
  return `0px ${Math.round(Math.min(Math.max(anchor.top + anchor.height / 2 - top, 0), height))}px`;
}

/** Beside-the-anchor placements keep this much clear of the window's edges. */
const SIDE_EDGE = space.xxl;

/**
 * After the first placement a beside-the-anchor popover never re-aligns: it
 * keeps its current top, moves up only by the amount it would cross
 * `SIDE_EDGE` above the window's bottom, and never goes above `SIDE_EDGE` from
 * the top. So content that grows (Options opening) moves Start by the
 * overflow only, and a scroll or resize does not make it jump. Pure; tested.
 */
export function keepTop(currentTop: number, panelHeight: number, viewportHeight: number): number {
  const overflow = currentTop + panelHeight - (viewportHeight - SIDE_EDGE);
  return Math.max(SIDE_EDGE, currentTop - Math.max(0, overflow));
}

function place(anchor: DOMRect, panel: { width: number; height: number }, placement: PopoverPlacement, minTop?: number, keepSide?: 'top' | 'bottom'): Pos {
  const vw = window.innerWidth;
  const vh = window.innerHeight;
  if (placement === 'right-start' || placement === 'right-end') {
    // Beside the anchor: its right edge plus a gap, top- or bottom-aligned to
    // it, clamped 16px inside the window.
    const edge = SIDE_EDGE;
    const wantTop = placement === 'right-start' ? anchor.top : anchor.bottom - panel.height;
    const top = Math.min(Math.max(edge, wantTop), Math.max(edge, vh - edge - panel.height));
    // 16px clear of the anchor (the rail's row sits 8px inside the rail's edge).
    const left = Math.min(Math.max(MARGIN, anchor.right + space.xxl), Math.max(MARGIN, vw - MARGIN - panel.width));
    return { top, left, origin: `${placement === 'right-start' ? 'top' : 'bottom'} left`, point: besidePoint(anchor, top, panel.height) };
  }
  let [side, align] = placement.split('-') as ['top' | 'bottom', 'start' | 'end'];
  if (side === 'bottom' && anchor.bottom + GAP + panel.height > vh - MARGIN && anchor.top - GAP - panel.height > MARGIN) side = 'top';
  else if (side === 'top' && anchor.top - GAP - panel.height < MARGIN && anchor.bottom + GAP + panel.height < vh - MARGIN) side = 'bottom';
  // Chosen at the first placement and kept while open: content that grows (a picker filling with
  // results) must not make the panel jump over its anchor. Past that, it is capped, never moved.
  if (keepSide) side = keepSide;
  let top = side === 'bottom' ? anchor.bottom + GAP : anchor.top - GAP - panel.height;
  // A menu that must not cover the surface's own heading: stop at `minTop`.
  let maxHeight: number | undefined;
  if (minTop !== undefined && side === 'top' && top < minTop) {
    // Held below the heading: it may cover the anchor (the menu's own button) but
    // never crosses the window's bottom margin, where its body scrolls instead.
    top = minTop;
    if (top + panel.height > vh - MARGIN) maxHeight = Math.max(0, vh - MARGIN - minTop);
  } else if (side === 'bottom' && top + panel.height > vh - MARGIN) {
    // Opens downward and does not fit (a short window, or Options grown open): the
    // body scrolls inside, so its last row is never below the window.
    maxHeight = Math.max(0, vh - MARGIN - top);
  }
  let left = align === 'start' ? anchor.left : anchor.right - panel.width;
  left = Math.min(Math.max(MARGIN, left), Math.max(MARGIN, vw - MARGIN - panel.width));
  // Rule 1: the origin is the trigger. x = the anchor's centre, in the panel's
  // own coordinates; y = the edge facing the anchor (the held-down height when capped).
  const ax = Math.min(Math.max(anchor.left + anchor.width / 2 - left, 0), panel.width);
  return {
    top, left,
    origin: `${side === 'bottom' ? 'top' : 'bottom'} ${align === 'start' ? 'left' : 'right'}`,
    point: `${Math.round(ax)}px ${side === 'bottom' ? '0px' : `${maxHeight ?? panel.height}px`}`,
    side,
    ...(maxHeight !== undefined ? { maxHeight } : null),
  };
}

export function Popover({
  open, onClose, anchorRef, placement = 'bottom-start', kind = 'popover', role = 'dialog',
  label, minWidth = 200, children, panelRef: externalRef, onKeyDown, initialFocus: focusMode = 'auto', zIndex, stopBelowRef, ...rest
}: PopoverProps) {
  const { colors, glass, reduceTransparency, reduceMotion } = useTheme();
  const ownRef = useRef<HTMLDivElement>(null);
  const panelRef = externalRef ?? ownRef;
  // Mounted while open AND for the length of the exit.
  const [leaving, setLeaving] = useState(false);
  const wasOpen = useRef(open);
  const [pos, setPos] = useState<Pos | null>(null);
  const beside = placement === 'right-start' || placement === 'right-end';
  /** Where a beside-the-anchor popover sits now (see keepTop). */
  const topRef = useRef<number | null>(null);
  /** The side an above/below popover first took; kept while it is open. */
  const sideRef = useRef<'top' | 'bottom' | null>(null);
  /** Taller than the window less its margins: the body scrolls inside. */
  const [tall, setTall] = useState(false);
  const present = open || leaving;
  const token = useRef(Symbol('popover'));

  useEffect(() => {
    const was = wasOpen.current;
    wasOpen.current = open;
    if (open) { setLeaving(false); return; }
    if (!was || reduceMotion) return;
    setLeaving(true);
    const t = setTimeout(() => setLeaving(false), duration.exit);
    return () => clearTimeout(t);
  }, [open]); // eslint-disable-line react-hooks/exhaustive-deps

  const reposition = useCallback(() => {
    const anchor = anchorRef.current;
    const panel = panelRef.current;
    if (!anchor || !panel) return;
    // The uncapped height: once a max-height clips the box, offsetHeight is the cap,
    // and measuring it would remove the cap on the next pass (it flips between two heights).
    const size = { width: panel.offsetWidth, height: Math.max(panel.offsetHeight, panel.scrollHeight) };
    const minTop = stopBelowRef?.current ? stopBelowRef.current.getBoundingClientRect().bottom + space.xs : undefined;
    const next = place(anchor.getBoundingClientRect(), size, placement, minTop, sideRef.current ?? undefined);
    if (!beside && next.side) sideRef.current = next.side;
    if (beside) {
      // First placement as computed; every later one keeps the current top.
      if (topRef.current !== null) next.top = keepTop(topRef.current, size.height, window.innerHeight);
      next.point = besidePoint(anchor.getBoundingClientRect(), next.top, size.height);
      topRef.current = next.top;
      // From scrollHeight, not offsetHeight: once maxHeight applies the box is exactly
      // the limit, so reading it would clear `tall` and the panel would flip between two heights.
      setTall(panel.scrollHeight > window.innerHeight - 2 * SIDE_EDGE);
    }
    setPos(next);
  }, [anchorRef, panelRef, placement, beside, stopBelowRef]);

  // Forget the placement once it is gone, so the next open is a first placement.
  useEffect(() => { if (!present) { topRef.current = null; sideRef.current = null; setTall(false); } }, [present]);

  // Content that grows (Options opening, results arriving) applies the same rule.
  useEffect(() => {
    if (!present || typeof ResizeObserver === 'undefined') return;
    const el = panelRef.current;
    if (!el) return;
    const ro = new ResizeObserver(() => reposition());
    ro.observe(el);
    return () => ro.disconnect();
  }, [present, panelRef, reposition]);

  useLayoutEffect(() => { if (present) reposition(); }, [present, reposition]);

  useEffect(() => {
    if (!open) return;
    const me = token.current;
    openStack.push(me);
    // C6 (WCAG 2.5.2): an outside press closes it on the CLICK, not the
    // pointer-down — the down only records where the press began.
    const isInside = (t: Node) => Boolean(panelRef.current?.contains(t) || anchorRef.current?.contains(t));
    // Escape closes the TOP popover only, and does not swallow the event:
    // other listeners consult isPopoverOpen() and stand down instead.
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || openStack[openStack.length - 1] !== me) return;
      onClose();
      anchorRef.current?.focus();
    };
    // A popover dialog closes when focus leaves it (it does not trap Tab);
    // focus moving to the anchor is not leaving.
    const panel = panelRef.current;
    const onFocusOut = (e: FocusEvent) => {
      const next = e.relatedTarget as Node | null;
      if (!next || panel?.contains(next) || anchorRef.current?.contains(next)) return;
      onClose();
    };
    window.addEventListener('resize', reposition);
    window.addEventListener('scroll', reposition, true);
    const stopOutside = listenOutsideClick(isInside, () => onClose());
    document.addEventListener('keydown', onKey);
    panel?.addEventListener('focusout', onFocusOut);
    // Focus in (M4, R2-M3): the caller's [data-autofocus], else the first
    // non-destructive item / control, else the panel itself.
    const first = panel && focusMode === 'auto' ? initialFocus(panel, role) : null;
    (first ?? panel)?.focus();
    return () => {
      const at = openStack.indexOf(me);
      if (at >= 0) openStack.splice(at, 1);
      window.removeEventListener('resize', reposition);
      window.removeEventListener('scroll', reposition, true);
      stopOutside();
      document.removeEventListener('keydown', onKey);
      panel?.removeEventListener('focusout', onFocusOut);
    };
  }, [open, onClose, anchorRef, panelRef, reposition, role, focusMode]);

  // R2-M2: Tab / Shift+Tab that would carry focus OUT of the panel closes it
  // and returns focus to the anchor (the panel is portalled to the end of
  // <body>, so the browser's next stop would be unrelated chrome). Tab
  // between a dialog popover's own controls is untouched. Runs after the
  // caller's handler, and not when that handler already took the key.
  const handleKeyDown = (e: ReactKeyboardEvent<HTMLDivElement>) => {
    onKeyDown?.(e);
    if (e.defaultPrevented || e.key !== 'Tab') return;
    const panel = panelRef.current;
    if (!panel) return;
    const stops = Array.from(panel.querySelectorAll<HTMLElement>(FOCUSABLE)).filter(el => el.tabIndex >= 0);
    const active = document.activeElement;
    const leaving = stops.length === 0
      || (e.shiftKey ? active === stops[0] || active === panel : active === stops[stops.length - 1]);
    if (!leaving) return;
    e.preventDefault();
    anchorRef.current?.focus();
    onClose();
  };

  if (!present) return null;
  const radius = kind === 'menu' ? shape.menu : shape.popover;
  const pad = kind === 'menu' ? space.sm : space.md;
  const motionClass = reduceMotion ? undefined : leaving ? 'pa-popover-out' : 'pa-popover-in';

  return createPortal(
    <ShapeInsetContext.Provider value={{ radius, padding: pad }}>
      <div
        ref={panelRef}
        role={role}
        aria-label={label}
        tabIndex={-1}
        data-popover={kind}
        data-leaving={leaving ? 'true' : undefined}
        data-testid={rest['data-testid']}
        className={motionClass}
        onKeyDown={handleKeyDown}
        style={{
          position: 'fixed',
          top: pos?.top ?? -9999,
          left: pos?.left ?? -9999,
          zIndex: zIndex ?? z.popover,
          minWidth,
          maxWidth: `calc(100vw - ${2 * MARGIN}px)`,
          padding: pad,
          borderRadius: radius,
          color: colors.text,
          fontFamily: font.body,
          ...glassSurface(glass.panel, reduceTransparency),
          '--pa-pop-origin': pos?.origin ?? 'top left',
          '--pa-origin': pos?.point,
          pointerEvents: leaving ? 'none' : undefined,
          ...(beside && tall ? { maxHeight: window.innerHeight - 2 * SIDE_EDGE, overflowY: 'auto' } : pos?.maxHeight !== undefined ? { maxHeight: pos.maxHeight, overflowY: 'auto' } : null),
        } as CSSProperties}
      >
        {children}
      </div>
    </ShapeInsetContext.Provider>,
    document.body,
  );
}

// ── Menu ──────────────────────────────────────────────────────────────

interface MenuCtx {
  close: () => void;
  anchorRef: RefObject<HTMLElement> | null;
  /** Set on the first activation; later ones (a second Enter during the
   *  150ms exit) are ignored until the menu opens again. */
  chosen: { current: boolean };
}
const MenuContext = createContext<MenuCtx>({ close: () => {}, anchorRef: null, chosen: { current: false } });

export interface MenuProps extends Omit<PopoverProps, 'role' | 'kind' | 'onKeyDown' | 'panelRef'> {}

/** A Popover with role="menu" and keyboard navigation between its items. */
export function Menu({ onClose, children, ...rest }: MenuProps) {
  const panelRef = useRef<HTMLDivElement>(null);
  const chosen = useRef(false);
  useEffect(() => { if (rest.open) chosen.current = false; }, [rest.open]);
  const onKeyDown = (e: ReactKeyboardEvent<HTMLDivElement>) => {
    const items = Array.from(panelRef.current?.querySelectorAll<HTMLElement>('.pa-menuitem:not([aria-disabled="true"])') ?? []);
    if (items.length === 0) return;
    const i = items.indexOf(document.activeElement as HTMLElement);
    let next: number | null = null;
    if (e.key === 'ArrowDown') next = (i + 1) % items.length;
    // From the bare panel (no item focused, R2-M3), ↑ goes to the last item.
    else if (e.key === 'ArrowUp') next = i < 0 ? items.length - 1 : (i - 1 + items.length) % items.length;
    else if (e.key === 'Home') next = 0;
    else if (e.key === 'End') next = items.length - 1;
    // Tab: Popover closes the menu and returns focus to the trigger (R2-M2).
    if (next === null) return;
    e.preventDefault();
    items[next].focus();
  };
  return (
    <MenuContext.Provider value={{ close: onClose, anchorRef: rest.anchorRef, chosen }}>
      <Popover {...rest} onClose={onClose} kind="menu" role="menu" panelRef={panelRef} onKeyDown={onKeyDown}>
        {children}
      </Popover>
    </MenuContext.Provider>
  );
}

export interface MenuItemProps {
  children: ReactNode;
  onSelect: () => void;
  icon?: ReactNode;
  /** Keyboard shortcut shown at the trailing edge (e.g. "⌘C"). */
  shortcut?: string;
  destructive?: boolean;
  disabled?: boolean;
  /** `menuitemradio` for one choice among several (a project switcher):
   *  `checked` is reported as aria-checked (R2-L). */
  role?: 'menuitem' | 'menuitemradio';
  checked?: boolean;
  /** A mutating item that is not destructive (no confirm follows): never the
   *  menu's first focus either (R2-M3) — rendered as data-no-autofocus. */
  noAutofocus?: boolean;
  'data-testid'?: string;
}

/** One menu row: 24px (spec §6.10), concentric with the menu, the instant
 *  accent highlight on hover and on keyboard focus alike. Selecting closes. */
export function MenuItem({ children, onSelect, icon, shortcut, destructive, disabled, role = 'menuitem', checked, noAutofocus, ...rest }: MenuItemProps) {
  const { colors } = useTheme();
  const { close, anchorRef, chosen } = useContext(MenuContext);
  const id = useId();
  const r = concentric(shape.menu, space.sm, CONCENTRIC_MIN);
  // Focus goes back to the control that opened the menu BEFORE the action
  // runs (H1): otherwise it fell to <body>, and a dialog the action opens
  // recorded a detached opener to return to.
  const run = () => {
    if (disabled || chosen.current) return;
    chosen.current = true;
    anchorRef?.current?.focus();
    close();
    onSelect();
  };
  return (
    <div
      id={id}
      role={role}
      aria-checked={role === 'menuitemradio' ? Boolean(checked) : undefined}
      tabIndex={-1}
      aria-disabled={disabled || undefined}
      data-destructive={destructive ? 'true' : undefined}
      data-no-autofocus={noAutofocus ? 'true' : undefined}
      data-testid={rest['data-testid']}
      className="pa-menuitem"
      onClick={run}
      onKeyDown={e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); run(); } }}
      style={{
        // R1-H2: the macOS highlight — solid fill, white text (AA on every
        // theme). Destructive rows read in dangerOnGlass at rest (the menu is
        // panel glass) and highlight on dangerFill.
        '--pa-menu-fg': destructive ? colors.dangerOnGlass : colors.text,
        '--pa-menu-hl': destructive ? colors.dangerFill : colors.accentFill,
        '--pa-menu-hl-fg': colors.onAccentFill,
        display: 'flex', alignItems: 'center', gap: space.md,
        minHeight: metrics.row.table,
        padding: `0 ${space.md}px`,
        borderRadius: r,
        fontSize: textSize.small,
        cursor: disabled ? 'not-allowed' : 'default',
        userSelect: 'none',
      } as CSSProperties}
    >
      {icon && <span aria-hidden="true" style={{ display: 'inline-flex', flex: 'none' }}>{icon}</span>}
      <span style={{ flex: 1, minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{children}</span>
      {shortcut && <kbd style={{ fontFamily: font.body, fontSize: textSize.small, opacity: 0.8 }}>{shortcut}</kbd>}
    </div>
  );
}

export function MenuSeparator() {
  const { colors } = useTheme();
  return <div role="separator" style={{ height: 1, margin: `${space.xs}px ${space.md}px`, background: colors.border }} />;
}
