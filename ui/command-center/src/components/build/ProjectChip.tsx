import { useState, useRef, useEffect, type CSSProperties } from 'react';
import { FiChevronDown, FiFolder } from 'react-icons/fi';
import { font, radius, space, textSize, transition } from '../../styles/tokens';
import { useProjects, Project } from './useProjects';
import { useTheme } from '../../styles/useTheme';
import { useCommandCenter, navigateToTool } from '../../lib/store';
import { Button, sizeVars } from '../common/Button';
import { launchTooltip, SUBSCRIPTION_FIRST_HINT } from '../grow/codingAgents';
import { HarnessRouteDetails } from './HarnessRouteDetails';
import { harnessLaunchDetail, harnessLaunchLine, useHarnessLaunchRoute } from './harnessRoute';

import { Tooltip } from '../common/Tooltip';
import { listenOutsideClick } from '../../lib/outsideClick';
import { Expand } from '../common/Expand';
import { Presence } from '../common/Presence';
import { useGlass } from '../common/Glass';
const PERSONAL_ID = '00000000-0000-0000-0000-000000000001';

interface Props {
  onLaunch: (project: Project, agent: string) => void;
  onVisitSite: (url: string) => void;
}

export function ProjectChip({ onLaunch, onVisitSite }: Props) {
  const { colors } = useTheme();
  const panelGlass = useGlass('panel');
  const { projects, loading, error, retry, touch } = useProjects();
  const [open, setOpen] = useState(false);
  const [sortMode, setSortMode] = useState<'recent' | 'az'>('recent');
  const ref = useRef<HTMLDivElement>(null);
  const pushOverlay = useCommandCenter(s => s.pushBrowserOverlay);
  const popOverlay = useCommandCenter(s => s.popBrowserOverlay);
  // Build's half of the one shared project selection (J7). The chip now says
  // which project the app is on rather than the generic word "Projects", and
  // launching from it moves that selection.
  //
  // THE ESCAPE HATCH, stated: terminal tabs keep their own `rootPath`, fixed
  // when the tab was created. Changing the current project changes what the
  // NEXT launch targets — it never re-points a shell somebody is working in.
  const currentProjectId = useCommandCenter(s => s.currentProjectId);
  const setCurrentProject = useCommandCenter(s => s.setCurrentProject);

  // Hide native browser webview while dropdown is open (z-index fix)
  useEffect(() => {
    if (open) { pushOverlay(); return () => { popOverlay(); }; }
  }, [open, pushOverlay, popOverlay]);

  // Close dropdown on outside click
  useEffect(() => {
    if (!open) return;
    // On the click, not the press (C6, WCAG 2.5.2).
    return listenOutsideClick(t => !ref.current || ref.current.contains(t), () => setOpen(false));
  }, [open]);

  const sorted = [...projects].sort((a, b) => {
    // Personal always first
    if (a.id === PERSONAL_ID) return -1;
    if (b.id === PERSONAL_ID) return 1;
    if (sortMode === 'az') return a.name.localeCompare(b.name);
    return new Date(b.lastOpenedAt).getTime() - new Date(a.lastOpenedAt).getTime();
  });

  const handleLaunch = (project: Project, agent: string) => {
    touch(project.id);
    setCurrentProject(project.id);
    onLaunch(project, agent);
    setOpen(false);
  };

  const handleVisit = (project: Project) => {
    if (!project.siteUrl) return;
    touch(project.id);
    setCurrentProject(project.id);
    onVisitSite(project.siteUrl);
    setOpen(false);
  };

  const current = projects.find(p => p.id === currentProjectId) ?? null;

  // This chip is the only way to launch a coding agent against a project, so
  // it is never removed: a daemon failure, an empty list and a load in flight
  // are three different sentences inside it, not one missing control.
  return (
    <div ref={ref} style={{ position: 'relative' }}>
      {/* Chip button */}
      <Tooltip content={error ? "Couldn't load your projects" : undefined}>
        <Button size="legacy"
          colors={colors}
          data-testid="project-chip"
          onClick={() => setOpen(!open)}
          style={{
            '--pa-btn-bg': colors.cyanSoft,
            '--pa-btn-fg': colors.textMuted,
            '--pa-btn-border': error ? colors.danger : colors.border,
            '--pa-btn-bg-hover': colors.cyanGlow,
            '--pa-btn-fg-hover': colors.text,
            '--pa-btn-border-hover': error ? colors.danger : colors.borderHi,
            '--pa-btn-bg-active': colors.cyanSoft,
            '--pa-btn-pad': '0 10px',
            '--pa-btn-radius': `${radius.sm}px`,
            height: 28,
            fontFamily: font.body,
          } as CSSProperties}
        >
          <FiFolder size={10} />
          <span style={{ maxWidth: 160, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
            {current ? current.name : 'Projects'}
          </span>
          <FiChevronDown size={8} />
        </Button>
      </Tooltip>

      {/* Dropdown */}
      <Presence show={open} anchorRef={ref}>
<div style={{
          // Anchored to the chip's LEFT edge so the menu opens rightward
          // across the header, not off toward the browser pane.
          position: 'absolute', top: '100%', left: 0, marginTop: space.xs,
          minWidth: 280, maxHeight: 360, overflowY: 'auto',
          ...panelGlass, border: `1px solid ${colors.border}`,
          borderRadius: radius.md,
          zIndex: 50, padding: '4px 0',
        }}>
          {loading && (
            <div style={{ padding: `${space.lg}px ${space.xl}px`, fontSize: textSize.micro, color: colors.textDim, fontFamily: font.body }}>
              Loading your projects…
            </div>
          )}

          {!loading && error && (
            <div style={{ padding: `${space.lg}px ${space.xl}px`, display: 'flex', flexDirection: 'column', gap: space.md, alignItems: 'flex-start' }}>
              <div style={{ fontSize: textSize.caption, fontWeight: 600, color: colors.danger, fontFamily: font.body }}>
                Couldn't load your projects
              </div>
              <div style={{ fontSize: textSize.micro, color: colors.textDim, fontFamily: font.body, lineHeight: 1.45 }}>
                The projects service didn't respond. Check that the daemon is running.
              </div>
              <Button size="legacy" colors={colors} type="button" onClick={() => retry()}>Retry</Button>
            </div>
          )}

          {!loading && !error && projects.length === 0 && (
            <div style={{ padding: `${space.lg}px ${space.xl}px`, display: 'flex', flexDirection: 'column', gap: space.md, alignItems: 'flex-start' }}>
              <div style={{ fontSize: textSize.caption, color: colors.textMuted, fontFamily: font.body, lineHeight: 1.45 }}>
                No active projects yet — add one in Projects.
              </div>
              <Button size="legacy"
                colors={colors}
                type="button"
                onClick={() => { setOpen(false); navigateToTool('projects'); }}
              >
                Open Projects
              </Button>
            </div>
          )}

          {/* Sort toggle */}
          {!loading && !error && projects.length > 0 && (
          <div style={{
            padding: `${space.sm}px ${space.lg}px`, display: 'flex', gap: space.md,
            borderBottom: `1px solid ${colors.border}`, marginBottom: space.xxs,
          }}>
            {(['recent', 'az'] as const).map(mode => (
              <Button
                key={mode}
                colors={colors}
                variant="bare"
                onClick={() => setSortMode(mode)}
                size="small"
                style={{
                  '--pa-btn-bg': sortMode === mode ? colors.cyanSoft : 'transparent',
                  '--pa-btn-fg': sortMode === mode ? colors.text : colors.textDim,
                  '--pa-btn-bg-hover': sortMode === mode ? colors.cyanSoft : colors.surfaceHi,
                  '--pa-btn-fg-hover': colors.text,
                  '--pa-btn-bg-active': sortMode === mode ? colors.cyanSoft : colors.surfaceHi,
                  fontFamily: font.body,
                } as CSSProperties}
              >
                {mode === 'recent' ? 'Recent' : 'A-Z'}
              </Button>
            ))}
          </div>
          )}

          {sorted.map(project => (
            <ProjectRow
              key={project.id}
              project={project}
              isCurrent={project.id === currentProjectId}
              onLaunch={handleLaunch}
              onVisit={handleVisit}
            />
          ))}
        </div>
</Presence>
    </div>
  );
}

function ProjectRow({
project, isCurrent, onLaunch, onVisit }: {
  project: Project;
  /** The app's current project — opened here, in Projects, or in Grow. */
  isCurrent: boolean;
  onLaunch: (p: Project, agent: string) => void;
  onVisit: (p: Project) => void;
}) {
  const { colors } = useTheme();
  // The one the app is already on opens ready to launch: it is the row the
  // user came here for.
  const [expanded, setExpanded] = useState(isCurrent);

  return (
    <div style={{ padding: '0 4px' }}>
      {/* A disclosure toggle, not an action: it opens the agent row below it and
          there is nothing to await, so the pending floor and the success tick
          would both be wrong for it. It takes the shared `.pa-btn` interaction
          rules directly instead — same treatment as FinanceView's PickRow — so
          its name and chevron stay its own flex children. */}
      <button
        type="button"
        className="pa-btn pa-btn--row"
        aria-expanded={expanded}
        aria-controls={`project-agents-${project.id}`}
        onClick={() => setExpanded(!expanded)}
        style={{
          '--pa-btn-bg': expanded ? colors.cyanSoft : 'transparent',
          '--pa-btn-fg': colors.text,
          '--pa-btn-bg-hover': expanded ? colors.cyanSoft : colors.surfaceHi,
          '--pa-btn-bg-active': expanded ? colors.cyanSoft : colors.surface,
          // C7: the large control box (a '7px 8px' pad), keeping its row
          // corner — a full-width row, not a capsule, and no press scale
          // (.pa-btn--row).
          ...sizeVars('large'),
          '--pa-btn-radius': `${radius.sm}px`,
          display: 'flex', width: '100%', textAlign: 'left',
          justifyContent: 'flex-start', gap: space.md,
          fontFamily: font.body,
        } as CSSProperties}
      >
        <span style={{ flex: 1, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
          {project.name}
        </span>
        {isCurrent && (
          <span
            data-testid="project-chip-current"
            style={{ fontSize: textSize.micro, fontFamily: font.mono, color: colors.accentText, flexShrink: 0 }}
          >
            current
          </span>
        )}
        <FiChevronDown
          size={8} color={colors.textDim}
          style={{ transform: expanded ? 'rotate(180deg)' : 'none', transition: transition('hover', 'transform') }}
        />
      </button>

      <Expand open={expanded}>
<ProjectAgents project={project} onLaunch={onLaunch} onVisit={onVisit} />
</Expand>
    </div>
  );
}

/**
 * The launch row under an expanded project. Its own component so the harness
 * route is read from the daemon each time a row opens (the user may have
 * changed models since), not once when the chip mounted.
 */
function ProjectAgents({ project, onLaunch, onVisit }: {
  project: Project;
  onLaunch: (p: Project, agent: string) => void;
  onVisit: (p: Project) => void;
}) {
  const { colors } = useTheme();
  // 2026-11-06, flow-tests Area 3 B1: name the model the Permagent button
  // starts on, its price, and whether it is the user's choice — BEFORE launch.
  const configRev = useCommandCenter(s => s.configRev);
  const harnessRoute = useHarnessLaunchRoute(configRev);
  return (
        <div id={`project-agents-${project.id}`} style={{ padding: `${space.xs}px ${space.md}px ${space.md}px ${space.md}px`, display: 'flex', gap: space.sm, flexWrap: 'wrap' }}>
          <div
            data-testid="subscription-first-hint"
            style={{
              width: '100%',
              fontSize: textSize.micro,
              fontFamily: font.body,
              color: colors.textDim,
              lineHeight: 1.35,
              marginBottom: space.xxs,
            }}
          >
            {SUBSCRIPTION_FIRST_HINT}
          </div>
          <ActionBtn
            label="Claude"
            disabled={!project.rootPath}
            tooltip={launchTooltip('claude', !!project.rootPath)}
            onClick={() => onLaunch(project, 'claude')}
          />
          <ActionBtn
            label="Codex"
            disabled={!project.rootPath}
            tooltip={launchTooltip('codex', !!project.rootPath)}
            onClick={() => onLaunch(project, 'codex')}
          />
          <ActionBtn
            label="Cursor"
            disabled={!project.rootPath}
            tooltip={launchTooltip('cursor-agent', !!project.rootPath)}
            // `cursor-agent`, not the `agent` symlink its installer also drops
            // in ~/.local/bin: "agent" is generic enough to collide with an
            // unrelated binary already on PATH.
            onClick={() => onLaunch(project, 'cursor-agent')}
          />
          <ActionBtn
            label="Permagent"
            disabled={!project.rootPath}
            tooltip={launchTooltip(
              'permagent run --recipe permagent-coding --interactive',
              !!project.rootPath,
              harnessRoute ? harnessLaunchDetail(harnessRoute) : null,
            )}
            onClick={() => onLaunch(project, 'permagent run --recipe permagent-coding --interactive')}
          />
          <ActionBtn
            label="Visit Site"
            disabled={!project.siteUrl}
            tooltip={!project.siteUrl ? "Add a site URL to open the project's site." : undefined}
            onClick={() => onVisit(project)}
          />
          {harnessRoute && (
            <div
              data-testid="permagent-launch-route"
              style={{
                width: '100%',
                fontSize: textSize.micro,
                fontFamily: font.mono,
                color: harnessRoute.differsFromChosen ? (colors.warning ?? colors.textMuted) : colors.textDim,
                lineHeight: 1.35,
                overflowWrap: 'anywhere',
              }}
            >
              Permagent {harnessLaunchLine(harnessRoute)}
              <HarnessRouteDetails route={harnessRoute} launcher />
            </div>
          )}
        </div>
  );
}

function ActionBtn({
label, disabled, tooltip, onClick }: {
  label: string; disabled?: boolean; tooltip?: string; onClick: () => void;
}) {
  const { colors } = useTheme();
  // `disabled` here has always been a look plus a dropped handler, never the
  // DOM attribute — the `title` explaining WHY it can't be pressed only shows
  // on a pointer-eventful element. Left exactly as it was; the button now
  // simply holds its resting look on hover when it is in that state.
  return (
    <Tooltip content={tooltip}>
      <Button
        colors={colors}
        onClick={disabled ? undefined : onClick}
        // R3: the state is stated as well as drawn — aria-disabled, not the
        // DOM attribute, so it keeps its tab stop and its tooltip.
        aria-disabled={disabled || undefined}
        size="regular"
        style={{
          '--pa-btn-bg': disabled ? colors.border : colors.cyanSoft,
          '--pa-btn-fg': disabled ? colors.textDim : colors.accentText,
          '--pa-btn-border': disabled ? colors.border : colors.borderHi,
          '--pa-btn-bg-hover': disabled ? colors.border : colors.cyanGlow,
          '--pa-btn-border-hover': disabled ? colors.border : colors.cyan,
          '--pa-btn-bg-active': disabled ? colors.border : colors.cyanSoft,
          // C7: the medium control box (it was '0 8px' pinned at 24px with a
          // 10px label; the size's corner is the shape.control it had).
          fontFamily: font.body,
          cursor: disabled ? 'not-allowed' : 'pointer',
          opacity: disabled ? 0.5 : 1,
        } as CSSProperties}
      >
        {label}
      </Button>
    </Tooltip>
  );
}
