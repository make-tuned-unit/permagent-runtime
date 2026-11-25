/**
 * RailStatus: the quiet status widget at the bottom of the rail, above the
 * Collapse control. A label, one value and an optional meter, e.g.
 * "Spent today  $1.42 of $5" or "3 agents running". Quiet by design: muted
 * text, a hairline meter in a NEUTRAL ink (accent discipline: cyan is for the
 * one action, the active nav item and live dots), no glass, no icons.
 *
 * This is the PRIMITIVE and the SLOT only. Nothing in the shipped app passes
 * data to it yet: `<Sidebar status={...}>` renders it when given props and
 * renders nothing otherwise, so no number is ever invented. TODO(wire): feed
 * today's model spend vs budget, or the running-agent count, from real state.
 *
 *   <RailStatus open label="Spent today" value="$1.42 of $5" progress={0.28} />
 *
 * Collapsed rail: renders nothing (the rail has no room for words); the value
 * is in `title` for the tooltip the caller may add.
 */
import type { CSSProperties } from 'react';
import { font, radius, space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';

export interface RailStatusProps {
  label: string;
  value: string;
  /** 0..1; omit for a status with no meter. Clamped. */
  progress?: number;
  open: boolean;
  style?: CSSProperties;
}

export function RailStatus({ label, value, progress, open, style }: RailStatusProps) {
  const { colors } = useTheme();
  if (!open) return null;
  const p = progress === undefined ? undefined : Math.min(1, Math.max(0, progress));
  return (
    <div
      role="status"
      data-testid="rail-status"
      style={{
        margin: `${space.sm}px ${space.xl}px 0`, padding: `${space.md}px ${space.lg}px`,
        borderRadius: radius.md, background: colors.fillSubtle,
        fontFamily: font.body, fontSize: textSize.micro, color: colors.textMuted,
        display: 'flex', flexDirection: 'column', gap: space.xs, ...style,
      }}
    >
      <div style={{ display: 'flex', justifyContent: 'space-between', gap: space.md }}>
        <span>{label}</span>
        <span style={{ color: colors.text, fontWeight: 600 }}>{value}</span>
      </div>
      {p !== undefined && (
        <div aria-hidden style={{ height: 3, borderRadius: radius.xxs, background: colors.fillActive, overflow: 'hidden' }}>
          <div data-testid="rail-status-meter" style={{ width: `${Math.round(p * 100)}%`, height: '100%', background: colors.textMuted }} />
        </div>
      )}
    </div>
  );
}
