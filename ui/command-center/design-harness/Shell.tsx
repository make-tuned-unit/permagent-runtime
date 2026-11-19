/**
 * The app window the mockups sit in: the sidebar rail and a content column,
 * drawn with the real tokens at the real shell geometry (`shell.rail.open`,
 * `shell.titlebar`). The rail rows are inert stand-ins for `SidebarRow`
 * (same height, padding, corner and colours) so they are not counted as
 * controls of the surface under review.
 */
import type { CSSProperties, ReactNode } from 'react';
import { FiBell, FiClock, FiCode, FiFolder, FiHome, FiList, FiMic, FiSettings, FiShare2, FiZap } from 'react-icons/fi';
import {
  font, glassSeamShadow, metrics, radius, shape, shell, space, tabularNums, textSize, type,
} from '../src/styles/tokens';
import { useTheme } from '../src/styles/useTheme';

/** The window size: 1280 x 800 unless the URL asks for another (`?w=1024&h=640`). */
const query = new URLSearchParams(typeof window === 'undefined' ? '' : window.location.search);
export const FRAME = { width: Number(query.get('w')) || 1280, height: Number(query.get('h')) || 800 } as const;

function RailRow({ icon, label, active, live, trailing, collapsed }: {
  icon: ReactNode; label: string; active?: boolean; live?: boolean; trailing?: ReactNode; collapsed?: boolean;
}) {
  const { colors } = useTheme();
  return (
    <div style={{
      display: 'flex', alignItems: 'center', gap: space.xl,
      height: metrics.row.sidebarLarge, margin: `0 ${space.md}px`, padding: collapsed ? 0 : `0 ${space.xl}px`, justifyContent: collapsed ? 'center' : undefined,
      borderRadius: shape.selection, position: 'relative',
      background: active ? colors.cyanSoft : 'transparent',
      border: `1px solid ${active ? colors.borderHi : 'transparent'}`,
      color: active ? colors.accentText : colors.textMuted,
      fontFamily: font.body, fontSize: textSize.small, fontWeight: active ? 600 : 500,
    }}>
      {active && <span aria-hidden style={{ position: 'absolute', left: -8, top: '50%', width: 3, height: 18, marginTop: -9, borderRadius: shape.mark, background: colors.cyan }} />}
      <span style={{ display: 'inline-flex', flexShrink: 0, position: 'relative' }}>
        {icon}
        {live && <span aria-hidden style={{ position: 'absolute', top: -2, right: -3, width: 7, height: 7, borderRadius: radius.pill, background: colors.dangerStrong }} />}
      </span>
      {!collapsed && <span style={{ whiteSpace: 'nowrap', flex: 1 }}>{label}</span>}
      {!collapsed && trailing}
    </div>
  );
}

export type RailSpot = 'home' | 'projects' | 'build' | 'meetings' | 'record';

