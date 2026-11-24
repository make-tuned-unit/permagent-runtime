/**
 * Projects as a table: the same rows as the cards, for scanning. Reading
 * surface, so it is a SolidPlane. Every cell is real data: status, open tasks
 * and goals from the board, last activity from the newest card. The micro-bar
 * is a project's open tasks against the busiest project in view (a relative
 * load), not a completion percentage; the board carries no total to divide by.
 */
import { font, radius, space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { SolidPlane } from '../common/SolidPlane';
import { relativeTimeAgo } from '../../lib/time-decay';
import { PERSONAL_ID, type Project } from './types';
import type { ProjectSignal } from './useProjectSignals';
import { initials, statusTone } from './projectStatus';

const COLS = 'minmax(220px, 2.4fr) 110px minmax(120px, 1fr) 70px 120px';

export function ProjectTable({ projects, signals, onOpen }: {
  projects: Project[];
  signals: Record<string, ProjectSignal | undefined>;
  onOpen: (id: string) => void;
}) {
  const { colors } = useTheme();
  const maxOpen = Math.max(1, ...projects.map(p => signals[p.id]?.openTasks ?? 0));
  const head = { fontSize: textSize.micro, color: colors.textDim, fontWeight: 600 } as const;
  return (
    <SolidPlane tone="surface" radius={radius.lg} data-testid="projects-table">
      <div role="table" aria-label="Projects" style={{ overflowY: 'auto', fontFamily: font.body }}>
        <div role="row" style={{ display: 'grid', gridTemplateColumns: COLS, gap: space.lg, padding: `${space.md}px ${space.xl}px`, borderBottom: `1px solid ${colors.border}` }}>
          <span role="columnheader" style={head}>Project</span>
          <span role="columnheader" style={head}>Status</span>
          <span role="columnheader" style={head}>Open tasks</span>
          <span role="columnheader" style={head}>Goals</span>
          <span role="columnheader" style={head}>Last activity</span>
        </div>
        {projects.length === 0 && (
          <div style={{ padding: space.xxl, fontSize: textSize.small, color: colors.textMuted }}>No projects match.</div>
        )}
        {projects.map(p => {
          const sig = signals[p.id];
          const tone = statusTone(p.status);
          const open = sig?.openTasks ?? 0;
          return (
            <div
              key={p.id} role="row" tabIndex={0} className="pa-pressable"
              aria-label={`Open project ${p.name}`}
              onClick={() => onOpen(p.id)}
              onKeyDown={e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); onOpen(p.id); } }}
              style={{ display: 'grid', gridTemplateColumns: COLS, gap: space.lg, alignItems: 'center', padding: `${space.md}px ${space.xl}px`, borderBottom: `1px solid ${colors.border}`, cursor: 'pointer' }}
            >
              <span role="cell" style={{ display: 'flex', alignItems: 'center', gap: space.lg, minWidth: 0 }}>
                <span aria-hidden="true" style={{ width: 28, height: 28, borderRadius: radius.md, background: colors.fillHover, color: colors.textMuted, display: 'inline-flex', alignItems: 'center', justifyContent: 'center', fontSize: textSize.micro, fontWeight: 700, flexShrink: 0 }}>{initials(p.name)}</span>
                <span style={{ minWidth: 0 }}>
                  <span style={{ display: 'block', fontSize: textSize.small, fontWeight: 600, color: colors.text, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{p.name}</span>
                  {p.description && <span style={{ display: 'block', fontSize: textSize.caption1, color: colors.textMuted, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{p.description}</span>}
                </span>
              </span>
              <span role="cell" style={{ display: 'inline-flex', alignItems: 'center', gap: space.sm, fontSize: textSize.caption1, color: colors[tone.text] }}>
                <span aria-hidden="true" style={{ width: 8, height: 8, borderRadius: '50%', background: colors[tone.dot] }} />
                {p.id === PERSONAL_ID ? 'Default' : tone.label}
              </span>
              <span role="cell" style={{ display: 'flex', alignItems: 'center', gap: space.md }}>
                {sig ? (<>
                  <span aria-hidden="true" style={{ flex: 1, height: 4, borderRadius: radius.xs, background: colors.fillHover, overflow: 'hidden' }}>
                    <span style={{ display: 'block', height: '100%', width: `${Math.round((open / maxOpen) * 100)}%`, background: colors.textMuted, borderRadius: radius.xs }} />
                  </span>
                  <span style={{ fontSize: textSize.caption1, color: colors.text, fontVariantNumeric: 'tabular-nums', minWidth: 18, textAlign: 'right' }}>{open}</span>
                </>) : <span style={{ color: colors.textDim }}>—</span>}
              </span>
              <span role="cell" style={{ fontSize: textSize.caption1, color: colors.text, fontVariantNumeric: 'tabular-nums' }}>{sig ? sig.goalsInFlight : '—'}</span>
              <span role="cell" style={{ fontSize: textSize.caption1, color: colors.textMuted }}>
                {sig?.lastActivityAt ? (relativeTimeAgo(sig.lastActivityAt) || 'just now') : '—'}
              </span>
            </div>
          );
        })}
      </div>
    </SolidPlane>
  );
}
