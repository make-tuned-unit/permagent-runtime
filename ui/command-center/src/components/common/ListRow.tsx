/**
 * ListRow — one row of a list (Liquid Glass phase 2, step B6).
 *
 * Promoted from `settings/atoms.tsx`, where it was the only shared row and
 * had no interaction states at all: an interactive row was a `<button>` with
 * an inline background, so hover could not land (inline beats `:hover`) and
 * the only press feedback was the global 3% scale meant for buttons. Brain,
 * Inbox, Decisions, Sessions and ProjectChip each hand-roll their own.
 *
 * Two variants, one behaviour:
 *
 *   inset  the bordered row of a grouped list (Settings): deeper fill,
 *          hairline, the row corner concentric with its container
 *   glass  the inset row where it sits on GLASS (a Settings slab, a Card): the
 *          same shape, but it rests on a plain `fillSubtle` plate, not the
 *          deeper fill, which read as a black hole on glass (no glass on glass)
 *   plain  a row IN a list (the spec's table/source-list row, §6.8): no
 *          border, transparent until hovered, `metrics.row.table` (24) tall
 *          at minimum
 *
 * States (CSS, `.pa-row` in index.css, colours fed as custom properties so
 * hover can land): hover is INSTANT — "frequent interactions such as row
 * hover … are instant, not animated" (spec §4.2, §7) — press darkens the fill
 * and never scales a full-width row; selected is the accent wash with
 * `aria-selected` (in a listbox) or `aria-current`; disabled dims and leaves
 * the tab order; focus is the global ring, drawn inside the row.
 */

import { forwardRef } from 'react';
import type { CSSProperties, HTMLAttributes, ReactNode, Ref } from 'react';

