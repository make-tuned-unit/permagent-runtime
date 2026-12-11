/**
 * PanelFrame — the surface the live panel, the after card and the recovered
 * meeting card sit in.
 *
 *  Floating (chat dock closed): bottom right, 16px from the window edges,
 *    `useGlass('panel')`, radius `shape.popover`, no border colour, no red.
 *  Docked (chat dock open): a glass card in the dock's column (`cardAttrs`:
 *    glass under the native material, `colors.surface` with a hairline elsewhere),
 *    no backdrop filter of its own (the in-app browser paints over anything that
 *    floats, so the dock is its home).
 * It arrives with the local enter (0.97 -> 1 + opacity, origin toward the rail).
 */
import type { CSSProperties, ReactNode } from 'react';
import { font, shape, space, z } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { useGlass } from '../common/Glass';
import { cardAttrs } from '../common/Card';
import { SurfaceSignal } from '../common/SurfaceSignal';
import { useSurfaceMotion } from '../common/useSurfaceMotion';
import { MeetingMotionStyles } from './meetingMotion';

const isMeetingActivity = (t: { source: string }) => t.source === 'meetings';
const never = () => false;

export const PANEL_WIDTH = 360;

export function PanelFrame({ docked, label, children, role = 'group', style, leaving, signal }: {
  docked: boolean; label: string; children: ReactNode; role?: 'group' | 'status'; style?: CSSProperties;
  /** Set by useExitFrame while the surface fades out. */
  leaving?: boolean;
  /** The live panel only: it shows the recording start and stop signals. */
  signal?: boolean;
}) {
  const { colors } = useTheme();
  const signalRef = useSurfaceMotion(signal ? 'meeting-panel' : 'meeting-panel-unused', signal ? isMeetingActivity : never);
  const glass = useGlass('panel');
  const base: CSSProperties = {
    boxSizing: 'border-box', display: 'flex', flexDirection: 'column', gap: space.xl, fontFamily: font.body, color: colors.text,
    '--pa-mtg-origin': 'left bottom',
  } as CSSProperties;
  const frame: CSSProperties = docked
    ? { ...base, position: 'relative', margin: `0 ${space.xl}px ${space.xl}px`, padding: space.xl, borderRadius: shape.card, background: colors.surface, border: `1px solid ${colors.border}` }
    : {
        ...base, ...glass, position: 'fixed', right: space.xxl, bottom: space.xxl, zIndex: z.recorder, width: PANEL_WIDTH,
        maxWidth: `calc(100vw - ${space.huge + space.md}px)`, padding: space.xxl, borderRadius: shape.popover,
      };
  return (
    <div ref={signalRef as (el: HTMLDivElement | null) => void} {...(docked ? cardAttrs : null)} data-surface="" data-pa-launcher-footer={docked ? undefined : ''} data-docked={docked ? 'true' : 'false'}
      role={role} aria-label={label} aria-hidden={leaving ? true : undefined}
      {...(leaving ? ({ inert: '' } as Record<string, string>) : null)}
      className={leaving ? 'pa-mtg-out' : 'pa-mtg-in'} style={{ ...frame, ...style, ...(leaving ? { pointerEvents: 'none' } : null) }}>
      <MeetingMotionStyles />
      {signal && <SurfaceSignal radius={docked ? `var(--pa-glass-card-radius, ${shape.card}px)` : `${shape.popover}px`} />}
      {children}
    </div>
  );
}
