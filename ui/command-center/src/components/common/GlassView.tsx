/**
 * GlassView: the root of every top-level view (the replacement for a view's own
 * opaque `gradient.workspace` / `colors.bg` root).
 *
 * The glass field is painted ONCE, on the app canvas (`.pa-canvas`,
 * index.css), behind every view. A view therefore paints NO background of its
 * own; wrapping its content in `<GlassView>` says so, and does three things:
 *
 *   1. leaves the background transparent, so the field shows through. It does
 *      not accept a `background` (a view that needs a fill for a region puts a
 *      <Card>, <Slab> or <SolidPlane> there instead);
 *   2. marks everything inside as printed on glass (`OnGlassContext`), so
 *      `useTheme().colors.textMuted/textDim` are the on-glass inks that hold
 *      4.5:1 over the field and the glass cards;
 *   3. sets the view's text colour and font.
 *
 * Without `html.native-vibrancy` (a phone, a remote browser) the app canvas is
 * the opaque canvas colour, so a GlassView is simply opaque there.
 *
 * Layout is the caller's, via `style`/`className` (width, height, flex, padding):
 *
 *   <GlassView style={{ width: '100%', height: '100%', display: 'flex', flexDirection: 'column' }}>
 *     <ViewHeader title="People" />
 *     <div style={{ flex: 1, minHeight: 0, overflow: 'auto' }}>...cards...</div>
 *   </GlassView>
 *
 * Reading areas inside it (transcript, editor, table, terminal) go in a
 * <SolidPlane>, which takes the glass ink off again.
 */
import { forwardRef } from 'react';
import type { CSSProperties, HTMLAttributes, ReactNode } from 'react';
import { font } from '../../styles/tokens';
import { OnGlassContext } from '../../styles/onGlass';
import { useTheme } from '../../styles/useTheme';

export interface GlassViewProps extends Omit<HTMLAttributes<HTMLDivElement>, 'style'> {
  children?: ReactNode;
  /** Layout only. A `background` here is ignored: the field is the background. */
  style?: Omit<CSSProperties, 'background' | 'backgroundColor' | 'backgroundImage'>;
}

export const GlassView = forwardRef<HTMLDivElement, GlassViewProps>(function GlassView(
  { children, style, className, ...rest }, ref,
) {
  const { colors } = useTheme();
  // The type forbids a background; this makes it true at runtime too.
  const { background: _b, backgroundColor: _bc, backgroundImage: _bi, ...layout } = (style ?? {}) as CSSProperties;
  return (
    <OnGlassContext.Provider value>
      <div
        ref={ref}
        className={className ? `pa-glass-view ${className}` : 'pa-glass-view'}
        style={{ color: colors.text, fontFamily: font.body, ...layout }}
        {...rest}
      >
        {children}
      </div>
    </OnGlassContext.Provider>
  );
});
