import { useState, useRef, useEffect, useCallback, type CSSProperties } from 'react';
import { FiArrowLeft, FiCheck, FiChevronDown } from 'react-icons/fi';
import { font, radius, space, textSize, transition } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { Menu, MenuItem } from '../common/Popover';
import { Segmented } from '../common/SegmentedControl';
import { ViewHeader } from '../common/ViewHeader';
import { ProjectKanban } from './ProjectsView';
import { ProjectOverview } from './ProjectOverview';
import { ProjectDetails } from './ProjectDetails';
import type { Project, ProjectLens } from './types';
import { useCommandCenter } from '../../lib/store';
import { useAppNavigationRequests, consumeNavigationRequest } from '../../lib/appNavigationRequests';
import { GlassView } from '../common/GlassView';

// ── Project Workspace ───────────────────────────────────────────────────────
//
// The Projects-tab surface for a single selected project (#471). Two orthogonal
// axes share one state: PROJECT (the switcher) × VIEW (the toggle). Switching
// the view keeps the same project; switching the project re-renders the active
// view. The chrome (back · switcher · toggle) is persistent above both lenses,
// so neither lens carries its own navigation and they can never desync.

export function ProjectWorkspace({ project, projects, onSwitchProject, onBack, onProjectUpdated }: {
  project: Project;
  projects: Project[];
  onSwitchProject: (id: string) => void;
  onBack: () => void;
  /** Parent refetch after an Overview summary edit persists (#472). */
  onProjectUpdated?: () => void;
}) {
  const { colors } = useTheme();
  // VIEW axis — persists across project switches (single source, no reset).
  const [lens, setLens] = useState<ProjectLens>('overview');

  // Deep-link from the dashboard's to-do list: a card lives on the board, so
  // force the Kanban lens when a card navigation lands on ITS project. Guarded
  // on the project id because the pending navigation and the project selection
  // settle in separate renders — without the guard, arriving here would yank
  // whatever project happened to be open over to Kanban.
  const pendingCard = useCommandCenter(s => s.pendingCardNavigation);
  useEffect(() => {
    if (pendingCard && pendingCard.projectId === project.id) setLens('kanban');
  }, [pendingCard, project.id]);

  // Same contract for the "note saved" deep link: notes render on the Details
  // lens only, so force it when the pending note belongs to THIS project.
  const pendingNote = useCommandCenter(s => s.pendingNoteNavigation);
  useEffect(() => {
    if (pendingNote && pendingNote.projectId === project.id) setLens('details');
  }, [pendingNote, project.id]);

  const requestedLens = useAppNavigationRequests(s => s.projectLens);
  const requestedNotes = useAppNavigationRequests(s => s.projectNotes);
  useEffect(() => {
    if (!requestedLens || requestedLens.projectId !== project.id) return;
    // A deliberate view request wins over an older note/card deep link.
    useCommandCenter.getState().clearPendingCardNavigation();
    useCommandCenter.getState().clearPendingNoteNavigation();
    setLens(requestedLens.lens);
    consumeNavigationRequest('projectLens', requestedLens);
  }, [requestedLens, project.id]);

  // Notes is a nested destination inside Details → Knowledge. Keep the
  // collection request pending until ProjectDetails consumes it.
  useEffect(() => {
    if (requestedNotes?.projectId === project.id) setLens('details');
  }, [requestedNotes, project.id]);


  return (
    <GlassView style={{
      width: '100%', height: '100%', display: 'flex', flexDirection: 'column', color: colors.text, fontFamily: font.body,
    }}>
      {/* Shared chrome — unified onto ViewHeader for drag-region, height & inset rhythm */}
      <ViewHeader
        titleAs="div"
        title={<ProjectSwitcher project={project} projects={projects} onSwitch={onSwitchProject} />}
        subtitle={project.slug}
        leading={
          <div style={{ display: 'inline-flex', alignItems: 'center', gap: space.xl }}>
            <Button size="regular"
              colors={colors}
              variant="bare"
              onClick={onBack}
              style={{
                '--pa-btn-fg': colors.textMuted,
                '--pa-btn-fg-hover': colors.text,
                '--pa-btn-bg-hover': 'transparent',
                '--pa-btn-bg-active': 'transparent',
                fontFamily: font.body,
                gap: space.xs,
              } as CSSProperties}
            >
              <FiArrowLeft size={12} />
              All Projects
            </Button>
            <div style={{ width: 1, height: 16, background: colors.border }} />
          </div>
        }
        actions={<ViewToggle lens={lens} onChange={setLens} />}
      />

      {/* Active lens — both render the SAME selected project */}
      {lens === 'overview' && <ProjectOverview key={project.id} project={project} onProjectUpdated={onProjectUpdated} />}
      {lens === 'details' && <ProjectDetails project={project} onProjectUpdated={onProjectUpdated} />}
      {lens === 'kanban' && <ProjectKanban project={project} />}
    </GlassView>
  );
}

