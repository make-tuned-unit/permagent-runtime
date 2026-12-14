/**
 * Slab: a GROUPED glass plane, one level up from a Card. A settings group, a
 * navigation list, an empty-state hero, a summary panel that holds several
 * rows or controls. Larger corner (`radius.xl`) and a touch more opaque than a
 * Card (`PLANES.slab`, styles/glassPlanes.ts), because it carries more text.
 *
 *   <Slab padding={space.xxl}>
 *     <Row label="Name">...</Row>
 *     <Row label="Email">...</Row>
 *   </Slab>
 *
 * Rows inside are plain fills (no glass on glass): a chip or control inside a
 * Slab is a `fillSubtle` plate. Text inside is on glass (`OnGlassContext`).
 * Never put a table, transcript or editor in a Slab; that is a <SolidPlane>.
 * Under `html.native-vibrancy` it is glass (index.css `[data-pa-slab]`);
 * elsewhere it is the opaque `colors.surface` plane with a hairline.
 */
import type { CSSProperties, ReactNode } from 'react';
import { radius, space } from '../../styles/tokens';
import { OnGlassContext } from '../../styles/onGlass';
import { useTheme } from '../../styles/useTheme';

/** Spread onto an element that must become a slab under `html.native-vibrancy`. */
export const slabAttrs = { 'data-pa-slab': '' } as const;

export interface SlabProps {
  children?: ReactNode;
  padding?: number;
  style?: CSSProperties;
  className?: string;
  as?: 'div' | 'section' | 'nav' | 'aside';
  'data-testid'?: string;
  'aria-label'?: string;
}

export function Slab({ children, padding = space.xxl, style, className, as: Tag = 'div', ...rest }: SlabProps) {
  const { colors } = useTheme();
  return (
    <OnGlassContext.Provider value>
      <Tag
        {...rest}
        {...slabAttrs}
        className={className}
        style={{
          borderRadius: radius.xl, background: colors.surface,
          border: `1px solid ${colors.border}`, padding, boxSizing: 'border-box',
          ...style,
        }}
      >
        {children}
      </Tag>
    </OnGlassContext.Provider>
  );
}
