/**
 * Surface — the opaque content-layer box (Liquid Glass phase 2, step B2).
 *
 * The other half of `<Glass>`. Apple's rule is that content never wears
 * glass: "Don't use Liquid Glass in the content layer" — cards, lists,
 * documents, transcripts and modal bodies are opaque (spec §1.2). Until now
 * every content shell was hand-written (`radius.lg` + `colors.surface` +
 * a border + a shadow, re-typed in fifteen dashboard cards alone), so its
 * corner, padding and edge drifted per screen and nothing nested inside one
 * could know what to be concentric with.
 *
 *   card   a content card: surface fill, hairline border, the faint contact
 *          shadow (content is flat — D13), radius `shape.card` (12)
 *   inset  a block INSIDE a card (a stat row, a quote): the subtle fill,
 *          no border, its corner concentric with the parent
 *   well   a recessed region (an input group, a code area): the deeper
 *          ground and a hairline, concentric with the parent
 *
 * Padding defaults to the spec's card padding (`space.xl`, 12; spec §6.9).
 * Children read their corner radius from `useConcentricRadius()`.
 */

import type { CSSProperties, ReactNode } from 'react';
import { useContext } from 'react';

import { CONCENTRIC_MIN, concentric, shape, space } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { ShapeInsetContext } from './Glass';

export type SurfaceLevel = 'card' | 'inset' | 'well';

export interface SurfaceProps {
  level?: SurfaceLevel;
  padding?: number;
  /** Override the corner. Default: `shape.card` for a card; concentric with
   *  the enclosing surface for inset/well (floor 4, spec §2.3). */
  radius?: number;
  style?: CSSProperties;
  children?: ReactNode;
  as?: 'div' | 'section' | 'article';
  'data-testid'?: string;
}

export function Surface({
  level = 'card', padding = space.xl, radius, style, children, as: Tag = 'div', ...rest
}: SurfaceProps) {
  const { colors } = useTheme();
  const parent = useContext(ShapeInsetContext);
  const r = radius
    ?? (level === 'card' || !parent ? shape.card : concentric(parent.radius, parent.padding, CONCENTRIC_MIN));
  const look: CSSProperties = level === 'card'
    ? { background: colors.surface, border: `1px solid ${colors.border}`, boxShadow: colors.cardShadow }
    : level === 'well'
      ? { background: colors.bgDeeper, border: `1px solid ${colors.border}` }
      : { background: colors.fillSubtle };
  return (
    <ShapeInsetContext.Provider value={{ radius: r, padding }}>
      <Tag data-surface={level} data-testid={rest['data-testid']} style={{ borderRadius: r, padding, ...look, ...style }}>
        {children}
      </Tag>
    </ShapeInsetContext.Provider>
  );
}
