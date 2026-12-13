import { useState, useEffect, useLayoutEffect, useCallback, useRef, type CSSProperties } from 'react';
import { concentric, duration, ease, font, radius, space, textSize, z, transition, pressScale, pageInset } from '../../styles/tokens';
import { Button, sizeVars } from '../common/Button';
import { useGlass } from '../common/Glass';
import { Menu, MenuItem } from '../common/Popover';
import { SearchField, Select, TextField } from '../common/Field';
import { useTheme } from '../../styles/useTheme';
import { apiFetch } from '../../lib/api';
import { insertRoadmapGoal } from '../../lib/roadmapClient';
import { toast } from '../../lib/notifications';
import { useGoalEvents } from '../../lib/useGoalEvents';
import { createVelocityTracker, ghostPosition, useGhostSettle } from '../../lib/dragGhost';
import { useCommandCenter } from '../../lib/store';
import { ProjectWorkspace } from './ProjectWorkspace';
import { CardDetailModal } from './CardDetailModal';
import { PERSONAL_ID, CANCELLABLE_STATES, type Project, type BoardColumn, type Card } from './types';
import { ViewHeader } from '../common/ViewHeader';
import { StateBlock } from '../common/StateBlock';
import { Chip } from '../common/Chip';
import { relativeTimeAgo } from '../../lib/time-decay';
import { useProjectSignals, type ProjectSignal } from './useProjectSignals';
import './projectsCollection.css';


import { Tooltip } from '../common/Tooltip';
import { Expand } from '../common/Expand';
import { GlassView } from '../common/GlassView';
import { cardAttrs } from '../common/Card';
import { Segmented } from '../common/SegmentedControl';
import { ProjectTable } from './ProjectTable';
import { statusTone } from './projectStatus';
import { useWorkspaceVisible } from '../../lib/workspaceVisibility';
function isProject(value: unknown): value is Project {
  if (!value || typeof value !== 'object') return false;
  const project = value as Record<string, unknown>;
  return typeof project.id === 'string'
    && typeof project.slug === 'string'
    && typeof project.name === 'string'
    && typeof project.status === 'string';
}

// ── Main component ─────────────────────────────────────────────────────────

/**
 * Emit a ProjectSelected activity event via Tauri IPC (fire-and-forget).
 *
 * `sessionId` is the id of the chat session this selection led to — pass it
 * whenever one is in scope (e.g. a "start chat in this project" action).
 * Opening a project's board with no chat session attached is a genuine,
 * sessionless selection: `sessionId` stays absent there, and `session_id` is
 * still sent explicitly as `null` (never omitted) to match the daemon's
 * ActivityEvent shape — never fabricate an id.
 */
function emitProjectSelected(project: Project, sessionId: string | null = null) {
  // Project navigation also works in the browser; this optional native
  // activity signal does not. Importing the JS package alone is not a bridge.
  if (typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window)) return;
  import('@tauri-apps/api/core')
    .then(({ invoke }) => {
      return invoke('emit_activity', {
        event_type: 'project_selected',
        source_surface: 'project_picker',
        payload: { project_id: project.id, project_name: project.name },
        session_id: sessionId,
        project_id: `project:${project.slug}`,
      });
    })
    .catch(() => { /* best-effort activity must not break project navigation */ });
}

export function ProjectsView() {
  const { colors } = useTheme();
  const workspaceVisible = useWorkspaceVisible();
  const [projects, setProjects] = useState<Project[]>([]);
  // The selection is shared with Grow and Build now (J7), and remembered
  // across launches by the store rather than by this view.
  const activeProjectId = useCommandCenter(s => s.currentProjectId);
  const setActiveProjectId = useCommandCenter(s => s.setCurrentProject);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState(false);
  const pendingProjectNavigation = useCommandCenter(s => s.pendingProjectNavigation);
  const setPendingProjectNavigation = useCommandCenter(s => s.setPendingProjectNavigation);
  // #629 multi-client liveness: `project_changed` on /events bumps this, so a
  // status drag / create / delete from another device pushes instantly instead
  // of waiting for the 5s poll (which stays as the backstop).
  const projectsRev = useCommandCenter(s => s.projectsRev);
  const requestGeneration = useRef(0);

  const foreground = useRef(workspaceVisible);
  const navigationRevision = useRef(0);
  useLayoutEffect(() => {
    foreground.current = workspaceVisible;
    navigationRevision.current++;
    return () => { foreground.current = false; };
  }, [workspaceVisible, activeProjectId, pendingProjectNavigation]);

  const loadProjects = useCallback(async () => {
    if (!foreground.current) return;
    const selectedAtStart = useCommandCenter.getState().currentProjectId;
    const navigationAtStart = navigationRevision.current;
    const generation = ++requestGeneration.current;
    try {
      const data = await apiFetch<unknown>('/api/projects');
      if (generation !== requestGeneration.current) return;
      if (!Array.isArray(data) || !data.every(isProject)) {
        throw new Error('Malformed projects response');
      }
      setProjects(data);
      setError(false);
      // A cached list can predate a project selected in another workspace.
      // Validate the selection only against a fresh, foreground response.
      if (foreground.current && data.length > 0 && selectedAtStart && navigationRevision.current === navigationAtStart
        && useCommandCenter.getState().currentProjectId === selectedAtStart
        && !data.some(project => project.id === selectedAtStart)) {
        setActiveProjectId(null);
      }
    } catch {
      if (generation !== requestGeneration.current) return;
      // Surface the failure instead of leaving a blank surface. Transient poll
      // failures are ignored while we already have projects on screen; only a
      // genuine load-with-nothing-to-show promotes to the error state below.
      setError(true);
    } finally {
      if (generation !== requestGeneration.current) return;
      setLoading(false);
    }
  }, [setActiveProjectId]);

  const retry = useCallback(() => { setLoading(true); loadProjects(); }, [loadProjects]);

  useEffect(() => {
    if (!workspaceVisible) {
      ++requestGeneration.current;
      return;
    }
    loadProjects();
    // Poll for new projects every 5s + refetch on window focus
    const interval = setInterval(loadProjects, 5000);
    const onFocus = () => loadProjects();
    window.addEventListener('focus', onFocus);
    return () => {
      clearInterval(interval);
      window.removeEventListener('focus', onFocus);
      ++requestGeneration.current;
    };
  }, [loadProjects, workspaceVisible]);

  // Event-driven refetch (#629): fires only on a real remote mutation.
  useEffect(() => {
    if (workspaceVisible && projectsRev > 0) loadProjects();
  }, [projectsRev, loadProjects, workspaceVisible]);

  // Agent/voice navigation: open a specific project when pendingProjectNavigation
  // is set. The id is resolved daemon-side against the LIVE project list
  // (project_resolve queries the DB), which can be AHEAD of this view's ≤5s-old
  // polled snapshot — and in the voice flow the drill-in fires seconds later,
  // only after the narration audio drains. So a target that is missing from the
  // current `projects` is NOT proof it doesn't exist. Dropping it there (the old
  // behavior) IS #266: the drill-in "reports done" but the board never changes,
  // flaky on whether the snapshot happened to be current. Instead, force ONE
  // fresh load and HOLD the pending id; clear it only once applied, or once a
  // freshly-loaded list still lacks it (a genuinely stale/deleted id) — so the
  // navigation self-heals against a lagging cache without ever looping forever.
  const refreshedForPendingRef = useRef<string | null>(null);
  useEffect(() => {
    if (!workspaceVisible || !pendingProjectNavigation || loading || projects.length === 0) return;
    const target = projects.find(p => p.id === pendingProjectNavigation);
    if (target) {
      setActiveProjectId(target.id);
      emitProjectSelected(target);
      refreshedForPendingRef.current = null;
      setPendingProjectNavigation(null);
      return;
    }
    // Absent from this snapshot. If we haven't already re-checked for THIS id,
    // force a fresh load (the snapshot may simply be stale) and keep the pending
    // id so the reloaded list can still resolve it.
    if (refreshedForPendingRef.current !== pendingProjectNavigation) {
      refreshedForPendingRef.current = pendingProjectNavigation;
      loadProjects();
      return;
    }
    // Already refreshed against the live list for this id and it's still not
    // there — a stale or deleted id. Drop it rather than hold a navigation that
    // can never resolve (and rather than re-loading on every future poll).
    refreshedForPendingRef.current = null;
    setPendingProjectNavigation(null);
  }, [workspaceVisible, pendingProjectNavigation, loading, projects, setPendingProjectNavigation, loadProjects]);

  const openProject = useCallback((id: string) => {
    setActiveProjectId(id);
    // Emit activity so agent knows which project is now active
    const project = projects.find(p => p.id === id);
    if (project) emitProjectSelected(project);
  }, [projects, setActiveProjectId]);

  const createProject = useCallback(async (name: string) => {
    const navigationAtStart = navigationRevision.current;
    const selectionAtStart = useCommandCenter.getState().currentProjectId;
    const created = await apiFetch<unknown>('/api/projects', {
      method: 'POST',
      body: JSON.stringify({ name: name.trim() }),
    });
    if (!isProject(created)) throw new Error('The project was created, but the response was incomplete. Retry to refresh the project list.');
    setProjects(current => [created, ...current.filter(project => project.id !== created.id)]);
    setError(false);
    if (foreground.current && navigationAtStart === navigationRevision.current
      && useCommandCenter.getState().currentProjectId === selectionAtStart) {
      setActiveProjectId(created.id);
      void loadProjects();
    }
  }, [loadProjects, setActiveProjectId]);

  const backToAll = useCallback(() => {
    setActiveProjectId(null);
  }, [setActiveProjectId]);

  const handleStatusChange = useCallback(async (projectId: string, newStatus: string) => {
    try {
      await apiFetch(`/api/projects/${projectId}`, {
        method: 'PATCH',
        body: JSON.stringify({ status: newStatus }),
      });
      loadProjects();
    } catch (err) {
      // Surfaced (2026-07 wiring audit): a swallowed failure left the card
      // visually snapped back with no explanation.
      toast('Couldn\'t move project', err instanceof Error ? err.message : String(err));
    }
  }, [loadProjects]);

  if (loading) {
    return (
      <GlassView style={{ width: '100%', height: '100%', display: 'grid', placeItems: 'center', color: colors.textMuted, fontFamily: font.body, fontSize: textSize.small }}>
        Loading projects...
      </GlassView>
    );
  }

  // Initial load failed with nothing to show — an explicit, recoverable dead-end
  // instead of a blank canvas.
  if (error && projects.length === 0) {
    return (
      <GlassView style={{ width: '100%', height: '100%', display: 'grid', placeItems: 'center', fontFamily: font.body }}>
        <StateBlock
          tone="error"
          title="Couldn't load projects"
          detail="The projects service didn't respond. Check that the daemon is running, then try again."
          onRetry={retry}
        />
      </GlassView>
    );
  }

  if (activeProjectId) {
    const project = projects.find(p => p.id === activeProjectId);
    // The effect above drops an id the list has lost; until it runs, show the
    // board rather than setting state during render.
    if (!project) return null;
    return (
      <ProjectWorkspace
        project={project}
        projects={projects}
        onSwitchProject={openProject}
        onBack={backToAll}
        onProjectUpdated={loadProjects}
      />
    );
  }

  return (
    <AllProjectsView projects={projects} onOpenProject={openProject} onStatusChange={handleStatusChange} onCreateProject={createProject} />
  );
}

