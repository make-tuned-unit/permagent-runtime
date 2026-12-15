import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type CSSProperties } from 'react';
import { createPortal } from 'react-dom';
import { FiCheck, FiChevronDown, FiLoader, FiRefreshCw } from 'react-icons/fi';
import { api } from '../../lib/api';
import { useCommandCenter, type ProviderInfo } from '../../lib/store';
import { font, radius, space, type as typeScale, transition } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { useGlass } from '../common/Glass';
import { Button, sizeVars } from '../common/Button';
import { SearchField } from '../common/Field';
import { ModelFreshness } from './ModelFreshness';
import { catalogue, describeModel, matchesQuery, mergeModelLists, type ModelEntry } from './modelCatalog';
import { isChatSelectableModel } from '../../lib/chatModelFilter';
import { summarizeModelRefresh, type ModelRefreshFeedback } from '../../lib/modelRefresh';
import { listenOutsideClick } from '../../lib/outsideClick';
import { groupByVendor } from '../../lib/providerGroups';

export type ProviderModelValue = { provider: string | null; model: string | null };

/** Below this the menu is not worth opening downward — flip it instead. */
const PANEL_MIN_HEIGHT = 220;

type Props = {
  value: ProviderModelValue;
  onChange: (value: { provider: string; model: string }) => void;
  onUseSession?: () => void;
  sessionActive?: boolean;
  compact?: boolean;
  'aria-label'?: string;
};

/**
 * Provider-first model chooser shared by Chat, role defaults and terminals.
 *
 * The user: "I also cant seem to find the latest Haiku model. The dropdown picker
 * for models is ugly, it needs better design." Those turned out to be one
 * problem wearing two hats. A list of raw ids in a mono font is not a menu you
 * can find anything in — `claude-haiku-4-5-20251001` is a serial number, not a
 * name — and the list itself was lossy: the live models fetched from the
 * daemon REPLACED the provider's known-models list, and the live list is
 * filtered through the bundled canonical registry, so a model the app fully
 * supports could simply not be in the menu. See `modelCatalog.ts`.
 */
/** Height of the compact trigger: it sits inside the chat header's 36px band
 *  and the Build status bar, and must never set their height. */
export const COMPACT_TRIGGER_HEIGHT = 26;

