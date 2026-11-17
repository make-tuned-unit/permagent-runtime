/**
 * Card — THE content card (Liquid Glass phase 2, step B3).
 *
 * Graduated from `components/settings/atoms.tsx` (#1177, #1185) and now the
 * one card shell. Before B3 it had one importer while seventeen dashboard
 * cards each re-typed the same five properties — `radius.lg`, `surface`, a
 * hairline, and a FLOATING shadow (`elevationRaised`) on what is content.
 * Content is flat (D13; spec §6.9): a card is an opaque surface with a
 * hairline and the faint contact shadow, and that now lives in one place.
 *
 *   <Card>                          static card, padding space.xxl (16)
 *   <Card onClick={…}>              interactive: a real keyboard control
 *                                    (role, tabIndex, Enter/Space), the
 *                                    shared hover lift / press dip, the focus
 *                                    ring; `selected` and `disabled` states
 *   cardSurface(colors)             the shell as a style object, for a card
 *                                    that must stay its own element (a grid
 *                                    cell, a <section> with its own layout)
 *
 * Children in the card's corner read their radius from
 * `useConcentricRadius()` (r − padding, floored at 4 — spec §2.3); `StatRow`
 * does.
 */

import type { CSSProperties, ReactNode } from 'react';
import { CONCENTRIC_MIN, concentric, font, shape, space, textSize, type } from '../../styles/tokens';
import type { ThemeColors } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { ShapeInsetContext, useConcentricRadius } from './Glass';
import { pressable } from './pressable';

/** Outer padding of a `Card`. */
const CARD_PAD = space.xxl;

/**
 * The card shell as a style object: corner, fill, hairline, contact shadow.
 * Layout (padding, height, flex) stays with the caller.
 */
export function cardSurface(colors: ThemeColors): CSSProperties {
  return {
    borderRadius: shape.card,
    background: colors.surface,
    border: `1px solid ${colors.border}`,
    boxShadow: [colors.cardShadow, colors.cardHighlight].filter(Boolean).join(', '),
  };
}

export interface CardProps {
  children: ReactNode;
  padding?: number;
  /** Makes the whole card a control. */
  onClick?: () => void;
  /** Accessible name when the card's text does not say what it does. */
  label?: string;
  /** Interactive cards only: the chosen one in a set (aria-pressed). */
  selected?: boolean;
  disabled?: boolean;
  style?: CSSProperties;
  as?: 'div' | 'section' | 'article';
  'data-testid'?: string;
  'aria-label'?: string;
}

export function Card({
  children, padding = CARD_PAD, onClick, label, selected, disabled, style, as: Tag = 'div', ...rest
}: CardProps) {
  const { colors } = useTheme();
  const control = onClick ? pressable(onClick, { enabled: !disabled, label }) : undefined;
  return (
    <ShapeInsetContext.Provider value={{ radius: shape.card, padding }}>
      <Tag
        {...control}
        data-testid={rest['data-testid']}
        aria-label={rest['aria-label'] ?? control?.['aria-label']}
        aria-pressed={onClick && selected !== undefined ? selected : undefined}
        style={{
          ...cardSurface(colors),
          padding,
          ...(selected ? { borderColor: colors.cyan } : {}),
          ...(disabled ? { opacity: 0.45, cursor: 'not-allowed' } : {}),
          ...style,
        }}
      >
        {children}
      </Tag>
    </ShapeInsetContext.Provider>
  );
}

export function SectionLabel({ children }: { children: React.ReactNode }) {
  const { colors } = useTheme();
  return <div style={{ ...type.label, fontFamily: font.body, color: colors.textDim }}>{children}</div>;
}

/** A labeled row: primary text + optional sub-line on the left, a value node on
 *  the right. Its corner is concentric with the `Card` it sits in. */
export function StatRow({ left, sub, right }: { left: React.ReactNode; sub?: React.ReactNode; right: React.ReactNode }) {
  const { colors } = useTheme();
  // Inside a Card: r − padding, floored at the spec's 4 (12 − 16 would square
  // it). Outside one: the same arithmetic against the default card.
  const r = useConcentricRadius(concentric(shape.card, CARD_PAD, CONCENTRIC_MIN));
  return (
    <div style={{
      display: 'flex', alignItems: 'center', gap: space.xl,
      padding: `${space.lg}px ${space.xl}px`,
      borderRadius: r,
      background: colors.fillSubtle,
    }}>
      <div style={{ flex: 1, minWidth: 0 }}>
        <div style={{ fontSize: textSize.small, fontWeight: 600, color: colors.text, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
          {left}
        </div>
        {sub != null && (
          <div style={{ fontSize: textSize.micro, color: colors.textMuted, fontFamily: font.mono, marginTop: space.xxs, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
            {sub}
          </div>
        )}
      </div>
      <div style={{ flexShrink: 0 }}>{right}</div>
    </div>
  );
}
