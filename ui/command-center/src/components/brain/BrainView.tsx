import { useEffect, useRef, useState, useCallback, useMemo, type CSSProperties } from 'react';
import { concentric, duration, ease, font, radius, space, textSize, alpha, pressScale } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { useWorkspaceVisible } from '../../lib/workspaceVisibility';
import { apiFetch } from '../../lib/api';
import { useCommandCenter, navigateToTool } from '../../lib/store';
import { Button } from '../common/Button';
import { glassSurface } from '../common/Glass';
import { Slab } from '../common/Slab';
import { SolidPlane } from '../common/SolidPlane';
import { Mobius } from '../mobius/Mobius';
import { BrainScene, type TypeFilters } from './BrainScene';
import { useBrainData, type GraphMemory, type GraphEntity } from './useBrainData';
import { BrainList } from './BrainList';
import { resolveFocusedMemory, deriveMemoryTitle, formatMemoryAge } from './brainMemoryFocus';
import { Chip } from '../common/Chip';
import { CanvasLegend } from '../common/CanvasLegend';
import { BRAIN_GESTURES, BRAIN_VOCABULARY } from './brainLegend';
import { MEMORY_STRENGTH } from '../../lib/vocabulary';
import {
  resolveSearchGraphNode,
  searchResultToGraphMemory,
  useBrainSearch,
  type BrainSearchResult,
} from './brainSearch';
import { readViewMode, rememberViewMode, type BrainViewMode as ViewMode } from './viewMode';
import { humanizeMemorySource, isForgettableMemoryKey } from './brainMemorySource';
import { scheduleForget, type PendingForget } from './brainForget';
import { toast } from '../../lib/notifications';

import { Tooltip } from '../common/Tooltip';
import { CHAT_LAUNCHER_MARGIN } from '../chat/ChatLauncher';
import { GlassView } from '../common/GlassView';

/** H1: the view-mode enum's labels. */
const VIEW_MODE_LABEL: Record<ViewMode, string> = { graph: 'Graph', list: 'List' };
const TOP_FILTERS: { key: keyof TypeFilters; label: string; shape: string }[] = [
  { key: 'person', label: 'people', shape: '●' },
  { key: 'project', label: 'projects', shape: '■' },
];

const TOPIC_SUB_FILTERS: { key: keyof TypeFilters; label: string; shape: string }[] = [
  { key: 'tool', label: 'tools', shape: '■' },
  { key: 'location', label: 'locations', shape: '◇' },
  { key: 'organization', label: 'orgs', shape: '■' },
  { key: 'concept', label: 'concepts', shape: '◆' },
];

const TOPIC_KEYS: (keyof TypeFilters)[] = ['tool', 'location', 'organization', 'concept'];

interface HoverInfo { id: string; kind: string; label: string; note: string; x: number; y: number }
interface SelectedInfo {
  id: string; kind: string; label: string; note: string; data: any;
  /** True when a focus deep-link resolved via the caller's PREVIEW rather than
      the live graph (fresh writes aren't in the graph until the Librarian
      enriches them; preview text may be a truncated content_summary). The side
      panel badges it so a snapshot never masquerades as the whole memory. */
  preview?: boolean;
  /** Full saved memory read by key, which may be outside the current graph. */
  savedMemory?: boolean;
}


/** Right inset of the time slider: clear of the side panel when a node is
 *  selected, otherwise clear of the floating chat pill (which QA saw sitting
 *  on the slider's right end), otherwise the plain 16px gutter. */
export function brainSliderRight(
  panelOpen: boolean,
  launcher: { width: number; height: number } | null,
): number {
  if (panelOpen) return 376;
  if (launcher) return Math.ceil(launcher.width) + CHAT_LAUNCHER_MARGIN + 12;
  return 16;
}