export function ProviderModelPicker({ value, onChange, onUseSession, sessionActive, compact, 'aria-label': ariaLabel }: Props) {
  const { colors } = useTheme();
  const glass = useGlass('glass');
  const providers = useCommandCenter(s => s.providers);
  const loadProviders = useCommandCenter(s => s.loadProviders);
  const [open, setOpen] = useState(false);
  const [expanded, setExpanded] = useState<string | null>(null);
  const [models, setModels] = useState<Record<string, string[]>>({});
  const [modelErrors, setModelErrors] = useState<Record<string, string>>({});
  const [loading, setLoading] = useState<string | null>(null);
  const [query, setQuery] = useState('');
  const [refreshing, setRefreshing] = useState(false);
  const [refreshFeedback, setRefreshFeedback] = useState<ModelRefreshFeedback | null>(null);
  const rootRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const panelRef = useRef<HTMLDivElement>(null);
  // Where to put the menu, in viewport coordinates.
  //
  // It used to be `position: absolute` inside the trigger's own box, which
  // works only when no ancestor clips or re-parents it. In the Build tab the
  // trigger sits in the terminal's glass tab strip — a rounded, backdrop
  // filtered bar — and the menu simply never appeared: the button toggled, and
  // the panel was painted somewhere you could not see. The user: "The select
  // provider and model dropdown doesnt open in the Build tab."
  //
  // A portal to `document.body` with fixed coordinates cannot be clipped by
  // anything, so the same menu behaves identically in the chat header, the
  // Settings rows and a terminal toolbar.
  const [anchor, setAnchor] = useState<
    { left: number; width: number; maxHeight: number; top?: number; bottom?: number } | null
  >(null);

  const placePanel = useCallback(() => {
    const el = triggerRef.current;
    if (!el) return;
    const r = el.getBoundingClientRect();
    const width = Math.max(r.width, 300);
    // Keep it on screen: prefer left-aligned with the trigger, but never let
    // it hang off the right edge of a narrow pane.
    const left = Math.min(Math.max(8, r.left), window.innerWidth - width - 8);

    // Flip up when there is no room below, and never exceed the room there is.
    //
    // The first version of this clamped `left` and ignored `top` entirely, so
    // a trigger near the bottom of the window opened its menu past the bottom
    // of the screen. In Settings the Harness row is the lowest of the three,
    // which is exactly where the user reported he "cant see the harness models
    // available in the dropdown" — the menu was open, just off the fold.
    const GAP = 6;
    const EDGE = 8;
    const below = window.innerHeight - r.bottom - GAP - EDGE;
    const above = r.top - GAP - EDGE;
    // Only flip when it genuinely helps; a menu that jumps above the trigger
    // when both sides are cramped is more disorienting than a short one.
    const flip = below < Math.min(PANEL_MIN_HEIGHT, above) && above > below;
    setAnchor(flip
      ? { bottom: window.innerHeight - r.top + GAP, left, width, maxHeight: above }
      : { top: r.bottom + GAP, left, width, maxHeight: below });
  }, []);

  useLayoutEffect(() => {
    if (!open) return;
    placePanel();
    window.addEventListener('resize', placePanel);
    // `true` so a scroll in ANY ancestor repositions it, not just the window.
    window.addEventListener('scroll', placePanel, true);
    return () => {
      window.removeEventListener('resize', placePanel);
      window.removeEventListener('scroll', placePanel, true);
    };
  }, [open, placePanel]);

  useEffect(() => { if (providers.length === 0) void loadProviders(); }, [providers.length, loadProviders]);
  const configured = useMemo(() => providers.filter(p => p.isConfigured), [providers]);

  /** Every model a provider can offer: live order, known list as the floor. */
  const modelsFor = useMemo(() => {
    const out: Record<string, ModelEntry[]> = {};
    for (const p of configured) {
      // Image, speech and embedding models cannot run the chat; hide them.
      out[p.name] = catalogue(mergeModelLists(models[p.name] ?? [], p.knownModels).filter(isChatSelectableModel));
    }
    return out;
  }, [configured, models]);

  const selectedProvider = providers.find(p => p.name === value.provider);
  const selectedLabel = !sessionActive && value.model ? describeModel(value.model).label : null;

  const visible = useMemo(() => {
    const q = query.trim();
    if (!q) return configured;
    return configured.filter(p =>
      p.name.toLowerCase().includes(q.toLowerCase())
      || p.displayName.toLowerCase().includes(q.toLowerCase())
      || (modelsFor[p.name] ?? []).some(m => matchesQuery(m, q)));
  }, [configured, query, modelsFor]);

  // One group per vendor: a custom entry (custom_anthropic_haiku55) nests under
  // its vendor's native provider instead of getting a section of its own.
  const groups = useMemo(() => groupByVendor(visible), [visible]);

  // Open on the provider you are already using. Making someone expand the
  // section their own current model lives in, every single time, is how a
  // model starts feeling missing even when it is right there.
  useEffect(() => {
    if (!open) return;
    setExpanded(current => current ?? value.provider ?? (configured.length === 1 ? configured[0].name : null));
  }, [open, value.provider, configured]);

  useEffect(() => {
    const q = query.trim();
    if (!q) return;
    const match = visible[0];
    if (match) setExpanded(match.name);
  }, [query, visible]);

  useEffect(() => {
    if (!open) return;
    // The panel is portalled, so it is NOT inside rootRef any more. Closes on
    // the click, not the press (C6, WCAG 2.5.2).
    const stopOutside = listenOutsideClick(
      t => Boolean(rootRef.current?.contains(t) || panelRef.current?.contains(t)),
      () => setOpen(false),
    );
    const onKeyDown = (event: KeyboardEvent) => { if (event.key === 'Escape') setOpen(false); };
    document.addEventListener('keydown', onKeyDown);
    return () => { stopOutside(); document.removeEventListener('keydown', onKeyDown); };
  }, [open]);

  // Fetching is driven by what is expanded, not by the click that expanded it:
  // a section opened automatically (the provider you are already using) needs
  // its live models just as much as one you opened by hand.
  useEffect(() => {
    if (!expanded || models[expanded]) return;
    let cancelled = false;
    const name = expanded;
    setLoading(name);
    void api.getProviderModels(name)
      .then(fetched => {
        if (cancelled) return;
        setModels(prev => ({ ...prev, [name]: fetched }));
        setModelErrors(prev => {
          const next = { ...prev };
          delete next[name];
          return next;
        });
      })
      .catch(() => {
        if (cancelled) return;
        // The known list is already the floor, so there is nothing to swap in
        // — only the fact that the live list is missing, which is worth saying.
        setModels(prev => ({ ...prev, [name]: [] }));
        setModelErrors(prev => ({ ...prev, [name]: 'Live models unavailable. Showing the configured fallback list.' }));
      })
      .finally(() => { if (!cancelled) setLoading(current => (current === name ? null : current)); });
    return () => { cancelled = true; };
  }, [expanded, models]);

  const expand = (provider: ProviderInfo) => {
    setExpanded(current => (current === provider.name ? null : provider.name));
  };

  const handleRefresh = async () => {
    if (refreshing) return;
    setRefreshing(true);
    setRefreshFeedback(null);
    try {
      const result = await api.refreshProviderModels();
      if (result.available && !result.busy) {
        await loadProviders();
        setModels({});
        setModelErrors({});
      }
      setRefreshFeedback(summarizeModelRefresh(result));
    } catch {
      setRefreshFeedback({ text: "Couldn't check configured APIs.", tone: 'warning' });
    } finally {
      setRefreshing(false);
    }
  };

  // With no override set the row above already prints what is in force (e.g.
  // "anthropic / claude-haiku-4-5 · from GOOSE_MODEL"), so the trigger names
  // the ACTION rather than repeating a blank. "Select a provider and model"
  // under a filled-in value line read as a control that had failed to load
  // (QA 2026-09-20, Settings → Models).
  const trigger = selectedLabel
    ? selectedLabel
    : (sessionActive ? 'Use session model' : 'Change model');

  return <div ref={rootRef} className="relative" data-testid="provider-model-picker">
    <button
      ref={triggerRef}
      type="button"
      aria-haspopup="dialog"
      aria-expanded={open}
      aria-label={ariaLabel}
      onClick={() => setOpen(v => !v)}
      className="pa-btn w-full"
      style={{
        '--pa-btn-fg': colors.text,
        '--pa-btn-bg': 'transparent',
        '--pa-btn-bg-hover': colors.surfaceHi,
        '--pa-btn-border': colors.border,
        // Compact lives in a fixed-height band — the chat window's 36px header
        // and the Build cost bar — so it takes an explicit height instead of
        // growing out of it from its own line box and padding. Reported
        // 2026-09-20: "the box around the model picker in the chat window
        // still exceeds the space of the chat window header".
        '--pa-btn-pad': compact ? `0 ${space.lg}px` : '8px 12px',
        '--pa-btn-radius': `${radius.md}px`,
        justifyContent: 'space-between',
        gap: space.md,
        ...(compact ? { height: COMPACT_TRIGGER_HEIGHT, minHeight: 0 } : null),
      } as CSSProperties}
    >
      <span className="truncate text-left flex items-baseline gap-2 min-w-0">
        <span className="truncate" style={{ ...typeScale.caption, fontFamily: font.body }}>{trigger}</span>
        {selectedLabel && selectedProvider && (
          <span className="truncate shrink-0" style={{ ...typeScale.micro, fontFamily: font.body, color: colors.textDim }}>
            {selectedProvider.displayName}
          </span>
        )}
      </span>
      <FiChevronDown size={13} className={open ? 'rotate-180' : ''} style={{ color: colors.textDim, transition: transition('hover', 'transform') }} />
    </button>

    {open && anchor && createPortal(<div
      ref={panelRef}
      role="dialog"
      aria-label="Choose provider and model"
      className="overflow-hidden"
      // A popover is exactly what the glass material is for — the token doc
      // lists "popovers, menu chrome" as the default `glass` surface — and
      // this menu was painting a flat opaque panel instead. Reduce
      // Transparency is handled inside `useGlass`.
      style={{
        ...glass,
        position: 'fixed',
        top: anchor.top,
        bottom: anchor.bottom,
        left: anchor.left,
        width: anchor.width,
        // The panel is a column: search, then a scrolling list. Capping the
        // whole thing to the space that exists is what keeps the list's own
        // scroll meaningful instead of pushing it off the screen.
        maxHeight: anchor.maxHeight,
        display: 'flex',
        flexDirection: 'column',
        zIndex: 1000,
        border: `1px solid ${colors.border}`,
        borderRadius: radius.lg,
      }}
    >
      {/* The search field is INSET, and that is a fix rather than a flourish.
          The app's focus ring is `outline: 2px` at `outline-offset: 2px`. On a
          field that ran the full width of the panel the ring had nowhere to
          go: it drew over the panel's own rounded edge and out past it, which
          is the cyan line the user photographed cutting across the menu. Given a
          margin and its own radius, the same ring lands inside the panel. */}
      {/* C5: the Field primitive's SearchField (glyph prefix, rim, hover rim;
          the group draws the ring) — it was a hand-drawn group whose input
          suppressed its ring inline. Still inset, for the reason above. */}
      <div className="flex items-center" style={{ gap: space.sm, margin: space.md, flexShrink: 0 }}>
        <SearchField
          autoFocus
          value={query}
          onChange={e => setQuery(e.target.value)}
          placeholder="Search models…"
          aria-label="Search providers or models"
          style={{ flex: 1, minWidth: 0 }}
        />
        <Button
          size="small"
          colors={colors}
          variant="ghost"
          type="button"
          data-testid="provider-model-picker-update"
          aria-label="Update models from configured APIs"
          title="Check each configured API for the latest models"
          disabled={refreshing}
          onClick={() => { void handleRefresh(); }}
          className="shrink-0"
          style={{
            '--pa-btn-fg': colors.text,
            '--pa-btn-bg': 'transparent',
            '--pa-btn-bg-hover': colors.surfaceHi,
            '--pa-btn-border': colors.border,
            '--pa-btn-pad': `0 ${space.md}px`,
            '--pa-btn-radius': `${radius.md}px`,
            gap: space.xs,
            height: 30,
            minHeight: 0,
            fontFamily: font.body,
            ...typeScale.micro,
          } as CSSProperties}
        >
          <FiRefreshCw size={12} className={refreshing ? 'animate-spin' : ''} aria-hidden />
          <span>{refreshing ? 'Checking…' : 'Update'}</span>
        </Button>
      </div>
      {(refreshing || refreshFeedback) && <div
        role="status"
        data-testid="provider-model-picker-update-status"
        style={{
          ...typeScale.micro,
          fontFamily: font.body,
          color: refreshFeedback?.tone === 'warning' ? colors.warning : colors.textDim,
          padding: `0 ${space.lg}px ${space.sm}px`,
        }}
      >
        {refreshing ? 'Checking configured APIs…' : refreshFeedback?.text}
      </div>}

      <div role="menu" className="overflow-y-auto py-1" style={{ flex: 1, minHeight: 0 }}>
        {onUseSession && <button
          type="button"
          role="menuitem"
          className="pa-btn w-full"
          aria-current={sessionActive || undefined}
          onClick={() => { onUseSession(); setOpen(false); }}
          style={{
            '--pa-btn-fg': sessionActive ? colors.accentText : colors.text,
            '--pa-btn-bg-hover': colors.surfaceHi,
            // The medium control box (24px, 13px label) — a menu row's
            // height; full-bleed in the panel, so no corner.
            ...sizeVars('regular'),
            '--pa-btn-radius': '0',
            justifyContent: 'space-between',
            fontFamily: font.body,
          } as CSSProperties}
        >Use session model {sessionActive && <FiCheck size={13} />}</button>}

        {groups.map(group => {
          const nestedGroup = group.providers.length > 1;
          const rows = group.providers.map(provider => {
          const nested = nestedGroup && provider.isCustom === true;
          const all = modelsFor[provider.name] ?? [];
          const q = query.trim();
          const providerNameMatches = !!q
            && (provider.name.toLowerCase().includes(q.toLowerCase())
              || provider.displayName.toLowerCase().includes(q.toLowerCase()));
          const entries = q && !providerNameMatches ? all.filter(m => matchesQuery(m, q)) : all;
          const isExpanded = expanded === provider.name;
          const unpriced = new Set((provider.discoveredModels ?? []).filter(m => !m.priced).map(m => m.id));
          return <div key={provider.name} style={nested ? { marginLeft: space.lg, borderLeft: `1px solid ${colors.border}` } : undefined}>
            <button
              type="button"
              aria-expanded={isExpanded}
              className="pa-btn w-full"
              onClick={() => expand(provider)}
              style={{
                '--pa-btn-fg': colors.text,
                '--pa-btn-bg-hover': colors.surfaceHi,
                    ...sizeVars('regular'),
                '--pa-btn-radius': '0',
                justifyContent: 'space-between',
                fontFamily: font.body,
              } as CSSProperties}
            >
              <span>{provider.displayName}{nested && <span
                style={{ ...typeScale.micro, fontFamily: font.body, color: colors.textMuted, marginLeft: space.md }}
              >custom</span>}</span>
              <span className="flex items-center gap-2" style={{ color: colors.textDim, ...typeScale.micro }}>
                {loading === provider.name
                  ? <FiLoader className="animate-spin" size={11} />
                  : `${entries.length} model${entries.length === 1 ? '' : 's'}`}
                <FiChevronDown size={11} className={isExpanded ? 'rotate-180' : ''} />
              </span>
            </button>

            {isExpanded && <div
              className="flex justify-end px-3 py-1"
              style={{ backgroundColor: colors.fillSubtle }}
            >
              <ModelFreshness
                updatedAt={provider.discoveredAt}
                onRefreshed={() => setModels(prev => { const next = { ...prev }; delete next[provider.name]; return next; })}
              />
            </div>}

            {isExpanded && modelErrors[provider.name] && <div
              role="status"
              className="px-3 py-1.5"
              style={{ ...typeScale.micro, fontFamily: font.body, color: colors.warning, backgroundColor: colors.fillSubtle }}
            >{modelErrors[provider.name]}</div>}

            {isExpanded && entries.map(entry => {
              const active = !sessionActive && value.provider === provider.name && value.model === entry.id;
              return <button
                type="button"
                role="menuitem"
                key={entry.id}
                aria-current={active || undefined}
                className="pa-btn w-full"
                onClick={() => { onChange({ provider: provider.name, model: entry.id }); setOpen(false); }}
                style={{
                  '--pa-btn-fg': active ? colors.accentText : colors.text,
                  '--pa-btn-bg-hover': colors.surfaceHi,
                  '--pa-btn-pad': `${space.sm}px ${space.xl}px ${space.sm}px ${space.huge}px`,
                  '--pa-btn-radius': '0',
                  justifyContent: 'space-between',
                  gap: space.lg,
                  textAlign: 'left',
                } as CSSProperties}
              >
                <span className="flex flex-col min-w-0 items-start">
                  <span className="truncate w-full" style={{ ...typeScale.caption, fontFamily: font.body }}>
                    {entry.label}
                    {unpriced.has(entry.id) && <span
                      style={{ ...typeScale.micro, fontFamily: font.body, color: colors.textMuted, marginLeft: space.md }}
                    >no price yet</span>}
                  </span>
                  {/* The id stays visible — it is what gets configured, logged
                      and quoted in a bug report — but it is secondary now,
                      under the name rather than instead of it. */}
                  {entry.label !== entry.id && <span
                    className="truncate w-full"
                    style={{ ...typeScale.micro, fontFamily: font.mono, color: colors.textDim }}
                  >{entry.id}</span>}
                </span>
                {active && <FiCheck size={13} className="shrink-0" />}
              </button>;
            })}

            {isExpanded && entries.length === 0 && loading !== provider.name && <div
              className="px-3 py-2"
              style={{ paddingLeft: space.huge, ...typeScale.micro, fontFamily: font.body, color: colors.textMuted }}
            >No models match.</div>}
          </div>;
          });
          return nestedGroup
            ? <div key={group.vendor} role="group" aria-label={group.label}>
              <div
                className="px-3 pt-2 pb-1"
                style={{ ...typeScale.micro, fontFamily: font.body, color: colors.textMuted }}
              >{group.label}</div>
              {rows}
            </div>
            : rows;
        })}

        {visible.length === 0 && <div
          className="px-3 py-5 text-center"
          style={{ ...typeScale.caption, fontFamily: font.body, color: colors.textMuted }}
        >No configured providers or matching models</div>}
      </div>
    </div>, document.body)}
  </div>;
}
