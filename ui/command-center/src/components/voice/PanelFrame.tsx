/**
 * PanelFrame — the surface the live panel, the after card and the recovered
 * meeting card sit in.
 *
 *  Floating (chat dock closed): bottom right, 16px from the window edges,
 *    `useGlass('panel')`, radius `shape.popover`, no border colour, no red.
 *  Docked (chat dock open): a flat block in the dock's column — `colors.surface`,
 *    1px `colors.border`, radius `shape.card`, no glass, no shadow (the in-app
 *    browser paints over anything that floats, so the dock is its home).
 * It arrives with the local enter (0.97 -> 1 + opacity, origin toward the rail).
 */
import type { CSSProperties, ReactNode } from 'react';
import { font, shape, space, z } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { useGlass } from '../common/Glass';
import { MeetingMotionStyles } from './meetingMotion';

export const PANEL_WIDTH = 360;

export function PanelFrame({ docked, label, children, role = 'group', style, leaving }: {
  docked: boolean; label: string; children: ReactNode; role?: 'group' | 'status'; style?: CSSProperties;
  /** Set by useExitFrame while the surface fades out. */
  leaving?: boolean;
}) {
  const { colors } = useTheme();
  const glass = useGlass('panel');
  const base: CSSProperties = {
    boxSizing: 'border-box', display: 'flex', flexDirection: 'column', gap: space.xl, fontFamily: font.body, color: colors.text,
    '--pa-mtg-origin': 'left bottom',
  } as CSSProperties;
  const frame: CSSProperties = docked
    ? { ...base, margin: `0 ${space.xl}px ${space.xl}px`, padding: space.xl, borderRadius: shape.card, background: colors.surface, border: `1px solid ${colors.border}` }
    : {
        ...base, ...glass, position: 'fixed', right: space.xxl, bottom: space.xxl, zIndex: z.recorder, width: PANEL_WIDTH,
        maxWidth: `calc(100vw - ${space.huge + space.md}px)`, padding: space.xxl, borderRadius: shape.popover,
      };
  return (
    <div data-surface="" data-pa-launcher-footer={docked ? undefined : ''} data-docked={docked ? 'true' : 'false'}
      role={role} aria-label={label} aria-hidden={leaving ? true : undefined}
      {...(leaving ? ({ inert: '' } as Record<string, string>) : null)}
      className={leaving ? 'pa-mtg-out' : 'pa-mtg-in'} style={{ ...frame, ...style, ...(leaving ? { pointerEvents: 'none' } : null) }}>
      <MeetingMotionStyles />
      {children}
    </div>
  );
}
