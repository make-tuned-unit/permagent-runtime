/**
 * MeetingsLibrary — every meeting, newest first, grouped by day (§4e).
 * Search by title, person or project (words said needs a transcript index and
 * is not offered yet, §2.5). Filters are chips under the header. Paging uses the
 * service's `before` / `before_id`. A service without the route (404/405/401)
 * says so plainly instead of showing an empty list.
 */
import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore, type CSSProperties } from 'react';
import { FiSliders, FiX } from 'react-icons/fi';
import { api, type MeetingListItem } from '../../lib/api';
import { font, pageInset, radius, space, textSize, type } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { Chip } from '../common/Chip';
import { SearchField, Select } from '../common/Field';
import { IconButton } from '../common/IconButton';
import { Popover } from '../common/Popover';
import { Skeleton } from '../common/Skeleton';
import { StateBlock } from '../common/StateBlock';
import { ViewHeader } from '../common/ViewHeader';
import { GlassView } from '../common/GlassView';
import { SolidPlane } from '../common/SolidPlane';
import { Slab } from '../common/Slab';
import { dayGroup, parseTime, statusOf } from './format';
import { MeetingRow } from './MeetingRow';
import { onMeetingsEvent } from './meetingsBus';
import { motionVars } from './motion';
import { hasNewMeetingListener, requestNewMeeting, subscribeNewMeetingListener } from './newMeeting';
import './meetings.css';

export const SEARCH_DEBOUNCE_MS = 250;
const PAGE = 30;

type When = 'any' | 'this-week' | 'last-week' | 'this-month' | 'earlier';
const WHEN_LABEL: Record<When, string> = { any: 'Any time', 'this-week': 'This week', 'last-week': 'Last week', 'this-month': 'This month', earlier: 'Earlier' };

interface Filters { person: { id: string; name: string } | null; project: { id: string; name: string } | null; when: When }
const NO_FILTERS: Filters = { person: null, project: null, when: 'any' };

function inWhen(iso: string | null | undefined, when: When, now: Date): boolean {
  if (when === 'any') return true;
  const g = dayGroup(iso, now);
  const d = parseTime(iso);
  if (when === 'this-week') return g === 'Today' || g === 'Yesterday' || g === 'This week';
  if (when === 'last-week') return g === 'Last week';
  if (when === 'this-month') return !!d && d.getFullYear() === now.getFullYear() && d.getMonth() === now.getMonth();
  return !(g === 'Today' || g === 'Yesterday' || g === 'This week' || g === 'Last week');
}

type Status = 'loading' | 'ready' | 'error' | 'unavailable';