export function Shell({ at, recording, children, overlay, recordSlot, aboveRecord, collapsed }: {
  /** What the rail shows right above Record (the call offer's block). */
  aboveRecord?: ReactNode;
  /** The collapsed rail: icons only. */
  collapsed?: boolean;
  /** The REAL Record row (MeetingRecorder), in place of the stand-in row. */
  recordSlot?: ReactNode;
  /** Which rail row is current. `record` marks the Record row as the popover's anchor. */
  at: RailSpot;
  /** A meeting is live: the Record row shows the elapsed time and a red dot. */
  recording?: string;
  children: ReactNode;
  /** Floating layer (popover, live panel), positioned against the window. */
  overlay?: ReactNode;
}) {
  const { colors, gradient, theme } = useTheme();
  const frame: CSSProperties = {
    width: FRAME.width, height: FRAME.height, display: 'flex', position: 'relative', overflow: 'hidden',
    background: gradient.workspace, color: colors.text, fontFamily: font.body,
  };
  const g = 18;
  return (
    <div style={frame} data-frame>
      <div style={{
        width: collapsed ? shell.rail.collapsed : shell.rail.open, flexShrink: 0, display: 'flex', flexDirection: 'column', gap: space.xs,
        padding: '0 0 14px', background: gradient.sidebar,
        boxShadow: glassSeamShadow(theme, 'glassHi', 'right'), position: 'relative', zIndex: 2,
      }}>
        <div style={{ height: shell.titlebar, flexShrink: 0, display: 'flex', alignItems: 'center', gap: 9, paddingLeft: shell.trafficLights.x }}>
          {['#FF5F57', '#FEBC2E', '#28C840'].map(c => (
            <span key={c} aria-hidden style={{ width: shell.trafficLights.buttonSize, height: shell.trafficLights.buttonSize, borderRadius: radius.pill, background: c }} />
          ))}
        </div>
        {!collapsed && <div style={{ padding: '0 14px 14px', ...type.headline, color: colors.text }}>Permagent</div>}
        {collapsed && <div style={{ height: 14 + 20 }} />}
        <RailRow collapsed={collapsed} icon={<FiHome size={g} />} label="Home" active={at === 'home'} />
        <RailRow collapsed={collapsed} icon={<FiFolder size={g} />} label="Projects" active={at === 'projects'} />
        <RailRow collapsed={collapsed} icon={<FiCode size={g} />} label="Build" active={at === 'build'} />
        <RailRow collapsed={collapsed} icon={<FiZap size={g} />} label="Automate" />
        <RailRow collapsed={collapsed} icon={<FiShare2 size={g} />} label="Brain" />
        <div style={{ flex: 1 }} />
        {aboveRecord}
        {recordSlot ?? (
          <RailRow
            collapsed={collapsed}
            icon={<FiMic size={g} />}
            label={recording ? 'Recording' : 'Record'}
            active={at === 'record'}
            live={Boolean(recording)}
            trailing={recording ? <span style={{ ...tabularNums, fontSize: textSize.micro, color: colors.textMuted }}>{recording}</span> : undefined}
          />
        )}
        <RailRow collapsed={collapsed} icon={<FiList size={g} />} label="Meetings" active={at === 'meetings'} />
        <RailRow collapsed={collapsed} icon={<FiClock size={g} />} label="History" />
        <RailRow collapsed={collapsed} icon={<FiBell size={g} />} label="Notifications" />
        <RailRow collapsed={collapsed} icon={<FiSettings size={g} />} label="Settings" />
      </div>
      <div style={{ flex: 1, minWidth: 0, display: 'flex', flexDirection: 'column', position: 'relative' }}>
        {children}
      </div>
      {overlay}
    </div>
  );
}

/** What the owner was looking at when the meeting started: a project page.
 *  Real words on purpose, so the glass panel has something to sit over. */
export function ProjectBackdrop({ dimmed }: { dimmed?: boolean }) {
  const { colors } = useTheme();
  const panel: CSSProperties = {
    background: colors.surface, border: `1px solid ${colors.border}`, borderRadius: shape.card,
    boxShadow: colors.cardShadow, padding: space.xxl, display: 'flex', flexDirection: 'column', gap: space.lg,
  };
  const row = (title: string, meta: string) => (
    <div key={title} style={{ display: 'flex', alignItems: 'baseline', gap: space.xl, fontSize: textSize.body }}>
      <span style={{ flex: 1, minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{title}</span>
      <span style={{ color: colors.textDim, fontSize: textSize.caption, flexShrink: 0 }}>{meta}</span>
    </div>
  );
  return (
    <div aria-hidden style={{ display: 'flex', flexDirection: 'column', flex: 1, minHeight: 0, opacity: dimmed ? 0.9 : 1 }}>
      <div style={{ padding: `${space.xxl}px ${space.huge}px`, minHeight: 64, boxSizing: 'border-box', borderBottom: `1px solid ${colors.border}` }}>
        <div style={{ ...type.title }}>Acme renewal</div>
        <div style={{ ...type.micro, color: colors.textMuted, marginTop: space.xxs }}>Renewal closes 12 December</div>
      </div>
      <div style={{ padding: space.huge, display: 'grid', gridTemplateColumns: '1fr 1fr', gap: space.xxl, alignContent: 'start' }}>
        <div style={panel}>
          <div style={{ ...type.label, color: colors.textDim }}>Tasks</div>
          {row('Draft the 12-month renewal quote', 'In progress')}
          {row('Pull seat usage for the last two quarters', 'To do')}
          {row('Confirm the security questionnaire is current', 'To do')}
          {row('Book the January reporting pilot kickoff', 'Waiting')}
        </div>
        <div style={panel}>
          <div style={{ ...type.label, color: colors.textDim }}>Notes</div>
          {row('Pricing call with Dana', '12 Nov')}
          {row('What the reporting add-on needs to cover', '9 Nov')}
          {row('Renewal timeline', '2 Nov')}
        </div>
        <div style={{ ...panel, gridColumn: '1 / span 2' }}>
          <div style={{ ...type.label, color: colors.textDim }}>People</div>
          {row('Dana Whitfield', 'Head of Operations, Acme')}
          {row('Priya Raman', 'Data lead, Acme')}
          {row('Marcus Lee', 'Procurement, Acme')}
        </div>
      </div>
    </div>
  );
}