// ── Shared empty / error state block ────────────────────────────────────────
//
// One shape for every "nothing to show" moment on the Projects surface, so an
// empty board and a failed fetch never read the same (blank) way. `error` tone
// gets a danger accent + a Retry affordance; `empty` tone is calm/dim.

// ── All Projects View — Active-dominant landing (ruling 2026-07-10) ──
//
// Progressive disclosure (the pattern behind Linear/Notion/Vercel landings):
// most projects are active, so Active IS the page — a responsive card grid.
// Paused and Archived collapse into slim disclosure strips below, expanding
// on demand and doubling as drop targets, so drag-to-change-status survives.

const SECONDARY_STATUSES = [
  { key: 'paused', label: 'Paused' },
  { key: 'archived', label: 'Archived' },
];

function AllProjectsView({
projects, onOpenProject, onStatusChange, onCreateProject }: {
  projects: Project[];
  onOpenProject: (id: string) => void;
  onStatusChange: (id: string, status: string) => Promise<void>;
  onCreateProject: (name: string) => Promise<void>;
}) {
  const { colors } = useTheme();
  useTheme();
  // White veils vanish on silver's white surfaces — flip to a faint graphite
  // tint there — which is exactly what `fillSubtle`/`fillHover` now are.
  const stripVeil = colors.fillSubtle;
  // `fillSubtle` IS this idiom, tokenised (#1162). The hand-written pair it
  // replaces predates the token and was a shade off on both themes; the token
  // carries the THEME's own ink, so one name reads as a lift on the void and
  // as a shade on the pearl without a conditional here.
  const chipVeil = colors.fillHover;
  // The chip tint, one rung up the same neutral ladder (4/7/11).
  const [dragOverCol, setDragOverCol] = useState<string | null>(null);
  const [expanded, setExpanded] = useState<Record<string, boolean>>({});
  const [query, setQuery] = useState('');
  const [createOpen, setCreateOpen] = useState(false);
  const [newProjectName, setNewProjectName] = useState('');
  const [createError, setCreateError] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  const creatingRef = useRef(false);
  const [statusFilter, setStatusFilter] = useState<'all' | 'active' | 'paused' | 'archived'>('all');
  const matches = (p: Project) => `${p.name} ${p.description} ${(p.tags ?? []).join(' ')}`.toLowerCase().includes(query.trim().toLowerCase());

  const handleDragStart = (e: React.DragEvent, projectId: string) => {
    e.dataTransfer.setData('text/plain', projectId);
    e.dataTransfer.effectAllowed = 'move';
  };

  const handleDragOver = (e: React.DragEvent, status: string) => {
    e.preventDefault();
    e.stopPropagation();
    e.dataTransfer.dropEffect = 'move';
    setDragOverCol(status);
  };

  const handleDragLeave = () => setDragOverCol(null);

  const handleDrop = (e: React.DragEvent, status: string) => {
    e.preventDefault();
    e.stopPropagation();
    setDragOverCol(null);
    const projectId = e.dataTransfer.getData('text/plain');
    if (projectId && projectId !== PERSONAL_ID) {
      onStatusChange(projectId, status);
    }
  };

  const byRecency = (a: Project, b: Project) => {
    if (a.id === PERSONAL_ID) return -1;
    if (b.id === PERSONAL_ID) return 1;
    return new Date(b.lastOpenedAt).getTime() - new Date(a.lastOpenedAt).getTime();
  };
  const active = projects.filter(p => p.status === 'active' && matches(p)).sort(byRecency);
  const shownActive = statusFilter === 'all' || statusFilter === 'active' ? active : [];
  const filteredCount = projects.filter(p => (statusFilter === 'all' || p.status === statusFilter) && matches(p)).length;
  const hasShelved = projects.some(p => p.status === 'paused' || p.status === 'archived');
  // P3 (QA 2026-09-24): the grid showed name/description/tags only, with no
  // way to tell which project needed attention without opening it. Fetched
  // for the active grid only — the shelved sections are collapsed by default
  // and load their signal once expanded, below.
  const [layout, setLayout] = useState<'cards' | 'table'>(() => {
    try { return localStorage.getItem('pa.projects.layout') === 'table' ? 'table' : 'cards'; } catch { return 'cards'; }
  });
  const pickLayout = (next: 'cards' | 'table') => {
    setLayout(next);
    try { localStorage.setItem('pa.projects.layout', next); } catch { /* per-viewer convenience only */ }
  };
  const submitProject = async (event: React.FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const name = newProjectName.trim();
    if (!name || creatingRef.current) return;
    creatingRef.current = true;
    setCreating(true);
    setCreateError(null);
    try {
      await onCreateProject(name);
      setNewProjectName('');
      setCreateOpen(false);
    } catch (error) {
      setCreateError(error instanceof Error ? error.message : String(error));
    } finally {
      creatingRef.current = false;
      setCreating(false);
    }
  };
  const tableRows = projects.filter(p => (statusFilter === 'all' || p.status === statusFilter) && matches(p)).sort(byRecency);
  const signals = useProjectSignals((layout === 'table' ? tableRows : active).map(p => p.id));

  return (
    <GlassView className="project-collection-page" style={{ width: '100%', height: '100%', display: 'flex', flexDirection: 'column', color: colors.text, fontFamily: font.body,
      '--project-collection-border': colors.border, '--project-collection-surface': colors.surface,
      '--project-collection-text': colors.text, '--project-collection-muted': colors.textMuted,
      '--project-collection-drop-border': colors.borderHi, '--project-collection-drop-fill': colors.cyanSoft,
    } as CSSProperties}>
      <ViewHeader
        title="Projects"
        subtitle={`${filteredCount} of ${projects.length} projects`}
        actions={<div className="project-collection-controls">
          <Button colors={colors} size="regular" type="button" onClick={() => { setCreateOpen(value => !value); setCreateError(null); }}>
            New project
          </Button>
          <Segmented kind="value" size="small" label="Projects layout" value={layout} onChange={pickLayout}
            items={[{ key: 'cards', label: 'Cards' }, { key: 'table', label: 'Table' }]} />
          <SearchField aria-label="Search projects" placeholder="Search projects" value={query}
            onChange={e => setQuery(e.target.value)} />
          <label className="project-collection-filter">
            <span>Status</span>
            <Select aria-label="Filter projects by status" value={statusFilter}
              onChange={e => setStatusFilter(e.target.value as typeof statusFilter)}>
              <option value="all">All</option><option value="active">Active</option>
              <option value="paused">Paused</option><option value="archived">Archived</option>
            </Select>
          </label>
        </div>}
      />

      {createOpen && (
        <form onSubmit={submitProject} aria-label="Create project" style={{
          display: 'flex', alignItems: 'center', flexWrap: 'wrap', gap: space.md,
          margin: `${space.md}px ${pageInset.x}px 0`, padding: space.lg,
          border: `1px solid ${colors.border}`, borderRadius: radius.md, background: colors.surface,
        }}>
          <TextField
            aria-label="Project name"
            autoFocus
            value={newProjectName}
            onChange={event => { setNewProjectName(event.target.value); setCreateError(null); }}
            placeholder="Project name"
            disabled={creating}
            style={{ flex: '1 1 240px' }}
          />
          <Button colors={colors} size="regular" type="submit" disabled={creating || !newProjectName.trim()} pending={creating}>
            Create project
          </Button>
          <Button colors={colors} size="regular" type="button" variant="bare" disabled={creating} onClick={() => { setCreateOpen(false); setCreateError(null); }}>
            Cancel
          </Button>
          {createError && <div role="alert" style={{ flexBasis: '100%', color: colors.danger, fontSize: textSize.micro }}>{createError}</div>}
        </form>
      )}

      <div className="project-collection-scroll" style={{ flex: 1, overflowY: 'auto', padding: `${space.lg}px ${pageInset.x}px` }}>
        {layout === 'table' && (
          <ProjectTable projects={tableRows} signals={signals} onOpen={onOpenProject} />
        )}
        {/* ACTIVE — the page. Responsive grid, drop target for reactivation. */}
        {layout === 'cards' && (statusFilter === 'all' || statusFilter === 'active') && <section aria-labelledby="projects-active-heading" className="project-collection-group">
        <div className="project-collection-group-heading">
          <div>
            <h2 id="projects-active-heading">Active</h2>
            <p>Projects currently in progress</p>
          </div>
          <span className="project-collection-count">{active.length}</span>
        </div>
        <div
          className={`project-card-grid${dragOverCol === 'active' ? ' is-drop-target' : ''}`}
          style={{ '--project-collection-drop-border': colors.borderHi, '--project-collection-drop-fill': colors.cyanSoft } as CSSProperties}
          onDragOver={(e) => handleDragOver(e, 'active')}
          onDragLeave={handleDragLeave}
          onDrop={(e) => handleDrop(e, 'active')}
        >
          {shownActive.map(project => (
            <ProjectCard
              key={project.id}
              onStatusChange={status => onStatusChange(project.id, status)}
              project={project}
              signal={signals[project.id]}
              onOpen={() => onOpenProject(project.id)}
              onDragStart={(e) => handleDragStart(e, project.id)}
            />
          ))}
          {shownActive.length === 0 && (
            <div style={{ gridColumn: '1 / -1' }}>
              <StateBlock
                tone="empty"
                title={query.trim() ? "No active projects match" : "No active projects yet"}
                detail={query.trim() ? 'Try another search, or check the other status groups.' : hasShelved
                  ? 'Create one, or drag a project out of the Paused or Archived shelves below to reactivate it.'
                  : 'Create your first project to start organizing goals, people, and documents.'}
              />
              {!query.trim() && !hasShelved && (
                <div style={{ display: 'flex', justifyContent: 'center', marginTop: -space.md }}>
                  <Button colors={colors} size="regular" type="button" onClick={() => { setCreateOpen(true); setCreateError(null); }}>
                    Create project
                  </Button>
                </div>
              )}
            </div>
          )}
        </div>
        </section>}

        {/* PAUSED / ARCHIVED — slim disclosure shelves, also drop targets. */}
        {layout === 'cards' && SECONDARY_STATUSES.filter(col => statusFilter === 'all' || statusFilter === col.key).map(col => {
          const colProjects = projects.filter(p => p.status === col.key && matches(p)).sort(byRecency);
          const isOver = dragOverCol === col.key;
          const isOpen = statusFilter === col.key || !!query.trim() || (expanded[col.key] ?? false);
          const shelfId = `projects-shelf-${col.key}`;
          return (
            <div
              key={col.key}
              className="project-collection-group project-shelf"
              onDragOver={(e) => handleDragOver(e, col.key)}
              onDragLeave={handleDragLeave}
              onDrop={(e) => handleDrop(e, col.key)}
              style={{
                marginTop: 14, borderRadius: radius.lg,
                border: isOver ? `1px solid ${colors.borderHi}` : `1px solid ${colors.border}`,
                background: isOver ? colors.cyanSoft : stripVeil,
                transition: transition('hover', 'border-color', 'background-color'),
              }}
            >
              {/* Disclosure toggle for the shelf below it, so it keeps its own
                  element (a `Button` would wrap this row of chips in one inline
                  label span and collapse the layout) and takes the shared
                  `.pa-btn` interaction rules instead. */}
              <button
                className="pa-btn"
                aria-expanded={isOpen}
                aria-controls={shelfId}
                onClick={() => setExpanded(prev => ({ ...prev, [col.key]: !isOpen }))}
                style={{
                  '--pa-btn-fg': colors.textMuted,
                  '--pa-btn-fg-hover': colors.text,
                  '--pa-btn-bg-hover': 'transparent',
                  // The large control box (C4: was a '9px 14px' pad).
                  ...sizeVars('large'),
                  width: '100%', gap: space.md, justifyContent: 'flex-start',
                  fontFamily: font.body,
                } as CSSProperties}
              >
                <span style={{
                  fontSize: textSize.micro, transform: isOpen ? 'rotate(90deg)' : 'none',
                  transition: transition('hover', 'transform'), display: 'inline-block',
                }}>▶</span>
                <span style={{ fontSize: textSize.micro, fontWeight: 600 }}>
                  {col.label}
                </span>
                <span style={{ fontSize: textSize.micro, color: colors.textDim, background: chipVeil, padding: `${space.xxs}px ${space.sm}px`, borderRadius: radius.md }}>
                  {colProjects.length}
                </span>
                {!isOpen && colProjects.length > 0 && (
                  <span style={{ fontSize: textSize.micro, color: colors.textDim, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                    {colProjects.slice(0, 4).map(p => p.name).join(' · ')}{colProjects.length > 4 ? ' · …' : ''}
                  </span>
                )}
                {isOver && <span style={{ fontSize: textSize.micro, color: colors.accentText, marginLeft: 'auto' }}>drop to {col.label.toLowerCase()}</span>}
              </button>
              <Expand open={isOpen}>
                {colProjects.length > 0 ? (
<div id={shelfId} className="project-card-grid project-shelf-grid">
                  {colProjects.map(project => (
                    <ProjectCard
                      key={project.id}
                      onStatusChange={status => onStatusChange(project.id, status)}
                      project={project}
                      onOpen={() => onOpenProject(project.id)}
                      onDragStart={(e) => handleDragStart(e, project.id)}
                    />
                  ))}
                </div>
                ) : (
<div id={shelfId} style={{ padding: `${space.xs}px 14px ${space.xl}px`, fontSize: textSize.micro, color: colors.textDim }}>Empty.</div>
                )}
              </Expand>
            </div>
          );
        })}
      </div>
    </GlassView>
  );
}

function ProjectCard({
  project, signal, onOpen, onDragStart, onStatusChange,
}: {
  onStatusChange?: (status: string) => Promise<void>;
  project: Project;
  /** Open tasks / goals in flight / last activity (P3). Absent while the
   *  fetch is in flight or for a shelved project the grid never fetched — the
   *  signal row is simply left off rather than shown as zeros, so "no signal
   *  yet" is never confused with "genuinely quiet". */
  signal?: ProjectSignal;
  onOpen: () => void;
  onDragStart: (e: React.DragEvent) => void;
}) {
  const { colors, reduceMotion } = useTheme();
  const [statusPending, setStatusPending] = useState(false);
  const isPersonal = project.id === PERSONAL_ID;
  const hasSignal = !!signal && (signal.openTasks > 0 || signal.goalsInFlight > 0 || !!signal.lastActivityAt);
  const visibleTags = project.tags.slice(0, 3);
  const remainingTags = project.tags.length - visibleTags.length;

  return (
    <article
      className="project-collection-card"
      {...cardAttrs}
      data-reduce-motion={reduceMotion ? 'true' : undefined}
      style={{
        '--project-card-surface': colors.surface,
        '--project-card-border': colors.border,
        '--project-card-border-hover': colors.borderHi,
        '--project-card-text': colors.text,
        '--project-card-muted': colors.textMuted,
        '--project-card-dim': colors.textDim,
        '--project-card-inset': colors.fillSubtle,
      } as CSSProperties}
    >
    <div
      className="project-collection-card-open"
      role="button"
      tabIndex={0}
      aria-label={`Open project ${project.name}`}
      draggable={!isPersonal}
      onDragStart={onDragStart}
      onClick={onOpen}
      onKeyDown={e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); onOpen(); } }}
    >
      <div className="project-collection-card-heading">
        {isPersonal && <Chip kind="static" tone="accent">Default</Chip>}
        {!isPersonal && (
          <span aria-hidden="true" data-testid="project-status-dot"
            style={{ width: 8, height: 8, borderRadius: '50%', flexShrink: 0, alignSelf: 'center', background: colors[statusTone(project.status).dot] }} />
        )}
        <span className="project-collection-card-title">
          {project.name}
        </span>
      </div>
      {project.description ? (
        <div className="project-collection-card-description">
          {project.description}
        </div>
      ) : <div className="project-collection-card-description" aria-hidden="true" />}
      {/* P3 live signal: what's actually in flight, so a reader can tell
          which project needs a look without opening it (NN/g H1, visibility
          of system status; HAX G4, contextually relevant info). Same Chip
          primitive the rest of the app uses for counts, not a hand-rolled
          pill — R6/R7 convergence. */}
      {hasSignal ? (
        <div data-testid="project-card-signal" className="project-collection-card-signal">
          {signal!.goalsInFlight > 0 && (
            <Chip kind="count" tone="accent" quiet title={`${signal!.goalsInFlight} goal${signal!.goalsInFlight === 1 ? '' : 's'} in flight`}>
              {signal!.goalsInFlight} goal{signal!.goalsInFlight === 1 ? '' : 's'}
            </Chip>
          )}
          {signal!.openTasks > 0 && (
            <Chip kind="count" quiet title={`${signal!.openTasks} open task${signal!.openTasks === 1 ? '' : 's'}`}>
              {signal!.openTasks} open
            </Chip>
          )}
          {signal!.lastActivityAt && (
            <Tooltip content={new Date(signal!.lastActivityAt).toLocaleString()}>
              <span style={{ fontSize: textSize.caption1, color: colors.textMuted }}>
                {relativeTimeAgo(signal!.lastActivityAt) || 'just now'}
              </span>
            </Tooltip>
          )}
        </div>
      ) : <div className="project-collection-card-signal" aria-hidden="true" />}
      <div className="project-collection-card-tags" aria-label={project.tags.length ? `${project.tags.length} project tags` : undefined}>
          {visibleTags.map((tag, ti) => (
            <Tooltip key={`${tag}-${ti}`} content={tag}>
              <span className="project-collection-tag">{tag}</span>
            </Tooltip>
          ))}
          {remainingTags > 0 && <span className="project-collection-tag project-collection-tag-more">+{remainingTags}</span>}
      </div>
    </div>
    <div className="project-collection-card-footer">
      {isPersonal || !onStatusChange ? (
        <span className="project-collection-card-personal">Default workspace</span>
      ) : (
        <label className="project-collection-card-status">
          <span>Status</span>
          <Select size="small" aria-label={`Status for ${project.name}`} value={project.status} style={{ minWidth: 115, fontWeight: 600 }}
            disabled={statusPending}
            aria-busy={statusPending || undefined}
            onChange={async e => {
              if (statusPending) return;
              setStatusPending(true);
              try {
                await onStatusChange(e.target.value);
              } finally {
                setStatusPending(false);
              }
            }}>
            <option value="active">Active</option><option value="paused">Paused</option><option value="archived">Archived</option>
          </Select>
        </label>
      )}
    </div>
    </article>
  );
}