export function MeetingsLibrary({ onOpen, visible = true }: { onOpen: (meetingId: string, noteId: string | null, title: string) => void; visible?: boolean }) {
  const { colors } = useTheme();
  const [items, setItems] = useState<MeetingListItem[]>([]);
  const [next, setNext] = useState<{ before: string; beforeId: string } | null>(null);
  const [status, setStatus] = useState<Status>('loading');
  const [more, setMore] = useState<'idle' | 'loading' | 'error'>('idle');
  const [query, setQuery] = useState('');
  const [debounced, setDebounced] = useState('');
  const [filters, setFilters] = useState<Filters>(NO_FILTERS);
  const [filterOpen, setFilterOpen] = useState(false);
  const filterRef = useRef<HTMLButtonElement>(null);
  const newRef = useRef<HTMLButtonElement>(null);
  const searchRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const gen = useRef(0);
  const canStart = useSyncExternalStore(subscribeNewMeetingListener, hasNewMeetingListener, () => false);

  // A meeting deleted, renamed or re-written on its page is reflected here without a refetch.
  useEffect(() => onMeetingsEvent(e => {
    if (e.type === 'deleted') setItems(prev => prev.filter(m => m.id !== e.id));
    else setItems(prev => prev.map(m => (m.id === e.id ? { ...m, ...e.patch } : m)));
  }), []);

  useEffect(() => {
    const t = setTimeout(() => setDebounced(query.trim()), SEARCH_DEBOUNCE_MS);
    return () => clearTimeout(t);
  }, [query]);

  const fetchPage = useCallback(async (reset: boolean, after?: { before: string; beforeId: string }) => {
    const g = ++gen.current;
    if (reset) setStatus('loading'); else setMore('loading');
    try {
      const r = await api.listMeetings({
        q: debounced || undefined, person: filters.person?.id, projectId: filters.project?.id, limit: PAGE,
        ...(after ? { before: after.before, beforeId: after.beforeId } : {}),
      });
      if (g !== gen.current) return;
      if (!r || !Array.isArray(r.meetings)) throw Object.assign(new Error('bad'), { status: 404 });
      setItems(prev => (reset ? r.meetings : [...prev, ...r.meetings]));
      setNext(r.truncated ? r.next ?? null : null);
      setStatus('ready'); setMore('idle');
    } catch (e) {
      if (g !== gen.current) return;
      const s = statusOf(e);
      if (reset) setStatus(s === 404 || s === 405 || s === 401 ? 'unavailable' : 'error'); else setMore('error');
    }
  }, [debounced, filters.person, filters.project]);

  useEffect(() => { void fetchPage(true); }, [fetchPage]);

  // `/` or ⌘F focuses the search field (only while the library is the visible view).
  useEffect(() => {
    if (!visible) return;
    const onKey = (e: KeyboardEvent) => {
      const t = e.target as HTMLElement | null;
      const typing = !!t && (t.tagName === 'INPUT' || t.tagName === 'TEXTAREA' || t.isContentEditable);
      if (((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'f') || (e.key === '/' && !typing)) {
        if (!searchRef.current) return;
        e.preventDefault(); searchRef.current.focus();
      }
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, [visible]);

  const now = useMemo(() => new Date(), [items]); // eslint-disable-line react-hooks/exhaustive-deps
  const shown = useMemo(() => items.filter(m => inWhen(m.occurredAt ?? m.startedAt ?? m.createdAt, filters.when, now)), [items, filters.when, now]);
  const searching = debounced !== '';
  const filtered = filters.person !== null || filters.project !== null || filters.when !== 'any';

  // People and projects the filters offer: everyone seen in any page loaded so far. The lists only grow,
  // so choosing a person does not shrink the list to their co-attendees.
  const [known, setKnown] = useState<{ people: Map<string, string>; projects: Map<string, string> }>({ people: new Map(), projects: new Map() });
  useEffect(() => {
    setKnown(prev => {
      const people = new Map(prev.people); const projects = new Map(prev.projects);
      for (const m of items) {
        for (const p of m.attendees ?? []) people.set(p.entityUuid, p.displayName);
        if (m.projectName) projects.set(m.projectId, m.projectName);
      }
      return people.size === prev.people.size && projects.size === prev.projects.size ? prev : { people, projects };
    });
  }, [items]);
  const knownList = (map: Map<string, string>) => [...map].map(([id, name]) => ({ id, name })).sort((a, b) => a.name.localeCompare(b.name));
  const peopleKnown = useMemo(() => knownList(known.people), [known.people]);
  const projectsKnown = useMemo(() => knownList(known.projects), [known.projects]);
  // Counts for the search's People and Projects groups are only of the rows loaded, and are labelled as such.
  const countIn = (pick: (m: MeetingListItem) => string[]) => {
    const map = new Map<string, { id: string; name: string; count: number }>();
    for (const m of items) for (const [id, name] of pick(m).map(x => x.split('\u0000') as [string, string])) {
      const cur = map.get(id);
      if (cur) cur.count += 1; else map.set(id, { id, name, count: 1 });
    }
    return [...map.values()].sort((a, b) => a.name.localeCompare(b.name));
  };
  const peopleSeen = useMemo(() => countIn(m => (m.attendees ?? []).map(p => `${p.entityUuid}\u0000${p.displayName}`)), [items]); // eslint-disable-line react-hooks/exhaustive-deps
  const projectsSeen = useMemo(() => countIn(m => (m.projectName ? [`${m.projectId}\u0000${m.projectName}`] : [])), [items]); // eslint-disable-line react-hooks/exhaustive-deps
  const countLabel = (n: number) => (next ? `${n} in the meetings shown` : `${n} ${n === 1 ? 'meeting' : 'meetings'}`);

  const groups = useMemo(() => {
    const out: { label: string; rows: MeetingListItem[] }[] = [];
    for (const m of shown) {
      const label = dayGroup(m.occurredAt ?? m.startedAt ?? m.createdAt, now);
      const last = out[out.length - 1];
      if (last && last.label === label) last.rows.push(m); else out.push({ label, rows: [m] });
    }
    return out;
  }, [shown, now]);

  const focusRow = (delta: 1 | -1, from: Element | null) => {
    const rows = Array.from(listRef.current?.querySelectorAll<HTMLElement>('[role="link"][data-interactive]') ?? []);
    if (rows.length === 0) return;
    const at = from ? rows.findIndex(r => r === from || r.contains(from)) : -1;
    const next = at < 0 ? (delta > 0 ? 0 : rows.length - 1) : Math.min(rows.length - 1, Math.max(0, at + delta));
    rows[next]?.focus();
  };

  const header = (empty: boolean) => (
    <ViewHeader
      title="Meetings"
      actions={(
        <>
          {!empty && (
            <>
              <SearchField
                ref={searchRef} value={query} onChange={e => setQuery(e.target.value)} aria-label="Search meetings"
                placeholder="Search by title, person or project" style={{ width: 300 }}
                onKeyDown={e => {
                  if (e.key === 'ArrowDown') { e.preventDefault(); focusRow(1, null); }
                  if (e.key === 'Escape' && query) { e.preventDefault(); e.stopPropagation(); setQuery(''); }
                }}
              />
              <IconButton ref={filterRef} colors={colors} size="regular" label="Filter by person, project or date" onClick={() => setFilterOpen(o => !o)}><FiSliders size={14} /></IconButton>
            </>
          )}
          {canStart && <Button ref={newRef} colors={colors} variant="primary" size="large" flashSuccess={false} onClick={() => requestNewMeeting(newRef.current)}>New meeting</Button>}
        </>
      )}
    />
  );

  // The list is a reading plane on the glass view; the empty and loading
  // states sit on the field, so they are not wrapped.
  const frame = (body: React.ReactNode, empty = false, reading = false) => (
    <GlassView data-testid="meetings-library" style={{ ...motionVars, display: 'flex', flexDirection: 'column', height: '100%', minHeight: 0, fontFamily: font.body }}>
      {header(empty)}
      {reading
        ? <div style={{ flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column', padding: `${space.xxl}px ${pageInset.x}px ${space.xxxl}px`, boxSizing: 'border-box' }}>
            <SolidPlane tone="surface" radius={radius.lg} style={{ flex: 1, minHeight: 0 }}>{body}</SolidPlane>
          </div>
        : body}
    </GlassView>
  );

  if (status === 'unavailable') return frame(<StateBlock tone="empty" title="Meetings need a newer version of Permagent." detail="Your meeting notes are still in each project's Notes." />, true);
  if (status === 'error') return frame(<StateBlock tone="error" title="Could not load your meetings." onRetry={() => { void fetchPage(true); }} />, !(searching || filtered || query !== ''));
  if (status === 'loading' && items.length === 0) {
    return frame(
      <div style={{ padding: `${space.huge}px ${pageInset.x}px 0` }}>
        <div role="status" aria-label="Loading your meetings" style={{ maxWidth: 820, margin: '0 auto', '--pa-skel-base': colors.fillHover, '--pa-skel-shine': colors.fillActive } as CSSProperties}>
          <Skeleton width={64} height={12} style={{ marginBottom: space.lg }} />
          {[0, 1, 2].map(i => (
            <div key={i} style={{ padding: `${space.lg}px 0`, display: 'flex', flexDirection: 'column', gap: space.md }}>
              <Skeleton width="40%" height={14} /><Skeleton width="60%" height={12} />
            </div>
          ))}
        </div>
      </div>,
    );
  }
  if (status === 'ready' && items.length === 0 && !searching && !filtered) {
    return frame(
      <div style={{ flex: 1, display: 'flex', alignItems: 'center', justifyContent: 'center', padding: space.huge }}>
        <Slab style={{ maxWidth: 460 }}>
          <h2 style={{ ...type.title2, fontWeight: 600, margin: 0, color: colors.text }}>No meetings yet</h2>
          <p style={{ fontSize: textSize.body, lineHeight: 1.45, color: colors.textMuted, margin: `${space.md}px 0 0` }}>
            {canStart ? 'Start one before your next call.' : 'Use Meetings in the sidebar to start one before your next call.'} Permagent listens on this Mac, no bot joins, and the notes, to-dos and follow-ups land here when you finish.
          </p>
        </Slab>
      </div>,
      true,
    );
  }

  const chips: { key: string; label: string; clear: () => void }[] = [];
  if (filters.person) chips.push({ key: 'p', label: `With ${filters.person.name}`, clear: () => setFilters(f => ({ ...f, person: null })) });
  if (filters.project) chips.push({ key: 'j', label: `In ${filters.project.name}`, clear: () => setFilters(f => ({ ...f, project: null })) });
  if (filters.when !== 'any') chips.push({ key: 'w', label: WHEN_LABEL[filters.when], clear: () => setFilters(f => ({ ...f, when: 'any' })) });

  const needle = debounced.toLowerCase();
  const peopleHits = searching ? peopleSeen.filter(p => p.name.toLowerCase().includes(needle)) : [];
  const projectHits = searching ? projectsSeen.filter(p => p.name.toLowerCase().includes(needle)) : [];
  const groupLabel = (text: string) => <div style={{ ...type.label, color: colors.textMuted, marginBottom: space.sm }}>{text}</div>;
  const summaryRow = (key: string, name: string, count: number, onPick: () => void) => (
    <Button key={key} colors={colors} variant="bare" size="regular" flashSuccess={false} onClick={onPick}
      style={{ '--pa-btn-fg': colors.text, '--pa-btn-pad': `0 ${space.xl}px`, justifyContent: 'space-between', width: `calc(100% + ${2 * space.xl}px)`, margin: `0 -${space.xl}px`, fontFamily: font.body, fontSize: textSize.body } as CSSProperties}>
      <span style={{ fontWeight: 600 }}>{name}</span>
      <span style={{ color: colors.textMuted, fontSize: textSize.caption }}>{countLabel(count)}</span>
    </Button>
  );

  const body = (
    <div ref={listRef} style={{ flex: 1, minHeight: 0, overflowY: 'auto', padding: `${space.huge}px ${space.huge}px`, scrollbarGutter: 'stable' }}
      onKeyDown={e => {
        if (e.key === 'ArrowDown') { e.preventDefault(); focusRow(1, document.activeElement); }
        if (e.key === 'ArrowUp') { e.preventDefault(); const rows = listRef.current?.querySelectorAll('[role="link"][data-interactive]'); if (rows && document.activeElement === rows[0]) searchRef.current?.focus(); else focusRow(-1, document.activeElement); }
      }}>
      <div style={{ maxWidth: 820, margin: '0 auto' }}>
        {chips.length > 0 && (
          <div style={{ display: 'flex', flexWrap: 'wrap', gap: space.md, marginBottom: space.xxl }}>
            {chips.map(c => (
              <span key={c.key} className="ms-enter" style={{ display: 'inline-flex' }}>
                <Chip kind="filter" pressed onClick={c.clear}>{c.label} <FiX size={11} aria-hidden style={{ marginLeft: space.xs }} /></Chip>
              </span>
            ))}
          </div>
        )}
        {searching && (peopleHits.length > 0 || projectHits.length > 0) && (
          <>
            {peopleHits.length > 0 && <section style={{ marginBottom: space.huge }}>{groupLabel('People')}{peopleHits.map(p => summaryRow(p.id, p.name, p.count, () => { setFilters(f => ({ ...f, person: { id: p.id, name: p.name } })); setQuery(''); }))}</section>}
            {projectHits.length > 0 && <section style={{ marginBottom: space.huge }}>{groupLabel('Projects')}{projectHits.map(p => summaryRow(p.id, p.name, p.count, () => { setFilters(f => ({ ...f, project: { id: p.id, name: p.name } })); setQuery(''); }))}</section>}
          </>
        )}
        {shown.length === 0 && status === 'ready' ? (
          searching ? (
            <StateBlock tone="empty" compact title={`Nothing matches "${debounced}".`} detail="Try a name, a project, or fewer words." />
          ) : (
            <StateBlock tone="empty" compact
              title={next
                ? `Nothing in the loaded meetings${filters.person ? ` with ${filters.person.name}` : ''}${filters.project ? ` in ${filters.project.name}` : ''}${filters.when !== 'any' ? ` for ${WHEN_LABEL[filters.when]}` : ''}.`
                : `No meetings${filters.person ? ` with ${filters.person.name}` : ''}${filters.project ? ` in ${filters.project.name}` : ''}${filters.when !== 'any' ? ` in ${WHEN_LABEL[filters.when]}` : ''}.`}
              detail={next ? 'There are older meetings that have not been loaded yet.' : undefined} />
          )
        ) : searching ? (
          <section>
            {groupLabel('Meetings')}
            {shown.map((m, i) => <MeetingRow key={m.id} meeting={m} first={i === 0} now={now} onOpen={() => onOpen(m.id, m.noteId ?? null, m.title)} />)}
          </section>
        ) : (
          groups.map(g => (
            <section key={g.label} style={{ marginBottom: space.huge }}>
              {groupLabel(g.label)}
              {g.rows.map((m, i) => <MeetingRow key={m.id} meeting={m} first={i === 0} now={now} onOpen={() => onOpen(m.id, m.noteId ?? null, m.title)} />)}
            </section>
          ))
        )}
        {shown.length === 0 && status === 'ready' && filtered && !searching && (
          <div style={{ display: 'flex', justifyContent: 'center' }}>
            <Button colors={colors} variant="ghost" size="regular" onClick={() => setFilters(NO_FILTERS)}>Clear filters</Button>
          </div>
        )}
        {next && status === 'ready' && (
          <div style={{ display: 'flex', alignItems: 'center', gap: space.md, justifyContent: 'center', marginTop: space.xl }}>
            <Button colors={colors} variant="ghost" size="regular" pending={more === 'loading'} flashSuccess={false} onClick={() => { void fetchPage(false, next); }}>Show older meetings</Button>
            {more === 'error' && <span role="alert" style={{ fontSize: textSize.caption, color: colors.danger }}>Could not load more. Try again.</span>}
          </div>
        )}
      </div>
    </div>
  );

  return (
    <>
      {frame(body, false, true)}
      <Popover open={filterOpen} onClose={() => setFilterOpen(false)} anchorRef={filterRef} placement="bottom-end" label="Filters" minWidth={280}>
        <div style={{ display: 'flex', flexDirection: 'column', gap: space.xl }}>
          <label style={{ display: 'flex', flexDirection: 'column', gap: space.sm, fontSize: textSize.caption, color: colors.textMutedOnGlass }}>
            Person
            <Select aria-label="Person" value={filters.person?.id ?? ''} onChange={e => { const p = peopleKnown.find(x => x.id === e.target.value); setFilters(f => ({ ...f, person: p ? { id: p.id, name: p.name } : null })); }}>
              <option value="">Anyone</option>
              {peopleKnown.map(p => <option key={p.id} value={p.id}>{p.name}</option>)}
            </Select>
          </label>
          <label style={{ display: 'flex', flexDirection: 'column', gap: space.sm, fontSize: textSize.caption, color: colors.textMutedOnGlass }}>
            Project
            <Select aria-label="Project" value={filters.project?.id ?? ''} onChange={e => { const p = projectsKnown.find(x => x.id === e.target.value); setFilters(f => ({ ...f, project: p ? { id: p.id, name: p.name } : null })); }}>
              <option value="">Any project</option>
              {projectsKnown.map(p => <option key={p.id} value={p.id}>{p.name}</option>)}
            </Select>
          </label>
          <label style={{ display: 'flex', flexDirection: 'column', gap: space.sm, fontSize: textSize.caption, color: colors.textMutedOnGlass }}>
            When
            <Select aria-label="When" value={filters.when} onChange={e => setFilters(f => ({ ...f, when: e.target.value as When }))}>
              {(Object.keys(WHEN_LABEL) as When[]).map(w => <option key={w} value={w}>{WHEN_LABEL[w]}</option>)}
            </Select>
          </label>
        </div>
      </Popover>
    </>
  );
}
