import { loadForumModule } from '../world/forum/forumStartup';
import { useCallback, lazy, Suspense, useEffect, useState, type CSSProperties } from 'react';
import { Panel, Group, Separator } from 'react-resizable-panels';
import { useCommandCenter } from '../../lib/store';
import { font, alpha } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import type { LayoutNode, LayoutSplit, LayoutPanel, ToolType } from '../../lib/store';
import { ChatView } from '../chat/ChatView';
import { SkillsPanel } from '../skills/SkillsPanel';
import { TerminalManager } from '../terminal/TerminalManager';
import { Browser } from '../browser';
// The `world` tool renders the Solar Forum (`ForumAppView`), which supplies the
// real workspace navigation, goal detail, Skills overlay and agent settings.
// `shouldUseLegacyWorld()` is the single rollback lever back to the original
// `WorldView` (see world/forum/worldRoute.ts). Both branches stay behind the
// same `lazy()` so neither Three.js bundle is fetched until a World panel is
// actually rendered; the flag is read once, at that first render.
const LazyWorldRoute = lazy(() => loadForumModule('World lazy module', async () => {
  const { shouldUseLegacyWorld } = await import('../world/forum/worldRoute');
  if (shouldUseLegacyWorld()) {
    return { default: (await import('../world/WorldView')).WorldView };
  }
  return { default: (await import('../world/forum/ForumAppView')).ForumAppView };
}));
import { ExecutionTrace } from '../trace/ExecutionTrace';
import { BrainView } from '../brain/BrainView';
import { ErrorBoundary } from '../common/ErrorBoundary';
import { Dashboard } from '../dashboard/Dashboard';
import { BuildView } from '../build/BuildView';
import { GrowView } from '../grow/GrowView';
import { FinanceView } from '../finance/FinanceView';
import { AutomateView } from '../automate/AutomateView';
import { ProjectsView } from '../projects/ProjectsView';
import { PeopleView } from '../people/PeopleView';
import { useWorkspaceVisible, WorkspaceVisible } from '../../lib/workspaceVisibility';

// First visibility pays for the lazy module and scene once. Later switches
// retain the scene but synchronously revoke rendering/input ownership; they
// must not wait for ResizeObserver to report the host's display:none.
function WorldPanel() {
  const visible = useWorkspaceVisible();
  const [visited, setVisited] = useState(false);
  useEffect(() => { if (visible) setVisited(true); }, [visible]);
  return visible || visited ? <Suspense fallback={<div role="status" aria-live="polite">Loading World…</div>}><LazyWorldRoute visible={visible} /></Suspense> : null;
}

const TOOL_COMPONENTS: Record<ToolType, React.ComponentType> = {
  chat: ChatView,
  skills: SkillsPanel,
  trace: ExecutionTrace,
  world: WorldPanel,
  terminal: TerminalManager,
  browser: Browser,
  memory: ForegroundTool,
  dashboard: Dashboard,
  build: BuildView,
  grow: GrowView,
  finance: FinanceView,
  automate: AutomateView,
  projects: ProjectsView,
  people: ForegroundPeopleTool,
};

/** Brain and People perform private-data reads (and People imports calendar
 *  entries) as soon as they mount. Workspaces stay mounted while hidden to
 *  preserve interactive sessions, so these two data-heavy surfaces must wait
 *  for their workspace to become foreground. Their view preferences are
 *  persisted independently; remounting on return is safe. */
function ForegroundTool() {
  const visible = useWorkspaceVisible();
  const [visited, setVisited] = useState(visible);
  useEffect(() => { if (visible) setVisited(true); }, [visible]);
  return visited ? <BrainView /> : null;
}

function ForegroundPeopleTool() {
  const visible = useWorkspaceVisible();
  const [visited, setVisited] = useState(visible);
  useEffect(() => { if (visible) setVisited(true); }, [visible]);
  return visited ? <PeopleView /> : null;
}

function LayoutNodeRenderer({
  node,
  path,
  onResize,
}: {
  node: LayoutNode;
  path: string;
  onResize: (path: string, sizes: number[]) => void;
}) {
  const { colors } = useTheme();
  const handleLayoutChanged = useCallback(
    (layout: Record<string, number>) => {
      const values = Object.values(layout);
      if (values.length > 0) {
        onResize(path, values);
      }
    },
    [path, onResize]
  );

  if (node.type === 'panel') {
    const panel = node as LayoutPanel;
    const Component = TOOL_COMPONENTS[panel.tool];
    if (!Component) {
      return (
        <div className="flex h-full items-center justify-center text-xs" style={{ fontFamily: font.body, color: colors.textMuted }}>
          Unknown tool: {panel.tool}
        </div>
      );
    }
    return (
      <ErrorBoundary surface={panel.tool}>
        <Suspense fallback={<div className="flex h-full items-center justify-center text-xs" style={{ fontFamily: font.body, color: colors.textMuted }}>Loading...</div>}>
          <Component />
        </Suspense>
      </ErrorBoundary>
    );
  }

  const split = node as LayoutSplit;
  const orientation = split.direction === 'horizontal' ? 'horizontal' : 'vertical';

  return (
    <Group orientation={orientation} onLayoutChanged={handleLayoutChanged}>
      {split.children.map((child, i) => {
        const panelId = `${path}-${i}`;
        return (
          <LayoutChildPanel
            key={panelId}
            child={child}
            index={i}
            panelId={panelId}
            path={path}
            orientation={orientation}
            defaultSize={split.sizes[i]}
            onResize={onResize}
          />
        );
      })}
    </Group>
  );
}