// ── Project Kanban (cards inside a project) ────────────────────────────────
//
// The board lens of the Projects tab. The shared workspace chrome
// (back · project switcher · view toggle) lives in ProjectWorkspace, so this
// renders only the columns — no header of its own.

/**
 * The board's corner ladder, derived once (D4).
 *
 * Apple's rule, verbatim from `concentric()` in tokens.ts: a child's radius is
 * its container's minus the distance between their corners. Written out for
 * this board:
 *
 *   column  `radius.xl` (16), inset `space.xs` (4)
 *   card    concentric(16, 4)  = 12   — the cards sit at the column's inset
 *   chip    concentric(12, 8)  = 4    — the chips sit at the card's padding
 *
 * Every number here is that arithmetic. None of them is a taste call, and the
 * only two chosen values are the outer radius and the two insets — which is
 * the point: "a single radius token applied at every level is the flattest
 * possible tell" (anti-slop #5).
 */
const COLUMN_RADIUS = radius.xl;
const COLUMN_INSET = space.xs;
const CARD_RADIUS = concentric(COLUMN_RADIUS, COLUMN_INSET);
const CARD_PAD = space.md;
const CARD_CHIP_RADIUS = concentric(CARD_RADIUS, CARD_PAD);

export function ProjectKanban({ project }: { project: Project }) {
  const { colors, reduceMotion } = useTheme();
  useTheme();
  // The drag ghost is the one thing on this board that floats over everything
  // else, so it is the one thing allowed to be glass (D1). Columns and cards
  // are content and stay opaque.
  const ghostGlass = useGlass('glass');
  const [columns, setColumns] = useState<BoardColumn[]>([]);
  const [cards, setCards] = useState<Card[]>([]);
  const [scope, setScope] = useState<'active' | 'history' | 'all'>('active');
  const terminal = (col: BoardColumn) => ['complete', 'cancelled'].includes(col.stateBinding ?? '') || /^(done|complete|completed|cancelled|canceled)$/i.test(col.name);
  const historyCount = cards.filter(card => columns.some(col => col.id === card.columnId && terminal(col))).length;
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState(false);
  const [addingCardCol, setAddingCardCol] = useState<string | null>(null);
  const [newCardTitle, setNewCardTitle] = useState('');
  const [dragOverCol, setDragOverCol] = useState<string | null>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  // Hard scroll edges (D11): the column header is pinned above a scroller, so
  // its boundary appears the moment there is content behind it and not before
  // — "it is not decoration; do not use it where nothing is floating". macOS
  // uses `hard`, not the iOS `soft` fade, so this is a line, not a gradient.
  const [scrolledCols, setScrolledCols] = useState<ReadonlySet<string>>(() => new Set());
  const noteColumnScroll = useCallback((colId: string, el: HTMLDivElement) => {
    const scrolled = el.scrollTop > 0;
    setScrolledCols(prev => {
      if (prev.has(colId) === scrolled) return prev;
      const next = new Set(prev);
      if (scrolled) next.add(colId); else next.delete(colId);
      return next;
    });
  }, []);

  // Horizontal overflow of the board itself: at narrow widths the last columns
  // (Review / Done) sit past the right edge with nothing saying so (QA
  // 2026-10-07 Q20). A hard edge plus a "more columns" control appears while
  // there is more to the right.
  const boardScrollRef = useRef<HTMLDivElement>(null);
  const [moreRight, setMoreRight] = useState(false);
  const noteBoardOverflow = useCallback((el: HTMLDivElement) => {
    setMoreRight(el.scrollWidth - el.clientWidth - el.scrollLeft > 4);
  }, []);
  useEffect(() => {
    const el = boardScrollRef.current;
    if (!el) return;
    noteBoardOverflow(el);
    if (typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(() => noteBoardOverflow(el));
    ro.observe(el);
    return () => ro.disconnect();
  });

  // Pointer-based card drag (bypasses HTML5 DnD which Tauri's native layer consumes)
  const [draggingCard, setDraggingCard] = useState<string | null>(null);
  const [ghostPos, setGhostPos] = useState<{ x: number; y: number } | null>(null);
  const [ghostLabel, setGhostLabel] = useState('');
  const colRefs = useRef<Map<string, HTMLDivElement>>(new Map());
  // Motion rules 6, 9, 10: the ghost rides a transform, resists at the window
  // edge, and glides on release (spring seeded with the pointer velocity). It
  // is decorative: the drop logic in the pointer effect is unchanged.
  const ghostVelocity = useRef(createVelocityTracker());
  const { position: settlePos, start: startSettle, cancel: cancelSettle } = useGhostSettle();
  // Distinguish a click (open detail) from a drag (move column): a press that
  // never travels past the threshold is a click. #503.
  const pressStart = useRef<{ x: number; y: number } | null>(null);
  const dragMoved = useRef(false);
  const openGoalDetail = useCommandCenter(s => s.openGoalDetail);
  const pendingCard = useCommandCenter(s => s.pendingCardNavigation);
  const clearPendingCardNavigation = useCommandCenter(s => s.clearPendingCardNavigation);
  // #629 liveness for the board itself. `cards::create_card` / `move_card` /
  // `update_card` / `delete_card` and the column writers now emit
  // `project_changed(.., "cards")`, which `livenessSync` maps to
  // `bumpProjects()`. Before this the board refetched on mount, after its own
  // mutations, and on `goal_state_changed` — so a plain (non-goal) card added
  // by the agent or on another device simply never appeared.
  const projectsRev = useCommandCenter(s => s.projectsRev);
  // The card the dashboard's to-do list asked us to surface. Held in local
  // state so the ring outlives the store entry, which is cleared as soon as we
  // consume it (one-shot deep link — see openCardOnBoard).
  const [highlightedCardId, setHighlightedCardId] = useState<string | null>(null);
  const cardEls = useRef<Map<string, HTMLDivElement>>(new Map());
  // The non-goal card whose detail modal is open. Goals keep their own modal
  // (lifecycle, evidence, cancel); every other card type opens this one — until
  // now they opened nothing at all, which is why a click looked broken.
  const [detailCardId, setDetailCardId] = useState<string | null>(null);

  const getColumnAtPoint = useCallback((x: number, y: number): string | null => {
    for (const [colId, el] of colRefs.current.entries()) {
      const rect = el.getBoundingClientRect();
      if (x >= rect.left && x <= rect.right && y >= rect.top && y <= rect.bottom) {
        return colId;
      }
    }
    return null;
  }, []);

  const loadBoard = useCallback(async () => {
    try {
      const [cols, cds] = await Promise.all([
        apiFetch<BoardColumn[]>(`/api/projects/${project.id}/columns`),
        apiFetch<Card[]>(`/api/projects/${project.id}/cards`),
      ]);
      setColumns(cols);
      setCards(cds);
      setError(false);
    } catch {
      // Don't leave the board blank on failure — flag it so the render path
      // shows a recoverable error state instead of empty columns.
      setError(true);
    } finally {
      setLoading(false);
    }
  }, [project.id]);

  const retryBoard = useCallback(() => { setLoading(true); loadBoard(); }, [loadBoard]);

  // Deep link from the dashboard's to-do list. Waits for the card to actually
  // exist in this board's state — the navigation and the board fetch race, and
  // scrolling to an element that hasn't rendered silently does nothing. The
  // store entry is cleared on consumption so returning to Projects later does
  // not re-scroll to a stale card; the ring then fades on a timer.
  useEffect(() => {
    if (!pendingCard || pendingCard.projectId !== project.id) return;
    if (!cards.some(c => c.id === pendingCard.cardId)) return;
    const cardId = pendingCard.cardId;
    const targetColumn = columns.find(col => col.id === cards.find(card => card.id === cardId)?.columnId);
    if (targetColumn && scope !== 'all' && (terminal(targetColumn) ? scope !== 'history' : scope !== 'active')) {
      setScope(terminal(targetColumn) ? 'history' : 'active');
      return;
    }
    setHighlightedCardId(cardId);
    clearPendingCardNavigation();
    const el = cardEls.current.get(cardId);
    el?.scrollIntoView({ behavior: reduceMotion ? 'auto' : 'smooth', block: 'center' });
    const timer = setTimeout(() => setHighlightedCardId(null), 2600);
    return () => clearTimeout(timer);
  }, [pendingCard, project.id, cards, columns, scope, reduceMotion, clearPendingCardNavigation]);

  // Set or clear a to-do's due date, then refetch so the badge reflects what
  // actually persisted rather than what we hoped would.
  const handleSetDueDate = useCallback(async (cardId: string, dueDate: string | null) => {
    try {
      await apiFetch(`/api/projects/${project.id}/cards/${cardId}/due-date`, {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ dueDate }),
      });
    } finally {
      await loadBoard();
    }
  }, [project.id, loadBoard]);

  useEffect(() => { loadBoard(); }, [loadBoard]);
  // `projectsRev > 0` guard: skip the duplicate fetch on first mount, matching
  // the projects-list effect above.
  useEffect(() => { if (projectsRev > 0) loadBoard(); }, [projectsRev, loadBoard]);
  // Live board: refetch when any goal is created or transitions (shared
  // subscription) so Henry's changes appear without a full app reload.
  useGoalEvents(loadBoard);
  useEffect(() => { if (addingCardCol && inputRef.current) inputRef.current.focus(); }, [addingCardCol]);

  // Pointer drag: track move + handle drop on pointerup
  useEffect(() => {
    if (!draggingCard) return;
    const onMove = (e: PointerEvent) => {
      const start = pressStart.current;
      if (start && Math.hypot(e.clientX - start.x, e.clientY - start.y) > 4) {
        dragMoved.current = true;
      }
      setGhostPos({ x: e.clientX, y: e.clientY });
      ghostVelocity.current.push({ x: e.clientX, y: e.clientY }, e.timeStamp);
      setDragOverCol(getColumnAtPoint(e.clientX, e.clientY));
    };
    const onUp = async (e: PointerEvent) => {
      const targetCol = getColumnAtPoint(e.clientX, e.clientY);
      const cardId = draggingCard;
      const moved = dragMoved.current;
      if (moved) {
        const box = { w: 200, h: 32 };
        const bounds = { w: window.innerWidth, h: window.innerHeight };
        const offset = { x: space.md, y: -space.xl };
        const from = ghostPosition({ x: e.clientX, y: e.clientY }, offset, box, bounds);
        // Only a drop into ANOTHER column flies there; the same column glides home.
        const movedCol = targetCol && cards.find(c => c.id === draggingCard)?.columnId !== targetCol;
        const col = movedCol && targetCol ? colRefs.current.get(targetCol)?.getBoundingClientRect() : null;
        const home = pressStart.current;
        const to = col ? { x: col.left + space.lg, y: col.top + space.lg }
          : home ? ghostPosition(home, offset, box, bounds) : from;
        startSettle(from, to, ghostVelocity.current.velocity());
      }
      setDraggingCard(null);
      setGhostPos(null);
      setDragOverCol(null);
      pressStart.current = null;
      dragMoved.current = false;
      // No travel = a click → open the card's detail instead of moving it. The
      // 4px threshold in onMove is what keeps the two apart: a drag sets
      // dragMoved and never opens anything, a press that never travels opens
      // the detail and never moves the card.
      if (!moved && cardId) {
        const card = cards.find(c => c.id === cardId);
        if (card?.cardType === 'goal') openGoalDetail(project.id, cardId);
        else if (card) setDetailCardId(cardId);
        return;
      }
      if (targetCol && cardId) {
        const card = cards.find(c => c.id === cardId);
        if (card && card.columnId !== targetCol) {
          try {
            await apiFetch(`/api/projects/${project.id}/cards/${cardId}`, {
              method: 'PATCH',
              body: JSON.stringify({ columnId: targetCol }),
            });
            loadBoard();
          } catch (err) {
            toast('Couldn\'t move card', err instanceof Error ? err.message : String(err));
          }
        }
      }
    };
    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', onUp);
    return () => {
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', onUp);
    };
  }, [draggingCard, cards, project.id, loadBoard, getColumnAtPoint, openGoalDetail, startSettle]);

  const handleCardPointerDown = (e: React.PointerEvent, cardId: string, title: string) => {
    e.preventDefault();
    pressStart.current = { x: e.clientX, y: e.clientY };
    dragMoved.current = false;
    setDraggingCard(cardId);
    setGhostPos({ x: e.clientX, y: e.clientY });
    cancelSettle();
    ghostVelocity.current.reset();
    ghostVelocity.current.push({ x: e.clientX, y: e.clientY }, e.timeStamp);
    setGhostLabel(title);
  };

  // Resolves `true`/`false` rather than void: the Add button reads the result to
  // decide whether it may tick, and this helper swallows its own failure into a
  // toast, so a silent `undefined` would confirm an add that never happened.
  const handleAddCard = async (columnId: string): Promise<boolean> => {
    if (!newCardTitle.trim()) return false;
    try {
      const column = columns.find(c => c.id === columnId);
      if (column?.stateBinding === 'triage') {
        // #251: adding into Triage inserts a real roadmap goal (validated
        // dependency wiring, lifecycle metadata) rather than a bare card.
        await insertRoadmapGoal(project.id, { title: newCardTitle.trim() });
      } else {
        await apiFetch(`/api/projects/${project.id}/cards`, {
          method: 'POST',
          body: JSON.stringify({ title: newCardTitle.trim(), columnId }),
        });
      }
      setNewCardTitle('');
      setAddingCardCol(null);
      loadBoard();
      return true;
    } catch (err) {
      toast('Couldn\'t add card', err instanceof Error ? err.message : String(err));
      return false;
    }
  };

  const handleDeleteCard = async (cardId: string) => {
    try {
      await apiFetch(`/api/projects/${project.id}/cards/${cardId}`, { method: 'DELETE' });
      loadBoard();
    } catch (err) {
      toast('Couldn\'t delete card', err instanceof Error ? err.message : String(err));
    }
  };

  // Cancel a goal (#490): kills the worker if running and moves it to the
  // terminal Cancelled column. Immediate — no approval gate.
  const handleCancelCard = async (cardId: string) => {
    try {
      await apiFetch(`/api/projects/${project.id}/cards/${cardId}/cancel`, { method: 'POST' });
      loadBoard();
    } catch (err) {
      toast('Couldn\'t cancel goal', err instanceof Error ? err.message : String(err));
    }
  };

  // (Card drag handled by pointer events above — no HTML5 DnD)

  if (loading) {
    return (
      <GlassView
        role="status"
        aria-label="Loading board"
        style={{ width: '100%', flex: 1, minHeight: 0, display: 'flex', gap: space.lg, padding: space.xxl, boxSizing: 'border-box' }}
      >
        {/* Skeleton in the board's own final shape: columns with card blocks. */}
        {[3, 2, 2, 1].map((n, c) => (
          <div key={c} style={{ flex: 1, minWidth: 200, background: colors.bgDeeper, borderRadius: COLUMN_RADIUS, padding: COLUMN_INSET, display: 'flex', flexDirection: 'column', gap: space.sm }}>
            <div style={{ width: 90, height: 12, borderRadius: radius.xs, background: colors.border, margin: space.md }} />
            {Array.from({ length: n }, (_, i) => (
              <div key={i} style={{ height: 64, borderRadius: radius.md, background: colors.surface, border: `1px solid ${colors.border}` }} />
            ))}
          </div>
        ))}
      </GlassView>
    );
  }

  // Fetch failed — a recoverable error rather than a blank board.
  if (error && columns.length === 0) {
    return (
      <GlassView style={{ width: '100%', flex: 1, minHeight: 0, display: 'grid', placeItems: 'center', fontFamily: font.body }}>
        <StateBlock
          tone="error"
          title="Couldn't load this board"
          detail="The board's columns and cards didn't load. Check the daemon connection and try again."
          onRetry={retryBoard}
        />
      </GlassView>
    );
  }

  // Loaded cleanly but there is no board configured yet.
  if (columns.length === 0) {
    return (
      <GlassView style={{ width: '100%', flex: 1, minHeight: 0, display: 'grid', placeItems: 'center', fontFamily: font.body }}>
        <StateBlock
          tone="empty"
          title="No board yet"
          detail="This project doesn't have any columns. A board is created automatically once the project has its first goal or card."
        />
      </GlassView>
    );
  }

  return (
    <GlassView style={{ width: '100%', flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column', color: colors.text, fontFamily: font.body }}>
      <nav aria-label="Board scope" style={{ display: 'flex', flexWrap: 'wrap', gap: space.md, padding: space.lg }}>
        {(['active', 'history', 'all'] as const).map(value => <Button key={value} colors={colors} size="regular"
          variant={scope === value ? 'ghostOn' : 'ghost'} aria-pressed={scope === value} onClick={() => setScope(value)}>
          {value === 'active' ? `Active work (${cards.length - historyCount})` : value === 'history' ? `History (${historyCount})` : `All tasks (${cards.length})`}
        </Button>)}
      </nav>
      {/* Kanban columns */}
      <div style={{ flex: 1, minHeight: 0, position: 'relative', display: 'flex' }}>
      <div
        ref={boardScrollRef}
        onScroll={e => noteBoardOverflow(e.currentTarget)}
        style={{ flex: 1, display: 'flex', gap: space.lg, padding: space.xxl, overflow: 'auto' }}
      >
        {columns.filter(col => scope === 'all' || (scope === 'history' ? terminal(col) : !terminal(col))).map(col => {
          const colCards = cards.filter(c => c.columnId === col.id).sort((a, b) => a.position - b.position);
          const isOver = dragOverCol === col.id;
          const isScrolled = scrolledCols.has(col.id);

          return (
            <div
              key={col.id}
              ref={(el) => { if (el) colRefs.current.set(col.id, el); else colRefs.current.delete(col.id); }}
              style={{
                flex: 1, minWidth: 200, display: 'flex', flexDirection: 'column',
                // A column is CONTENT (D1), so it stays opaque in every state —
                // it was a translucent white wash, which is both the glass rule
                // broken and invisible on silver. `bgDeeper` is the theme's own
                // recessed fill, so the cards' `surface` reads as sitting IN a
                // well rather than as a lighter shade of the same thing.
                background: colors.bgDeeper,
                borderRadius: COLUMN_RADIUS, padding: COLUMN_INSET,
                // The drop target changes its RING, not its transparency: an
                // opaque surface that lights up at the edge, tinted with the
                // one accent this view is allowed (D8).
                border: `1px solid ${isOver ? colors.cyan : 'transparent'}`,
                boxShadow: isOver ? `inset 0 0 0 3px ${colors.cyanSoft}` : 'none',
                transition: reduceMotion ? 'none'
                  : `border-color ${duration.snappy}ms ${ease.snappy}, box-shadow ${duration.snappy}ms ${ease.snappy}`,
              }}
            >
              {/* Column header — pinned above the scroller, so it owns the hard
                  scroll edge (D11): a line that exists only while content is
                  actually passing under it. */}
              <div style={{
                display: 'flex', alignItems: 'center', gap: space.md,
                padding: `${space.md}px ${space.md}px ${space.lg}px`,
                borderBottom: `1px solid ${isScrolled ? colors.border : 'transparent'}`,
                transition: reduceMotion ? 'none' : `border-color ${duration.fast}ms ${ease.out}`,
              }}>
                <span style={{ fontSize: textSize.caption, fontWeight: 600, color: colors.textMuted, flex: 1 }}>
                  {col.name}
                </span>
                <span style={{
                  fontSize: textSize.micro, color: colors.textDim, background: colors.fillHover,
                  padding: `1px ${space.sm}px`, borderRadius: radius.pill,
                }}>
                  {colCards.length}
                </span>
              </div>

              {/* Cards */}
              <div
                onScroll={e => noteColumnScroll(col.id, e.currentTarget)}
                style={{
                  flex: 1, paddingTop: space.md, display: 'flex', flexDirection: 'column',
                  gap: space.sm, overflow: 'auto', overscrollBehavior: 'contain',
                }}
              >
                {colCards.map(card => (
                  <CardItem
                    key={card.id}
                    card={card}
                    cardRef={el => {
                      if (el) cardEls.current.set(card.id, el);
                      else cardEls.current.delete(card.id);
                    }}
                    highlighted={highlightedCardId === card.id}
                    onPointerDown={(e) => handleCardPointerDown(e, card.id, card.title)}
                    onOpen={card.cardType === 'goal'
                      ? () => openGoalDetail(project.id, card.id)
                      : () => setDetailCardId(card.id)}
                    isDragging={draggingCard === card.id}
                    onDelete={() => handleDeleteCard(card.id)}
                    onSetDueDate={
                      card.cardType === 'standard'
                        ? (dueDate) => { void handleSetDueDate(card.id, dueDate); }
                        : undefined
                    }
                    onCancel={
                      card.cardType === 'goal' &&
                      CANCELLABLE_STATES.includes(col.stateBinding ?? '')
                        ? () => handleCancelCard(card.id)
                        : undefined
                    }
                  />
                ))}
              </div>

              {/* Add card */}
              {addingCardCol === col.id ? (
                <div style={{ marginTop: space.md, display: 'flex', flexDirection: 'column', gap: space.xs }}>
                  {/* C4: the Field primitive (rim, hover rim, the global ring —
                      its ring was suppressed inline). */}
                  <TextField
                    ref={inputRef}
                    aria-label="New card title"
                    value={newCardTitle}
                    onChange={e => setNewCardTitle(e.target.value)}
                    onKeyDown={e => {
                      // An Enter (or Escape) that belongs to an IME
                      // composition is the input method's (R2).
                      if (e.nativeEvent.isComposing || e.keyCode === 229) return;
                      if (e.key === 'Enter') handleAddCard(col.id);
                      if (e.key === 'Escape') { setAddingCardCol(null); setNewCardTitle(''); }
                    }}
                    placeholder="Card title..."
                    style={{
                      // The draft card is a card: same corner as the ones above
                      // it, so it lands in the stack instead of beside it.
                      borderRadius: CARD_RADIUS, fontFamily: font.body,
                    }}
                  />
                  <div style={{ display: 'flex', gap: space.xs }}>
                    <Button
                      colors={colors}
                      variant="ghostOn"
                      size="regular"
                      onClick={() => handleAddCard(col.id)}
                      style={{
                        '--pa-btn-bg': colors.cyanSoft,
                        '--pa-btn-bg-hover': colors.cyanSoft,
                        '--pa-btn-border': colors.borderHi,
                        '--pa-btn-border-hover': colors.cyan,
                        '--pa-btn-weight': 600,
                        flex: 1, fontFamily: font.body,
                      } as CSSProperties}
                    >
                      Add
                    </Button>
                    <Button
                      colors={colors}
                      size="regular"
                      onClick={() => { setAddingCardCol(null); setNewCardTitle(''); }}
                      style={{
                        '--pa-btn-fg': colors.textMuted,
                        '--pa-btn-fg-hover': colors.text,
                        '--pa-btn-border': colors.border,
                        '--pa-btn-border-hover': colors.borderHi,
                        fontFamily: font.body,
                      } as CSSProperties}
                    >
                      Cancel
                    </Button>
                  </div>
                </div>
              ) : (
                <Button size="legacy"
                  colors={colors}
                  onClick={() => setAddingCardCol(col.id)}
                  style={{
                    '--pa-btn-fg': colors.textDim,
                    '--pa-btn-fg-hover': colors.textMuted,
                    '--pa-btn-border': colors.border,
                    '--pa-btn-border-hover': colors.borderHi,
                    '--pa-btn-bg-hover': 'transparent',
                    '--pa-btn-pad': `${space.sm}px 0`,
                    // A card-shaped hole in the card stack, so it reads as the
                    // slot the next card goes in.
                    '--pa-btn-radius': `${CARD_RADIUS}px`,
                    // The dashed rule is what says "not a card yet". `.pa-btn`
                    // owns the 1px width and the (hoverable) color, so only the
                    // style is overridden here.
                    borderStyle: 'dashed',
                    marginTop: space.md, fontSize: textSize.micro, fontFamily: font.body,
                  } as CSSProperties}
                >
                  + Add card
                </Button>
              )}
            </div>
          );
        })}
      </div>
      {moreRight && (
        <div style={{ position: 'absolute', top: 0, right: 0, bottom: 0, width: 1, background: colors.borderHi, pointerEvents: 'none' }}>
          <Button size="legacy"
            colors={colors}
            variant="bare"
            flashSuccess={false}
            aria-label="Show more columns"
            onClick={() => boardScrollRef.current?.scrollBy({ left: Math.round((boardScrollRef.current?.clientWidth ?? 0) / 2), behavior: reduceMotion ? 'auto' : 'smooth' })}
            style={{
              position: 'absolute', right: space.md, top: '50%', transform: 'translateY(-50%)', pointerEvents: 'auto',
              '--pa-btn-fg': colors.textMuted, '--pa-btn-fg-hover': colors.text,
              '--pa-btn-pad': `${space.sm}px ${space.md}px`, '--pa-btn-radius': `${radius.pill}px`,
              background: colors.surface, border: `1px solid ${colors.border}`,
              fontSize: textSize.micro, fontFamily: font.body,
            } as CSSProperties}
          >
            More columns ›
          </Button>
        </div>
      )}
      </div>

      {/* Card detail (#503 sibling) — opened by a click that did not drag. */}
      {detailCardId && (
        <CardDetailModal
          projectId={project.id}
          projectName={project.name}
          cardId={detailCardId}
          onClose={() => setDetailCardId(null)}
          onSaved={loadBoard}
        />
      )}

      {/* Drag ghost — follows pointer during card drag.
          The board's only floating element, so the board's only glass (D1). It
          carries the top of the elevation ladder because it is genuinely the
          furthest thing off the page, and `glassSurface` already supplies the
          rim; `elevationFloating` is appended for the drop shadow that says
          "lifted", and collapses with the rest under Reduce Transparency. */}
      {((draggingCard && ghostPos) || settlePos) && (
        <div style={{
          position: 'fixed', left: 0, top: 0, willChange: 'transform',
          transform: (() => {
            const at = settlePos ?? ghostPosition(ghostPos!, { x: space.md, y: -space.xl }, { w: 200, h: 32 }, { w: window.innerWidth, h: window.innerHeight });
            return `translate3d(${at.x}px, ${at.y}px, 0)`;
          })(),
          padding: `${space.sm}px ${space.lg}px`, borderRadius: CARD_RADIUS,
          ...ghostGlass,
          border: `1px solid ${colors.cyan}`,
          boxShadow: [ghostGlass.boxShadow, colors.elevationFloating].filter(Boolean).join(', '),
          fontSize: textSize.caption, fontWeight: 500, color: colors.text,
          pointerEvents: 'none', zIndex: z.tooltip, maxWidth: 200,
          overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap',
        }}>
          {ghostLabel}
        </div>
      )}
    </GlassView>
  );
}

function CardItem({
card, onPointerDown, onOpen, isDragging, onDelete, onCancel, onSetDueDate, highlighted, cardRef }: {
  card: Card;
  onPointerDown: (e: React.PointerEvent) => void;
  /** Activate the card via keyboard — mirrors the click path the parent's
   *  pointer handler runs (goal detail for goals, card detail for the rest).
   *  Every card is openable, so in practice this is always supplied; it stays
   *  optional so the component does not force a caller to invent a handler. */
  onOpen?: () => void;
  isDragging: boolean;
  onDelete: () => void;
  onCancel?: () => void;
  /** Set (or clear, with null) the to-do's due date. Absent for goal cards,
   *  whose scheduling belongs to the goal lifecycle, not a date field. */
  onSetDueDate?: (dueDate: string | null) => void;
  /** Briefly ringed after a deep-link from the dashboard's to-do list, so the
   *  card you clicked is findable on a board that may hold dozens. */
  highlighted?: boolean;
  cardRef?: (el: HTMLDivElement | null) => void;
}) {
  const { colors, reduceMotion } = useTheme();
  // The card's own menu is the one floating control ON a card, so it — and
  // nothing else in this component — wears the glass (D1/D2: one glass plane,
  // never glass on glass; the card underneath stays an opaque content fill).
  const [showMenu, setShowMenu] = useState(false);
  const menuTriggerRef = useRef<HTMLButtonElement>(null);
  const closeMenu = useCallback(() => setShowMenu(false), []);
  const [editingDue, setEditingDue] = useState(false);
  const isGoal = card.cardType === 'goal';
  const dueDate = typeof card.metadataJson?.dueDate === 'string' ? card.metadataJson.dueDate : null;

  /**
   * The card's elevation ladder (#1163's pattern, plus the press-to-drag step
   * this surface needs and the dashboard cards do not).
   *
   * Rest is border-first and flat — "static content stays border-first"
   * (ThemeColors) and "hierarchy comes from layout, not decoration" (D13).
   * Hover LIFTS: `elevationRaised` + the `surfaceHi` fill, which is the Mac
   * pointer affordance D10 asks for and this card had nothing of (it only
   * changed its border colour). Press SETTLES: the shadow collapses back to
   * flat and the card scales to `pressScale` (0.97) under the finger, which is the physical
   * feedback that this thing is now attached to the pointer — the affordance
   * that says press-to-drag before the drag has travelled a pixel.
   *
   * `highlighted` (the dashboard's deep link) keeps its cyan ring at every
   * step, because it is a state of the card and not a state of the pointer.
   */
  const ring = highlighted ? `0 0 0 3px ${colors.cyanSoft}` : '';
  const restShadow = [ring, colors.cardHighlight].filter(Boolean).join(', ') || 'none';
  const hoverShadow = [ring, colors.elevationRaised, colors.cardHighlight].filter(Boolean).join(', ');
  const restBorder = highlighted ? colors.cyan : colors.border;
  const settle = (el: HTMLElement) => {
    el.style.background = colors.surface;
    el.style.boxShadow = restShadow;
    el.style.borderColor = restBorder;
    el.style.transform = 'none';
  };
  const lift = (el: HTMLElement) => {
    el.style.background = colors.surfaceHi;
    el.style.boxShadow = hoverShadow;
    el.style.borderColor = highlighted ? colors.cyan : colors.borderHi;
    el.style.transform = 'none';
  };

  return (
    <div
      ref={cardRef}
      role="button"
      tabIndex={0}
      aria-label={onOpen ? `Open card ${card.title}` : card.title}
      onPointerDown={e => {
        // Press feedback first, then the parent's drag bookkeeping — a press
        // that never travels is a click, and it still gets its press state.
        const el = e.currentTarget as HTMLElement;
        el.style.transform = `scale(${pressScale})`;
        el.style.boxShadow = restShadow;
        el.style.cursor = 'grabbing';
        onPointerDown(e);
      }}
      onPointerUp={e => { (e.currentTarget as HTMLElement).style.cursor = 'grab'; lift(e.currentTarget as HTMLElement); }}
      onKeyDown={e => {
        // R2-H1: only keys aimed at the card itself. React bubbles keydown
        // from the portalled card menu (and from the menu trigger, the
        // due-date editor) through this element, so Enter on "Delete card"
        // ran the action AND opened the card. Not stopPropagation on the
        // menu wrapper: that would also stop Popover's document-level
        // Escape listener.
        if (e.target !== e.currentTarget) return;
        if (onOpen && (e.key === 'Enter' || e.key === ' ')) { e.preventDefault(); onOpen(); }
        if (e.key === 'Escape') setShowMenu(false);
      }}
      onContextMenu={e => { e.preventDefault(); setShowMenu(m => !m); }}
      style={{
        padding: CARD_PAD, borderRadius: CARD_RADIUS,
        background: colors.surface,
        border: `1px solid ${restBorder}`,
        boxShadow: restShadow,
        cursor: 'grab', position: 'relative',
        opacity: isDragging ? 0.4 : 1,
        // Spring motion, all of it well inside Apple's 500ms ceiling: the
        // transform rides `snappy` (240ms, the control-state spring) and the
        // colour/shadow fades ride `fast`. Reduce Motion makes every one of
        // them instant rather than merely shorter.
        transition: reduceMotion ? 'none' : [
          `transform ${duration.snappy}ms ${ease.snappy}`,
          `box-shadow ${duration.fast}ms ${ease.out}`,
          `background ${duration.fast}ms ${ease.out}`,
          `border-color ${duration.fast}ms ${ease.out}`,
          `opacity ${duration.fast}ms ${ease.out}`,
        ].join(', '),
      }}
      onMouseEnter={e => lift(e.currentTarget as HTMLElement)}
      onMouseLeave={e => { settle(e.currentTarget as HTMLElement); (e.currentTarget as HTMLElement).style.cursor = 'grab'; setShowMenu(false); }}
      // Keyboard focus lifts the card like hover; the ring is the global
      // focus ring (C4: the extra `0 0 0 2px cyanGlow` halo is gone — a neon
      // glow, and a second ring beside the real one).
      onFocus={e => lift(e.currentTarget as HTMLElement)}
      onBlur={e => settle(e.currentTarget as HTMLElement)}
    >
      <div style={{ display: 'flex', alignItems: 'flex-start', gap: space.sm }}>
        <div style={{ fontSize: textSize.caption, fontWeight: 500, flex: 1, minWidth: 0 }}>{card.title}</div>
        {/* Visible, keyboard-reachable menu trigger — right-click still works too.
            stopPropagation on pointer-down so opening the menu never starts a drag.

            It was already labelled and already focusable; what it lacked was
            looking like a control. At 18×18 with no chrome at any state it read
            as a stray character that happened to sit in the corner, and it was
            below any reasonable pointer target — on a card you are also
            expected to drag, so a near-miss starts a drag instead of opening a
            menu. It is now a 28px target with resting chrome and a `title`, so
            it is both hittable and identifiable before it is hovered. */}
        <Tooltip content="Card actions">
          <button
            ref={menuTriggerRef}
            className="pa-btn"
            data-testid={`card-menu-${card.id}`}
            aria-label={`Card actions for ${card.title}`}
            aria-haspopup="menu"
            aria-expanded={showMenu}
            onPointerDown={e => e.stopPropagation()}
            onClick={e => { e.stopPropagation(); setShowMenu(m => !m); }}
            style={{
              '--pa-btn-bg': showMenu ? colors.surfaceHi : 'transparent',
              '--pa-btn-fg': showMenu ? colors.text : colors.textDim,
              '--pa-btn-border': showMenu ? colors.borderHi : colors.border,
              '--pa-btn-bg-hover': colors.surfaceHi,
              '--pa-btn-fg-hover': colors.text,
              '--pa-btn-border-hover': colors.borderHi,
              '--pa-btn-pad': '0',
              // A floating control sitting at the card's inner corner, so its own
              // corner is concentric with the card's (D4).
              '--pa-btn-radius': `${CARD_CHIP_RADIUS}px`,
              flexShrink: 0,
              width: 28, height: 28, marginTop: -space.xs, marginRight: -space.sm,
              lineHeight: 1, fontSize: textSize.body,
              transition: reduceMotion ? 'none' : undefined,
            } as CSSProperties}
          >
            ⋯
          </button>
        </Tooltip>
      </div>
      {card.description && (
        <div style={{ fontSize: textSize.micro, color: colors.textMuted, marginTop: space.xxs, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
          {card.description}
        </div>
      )}
      {editingDue && onSetDueDate ? (
        <TextField
          size="small"
          type="date"
          autoFocus
          aria-label="Due date"
          defaultValue={dueDate ?? ''}
          onPointerDown={e => e.stopPropagation()}
          onClick={e => e.stopPropagation()}
          onBlur={e => { onSetDueDate(e.target.value || null); setEditingDue(false); }}
          onKeyDown={e => {
            e.stopPropagation();
            if (e.key === 'Enter') { onSetDueDate((e.target as HTMLInputElement).value || null); setEditingDue(false); }
            if (e.key === 'Escape') setEditingDue(false);
          }}
          style={{ marginTop: space.xs, width: '100%' }}
        />
      ) : dueDate ? (
        <Tooltip content={onSetDueDate ? 'Change the due date' : undefined}>
          <Button size="legacy"
            colors={colors}
            variant="bare"
            onPointerDown={e => e.stopPropagation()}
            onClick={e => { e.stopPropagation(); if (onSetDueDate) setEditingDue(true); }}
            style={{
              '--pa-btn-bg': colors.cyanSoft,
              '--pa-btn-fg': colors.accentText,
              // Without a handler this chip is a label, not an affordance: it must
              // not light up under the mouse as if it did something.
              '--pa-btn-bg-hover': colors.cyanSoft,
              '--pa-btn-bg-active': colors.cyanSoft,
              '--pa-btn-border-hover': onSetDueDate ? colors.cyan : 'transparent',
              '--pa-btn-pad': `1px ${space.sm}px`,
              '--pa-btn-radius': `${CARD_CHIP_RADIUS}px`,
              fontSize: textSize.micro, marginTop: space.xs, fontFamily: font.body,
              cursor: onSetDueDate ? 'pointer' : 'default',
            } as CSSProperties}
          >
            Due {dueDate}
          </Button>
        </Tooltip>
      ) : null}
      {card.cardType !== 'standard' && (
        <span style={{
          fontSize: textSize.micro, padding: `1px ${space.sm}px`, borderRadius: CARD_CHIP_RADIUS,
          marginTop: space.xs, display: 'inline-block',
          background: isGoal ? colors.purpleSoft : colors.cyanSoft,
          color: isGoal ? colors.purpleBright : colors.accentText,
        }}>
          {card.cardType}
        </span>
      )}
      {/* C4: the card menu is the Menu primitive — portalled panel glass at
          z.popover (one material, the tier's own rim), shape.menu, the
          snappy morph in and 150ms exit, ↑/↓/Home/End, Escape / outside
          press to close and focus back to the trigger; rows are MenuItems
          with the instant macOS highlight (destructive rows in dangerOnGlass
          on dangerFill). It was an absolute glass box at zIndex 10 with a
          second border and elevation over the tier's own, radius.glass, and
          raw .pa-btn rows. The wrapper keeps a press inside the portalled
          menu from reaching the card's drag handler (React bubbles portal
          events through it). */}
      <span onPointerDown={e => e.stopPropagation()} onClick={e => e.stopPropagation()}
        onContextMenu={e => e.stopPropagation()}>
        <Menu open={showMenu} onClose={closeMenu} anchorRef={menuTriggerRef} placement="bottom-end"
          label={`Card actions for ${card.title}`} minWidth={140}>
          {onCancel && (
            <MenuItem destructive onSelect={onCancel}>Cancel goal</MenuItem>
          )}
          {onSetDueDate && (
            <MenuItem onSelect={() => setEditingDue(true)}>{dueDate ? 'Change due date' : 'Set due date'}</MenuItem>
          )}
          {onSetDueDate && dueDate && (
            <MenuItem onSelect={() => onSetDueDate(null)}>Clear due date</MenuItem>
          )}
          <MenuItem destructive onSelect={onDelete}>Delete card</MenuItem>
        </Menu>
      </span>
    </div>
  );
}