import { font, metrics, radius, space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { useConcentricRadius } from './Glass';
import { pressable } from './pressable';

export interface ListRowProps
  extends Omit<HTMLAttributes<HTMLElement>, 'title' | 'role' | 'children' | 'style' | 'onClick' | 'className'> {
  /** The title line. Optional only when `children` supplies the whole body. */
  title?: ReactNode;
  icon?: ReactNode;
  /** A short status pill next to the title — "on"/"off", "connected", etc. */
  chip?: ReactNode;
  /** Status text at the row's trailing edge (top line) — live state. */
  status?: ReactNode;
  /** The plain-language sentence under the title. */
  detail?: ReactNode;
  /** Buttons or controls on their own line, below detail. */
  trailing?: ReactNode;
  onOpen?: () => void;
  selected?: boolean;
  disabled?: boolean;
  /** Dims the row for something never seen / not yet real (R3 — honest, not hidden). */
  tone?: 'default' | 'dim' | 'problem';
  variant?: 'inset' | 'plain' | 'glass';
  /** `option` inside a listbox (selection becomes aria-selected). */
  role?: 'button' | 'option' | 'link';
  testId?: string;
  /** Accessible name, when the row's text does not say what it does. */
  label?: string;
  style?: CSSProperties;
  /**
   * A custom body in place of the icon/title/detail layout (C2), for a row
   * whose content has its own shape (a clamped title, a reserved note line).
   * The row keeps everything else: states, corner, padding, semantics. Such a
   * body may hold block content and its own controls, which a <button> may
   * not contain, so an interactive row with `children` is a pressable()
   * element (role, tabIndex, Enter/Space) rather than a <button>.
   */
  children?: ReactNode;
}

/**
 * Extra DOM attributes (mouse and focus handlers, `aria-describedby`, a ref) reach the
 * row's root element, so a `Tooltip` wrapped around a row can attach to it.
 */
export const ListRow = forwardRef<HTMLElement, ListRowProps>(function ListRow({
  icon, title, chip, status, detail, trailing, onOpen, selected, disabled, tone,
  variant = 'inset', role = 'button', testId, label, style, children, ...attrs
}, ref) {
  const { colors } = useTheme();
  const inset = variant !== 'plain';
  const r = useConcentricRadius(inset ? radius.md : radius.sm);
  const interactive = Boolean(onOpen);
  const custom = children !== undefined;
  const control = onOpen && (role !== 'button' || custom)
    ? pressable(onOpen, { role, enabled: !disabled, label })
    : undefined;
  const selectedAttr = selected === undefined ? {}
    : role === 'option' ? { 'aria-selected': selected } : selected ? { 'aria-current': true as const } : {};

  // L2: a row that opens something AND carries its own controls must not nest
  // those controls inside its <button> (invalid, and Space/Enter on a nested
  // control would also open the row). The row becomes a group: a hit button
  // for the body, the controls beside it.
  const splitTrailing = Boolean(onOpen && role === 'button' && trailing && !custom);
  const body = custom ? children : (
    <div style={{ display: 'flex', alignItems: 'flex-start', gap: space.lg, opacity: tone === 'dim' ? 0.6 : 1 }}>
      {icon}
      <div style={{ flex: 1, minWidth: 0 }}>
        <div style={{
          display: 'flex', flexWrap: 'wrap', justifyContent: 'space-between',
          columnGap: space.xl, rowGap: space.xxs, marginBottom: detail || trailing ? space.xs : 0,
        }}>
          <span style={{ display: 'flex', alignItems: 'center', gap: space.md, minWidth: 0 }}>
            <span style={{
              fontSize: textSize.small, fontWeight: inset || selected ? 600 : 400,
              color: selected ? `var(--pa-row-selected-fg, ${colors.onAccentFill})` : colors.text,
              overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap',
            }}>{title}</span>
            {chip}
          </span>
          {status}
        </div>
        {detail && <div style={{ fontSize: textSize.caption, color: selected ? `var(--pa-row-selected-fg, ${colors.onAccentFill})` : colors.textMuted, lineHeight: 1.45 }}>{detail}</div>}
        {trailing && !splitTrailing && <div style={{ marginTop: space.md }}>{trailing}</div>}
      </div>
    </div>
  );

  const rowStyle = {
    '--pa-row-bg': variant === 'glass' ? colors.fillSubtle : inset ? colors.bgDeeper : 'transparent',
    '--pa-row-hover': colors.fillHover,
    '--pa-row-active': colors.fillActive,
    // R1-H2: list selection is the solid accent fill with white text.
    '--pa-row-selected': colors.accentFill,
    '--pa-row-radius': `${r}px`,
    display: 'block',
    width: '100%',
    boxSizing: 'border-box',
    textAlign: 'left',
    minHeight: inset ? undefined : metrics.row.table,
    padding: inset ? `${space.xl}px ${space.xxl}px` : `${space.xs}px ${space.md}px`,
    border: inset ? `1px solid ${tone === 'problem' ? colors.danger : colors.border}` : 0,
    color: 'inherit',
    font: 'inherit',
    fontFamily: font.body,
    ...style,
  } as CSSProperties;
  const common = {
    ...attrs,
    ...selectedAttr,
    'data-interactive': interactive ? 'true' : undefined,
    'data-selected': selected ? 'true' : undefined,
    'data-testid': testId,
    style: rowStyle,
  };

  // A row that opens something is a real <button> (native keyboard, native
  // disabled); one that is an option in a listbox gets pressable()'s role.
  if (splitTrailing) {
    return (
      <div {...common} ref={ref as Ref<HTMLDivElement>} className="pa-row">
        <button type="button" className="pa-row__hit" onClick={onOpen} disabled={disabled}
          aria-disabled={disabled || undefined} aria-label={label}>
          {body}
        </button>
        <div style={{ marginTop: space.md }}>{trailing}</div>
      </div>
    );
  }
  if (onOpen && role === 'button' && !custom) {
    return (
      <button {...common} ref={ref as Ref<HTMLButtonElement>} type="button" className="pa-row"
        onClick={onOpen} disabled={disabled} aria-disabled={disabled || undefined} aria-label={label}>
        {body}
      </button>
    );
  }
  return (
    <div {...control} {...common} ref={ref as Ref<HTMLDivElement>}
      className={['pa-row', control?.className].filter(Boolean).join(' ')}>
      {body}
    </div>
  );
});