export function BrainView() {
  const { colors, glass, reduceTransparency, reduceMotion } = useTheme();
  const workspaceVisible = useWorkspaceVisible();

  // The floating control layer's material (D1/D7): header bars, the mode
  // toggle, the time slider and the hover tooltip all share this one glass
  // recipe. `glassHi` is reserved for the side panel — the largest surface on
  // this screen, so the most opaque one (D6).
  const glassMat = glassSurface(glass.glass, reduceTransparency);
  // Every floating shell on this screen is a top-level surface anchored to
  // the window edge, so each one takes the outermost concentric radius (D4)
  // rather than a second hand-picked number.
  const shellRadius = radius.glass;
  // Chips nested one level inside a shell inherit their radius from the
  // shell's own padding via the concentric rule (D4): `max(0, r_outer - pad)`.
  const chipRadius = concentric(shellRadius, 6);
  const containerRef = useRef<HTMLDivElement>(null);
  const sceneRef = useRef<BrainScene | null>(null);
  const sceneResizeRef = useRef<ResizeObserver | null>(null);
  // Fit-to-visible-rect (QA 2026-09-25): the header, the bottom time-slider
  // bar and an open key panel all overlap the canvas without resizing it —
  // the scene's own framing needs to know how much of the canvas they cover
  // so the graph doesn't fit itself under the bar.
  const headerRef = useRef<HTMLDivElement>(null);
  // The header can wrap to a second row on a narrow window; the list below it
  // starts where the header actually ends, not at a fixed one-row offset.
  const [headerHeight, setHeaderHeight] = useState(0);
  const sliderBarRef = useRef<HTMLDivElement>(null);
  // The list must end above the time slider's MEASURED top edge (QA
  // 2026-10-07 Q15: the slider sat over the last entity row). Slider height +
  // its bottom offset + a gap.
  const [sliderClearance, setSliderClearance] = useState(0);
  useEffect(() => {
    const el = sliderBarRef.current;
    if (!el) return;
    const measure = () => setSliderClearance(Math.ceil(el.getBoundingClientRect().height) + space.xxl + space.md);
    measure();
    if (typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);
  const [legendEl, setLegendEl] = useState<HTMLElement | null>(null);

  // List by default; Graph is a toggle away and the choice sticks (J12). The
  // graph has no legend and an undiscoverable interaction model, so it was the
  // hardest surface in the app to meet first.
  const [viewMode, setViewMode] = useState<ViewMode>(readViewMode);
  const [sceneError, setSceneError] = useState(false);
  const [sceneRevision, setSceneRevision] = useState(0);
  const [sceneEpoch, setSceneEpoch] = useState(0);
  const [search, setSearch] = useState('');
  const [debouncedSearch, setDebouncedSearch] = useState('');
  const [modeBeforeSearch, setModeBeforeSearch] = useState<ViewMode>(readViewMode);

  const { data, loading, error, refresh } = useBrainData();
  // During debounce neither Enter nor the graph should act on the previous phrase.
  const waitingForQuery = search.trim() !== debouncedSearch;
  const ranked = useBrainSearch(waitingForQuery ? '' : debouncedSearch, workspaceVisible);
  const searchResults = waitingForQuery ? null : ranked.results;
  const searchMemories = useMemo(
    () => (searchResults ?? []).map(searchResultToGraphMemory),
    [searchResults],
  );
  const [filters, setFilters] = useState<TypeFilters>({ person: true, project: true, tool: true, location: true, organization: true, concept: true, memory: true });
  const [topicsExpanded, setTopicsExpanded] = useState(false);
  const [timeValue, setTimeValue] = useState(1);
  const [hover, setHover] = useState<HoverInfo | null>(null);
  const [selected, setSelected] = useState<SelectedInfo | null>(null);
  // The side panel's memory body scrolls beneath a pinned type/title header.
  // Per D11/§1.8, macOS wants a HARD edge there, present only once something
  // has actually scrolled under the pin — not decorative, so it stays off at
  // rest. Resets per selection so an old memory's scroll position never
  // paints a line under a freshly opened one.
  const [panelScrolled, setPanelScrolled] = useState(false);
  useEffect(() => { setPanelScrolled(false); }, [selected?.id]);

  const onHover = useCallback((item: HoverInfo | null) => setHover(item), []);
  const onSelect = useCallback((item: SelectedInfo | null) => setSelected(item), []);

  // Resolve opaque entity IDs → entity records so memory→entity chips can show
  // a human name and reuse the shared selection mechanism (same shape onSelect
  // receives from the list rows and the 3D scene).
  const entityById = useMemo(
    () => new Map((data?.entities ?? []).map(e => [e.id, e])),
    [data],
  );

  // Select an entity by id using the same channel the list/scene use.
  const selectEntity = useCallback((ent: GraphEntity) => {
    setSelected({ id: ent.id, kind: ent.type, label: ent.name, note: ent.note, data: ent });
  }, []);

  // Select a memory through the same channel (mirrors selectEntity + the list
  // row's onSelect shape, so the side panel renders identically). `viaPreview`
  // marks a preview-resolved focus (P4) so the panel can badge it honestly.
  const selectMemory = useCallback((mem: GraphMemory, viaPreview = false) => {
    setSelected({ id: mem.id, kind: 'memory', label: deriveMemoryTitle(mem), note: mem.text.slice(0, 120), data: mem, preview: viaPreview });
  }, []);

  const [previewLookup, setPreviewLookup] = useState<'loading' | 'unavailable' | null>(null);
  useEffect(() => {
    if (!workspaceVisible) return;
    if (selected?.kind !== 'memory' || !selected.preview || !selected.data?.key) {
      setPreviewLookup(null);
      return;
    }
    const preview = selected.data as GraphMemory;
    const controller = new AbortController();
    let active = true;
    setPreviewLookup('loading');
    // A saved note can be absent from the capped/enriched graph. Resolve its
    // stable key through the existing full-memory read, without changing graph
    // population or inventing provenance from the note's UI origin.
    apiFetch<GraphMemory>(`/api/brain/memory?key=${encodeURIComponent(preview.key!)}`, { signal: controller.signal })
      .then(memory => {
        if (!active) return;
        if (!memory || typeof memory.id !== 'string' || !memory.id || memory.key !== preview.key
          || (preview.id && memory.id !== preview.id)
          || typeof memory.text !== 'string'
          || (memory.source != null && typeof memory.source !== 'string')
          || (memory.description != null && typeof memory.description !== 'string')
          || !Array.isArray(memory.ent) || !memory.ent.every(id => typeof id === 'string')
          || !Number.isFinite(memory.age) || !Number.isFinite(memory.weight)
          || typeof memory.timestamp !== 'string') {
          throw new Error('Saved memory identity or response did not match');
        }
        setSelected(current => current === selected ? {
          id: memory.id, kind: 'memory', label: deriveMemoryTitle(memory),
          note: memory.text.slice(0, 120), data: memory, savedMemory: true,
        } : current);
      })
      .catch(() => { if (active) setPreviewLookup('unavailable'); });
    return () => { active = false; controller.abort(); };
  }, [workspaceVisible, selected, sceneRevision]);

  // Forget (R5 "explicit forget with undo") from the side panel. Closing the
  // panel IS the immediate feedback (R8) — the toast that follows offers ~8s
  // to undo, which reopens exactly what was showing; only once that window
  // lapses unactioned does the DELETE actually fire (`brainForget.ts`).
  const forgetCancelRef = useRef<PendingForget | null>(null);
  const handleForgetSelected = useCallback((mem: GraphMemory) => {
    if (!isForgettableMemoryKey(mem.key)) return;
    const key = mem.key;
    const title = deriveMemoryTitle(mem);
    const reopen = selected;
    setSelected(null);
    const cancel = scheduleForget(key, outcome => {
      forgetCancelRef.current = null;
      if (outcome === 'deleted') {
        void refresh();
      } else if (outcome === 'restored') {
        setSelected(reopen);
        toast('Could not forget that memory', `"${title}" is back — try again.`, undefined, {
          tone: 'danger', force: true,
        });
      }
    });
    forgetCancelRef.current = cancel;
    toast('Memory forgotten', `"${title}" will be removed from memory.`, undefined, {
      action: {
        label: 'Undo',
        onAction: () => { if (cancel()) { forgetCancelRef.current = null; setSelected(reopen); } },
      },
      force: true, expiresAt: cancel.expiresAt, onDismiss: cancel.commit,
    });
  }, [selected, refresh]);

  // Brain-loop deep-link (#587-adjacent): focus the memory a product surface
  // asked to surface. Graph-preferred (real recency/chips); the caller's preview
  // is the fallback when the memory isn't in the current graph — fresh,
  // description-less writes are excluded from the graph's default view until the
  // Librarian enriches them, so a just-created note/code memory needs the
  // preview to render at all.
  const pendingBrainMemory = useCommandCenter(s => s.pendingBrainMemory);
  // The floating "Chat with …" pill (null while it is hidden) sits over this
  // corner; the time slider stops short of it instead of running underneath.
  const chatLauncherSize = useCommandCenter(s => s.chatLauncherSize);
  const clearPendingBrainMemory = useCommandCenter(s => s.clearPendingBrainMemory);
  useEffect(() => {
    if (!workspaceVisible || !pendingBrainMemory) return;
    const resolution = resolveFocusedMemory(pendingBrainMemory, data?.memories ?? []);
    if (resolution.kind === 'none') {
      // No graph hit and no preview. If the graph hasn't loaded yet, wait — it
      // may still carry the memory. Once loaded, best-effort seed the search
      // with the key rather than strand the click, then stop retrying.
      if (data) {
        if (pendingBrainMemory.key) setSearch(pendingBrainMemory.key);
        clearPendingBrainMemory();
      }
      return;
    }
    selectMemory(resolution.memory, resolution.kind === 'preview');
    clearPendingBrainMemory();
  }, [workspaceVisible, pendingBrainMemory, data, selectMemory, clearPendingBrainMemory]);

  // Project entities link out to their real workspace: resolve the graph
  // entity to a project by name/slug, and offer "Open project" instead of a
  // dead-end. No match (or an unreachable projects API) simply shows nothing.
  const setPendingProjectNavigation = useCommandCenter(s => s.setPendingProjectNavigation);
  const [projectMatch, setProjectMatch] = useState<{ id: string; name: string } | null>(null);
  useEffect(() => {
    setProjectMatch(null);
    if (!workspaceVisible || selected?.kind !== 'project' || !selected.label) return;
    let active = true;
    apiFetch<{ id: string; slug: string; name: string }[]>('/api/projects')
      .then(list => {
        if (!active) return;
        const needle = selected.label.trim().toLowerCase();
        const hit = list.find(p => p.name.trim().toLowerCase() === needle || p.slug.toLowerCase() === needle);
        if (hit) setProjectMatch({ id: hit.id, name: hit.name });
      })
      .catch(() => { /* no affordance when projects can't be resolved */ });
    return () => { active = false; };
  }, [workspaceVisible, selected?.id, selected?.kind, selected?.label]);

  const openProjectWorkspace = useCallback(() => {
    if (!projectMatch) return;
    setPendingProjectNavigation(projectMatch.id);
    navigateToTool('projects');
  }, [projectMatch, setPendingProjectNavigation]);

  // `reduceMotion` is the three-state token read (explicit in-app choice,
  // else the OS preference) rather than a raw matchMedia call, so a user who
  // set this in Permagent's own settings is honoured here too, not just the
  // one who set it in macOS. Chip/stat feedback is a control-state change
  // (D9), so it takes the `snappy` spring, not the plain `ease.out` curve.
  const chipTransition = reduceMotion ? 'none' : `all ${duration.snappy}ms ${ease.snappy}`;

  /**
   * The filter bar's chips. Every one of them was `border: 'none'` plus an
   * inline background, which cannot express `:hover` or `:active` — so the
   * whole bar was pressable with no acknowledgement whatsoever. The resting
   * fills and type are exactly the ones that were here; only the states are
   * new. `lit` is the on/off that drives the text colour, `fill` is passed
   * separately because the topics chip has a third, half-on fill.
   */
  const chipVars = (fill: string, lit: boolean, pad: string, r: number, size: number): CSSProperties => ({
    '--pa-btn-bg': fill,
    '--pa-btn-fg': lit ? colors.text : colors.textDim,
    '--pa-btn-fg-hover': colors.text,
    '--pa-btn-bg-hover': lit ? alpha(colors.cyan, 0.2) : alpha(colors.cyan, 0.071),
    '--pa-btn-bg-active': fill,
    '--pa-btn-border': 'transparent',
    '--pa-btn-border-hover': 'transparent',
    '--pa-btn-pad': pad,
    '--pa-btn-radius': `${r}px`,
    '--pa-btn-weight': 500,
    fontFamily: font.body,
    fontSize: size,
  } as CSSProperties);

  // The default is List, so do not allocate a WebGL renderer until Graph is
  // actually requested. Once created, keep it through List switches and pause
  // its frame loop with setActive; returning to Graph reuses the same scene.
  const ensureScene = useCallback(() => {
    if (!containerRef.current || sceneRef.current) return;
    try {
      const scene = new BrainScene(containerRef.current, { onHover, onSelect });
      sceneRef.current = scene;
      const observer = new ResizeObserver(() => scene.resize());
      observer.observe(containerRef.current);
      sceneResizeRef.current = observer;
      setSceneError(false);
      setSceneEpoch(epoch => epoch + 1);
    } catch {
      setSceneError(true);
    }
  }, [onHover, onSelect]);
  const disposeScene = useCallback(() => {
    sceneResizeRef.current?.disconnect();
    sceneResizeRef.current = null;
    sceneRef.current?.dispose();
    sceneRef.current = null;
  }, []);
  const sceneRevisionSeen = useRef(sceneRevision);
  useEffect(() => {
    if (sceneRevisionSeen.current !== sceneRevision) {
      disposeScene();
      sceneRevisionSeen.current = sceneRevision;
    }
    if (workspaceVisible && viewMode === 'graph') ensureScene();
  }, [workspaceVisible, viewMode, sceneRevision, ensureScene, disposeScene]);
  useEffect(() => () => disposeScene(), [disposeScene]);

  /** Overlap (in px) of a chrome element with the canvas's edges, so the
   *  scene can fit the graph into what's actually left over. */
  const recomputeInsets = useCallback(() => {
    const scene = sceneRef.current;
    const box = containerRef.current;
    if (!scene || !box) return;
    const canvasRect = box.getBoundingClientRect();
    const overlapTop = (el: HTMLElement | null) =>
      el ? Math.max(0, el.getBoundingClientRect().bottom - canvasRect.top) : 0;
    const overlapBottom = (el: HTMLElement | null) =>
      el ? Math.max(0, canvasRect.bottom - el.getBoundingClientRect().top) : 0;
    const overlapLeft = (el: HTMLElement | null) =>
      el ? Math.max(0, el.getBoundingClientRect().right - canvasRect.left) : 0;
    scene.setContentInsets({
      top: overlapTop(headerRef.current),
      bottom: overlapBottom(sliderBarRef.current),
      left: overlapLeft(legendEl),
      right: 0,
    });
  }, [legendEl]);

  // Re-measure whenever the canvas, the header or the bottom bar change size,
  // and whenever the key panel opens/closes (`legendEl`'s identity changes —
  // it swaps between the collapsed button and the open panel).
  useEffect(() => {
    recomputeInsets();
    const obs = new ResizeObserver(() => {
      if (headerRef.current) setHeaderHeight(headerRef.current.offsetHeight);
      recomputeInsets();
    });
    if (headerRef.current) setHeaderHeight(headerRef.current.offsetHeight);
    [containerRef.current, headerRef.current, sliderBarRef.current].forEach(el => {
      if (el) obs.observe(el);
    });
    return () => obs.disconnect();
  }, [recomputeInsets, viewMode, sceneEpoch]);

  // Feed data to scene
  useEffect(() => {
    if (sceneRef.current && data) sceneRef.current.setData(data);
  }, [data, sceneRevision, sceneEpoch]);

  // The panel's selection breaks a label collision in its favour over an
  // unselected same-degree neighbour (QA 2026-09-25: priority hovered >
  // selected > degree).
  useEffect(() => {
    sceneRef.current?.setSelectedId(selected?.id ?? null);
  }, [selected, sceneRevision, sceneEpoch]);

  // Perf (QA 2026-09-25): List mode leaves the graph's container `display:
  // none` — a 0×0 canvas the render loop kept rendering into anyway, hundreds
  // of GL_INVALID_FRAMEBUFFER_OPERATION warnings a minute for a scene nobody
  // can see. The scene's own gate also catches a 0×0 mid-resize and a
  // backgrounded tab; this just tells it which mode is showing.
  useEffect(() => {
    sceneRef.current?.setActive(workspaceVisible && viewMode === 'graph');
  }, [workspaceVisible, viewMode, sceneRevision, sceneEpoch]);

  // Search drives the list/results and the temporary list-mode switch. Keep
  // this query effect independent of scene creation so a late Graph mount
  // cannot replay the switch and override a deliberate Graph selection.
  useEffect(() => {
    const t = setTimeout(() => {
      const q = search.trim();
      setDebouncedSearch(q);
      if (q) {
        if (viewMode !== 'list') {
          setModeBeforeSearch(viewMode);
          setViewMode('list');
        }
      } else if (debouncedSearch) {
        // Query cleared — restore previous mode
        setViewMode(modeBeforeSearch);
      }
    }, 300);
    return () => clearTimeout(t);
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [search]);

  // Synchronize a newly-created scene with the settled query without rerunning
  // the query-driven view-mode transition.
  useEffect(() => {
    sceneRef.current?.setSearch(debouncedSearch);
  }, [debouncedSearch, sceneEpoch]);

  // Centre the graph on the top ranked hit once search results land.
  useEffect(() => {
    if (waitingForQuery || !debouncedSearch.trim()) {
      sceneRef.current?.clearSearchFocus();
      return;
    }
    const top = searchResults?.[0];
    if (!top) return;
    const nodeId = resolveSearchGraphNode(top, data?.memories ?? []);
    sceneRef.current?.focusSearchHit(nodeId, top.preview);
  }, [debouncedSearch, searchResults, data, sceneEpoch, waitingForQuery]);

  const openSearchResult = useCallback((result: BrainSearchResult) => {
    const mem = searchResultToGraphMemory(result);
    selectMemory(mem, !resolveSearchGraphNode(result, data?.memories ?? []));
  }, [data, selectMemory]);

  // Filters
  useEffect(() => { sceneRef.current?.setTypeFilter(filters); }, [filters, sceneRevision, sceneEpoch]);

  // Time
  useEffect(() => { sceneRef.current?.setTimeRange([0, timeValue]); }, [timeValue, sceneRevision, sceneEpoch]);

  const isEmpty = !loading && data && data.entities.length === 0 && data.memories.length === 0;
  const wrapperRef = useRef<HTMLDivElement>(null);

  // Suppress WebKit's HTML5 drag indicator — Brain is a read-only view, not a drop target.
  useEffect(() => {
    const el = wrapperRef.current;
    if (!el) return;
    const prevent = (e: Event) => e.preventDefault();
    el.addEventListener('dragover', prevent);
    el.addEventListener('dragenter', prevent);
    return () => {
      el.removeEventListener('dragover', prevent);
      el.removeEventListener('dragenter', prevent);
    };
  }, []);

  const toggleFilter = (key: keyof TypeFilters) =>
    setFilters(f => ({ ...f, [key]: !f[key] }));

  // Recency reads from the memory's own timestamp, not from the scene's
  // clamped 0..1 age — that scalar tops out at 90 days, so it rendered a
  // three-year-old memory and a three-month-old one with the same four words.

  return (
    <GlassView ref={wrapperRef} style={{ position: 'relative', width: '100%', height: '100%', overflow: 'hidden' }}>
      {/* Three.js canvas container — hidden in list mode */}
      <div ref={containerRef} style={{ position: 'absolute', inset: 0, display: viewMode === 'graph' ? 'block' : 'none' }} />

      {sceneError && viewMode === 'graph' && <div role="status" style={{ position: 'absolute', inset: 0,
        display: 'flex', alignItems: 'center', justifyContent: 'center', zIndex: 11 }}>
        <Slab style={{ display: 'flex', flexDirection: 'column', alignItems: 'center', gap: space.lg, textAlign: 'center', maxWidth: 420 }}>
          <p style={{ margin: 0 }}>The graph could not start. Your saved memories are still available in List.</p>
          <Button colors={colors} size="regular" variant="primary" onClick={() => setViewMode('list')}>Open memory list</Button>
          <Button colors={colors} size="regular" onClick={() => setSceneRevision(value => value + 1)}>Retry graph</Button>
        </Slab>
      </div>}
      {/* Empty state overlay */}
      {error && !data && (
        <div style={{
          position: 'absolute', inset: 0, display: 'flex', flexDirection: 'column',
          alignItems: 'center', justifyContent: 'center', zIndex: 11, gap: space.xl,
        }}>
          <Slab style={{ display: 'flex', flexDirection: 'column', alignItems: 'center', gap: space.xl, padding: space.huge }}>
          <div style={{ fontSize: textSize.display, color: colors.textMuted }}>◇</div>
          <h2 style={{ fontFamily: font.display, fontSize: 18, fontWeight: 700, color: colors.text }}>
            Can't reach the Brain
          </h2>
          <p style={{ fontFamily: font.body, fontSize: textSize.small, color: colors.textMuted, maxWidth: 340, textAlign: 'center', lineHeight: 1.5 }}>
            The memory graph didn't load. It may be a brief hiccup — try again.
          </p>
          <Button size="large"
            colors={colors}
            variant="ghostOn"
            type="button"
            onClick={() => refresh()}
            style={{
              '--pa-btn-bg': colors.cyanSoft,
              '--pa-btn-fg': colors.accentText,
              '--pa-btn-border': colors.borderHi,
              '--pa-btn-bg-hover': alpha(colors.cyan, 0.149),
              '--pa-btn-border-hover': colors.cyan,
              '--pa-btn-bg-active': colors.cyanSoft,
              '--pa-btn-weight': 600,
              marginTop: space.xs, lineHeight: 1.5,
            } as CSSProperties}
          >Try again</Button>
          </Slab>
        </div>
      )}

      {/* Loading state — distinct from empty: we don't yet know if the graph
          has content, so show motion, not the "grows here" empty prompt. */}
      {loading && !data && !error && viewMode === 'graph' && (
        <div style={{
          position: 'absolute', inset: 0, display: 'flex', flexDirection: 'column',
          alignItems: 'center', justifyContent: 'center', zIndex: 10, gap: space.xxl,
        }}>
          <Mobius size={160} state={reduceMotion ? 'idle' : 'thinking'} />
          <p style={{ fontFamily: font.mono, fontSize: textSize.micro, color: colors.textDim }}>
            recalling the graph…
          </p>
        </div>
      )}

      {isEmpty && !error && viewMode === 'graph' && (
        <div style={{
          position: 'absolute', inset: 0, display: 'flex', flexDirection: 'column',
          alignItems: 'center', justifyContent: 'center', zIndex: 10,
        }}>
          <Slab style={{ display: 'flex', flexDirection: 'column', alignItems: 'center', padding: space.huge }}>
          <Mobius size={160} state="idle" />
          <h2 style={{ fontFamily: font.display, fontSize: textSize.title, fontWeight: 700, color: colors.text, marginTop: space.xl, marginBottom: 0 }}>
            Your agent's memory grows here.
          </h2>
          <p style={{ fontFamily: font.body, fontSize: textSize.body, color: colors.textMuted, marginTop: space.md, marginBottom: 0 }}>
            Begin a conversation.
          </p>
          </Slab>
        </div>
      )}

      {/* Header */}
      <div ref={headerRef} style={{
        position: 'absolute', top: space.xxl, left: space.xxl, right: space.xxl, zIndex: 10,
        // Wrap, don't squeeze: at 1024 the search field was crushed to a stub
        // that read "try". The list/graph inset follows the measured height.
        display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: space.xl,
      }}>
        {/* Mind label — a capsule badge, not a "control", so it keeps the pill
            shape regardless of D5 (D5 governs buttons, not branding chrome). */}
        <div style={{
          display: 'flex', alignItems: 'center', gap: space.lg, padding: `${space.md}px 14px`,
          ...glassMat,
          border: `1px solid ${colors.borderHi}`, borderRadius: radius.pill,
        }}>
          <Mobius size={28} state="idle" logoMode />
          <span style={{ fontFamily: font.display, fontSize: textSize.small, fontWeight: 700, color: colors.text }}>
            {data?.self.name || 'Agent'}'s mind
          </span>
        </div>

        {/* Search */}
        <div style={{ flex: '1 1 200px', minWidth: 200, maxWidth: 360 }}>
          <input
            aria-label="Search memories and conversations"
            value={search} onChange={e => setSearch(e.target.value)}
            onKeyDown={e => {
              if (e.nativeEvent.isComposing || e.keyCode === 229) return;
              if (e.key === 'Enter' && debouncedSearch.trim() && searchResults?.[0]) {
                e.preventDefault();
                openSearchResult(searchResults[0]);
              }
            }}
            placeholder="try a name or project…"
            style={{
              width: '100%', fontFamily: font.body, fontSize: textSize.small, color: colors.text,
              ...glassMat,
              // The control glass's own rim is the edge: no cyan border over
              // it (same box — the 1px stays, transparent; R2-L).
              border: '1px solid transparent', borderRadius: radius.pill,
              // The search pill floats on the scene (control glass); its ring is
              // the global text-entry ring, hard on its edge (C6).
              padding: `${space.md}px ${space.xxl}px`,
            }}
          />
        </div>

        {/* Filter chips */}
        <div style={{
          display: 'flex', alignItems: 'center', gap: space.sm, padding: `${space.sm}px ${space.lg}px`,
          ...glassMat,
          border: `1px solid ${colors.borderHi}`, borderRadius: shellRadius,
        }}>
          <span style={{ fontFamily: font.body, fontSize: textSize.caption1, color: colors.textMuted, marginRight: space.xs }}>show</span>
          {TOP_FILTERS.map(f => (
            <Button size="legacy"
              key={f.key}
              colors={colors}
              variant="bare"
              type="button"
              onClick={() => toggleFilter(f.key)}
              style={chipVars(
                filters[f.key] ? colors.cyanSoft : 'transparent',
                filters[f.key], '4px 8px', chipRadius, textSize.micro,
              )}
            >
              <span style={{ marginRight: space.xs }}>{f.shape}</span>{f.label}
            </Button>
          ))}

          {/* Topics group with drilldown */}
          <span style={{
            display: 'inline-flex', alignItems: 'center', gap: space.xxs,
            borderLeft: `1px solid ${colors.border}`, paddingLeft: space.sm,
          }}>
            <Button size="legacy"
              colors={colors}
              variant="bare"
              type="button"
              onClick={() => {
                const allOn = TOPIC_KEYS.every(k => filters[k]);
                setFilters(f => {
                  const next = { ...f };
                  for (const k of TOPIC_KEYS) next[k] = !allOn;
                  return next;
                });
              }}
              style={chipVars(
                TOPIC_KEYS.every(k => filters[k])
                  ? colors.cyanSoft
                  // R1-L1: before A2 this appended '88' to cyanSoft — an rgba token with
                  // two hex digits appended, an invalid colour, so the wash never
                  // drew. Deliberate now: the "a topic filter is on" cue is the
                  // faint wash it was written to be (cyanSoft at ~53%).
                  : TOPIC_KEYS.some(k => filters[k]) ? alpha(colors.cyanSoft, 0.533) : 'transparent',
                TOPIC_KEYS.some(k => filters[k]), '4px 8px', chipRadius, textSize.micro,
              )}
            >
              <span style={{ marginRight: space.xs }}>◆</span>topics
            </Button>
            {/* A disclosure toggle for the sub-filters beside it: nothing to
                await, so the pending floor and the success tick are both wrong
                for it, and it keeps being a plain element so `aria-expanded`
                describes what it does. It takes the shared `.pa-btn` rules —
                which it had none of — but not the primitive. */}
            <button
              type="button"
              className="pa-btn"
              aria-expanded={topicsExpanded}
              aria-label="Topic types"
              onClick={() => setTopicsExpanded(e => !e)}
              style={{
                '--pa-btn-fg': colors.textDim,
                '--pa-btn-fg-hover': colors.text,
                '--pa-btn-bg-hover': alpha(colors.cyan, 0.071),
                '--pa-btn-pad': '2px 4px',
                '--pa-btn-radius': `${radius.xs}px`,
                fontFamily: font.mono, fontSize: textSize.micro,
                // The rotation is this control's whole read-out, so it stays an
                // inline transform — which does mean `.pa-btn`'s press scale
                // cannot apply to this one button. Same spring family as the
                // chips beside it (D9: control-state change → snappy).
                transition: `transform ${duration.snappy}ms ${ease.snappy}`,
                transform: topicsExpanded ? 'rotate(90deg)' : 'rotate(0deg)',
              } as CSSProperties}
            >▸</button>
            {topicsExpanded && TOPIC_SUB_FILTERS.map(f => (
              <Button size="legacy"
                key={f.key}
                colors={colors}
                variant="bare"
                type="button"
                onClick={() => toggleFilter(f.key)}
                style={chipVars(
                  filters[f.key] ? colors.cyanSoft : 'transparent',
                  filters[f.key], '3px 6px', chipRadius, textSize.micro,
                )}
              >
                <span style={{ marginRight: space.xxs }}>{f.shape}</span>{f.label}
              </Button>
            ))}
          </span>

          <span style={{ borderLeft: `1px solid ${colors.border}`, paddingLeft: space.sm }}>
            <Button size="legacy"
              colors={colors}
              variant="bare"
              type="button"
              onClick={() => toggleFilter('memory')}
              style={chipVars(
                filters.memory ? colors.cyanSoft : 'transparent',
                filters.memory, '4px 8px', chipRadius, textSize.micro,
              )}
            >
              <span style={{ marginRight: space.xs }}>·</span>memories
            </Button>
          </span>
        </div>

        {/* Graph / List toggle */}
        <div style={{
          display: 'flex', alignItems: 'center', gap: space.xxs, padding: `${space.xs}px ${space.sm}px`,
          ...glassMat,
          border: `1px solid ${colors.borderHi}`, borderRadius: shellRadius,
        }} role="group" aria-label="Brain view">
          {(['graph', 'list'] as const).map(mode => (
            <Button size="legacy"
              key={mode}
              colors={colors}
              variant="bare"
              type="button"
              aria-pressed={viewMode === mode}
              onClick={() => {
                // A deliberate choice, so it is the one that gets remembered —
                // unlike the search auto-switch below, which is the app
                // changing the view on the user's behalf.
                setViewMode(mode);
                setModeBeforeSearch(mode);
                rememberViewMode(mode);
              }}
              style={{
                ...chipVars(
                  viewMode === mode ? colors.cyanSoft : 'transparent',
                  viewMode === mode, '4px 10px', chipRadius, textSize.micro,
                ),
                '--pa-btn-weight': 600,
                fontFamily: font.mono,
              } as CSSProperties}
            >
              {VIEW_MODE_LABEL[mode]}
            </Button>
          ))}
        </div>
      </div>

      {/* List follows the header in document order so keyboard and assistive
          technology users reach search and view controls before memory rows. */}
      {viewMode === 'list' && (
        <SolidPlane tone="surface" style={{ position: 'absolute', inset: 0, top: Math.max(64, space.xxl + headerHeight), left: space.xxl, right: space.xxl, bottom: Math.max(64, sliderClearance) }}>
          <BrainList
            onSelect={onSelect}
            selectedId={selected?.id ?? null}
            timeValue={timeValue}
            searchQuery={search.trim()}
            searchResults={searchMemories}
            searchLoading={waitingForQuery || ranked.loading}
            searchError={waitingForQuery ? null : ranked.error}
            retrySearch={ranked.retry}
            entities={data?.entities ?? []}
            graphMemories={data?.memories ?? []}
            filters={filters}
          />
        </SolidPlane>
      )}

      {/* Hover tooltip */}
      {hover && (
        <div style={{
          position: 'fixed', left: hover.x + 14, top: hover.y + 14, zIndex: 20,
          maxWidth: 280, padding: `${space.md}px ${space.xl}px`,
          ...glassMat,
          border: `1px solid ${colors.borderHi}`, borderRadius: shellRadius,
          fontFamily: font.body, fontSize: textSize.caption, color: colors.text,
          pointerEvents: 'none',
        }}>
          <div style={{ fontWeight: 600 }}>{hover.label}</div>
          {hover.note && hover.note !== hover.label && (
            <div style={{ color: colors.textMuted, marginTop: space.xxs, fontSize: textSize.micro }}>{hover.note.slice(0, 120)}</div>
          )}
        </div>
      )}

      {/* Side panel — the one large floating surface on this screen, so it
          takes `glassHi` (D6: bigger glass, more opaque) rather than the
          toolbar-scale `glass` everything else on this view uses. */}
      <div style={{
        position: 'absolute', top: 0, right: 0, bottom: 0, width: 360, zIndex: 15,
        padding: space.xxl, pointerEvents: selected ? 'auto' : 'none',
        transform: selected ? 'translateX(0)' : 'translateX(105%)',
        transition: `transform ${duration.smooth}ms ${ease.smooth}`,
      }}>
        <SolidPlane tone="surface" radius={shellRadius} padding={space.huge} style={{ height: '100%', position: 'relative', borderColor: colors.borderHi }}>
          {selected && (<>
            {/* Close */}
            <Button size="legacy"
              colors={colors}
              variant="bare"
              type="button"
              onClick={() => setSelected(null)}
              aria-label="Close details"
              style={{
                '--pa-btn-fg': colors.textMuted,
                '--pa-btn-fg-hover': colors.text,
                '--pa-btn-bg-hover': 'transparent',
                '--pa-btn-bg-active': 'transparent',
                '--pa-btn-pad': '0',
                '--pa-btn-radius': '0',
                position: 'absolute', top: 28, right: 28, zIndex: 1,
                fontSize: 18, lineHeight: 1,
              } as CSSProperties}
            >×</Button>

            {/* Type label (+ P4 honesty badge: a preview-resolved memory is the
                caller's snapshot — possibly a truncated content_summary — not
                the enriched graph copy; styled like the field-provenance chip) */}
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: space.md }}>
              <span style={{
                fontFamily: font.mono, fontSize: textSize.micro, fontWeight: 600,
                color: colors.accentText,
              }}>
                {selected.kind === 'memory' ? 'Memory' : (selected.data as GraphEntity)?.type || selected.kind}
                {selected.kind === 'memory' && (selected.data as GraphMemory)?.layer && (
                  <span style={{
                    fontFamily: font.mono, fontSize: textSize.micro, fontWeight: 500,
                    color: colors.textMuted,
                    border: `1px solid ${colors.border}`, borderRadius: radius.pill, padding: `${space.xxs}px ${space.sm}px`,
                  }}>{(selected.data as GraphMemory).layer}</span>
                )}
              </span>
              {selected.kind === 'memory' && selected.preview && (
                <Tooltip content="Preview from the surface you came from. The saved memory has not been verified; this text may be truncated.">
                  <span tabIndex={0}>
                    <span
                      style={{
                        fontFamily: font.mono, fontSize: textSize.micro, padding: `${space.xxs}px ${space.xs}px`, borderRadius: concentric(radius.sm, 3),
                        color: colors.warning, border: `1px solid ${colors.warning}`,
                      }}
                    >Preview — saved memory not verified</span>
                  </span>
                </Tooltip>
              )}
            </span>

            {selected.kind === 'memory' && selected.savedMemory && !(data?.memories ?? []).some(memory => memory.id === selected.id) && (
              <div style={{ color: colors.textMuted, fontSize: textSize.caption, marginTop: space.sm }}>
                Saved memory — outside current graph
              </div>
            )}
            {selected.kind === 'memory' && selected.preview && previewLookup && (
              <div role="status" style={{ color: colors.textMuted, fontSize: textSize.caption, marginTop: space.sm }}>
                {previewLookup === 'loading' ? 'Loading saved memory…' : 'Saved memory unavailable. Showing the original preview.'}
              </div>
            )}

            {/* Name / title */}
            <h3 style={{ fontFamily: font.display, fontSize: textSize.title, fontWeight: 700, color: colors.text, margin: '8px 0 12px' }}>
              {selected.label}
            </h3>

            {/* Memory provenance + Forget (R5) — metadata about the whole
                row, so it sits under the title rather than inside the
                scrollable content below. */}
            {selected.kind === 'memory' && selected.data && (() => {
              const mem = selected.data as GraphMemory;
              const sourceInfo = humanizeMemorySource(mem.source);
              const forgettable = isForgettableMemoryKey(mem.key);
              return (
                <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: space.md, marginBottom: space.xl }}>
                  <Chip
                    kind="static"
                    quiet
                    title={sourceInfo.known ? 'Where this memory came from' : selected.preview ? 'Source metadata is unavailable in this preview' : "No source was recorded for this memory"}
                  >
                    {sourceInfo.phrase}
                  </Chip>
                  {forgettable && (
                    <Button size="small"
                      colors={colors}
                      variant="ghost"
                      type="button"
                      onClick={() => handleForgetSelected(mem)}
                      style={{
                        '--pa-btn-fg': colors.danger,
                        '--pa-btn-fg-hover': colors.danger,
                        '--pa-btn-border': 'transparent',
                        '--pa-btn-border-hover': colors.danger,
                        '--pa-btn-bg-hover': alpha(colors.danger, 0.102),
                        fontFamily: font.body,
                      } as CSSProperties}
                    >
                      Forget
                    </Button>
                  )}
                </div>
              );
            })()}

            {/* Entity card: description + typed fields with provenance +
                connection stats — the entity now reads like a memory card. */}
            {selected.kind !== 'memory' && (() => {
              const ent = selected.data as GraphEntity | undefined;
              const fields = ent?.fields ?? [];
              const degree = data?.edges?.filter(e => e.from === selected.id || e.to === selected.id).length ?? 0;
              const linkedMemories = data?.memories?.filter(m => m.ent.includes(selected.id)) ?? [];
              const memLinks = linkedMemories.length;
              return (<>
                <p style={{ fontFamily: font.body, fontSize: textSize.small, color: colors.textMuted, lineHeight: 1.6, margin: '0 0 16px' }}>
                  {selected.note || 'No description yet — the Librarian writes one on its next run.'}
                </p>

                {fields.length > 0 && (
                  <div style={{ marginBottom: space.xxl, overflowY: 'auto', maxHeight: 200 }}>
                    {fields.map(f => (
                      <div key={f.field_name} style={{ display: 'flex', alignItems: 'baseline', gap: space.md, padding: '5px 0', borderBottom: `1px solid ${colors.border}` }}>
                        <span style={{ fontFamily: font.mono, fontSize: textSize.micro, color: colors.textDim, minWidth: 84 }}>
                          {f.field_name.replace(/_/g, ' ')}
                        </span>
                        <span style={{ fontFamily: font.body, fontSize: textSize.caption, color: colors.text, flex: 1, overflowWrap: 'anywhere' }}>
                          {f.source_url ? (
                            <a href={f.source_url} target="_blank" rel="noreferrer" style={{ color: colors.accentText, textDecoration: 'none' }}>{f.value}</a>
                          ) : f.value}
                        </span>
                        <span style={{
                          fontFamily: font.mono, fontSize: textSize.micro, padding: `${space.xxs}px ${space.xs}px`, borderRadius: concentric(radius.sm, 3),
                          color: f.source === 'manual' ? colors.accentText : colors.textMuted,
                          border: `1px solid ${f.source === 'manual' ? colors.cyan : colors.border}`,
                          flexShrink: 0,
                        }}>{f.source}</span>
                      </div>
                    ))}
                  </div>
                )}

                {/* The entity's own memories, one click from the card — the
                    same list whether it was opened from a graph node or a list
                    row. Drawn from the graph sample (as the MEMORIES stat is);
                    the stat below still searches the whole Brain. */}
                {linkedMemories.length > 0 && (
                  <div data-testid="brain-entity-memories" style={{ marginBottom: space.xxl, overflowY: 'auto', maxHeight: 240, display: 'flex', flexDirection: 'column', gap: space.xxs }}>
                    <div style={{ fontFamily: font.mono, fontSize: textSize.micro, color: colors.textDim, marginBottom: space.xs }}>
                      Memories
                    </div>
                    {linkedMemories.slice(0, 12).map(m => (
                      <Button size="regular"
                        key={m.id}
                        colors={colors}
                        variant="bare"
                        type="button"
                        onClick={() => selectMemory(m)}
                        style={{
                          '--pa-btn-fg': colors.text,
                          '--pa-btn-bg-hover': colors.fillHover,
                          '--pa-btn-bg-active': colors.fillActive,
                          '--pa-btn-weight': 500,
                          justifyContent: 'flex-start', textAlign: 'left',
                          fontFamily: font.body,
                        } as CSSProperties}
                      >
                        <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', minWidth: 0 }}>
                          {deriveMemoryTitle(m)}
                        </span>
                      </Button>
                    ))}
                  </div>
                )}

                {selected.kind === 'project' && projectMatch && (
                  <Tooltip content={`Open ${projectMatch.name} in Projects`}>
                    <Button size="regular"
                      colors={colors}
                      variant="ghostOn"
                      type="button"
                      onClick={openProjectWorkspace}
                      style={{
                        '--pa-btn-bg': colors.cyanSoft,
                        '--pa-btn-fg': colors.accentText,
                        '--pa-btn-border': colors.borderHi,
                        '--pa-btn-bg-hover': colors.cyanGlow,
                        '--pa-btn-border-hover': colors.borderHi,
                        '--pa-btn-bg-active': colors.cyanSoft,
                        '--pa-btn-weight': 600,
                        alignSelf: 'flex-start', marginBottom: space.xxl,
                        fontFamily: font.body, lineHeight: 1.5,
                      } as CSSProperties}
                    >
                      Open project →
                    </Button>
                  </Tooltip>
                )}

                <div style={{ display: 'flex', gap: 18, marginTop: 'auto', paddingTop: space.xl, borderTop: `1px solid ${colors.border}` }}>
                  {[
                    { label: 'Connections', value: degree, onClick: undefined as (() => void) | undefined },
                    // Clicking MEMORIES surfaces the memories that mention this
                    // entity — search the entity name, which auto-switches to the
                    // list view (see the search effect above).
                    {
                      label: 'Memories', value: memLinks,
                      onClick: memLinks > 0 && ent?.name ? () => setSearch(ent.name) : undefined,
                    },
                    { label: 'Fields', value: fields.length, onClick: undefined },
                  ].map(stat => {
                    const interactive = !!stat.onClick;
                    return (
                      <Tooltip key={stat.label} content={interactive ? `Show memories that mention ${selected.label}` : undefined}>
                        {/* Never a tab stop (R3): an enabled stat is its own
                            button, and a disabled one has no tooltip to reach —
                            the span was an empty stop on every inert stat. */}
                        <span style={{ display: 'inline-flex' }}>
                          <button
                            type="button"
                            onClick={stat.onClick}
                            disabled={!interactive}
                            style={{
                              textAlign: 'left', background: 'transparent', border: 'none',
                              padding: `${space.xxs}px ${space.sm}px`, margin: `-${space.xxs}px -${space.sm}px`,
                              cursor: interactive ? 'pointer' : 'default', borderRadius: radius.sm,
                              transition: chipTransition,
                            }}
                            onMouseEnter={e => { if (interactive) (e.currentTarget as HTMLButtonElement).style.background = colors.fillHover; }}
                            onMouseLeave={e => { (e.currentTarget as HTMLButtonElement).style.background = 'transparent'; (e.currentTarget as HTMLButtonElement).style.transform = 'none'; }}
                            onPointerDown={e => { if (interactive) { (e.currentTarget as HTMLButtonElement).style.background = colors.fillActive; (e.currentTarget as HTMLButtonElement).style.transform = `scale(${pressScale})`; } }}
                            onPointerUp={e => { if (interactive) { (e.currentTarget as HTMLButtonElement).style.background = colors.fillHover; (e.currentTarget as HTMLButtonElement).style.transform = 'none'; } }}
                            onFocus={e => { if (interactive) (e.currentTarget as HTMLButtonElement).style.outline = `2px solid ${colors.cyan}`; }}
                            onBlur={e => { (e.currentTarget as HTMLButtonElement).style.outline = 'none'; }}
                          >
                            <div style={{ fontFamily: font.display, fontSize: 18, fontWeight: 700, color: interactive ? colors.accentText : colors.text }}>{stat.value}</div>
                            <div style={{ fontFamily: font.mono, fontSize: textSize.micro, color: colors.textDim }}>{stat.label}</div>
                          </button>
                        </span>
                      </Tooltip>
                    );
                  })}
                </div>
              </>);
            })()}

            {/* Memory: description + content + chips + stats */}
            {selected.kind === 'memory' && selected.data && (() => {
              const mem = selected.data as GraphMemory;
              return (
                <div style={{ display: 'flex', flexDirection: 'column', gap: 0, minHeight: 0, flex: 1 }}>
                  {/* Scrollable content area. `borderTop` is the hard scroll
                      edge (D11/§1.8): transparent at rest, an opaque hairline
                      once the content has actually scrolled under the pinned
                      type/title header above it — never decorative. */}
                  <div
                    onScroll={e => setPanelScrolled(e.currentTarget.scrollTop > 2)}
                    style={{
                      flex: 1, overflowY: 'auto', display: 'flex', flexDirection: 'column', gap: 14, marginBottom: 14,
                      borderTop: `1px solid ${panelScrolled ? colors.borderHi : 'transparent'}`,
                      marginTop: -1, paddingTop: space.xxs,
                      transition: reduceMotion ? 'none' : `border-color ${duration.fast}ms ${ease.out}`,
                    }}
                  >
                    {mem.description && (
                      <p style={{ fontFamily: font.body, fontSize: textSize.small, color: colors.text, lineHeight: 1.7, margin: 0 }}>
                        {mem.description}
                      </p>
                    )}
                    <p style={{
                      fontFamily: font.mono, fontSize: textSize.micro, color: colors.textMuted, lineHeight: 1.6, margin: 0,
                      padding: `${space.lg}px ${space.xl}px`, background: colors.fillSubtle, borderRadius: radius.md,
                      whiteSpace: 'pre-wrap', wordBreak: 'break-word',
                    }}>
                      {mem.text}
                    </p>
                    {mem.why && (
                      <details>
                        <summary style={{
                          fontFamily: font.body, fontSize: textSize.micro, color: colors.textDim, cursor: 'pointer',
                        }}>Why this?</summary>
                        <p style={{ fontFamily: font.mono, fontSize: textSize.micro, color: colors.textMuted, margin: '6px 0 0' }}>
                          {mem.why}
                        </p>
                      </details>
                    )}
                    {mem.ent.length > 0 && (
                      <div style={{ display: 'flex', flexWrap: 'wrap', gap: space.sm }}>
                        {mem.ent.map(id => {
                          const ent = entityById.get(id);
                          // Unresolved id — render an inert chip rather than a
                          // dead link. Resolved entities become clickable and
                          // select the entity via the shared mechanism.
                          if (!ent) {
                            // Static, and shaped like it: this id is a
                            // reference the graph can no longer resolve, so
                            // there is nothing to open. Sitting among live,
                            // clickable siblings in the same pill shape, it
                            // used to read as a link that simply ignored you.
                            return (
                              <Chip
                                key={id}
                                kind="static"
                                title="This memory references an entity that is not in the graph — nothing to open"
                                style={{ fontFamily: font.mono, fontSize: textSize.micro, letterSpacing: 0, padding: `${space.xs}px ${space.lg}px` }}
                              >
                                {id}
                              </Chip>
                            );
                          }
                          return (
                            <Tooltip key={id} content={`View ${ent.name}`}>
                              <Button size="regular"
                                colors={colors}
                                variant="ghostOn"
                                type="button"
                                onClick={() => selectEntity(ent)}
                                style={{
                                  '--pa-btn-bg': colors.cyanSoft,
                                  '--pa-btn-fg': colors.accentText,
                                  '--pa-btn-border': colors.borderHi,
                                  '--pa-btn-bg-hover': colors.cyanGlow,
                                  '--pa-btn-border-hover': colors.borderHi,
                                  '--pa-btn-bg-active': colors.cyanSoft,
                                  '--pa-btn-radius': `${radius.pill}px`,
                                  '--pa-btn-weight': 500,
                                  fontFamily: font.body,
                                } as CSSProperties}
                              >{ent.name}</Button>
                            </Tooltip>
                          );
                        })}
                      </div>
                    )}
                  </div>
                  {/* Pinned stats footer. "last recalled" removed (2026-07
                      wiring audit): it fabricated concrete recall dates
                      ("3 days ago") from the same age bucket recency already
                      shows — the backend tracked no recall timestamp then.
                      "referenced" (R5) is different: Spectral's own Memify
                      reinforcement timestamp, a real value the backend now
                      carries — not a re-fabrication of the same age bucket. */}
                  <div style={{ flexShrink: 0, display: 'grid', gridTemplateColumns: '1fr 1fr 1fr', gap: space.md, borderTop: `1px solid ${colors.borderHi}`, paddingTop: space.xl }}>
                    {/* One number, one word. This said "reinforcement" while
                        the List view called the same field "signal" — same
                        memory, same tab, two vocabularies and neither defined.
                        The word and the gloss both come from the shared
                        vocabulary now, so the two surfaces cannot drift. */}
                    <Tooltip content={MEMORY_STRENGTH.gloss}>
                      <span tabIndex={0}>
                        <Stat
                          label={sentenceStart(MEMORY_STRENGTH.one)}
                          value={`${Math.round(mem.weight * 100)}%`}
     />
                      </span>
                    </Tooltip>
                    {(() => {
                      const age = formatMemoryAge(mem.timestamp);
                      return (
                        <Tooltip content={mem.timestamp || undefined}>
                          <span tabIndex={0}>
                            <Stat
                              label="Recency"
                              value={age.label}
                              // Past the staleness threshold the age is the point:
                              // it must not sit at the same quiet weight as "today".
                              tone={age.stale ? 'stale' : undefined}
     />
                          </span>
                        </Tooltip>
                      );
                    })()}
                    <Tooltip content={mem.last_reinforced_at || 'Never reinforced since it was written'}>
                      <span tabIndex={0}>
                        <Stat
                          label="Referenced"
                          value={mem.last_reinforced_at ? formatMemoryAge(mem.last_reinforced_at).label : 'not yet'}
     />
                      </span>
                    </Tooltip>
                  </div>
                </div>
              );
            })()}
          </>)}
        </SolidPlane>
      </div>

      {/* The graph's key. Only in graph mode, and not over an empty or broken
          one: a vocabulary for shapes that are not on screen is noise. It sits
          above the time slider, on the side the side-panel never covers. */}
      {viewMode === 'graph' && !error && !isEmpty && (
        <CanvasLegend
          canvasId="brain-graph"
          gestures={BRAIN_GESTURES}
          vocabulary={BRAIN_VOCABULARY}
          palette={{ bg: reduceTransparency ? glass.glass.opaque : glass.glass.background, border: colors.borderHi }}
          style={{ bottom: 72 }}
          // QA 2026-09-25: this key covers roughly the left third of the
          // graph — the same "starts collapsed behind its own button" call
          // the People graph already makes for a key that size (see
          // legendMemory.ts). Dismissal is remembered per canvas either way;
          // this only changes what a first visit sees.
          defaultOpen={false}
          // Feeds the framing fit (recomputeInsets): an open key panel eats
          // the left third of the canvas, so the graph must not centre under it.
          onElement={setLegendEl}
        />
      )}

      {/* Time slider */}
      <div ref={sliderBarRef} style={{
        position: 'absolute', bottom: space.xxl, left: space.xxl, right: brainSliderRight(selected != null, chatLauncherSize), zIndex: 10,
        display: 'flex', alignItems: 'center', gap: space.xl, padding: `${space.lg}px ${space.xxl}px`,
        ...glassMat,
        border: `1px solid ${colors.borderHi}`, borderRadius: shellRadius,
      }}>
        <span style={{ fontFamily: font.mono, fontSize: textSize.caption1, color: colors.textMuted }}>today</span>
        <input type="range" min={0} max={1} step={0.01} value={timeValue}
          onChange={e => setTimeValue(parseFloat(e.target.value))}
          style={{ flex: 1, accentColor: colors.cyan }}
        />
        <span style={{ fontFamily: font.mono, fontSize: textSize.caption1, color: colors.textMuted }}>all time</span>
        <Tooltip content="Imported memories are dated by import time, not original event time">
          <span tabIndex={0}>
            <span style={{ fontFamily: font.mono, fontSize: textSize.micro, color: colors.textDim, opacity: 0.6 }}>
              *
            </span>
          </span>
        </Tooltip>
      </div>
    </GlassView>
  );
}

/** Capitalises a fixed vocabulary word of our own (never data). */
const sentenceStart = (word: string) => word.charAt(0).toUpperCase() + word.slice(1);

function Stat({ label, value, tone, title }: {
  label: string; value: string;
  /** `stale` colours the figure as a caution rather than a plain fact — for a
   *  number whose age is the thing worth noticing. */
  tone?: 'stale';
  title?: string;
}) {
  const { colors } = useTheme();
  return (
    <Tooltip content={title}>
      <span tabIndex={0}>
        <div style={{ textAlign: 'center' }}>
          {/* The labels are single lowercase words ("recency", "strength"):
              capitalised, not shouted (R1-D1, R2-L) — the DOM text is
              unchanged. */}
          <div style={{ fontFamily: font.mono, fontSize: textSize.caption1, color: colors.textMuted, marginBottom: space.xxs }}>{label}</div>
          <div style={{
            fontFamily: font.body, fontSize: textSize.small, fontWeight: 600,
            color: tone === 'stale' ? colors.stale : colors.text,
          }}>{value}</div>
        </div>
      </span>
    </Tooltip>
  );
}
