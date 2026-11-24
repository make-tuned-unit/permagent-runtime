/**
 * SolidPlane: the READING surface. An opaque plane with a hairline and a
 * radius, placed inside the glass frame, for anything people read or edit for
 * long: a chat transcript, an editor, a table, a long list, a terminal, a code
 * block, a document. Glass is for navigation and containers; text-dense
 * content stays on a solid plane (Apple's content-layer rule).
 *
 *   <SolidPlane style={{ flex: 1, minHeight: 0 }}>...transcript...</SolidPlane>
 *   <SolidPlane tone="deeper" padding={0}>...terminal...</SolidPlane>
 *
 * It never has `backdrop-filter`, never turns translucent, and takes the
 * on-glass ink off (`OnGlassContext` false), so text inside keeps the tuned
 * solid-plane colours. It is a column flex container with `minHeight: 0`, so a
 * scrolling child fills it (`flex: 1; overflow: auto`).
 *
 * `tone`: 'bg' (default) the canvas colour, the quietest reading ground;
 * 'surface' the card colour; 'deeper' the recessed colour (terminal, code).
 * Corner: `shape.card` by default; pass `radius` to nest concentrically.
 */
import type { CSSProperties, ReactNode } from 'react';
import { shape } from '../../styles/tokens';
import { OnGlassContext } from '../../styles/onGlass';
import { useTheme } from '../../styles/useTheme';

export type SolidTone = 'bg' | 'surface' | 'deeper';

export interface SolidPlaneProps {
  children?: ReactNode;
  tone?: SolidTone;
  radius?: number;
  /** Inner padding in px (default 0: the content decides). */
  padding?: number;
  style?: CSSProperties;
  className?: string;
  as?: 'div' | 'section' | 'article' | 'main';
  'data-testid'?: string;
  'aria-label'?: string;
  role?: string;
}

export function SolidPlane({
  children, tone = 'bg', radius = shape.card, padding = 0, style, className, as: Tag = 'div', ...rest
}: SolidPlaneProps) {
  // Colours are read with the glass ink OFF: this hook sits above the Provider below.
  const { colors } = useTheme();
  const fill = tone === 'surface' ? colors.surface : tone === 'deeper' ? colors.bgDeeper : colors.bg;
  return (
    <OnGlassContext.Provider value={false}>
      <Tag
        {...rest}
        className={className ? `pa-solid-plane ${className}` : 'pa-solid-plane'}
        data-pa-solid=""
        style={{
          display: 'flex', flexDirection: 'column', minHeight: 0, minWidth: 0,
          background: fill, border: `1px solid ${colors.border}`, borderRadius: radius,
          overflow: 'hidden', padding, boxSizing: 'border-box',
          ...style,
        }}
      >
        {children}
      </Tag>
    </OnGlassContext.Provider>
  );
}