// ── Project switcher ────────────────────────────────────────────────────────

function ProjectSwitcher({ project, projects, onSwitch }: {
  project: Project;
  projects: Project[];
  onSwitch: (id: string) => void;
}) {
  const { colors } = useTheme();
  const [open, setOpen] = useState(false);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const close = useCallback(() => setOpen(false), []);

  const sorted = [...projects].sort((a, b) => a.name.localeCompare(b.name));

  return (
    <div style={{ position: 'relative', display: 'inline-flex', alignItems: 'center' }}>
      <Button size="regular"
        ref={triggerRef}
        colors={colors}
        variant="bare"
        aria-haspopup="menu"
        aria-expanded={open}
        onClick={() => setOpen(o => !o)}
        style={{
          '--pa-btn-bg-hover': 'transparent',
          '--pa-btn-bg-active': 'transparent',
          '--pa-btn-pad': '0',
          '--pa-btn-radius': `${radius.xs}px`,
          '--pa-btn-weight': 700,
          fontFamily: font.display, fontSize: textSize.title, letterSpacing: '-0.02em',
          height: 'auto',
        } as CSSProperties}
      >
        {project.name}
        <FiChevronDown size={13} color={colors.textMuted}
          style={{ marginLeft: space.sm, verticalAlign: 'middle', transform: open ? 'rotate(180deg)' : 'none', transition: transition('hover', 'transform') }} />
      </Button>

      {/* C4: a Menu — portalled panel glass at z.popover, shape.menu, the
          snappy morph in and 150ms exit, ↑/↓/Home/End, Escape / outside
          press to close, focus back to the title. It was an absolute box
          (gradient.dropdown, elevationOverlay, radius.md, zIndex 50) with its
          own mousedown listener and no entrance. The project you are on is
          marked with a check, as a Mac menu marks the current choice. */}
      <Menu open={open} onClose={close} anchorRef={triggerRef} label="Switch project" minWidth={200}>
        <div style={{ maxHeight: 320, overflow: 'auto' }}>
          {sorted.map(p => {
            const isCurrent = p.id === project.id;
            return (
              <MenuItem
                key={p.id}
                // One choice among several: a radio item, the current project
                // checked (R2-L) — the check glyph is its visible form.
                role="menuitemradio"
                checked={isCurrent}
                icon={isCurrent ? <FiCheck size={12} /> : <span style={{ display: 'inline-block', width: 12 }} />}
                onSelect={() => { if (!isCurrent) onSwitch(p.id); }}
              >
                {p.name}
              </MenuItem>
            );
          })}
        </div>
      </Menu>
    </div>
  );
}

// ── View toggle ─────────────────────────────────────────────────────────────

function ViewToggle({ lens, onChange }: { lens: ProjectLens; onChange: (l: ProjectLens) => void }) {
  const tabs: { key: ProjectLens; label: string }[] = [
    { key: 'overview', label: 'Overview' },
    { key: 'details', label: 'Details' },
    { key: 'kanban', label: 'Kanban' },
  ];
  // C4: the Segmented control (tabs) — one selection thumb that slides on
  // the smooth spring, roving focus with ←/→/Home/End, the global ring, and
  // the macOS selection (raised thumb, label in `text`). It was a strip of
  // three bare Buttons with a cyanSoft wash on the active one.
  return <Segmented kind="tabs" label="Project view" items={tabs} value={lens} onChange={onChange} />;
}
