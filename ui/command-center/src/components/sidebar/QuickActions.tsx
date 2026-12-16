import { Suspense, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { FiCompass, FiCornerDownLeft, FiSearch } from 'react-icons/fi';
import { useCommandCenter } from '../../lib/store';
import { shape, space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { DetailModal } from '../common/DetailModal';
import { TextField } from '../common/Field';
import { ErrorBoundary } from '../common/ErrorBoundary';
import { lazyPanel, PanelLoading } from '../common/lazyPanel';
import { findActions, quickActions, type GuideEntry, type QuickAction } from './actionCatalog';

const WorkspaceSearch = lazyPanel(async () => ({ default: (await import('./WorkspaceSearch')).WorkspaceSearch }));
const Guide = lazyPanel(async () => ({ default: (await import('./Guide')).Guide }));

export function QuickActions({ close, onNavigate }: { close: () => void; onNavigate?: () => void }) {
  const { colors } = useTheme();
  const workspaces = useCommandCenter(s => s.workspaces);
  const project = useCommandCenter(s => s.currentProjectId);
  const detached = useCommandCenter(s => s.chatWindowOpen);
  const actions = useMemo(() => quickActions(workspaces, project, detached), [workspaces, project, detached]);
  const [guide, setGuide] = useState<GuideEntry>();
  const [workQuery, setWorkQuery] = useState('');
  const [query, setQuery] = useState('');
  const [selected, setSelected] = useState('');
  const [failed, setFailed] = useState(false);
  // Search and Guide have dedicated buttons. Still include both when typed.
  const matches = useMemo(() => query.trim() ? findActions(actions, query)
    : actions.filter(action => action.id !== 'search' && action.id !== 'guide'), [actions, query]);
  const index = Math.max(0, matches.findIndex(item => item.id === selected));
  const active = matches[index];
  const listId = useId();
  const list = useRef<HTMLDivElement>(null);
  const keyboard = useRef(true);

  useLayoutEffect(() => {
    const { pushBrowserOverlay, popBrowserOverlay } = useCommandCenter.getState();
    pushBrowserOverlay();
    return popBrowserOverlay;
  }, []);

  useEffect(() => {
    if (keyboard.current) list.current?.children[index]?.scrollIntoView?.({ block: 'nearest' });
  }, [index, matches, guide]);

  function choose(action: QuickAction) {
    let openedGuide = false;
    const accepted = action.run(section => {
      openedGuide = true;
      setFailed(false);
      setWorkQuery('');
      setGuide(section);
    });
    if (openedGuide) return;
    if (!accepted) { setFailed(true); return; }
    close();
    onNavigate?.();
  }

  return <DetailModal title={guide === 'Search' ? 'Search work' : guide ? 'Guide' : 'Quick actions'} onClose={close} stopEscapePropagation
    headerRight={<Button type="button" colors={colors} size="small" variant="ghost"
      onClick={() => { setFailed(false); setGuide(guide ? undefined : 'Start'); }}>
      {guide ? <><FiSearch aria-hidden="true" /> Find actions</> : <><FiCompass aria-hidden="true" /> Guide</>}
    </Button>}
    height="min(540px, 80dvh)" bodyStyle={{
      padding: space.lg, display: 'flex', flexDirection: 'column', gap: space.md, overflow: 'hidden',
    }}>
    {guide === 'Search' ? <ErrorBoundary surface="workspace search">
      <Suspense fallback={<PanelLoading name="search" />}>
        <WorkspaceSearch initialQuery={workQuery} onOpened={() => { close(); onNavigate?.(); }} />
      </Suspense>
    </ErrorBoundary> : guide ? <>
      <ErrorBoundary surface="the guide">
        <Suspense fallback={<PanelLoading name="guide" />}>
          <Guide initial={guide} actions={actions} choose={choose} />
        </Suspense>
      </ErrorBoundary>
      {failed && <div role="alert" style={{ color: colors.danger, fontSize: textSize.caption }}>That destination changed. Choose another action.</div>}
    </> : <>
    <TextField autoFocus role="combobox" aria-label="Find an action" aria-autocomplete="list"
      aria-controls={listId} aria-expanded="true" aria-activedescendant={active ? listId + '-' + index : undefined}
      prefix={<FiSearch aria-hidden="true" />} placeholder="Search actions and workspaces"
      autoComplete="off" spellCheck={false} value={query}
      onChange={event => {
        keyboard.current = true;
        setQuery(event.currentTarget.value);
        setSelected('');
        setFailed(false);
        if (list.current) list.current.scrollTop = 0;
      }}
      onKeyDown={event => {
        if (event.nativeEvent.isComposing || event.keyCode === 229) {
          event.stopPropagation();
          return;
        }
        if (event.key === 'Enter') {
          event.preventDefault();
          if (active && !event.repeat) choose(active);
        } else if (active && (event.key === 'ArrowUp' || event.key === 'ArrowDown')) {
          event.preventDefault();
          keyboard.current = true;
          setSelected(matches[(index + (event.key === 'ArrowUp' ? -1 : 1) + matches.length) % matches.length].id);
        }
      }} />
    <div ref={list} role="listbox" aria-label="Actions" id={listId}
      style={{ flex: 1, overflowY: 'auto', overscrollBehavior: 'contain', minHeight: 0 }}>
      {matches.map((action, i) => {
        const current = i === index;
        return <Button key={action.id} colors={colors} size="regular" variant="bare"
          type="button" tabIndex={-1} role="option" aria-selected={current} id={listId + '-' + i}
          onMouseMove={() => { if (!current) { keyboard.current = false; setSelected(action.id); } }}
          onClick={() => choose(action)}
          style={{
            display: 'flex', alignItems: 'center', justifyContent: 'flex-start', gap: space.md,
            textAlign: 'left', width: '100%', minHeight: 40, height: 'auto', padding: `${space.sm}px ${space.md}px`, whiteSpace: 'normal',
            borderRadius: shape.selection, background: current ? colors.fillActive : 'transparent',
            color: colors.text, fontSize: textSize.small,
          }}>
          <span style={{ flex: 1, overflowWrap: 'anywhere' }}>{action.title}</span>
          <span style={{ maxWidth: '36%', overflowWrap: 'anywhere', color: colors.textMuted, fontSize: textSize.caption }}>
            {action.source}
          </span>
          <span aria-hidden="true" style={{ width: 14, display: 'flex', color: colors.textMuted }}>
            {current && <FiCornerDownLeft size={14} />}
          </span>
        </Button>;
      })}
    </div>
    <div style={{ display: 'flex', gap: space.md, alignItems: 'center', justifyContent: 'space-between' }}>
    <div role="status" style={{ color: colors.textMuted, fontSize: textSize.caption, paddingInline: space.md }}>
      {failed ? 'That destination changed. Choose another action.'
        : !active ? 'No actions found. Try searching your work.'
          : active.id.startsWith('draft.') ? 'Adds to your draft without sending.'
            : active.id === 'record' ? 'Recording starts when you press Start.'
              : active.id === 'world.mesh' ? 'Joining a room and sharing compute are separate choices.'
                : <span style={{ display: 'flex', flexWrap: 'wrap', columnGap: space.lg }}>
                  <span>↑ ↓ Move</span><span>Enter to open</span><span>Esc to close</span>
                </span>}
    </div>
    <Button type="button" colors={colors} size="small" variant="ghost" style={{ flexShrink: 0 }}
      onClick={() => { setWorkQuery(query); setGuide('Search'); }}>
      <FiSearch aria-hidden="true" /> Search work
    </Button>
    </div>
    </>}
  </DetailModal>;
}