function LayoutChildPanel({
  child,
  index,
  panelId,
  path,
  orientation,
  defaultSize,
  onResize,
}: {
  child: LayoutNode;
  index: number;
  panelId: string;
  path: string;
  orientation: 'horizontal' | 'vertical';
  defaultSize: number;
  onResize: (path: string, sizes: number[]) => void;
}) {
  const { colors } = useTheme();
  return (
    <>
      {index > 0 && (
        <Separator
          className={`pa-separator relative flex items-center justify-center ${
            orientation === 'horizontal' ? 'w-1' : 'h-1'
          }`}
          // C7: the rule lights from the separator's own data-separator state
          // in CSS (.pa-separator, index.css) instead of four mouse handlers.
          style={{
            '--pa-sep-rest': colors.border,
            '--pa-sep-hover': alpha(colors.cyan, 0.502),
            '--pa-sep-active': colors.cyan,
          } as CSSProperties}
        >
          <div
            className={`pa-separator__rule transition-colors ${
              orientation === 'horizontal' ? 'w-px h-full' : 'h-px w-full'
            }`}
          />
        </Separator>
      )}
      <Panel id={panelId} defaultSize={defaultSize} minSize={10}>
        <div className="h-full w-full overflow-hidden">
          <LayoutNodeRenderer
            node={child}
            path={`${path}.${index}`}
            onResize={onResize}
          />
        </div>
      </Panel>
    </>
  );
}

export function WorkspaceRenderer({ workspaceId, visible = true }: { workspaceId: string; visible?: boolean }) {
  const { colors } = useTheme();
  const workspace = useCommandCenter(s =>
    s.workspaces.find(w => w.id === workspaceId)
  );
  const updateLayout = useCommandCenter(s => s.updateWorkspaceLayout);

  const handleResize = useCallback(
    (path: string, sizes: number[]) => {
      if (!workspace || !visible) return;
      const updated = updateSizesAtPath(workspace.layoutJson, path, sizes);
      if (updated) {
        updateLayout(workspaceId, updated);
      }
    },
    [workspace, workspaceId, updateLayout, visible]
  );

  if (!workspace) {
    return (
      <div className="flex h-full items-center justify-center" style={{ fontFamily: font.body, color: colors.textMuted }}>
        Workspace not found
      </div>
    );
  }

  return (
    <WorkspaceVisible.Provider value={visible}><div className="h-full w-full">
      <LayoutNodeRenderer
        node={workspace.layoutJson}
        path="root"
        onResize={handleResize}
      />
    </div></WorkspaceVisible.Provider>
  );
}

function updateSizesAtPath(
  node: LayoutNode,
  path: string,
  newSizes: number[]
): LayoutNode | null {
  if (path === 'root' && node.type === 'split') {
    if (node.sizes.length === newSizes.length && node.sizes.every((size, i) => size === newSizes[i])) return null;
    return { ...node, sizes: newSizes };
  }

  if (node.type !== 'split') return null;

  const parts = path.split('.');
  if (parts[0] !== 'root' || parts.length < 2) return null;

  const childIndex = parseInt(parts[1], 10);
  if (isNaN(childIndex) || childIndex >= node.children.length) return null;

  if (parts.length === 2) {
    const child = node.children[childIndex];
    if (child.type === 'split') {
      if (child.sizes.length === newSizes.length && child.sizes.every((size, i) => size === newSizes[i])) return null;
      const newChildren = [...node.children];
      newChildren[childIndex] = { ...child, sizes: newSizes };
      return { ...node, children: newChildren };
    }
    return null;
  }

  const remainingPath = 'root.' + parts.slice(2).join('.');
  const child = node.children[childIndex];
  const updatedChild = updateSizesAtPath(child, remainingPath, newSizes);
  if (!updatedChild) return null;

  const newChildren = [...node.children];
  newChildren[childIndex] = updatedChild;
  return { ...node, children: newChildren };
}
