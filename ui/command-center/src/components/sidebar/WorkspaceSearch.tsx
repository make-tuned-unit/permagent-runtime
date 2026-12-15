import { useEffect, useRef, useState } from 'react';
import { FiCalendar, FiFolder, FiLayers, FiMessageSquare, FiUsers, FiZap, FiBookOpen } from 'react-icons/fi';
import { useCommandCenter } from '../../lib/store';
import { shape, space, textSize, type ThemeColors } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { Select, SearchField } from '../common/Field';
import { availableSources, openHit, searchWork, type Group, type Source } from './workSearch';

const categories = {
  Projects: [FiFolder, 'Names, descriptions and tags'],
  People: [FiUsers, 'People in your directory'],
  Meetings: [FiCalendar, 'Meeting notes and titles'],
  Chat: [FiMessageSquare, 'Messages grouped by conversation'],
  Memory: [FiLayers, 'Related memories in Brain'],
  Skills: [FiBookOpen, 'Names, descriptions and tools'],
  Automations: [FiZap, 'Schedules and descriptions'],
} as const;

export function WorkspaceSearch({ initialQuery, onOpened }: {
  initialQuery: string; onOpened: () => void;
}) {
  const { colors } = useTheme();
  const workspaces = useCommandCenter(s => s.workspaces);
  const detached = useCommandCenter(s => s.chatWindowOpen);
  const available = availableSources(workspaces, detached);
  // Remount if a source disappears, including when chat moves to another window.
  return <SearchForm key={available.join()} available={available} initialQuery={initialQuery}
    colors={colors} onOpened={onOpened} />;
}

function SearchForm({ available, initialQuery, colors, onOpened }: {
  available: Source[]; initialQuery: string; colors: ThemeColors; onOpened: () => void;
}) {
  const [query, setQuery] = useState(initialQuery);
  const [scope, setScope] = useState<Source | 'All'>('All');
  const [groups, setGroups] = useState<Group[]>([]);
  const [pending, setPending] = useState<Source[]>([]);
  const [error, setError] = useState<string | null>(null);
  const request = useRef<AbortController | null>(null);
  const input = useRef<HTMLInputElement>(null);
  const list = useRef<HTMLDivElement>(null);
  useEffect(() => () => request.current?.abort(), []);
  const count = groups.reduce((sum, g) => sum + g.hits.length, 0);
  const failed = groups.filter(g => g.failed).map(g => g.source);
  const started = pending.length > 0 || groups.length > 0;
  const note = { fontSize: textSize.caption, color: colors.textMuted };
  const row = { display: 'flex', alignItems: 'center', gap: space.md };

  function reset() {
    request.current?.abort();
    setError(null);
    setGroups([]);
    setPending([]);
    if (list.current) list.current.scrollTop = 0;
  }

  function submit(selected: Source[], retry = false, narrowed = scope !== 'All') {
    if (!query.trim()) return;
    if (retry) {
      request.current?.abort();
      setGroups(old => old.filter(g => !g.failed));
      setError(null);
    } else reset();
    const controller = new AbortController();
    request.current = controller;
    setPending(selected);
    void searchWork(query.trim(), selected, controller.signal, group => {
      setGroups(old => [...old, group]);
      setPending(old => old.filter(source => source !== group.source));
    }, narrowed ? 20 : 5);
  }

  function narrow(source: Source) {
    setScope(source);
    if (started) submit([source], false, true);
    input.current?.focus();
  }

  return <>
    <form onSubmit={event => {
      event.preventDefault();
      if (!pending.length) submit(scope === 'All' ? available : [scope]);
    }} style={{ display: 'grid', gap: space.md }}>
      <div style={row}>
        <div style={{ flex: 1, minWidth: 0 }}>
          <SearchField ref={input} autoFocus aria-label="Search work" placeholder="Name, topic or phrase"
            maxLength={240} autoComplete="off" spellCheck={false}
            value={query} onChange={e => { reset(); setQuery(e.currentTarget.value); }}
            onKeyDown={e => {
              if (e.nativeEvent.isComposing || e.keyCode === 229) { e.stopPropagation(); return; }
              if (e.key === 'ArrowDown' && count) {
                e.preventDefault();
                list.current?.querySelector<HTMLButtonElement>('button[data-search-result]')?.focus();
              }
            }} />
        </div>
        <Button colors={colors} type="submit" variant="primary" disabled={!query.trim() || !!pending.length}>Search</Button>
      </div>
      <div style={{ ...row, justifyContent: 'space-between' }}>
        <Select aria-label="Search in" value={scope} onChange={e => {
          reset();
          setScope(e.currentTarget.value as Source | 'All');
          input.current?.focus();
        }}>
          <option value="All">All sources</option>
          {available.map(source => <option key={source}>{source}</option>)}
        </Select>
        <span role="status" style={{ ...note, textAlign: 'right' }}>
          {pending.length ? 'Searching ' + pending.length + (pending.length === 1 ? ' source…' : ' sources…')
            : !started ? 'Press Enter to search'
              : count ? count + (count === 1 ? ' result' : ' results')
                : failed.length ? 'No results to show' : 'No matches. Try a shorter phrase.'}
        </span>
      </div>
    </form>
    {error && <div role="alert" style={{ ...note, color: colors.danger }}>{error}</div>}
    <div ref={list} style={{ flex: 1, minHeight: 0, overflowY: 'auto', overscrollBehavior: 'contain' }}
      onKeyDown={e => {
        if (e.key !== 'ArrowUp' && e.key !== 'ArrowDown') return;
        const hits = [...e.currentTarget.querySelectorAll<HTMLButtonElement>('button[data-search-result]')];
        const index = hits.indexOf(e.target as HTMLButtonElement);
        if (index < 0) return;
        e.preventDefault();
        (hits[index + (e.key === 'ArrowDown' ? 1 : -1)] ?? input.current)?.focus();
      }}>
      {!started && <>
        {scope !== 'All' && <p style={note}>{categories[scope][1]}</p>}
        {scope === 'All' && !available.includes('Chat') && <p style={note}>Close the separate chat window to include conversations.</p>}
        {scope === 'All' && available.map(source => {
          const [Icon, description] = categories[source];
          return <Button type="button" key={source} colors={colors} variant="bare" onClick={() => narrow(source)}
            style={{ width: '100%', height: 'auto', minHeight: 42, justifyContent: 'flex-start', padding: space.md, textAlign: 'left', whiteSpace: 'normal' }}>
            <Icon aria-hidden="true" color={colors.textMuted} />
            <span style={{ flex: '0 0 32%' }}>{source}</span>
            <span style={note}>{description}</span>
          </Button>;
        })}
      </>}
      {groups.map(({ source, hits, more }) => {
        const [Icon] = categories[source];
        if (!hits.length) return null;
        return <section key={source} aria-label={source} style={{ marginBottom: space.lg }}>
          <div style={{ ...row, ...note, padding: space.sm, minHeight: 28 }}>
            <Icon aria-hidden="true" /><strong>{source}</strong>
            {more && scope !== 'All' && <span>First {hits.length} matches · Refine your search for more</span>}
            {more && scope === 'All' && <Button colors={colors} type="button" size="small"
              onClick={() => narrow(source)} style={{ marginLeft: 'auto' }}>More in {source}</Button>}
          </div>
          {hits.map(hit => <Button type="button" key={hit.id} colors={colors} variant="bare" data-search-result={source}
            style={{ width: '100%', height: 'auto', minHeight: 40, textAlign: 'left', whiteSpace: 'normal',
              justifyContent: 'flex-start', padding: space.md, borderRadius: shape.selection }}
            onClick={() => {
              const message = openHit(source, hit);
              if (message) setError(message);
              else onOpened();
            }}>
            <span style={{ display: 'grid', gap: space.xs, minWidth: 0, flex: 1, overflowWrap: 'anywhere' }}>
              <span dir="auto" style={{ display: '-webkit-box', WebkitBoxOrient: 'vertical', WebkitLineClamp: 3, overflow: 'hidden' }}>{hit.title}</span>
              {hit.detail && <span dir="auto" style={{ ...note, whiteSpace: 'nowrap', overflow: 'hidden', textOverflow: 'ellipsis' }}>{hit.detail}</span>}
            </span>
          </Button>)}
        </section>;
      })}
    </div>
    {!!failed.length && <div style={{ ...row, ...note }} role="alert">
      <span>Couldn’t check {failed.join(', ')}.</span>
      <Button colors={colors} type="button" size="small" disabled={!!pending.length}
        onClick={() => submit(failed, true)}>Retry</Button>
    </div>}
  </>;
}
