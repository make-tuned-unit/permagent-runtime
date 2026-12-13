/**
 * MeetingAttendeesField — "Who is in it" for the Start popover and the live
 * panel's People section: the people listed as chips (PersonChip), then one
 * PersonPicker field.
 *
 * Linking rules are unchanged: picking a CRM person carries their `entityUuid`;
 * a typed-in name NEVER carries one — whether an email matches exactly one
 * person is the server's decision, and this field does not claim a link it was
 * not given. Zero people is valid. A failed directory search is a line in the
 * results, never a block: adding a typed name works without the directory.
 */

import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState, type CSSProperties, type KeyboardEvent } from 'react';
import { FiSearch } from 'react-icons/fi';
import { apiFetch } from '../../lib/api';
import { font, shape, space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { attendeeKey, sameAttendee, type MeetingAttendeeInput } from '../../hooks/useMeetingDictation';
import { Button } from '../common/Button';
import { TextField } from '../common/Field';
import type { DirectoryPerson } from '../projects/types';
import { PersonChip } from './PersonChip';

/** Quiet time after a keystroke before the directory is asked. Exported for tests. */
export const PEOPLE_SEARCH_DEBOUNCE_MS = 250;
const MAX_RESULTS = 6;
/** Most rows asked of (and kept from) the directory per search. */
const FETCH_LIMIT = 12;
const EMAIL_SHAPE = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;
const EMAIL_TOKEN = /[^\s@]+@[^\s@]+\.[^\s@]+/;

/** What a typed line means as a new name: an email in it is kept with the
 *  name; with no other words the name is the email's local part. */
export function parseTypedPerson(text: string): { name: string; email: string | null; badEmail: boolean } | null {
  const t = text.trim();
  if (!t) return null;
  const token = t.match(EMAIL_TOKEN)?.[0];
  if (token) {
    const rest = t.replace(token, '').replace(/[<>,]/g, ' ').replace(/\s+/g, ' ').trim();
    return { name: rest || token.split('@')[0], email: token, badEmail: false };
  }
  if (t.includes('@')) return { name: t, email: null, badEmail: !EMAIL_SHAPE.test(t) };
  return { name: t, email: null, badEmail: false };
}

export interface MeetingAttendeesFieldProps {
  attendees: MeetingAttendeeInput[];
  /** Returns false when the entry duplicates someone already listed. */
  onAdd: (a: { entityUuid?: string; displayName: string; email?: string | null }) => boolean;
  onRemove: (key: string) => void;
  /** A line under the field (kept for callers that want one; none by default). */
  helper?: string;
  placeholder?: string;
}

export function MeetingAttendeesField({ attendees, onAdd, onRemove, helper, placeholder = 'Name, or name and email' }: MeetingAttendeesFieldProps) {
  const { colors, gradient } = useTheme();
  const listId = useId();
  const [query, setQuery] = useState('');
  const [results, setResults] = useState<DirectoryPerson[]>([]);
  const [status, setStatus] = useState<'idle' | 'loading' | 'error' | 'ready'>('idle');
  const [note, setNote] = useState<string | null>(null);
  const searchRef = useRef<HTMLInputElement | null>(null);
  const listRef = useRef<HTMLUListElement | null>(null);

  useEffect(() => {
    const q = query.trim();
    if (!q) { setResults([]); setStatus('idle'); return; }
    let live = true;
    const ctl = new AbortController();
    setStatus('loading');
    const t = setTimeout(() => {
      apiFetch<DirectoryPerson[]>(`/api/people?q=${encodeURIComponent(q)}&limit=${FETCH_LIMIT}`, { signal: ctl.signal })
        .then(rows => {
          if (!Array.isArray(rows)) throw new Error('Invalid people response');
          if (live) { setResults(rows.slice(0, FETCH_LIMIT)); setStatus('ready'); }
        })
        .catch(() => { if (live) { setResults([]); setStatus('error'); } });
    }, PEOPLE_SEARCH_DEBOUNCE_MS);
    // A newer query supersedes this one: ignore its answer and cancel the request.
    return () => { live = false; ctl.abort(); clearTimeout(t); };
  }, [query]);

  // Not offered: the owner's own record, and anyone already listed as that
  // CRM person. A typed-in entry with the same email stays offered — picking
  // it links that entry to the person.
  const candidates = results
    .filter(p => !(p.is_self === true || p.kind === 'self'))
    .filter(p => !attendees.some(a => a.entityUuid && sameAttendee(a, {
      entityUuid: p.entity_uuid, displayName: p.display_name, email: p.email ?? undefined, source: 'manual',
    })))
    .slice(0, MAX_RESULTS);

  const reset = () => { setQuery(''); setResults([]); setStatus('idle'); };

  const pick = useCallback((p: DirectoryPerson) => {
    // A typed-in entry with this person's email but another name stays listed.
    const kept = attendees.find(a => !a.entityUuid && a.email && p.email
      && a.email.trim().toLowerCase() === p.email.trim().toLowerCase()
      && a.displayName.trim().toLowerCase() !== p.display_name.trim().toLowerCase());
    const added = onAdd({ entityUuid: p.entity_uuid, displayName: p.display_name, email: p.email });
    setNote(!added ? `${p.display_name} is already listed.`
      : kept ? `Kept the typed-in ${kept.displayName} as well: same email, different name.` : null);
    if (added) reset();
    searchRef.current?.focus();
  }, [onAdd, attendees]);

  const typed = parseTypedPerson(query);
  const addTyped = useCallback(() => {
    if (!typed || typed.badEmail) return;
    const added = onAdd({ displayName: typed.name, email: typed.email });
    if (!added) { setNote(typed.email ? 'Someone with that email is already listed.' : `A person named ${typed.name} with no email is already listed.`); return; }
    setNote(null); reset();
    searchRef.current?.focus();
  }, [typed, onAdd]);

  const rows = () => Array.from(listRef.current?.querySelectorAll<HTMLElement>('button') ?? []);
  const onFieldKey = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === 'ArrowDown') { e.preventDefault(); rows()[0]?.focus(); }
    else if (e.key === 'Escape' && query) { e.preventDefault(); e.stopPropagation(); reset(); setNote(null); }
    else if (e.key === 'Enter') {
      // Enter here belongs to the field: never the popover's Start. It adds the
      // typed name only when no contact matches; otherwise it moves to the first
      // row. A link to a contact is only ever Enter or a click on THAT person's
      // own row — never a guess from a name that happens to match one contact.
      e.preventDefault(); e.stopPropagation();
      if (candidates.length > 0) rows()[0]?.focus();
      else if (typed && !typed.badEmail && status !== 'loading') addTyped();
    }
  };
  const onRowKey = (e: KeyboardEvent<HTMLElement>) => {
    const items = rows(); const i = items.indexOf(e.target as HTMLElement);
    if (e.key === 'ArrowDown') { e.preventDefault(); items[Math.min(i + 1, items.length - 1)]?.focus(); }
    else if (e.key === 'ArrowUp') { e.preventDefault(); if (i <= 0) searchRef.current?.focus(); else items[i - 1].focus(); }
    else if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); searchRef.current?.focus(); }
  };

  const small: CSSProperties = { fontSize: textSize.micro, lineHeight: 1.5 };
  const rowStyle = { '--pa-btn-fg': colors.text, '--pa-btn-bg-hover': colors.cyanSoft, '--pa-btn-weight': 'inherit', alignItems: 'center', justifyContent: 'flex-start', gap: space.md, textAlign: 'left', width: '100%', fontFamily: font.body } as CSSProperties;
  const open = query.trim().length > 0;
  // The results open downward; when the window leaves no room below the field
  // they open upward, so every row can be reached with the mouse.
  const [up, setUp] = useState(false);
  const [maxList, setMaxList] = useState(220);
  useLayoutEffect(() => {
    const el = searchRef.current;
    if (!open || !el) return;
    const r = el.getBoundingClientRect();
    const below = window.innerHeight - r.bottom - space.xxl;
    const above = r.top - space.xxl;
    const goUp = below < 160 && above > below;
    setUp(goUp);
    setMaxList(Math.max(96, Math.min(220, goUp ? above : below)));
  }, [open, status, candidates.length, attendees.length]);

  return (
    <div role="group" aria-label="People in this meeting" style={{ display: 'flex', flexDirection: 'column', gap: space.md, position: 'relative' }}>
      {attendees.length > 0 && (
        <ul aria-label="People listed" style={{ listStyle: 'none', margin: 0, padding: 0, display: 'flex', flexWrap: 'wrap', gap: space.sm }}>
          {attendees.map(a => (
            <li key={attendeeKey(a)} style={{ display: 'inline-flex', maxWidth: '100%' }}>
              <PersonChip
                kind={a.entityUuid ? 'linked' : 'typed'}
                name={a.displayName}
                detail={a.email}
                removeLabel={`Remove ${a.displayName}${a.email ? ` (${a.email})` : ''}`}
                onRemove={() => { onRemove(attendeeKey(a)); searchRef.current?.focus(); }}
              />
            </li>
          ))}
        </ul>
      )}
      <div style={{ position: 'relative', display: 'flex', flexDirection: 'column' }}>
      <TextField
        ref={searchRef}
        value={query}
        onChange={e => { setQuery(e.target.value); setNote(null); }}
        onKeyDown={onFieldKey}
        placeholder={placeholder}
        aria-label="Search people to add to this meeting"
        aria-controls={open ? listId : undefined}
        autoComplete="off"
        prefix={<FiSearch size={13} aria-hidden="true" />}
      />
      {/* Results float under the field (not portalled, so the popover that holds
          the field does not see a click outside it) and never resize the panel. */}
      {open && (
        <ul id={listId} ref={listRef} aria-label="People found" onKeyDown={onRowKey} style={{
          listStyle: 'none', margin: 0, padding: space.xs, position: 'absolute', left: 0, right: 0, zIndex: 2,
          ...(up ? { bottom: '100%', marginBottom: space.xs } : { top: '100%', marginTop: space.xs }), maxHeight: maxList, overflowY: 'auto', display: 'flex', flexDirection: 'column', gap: space.xxs,
          background: gradient.dropdownSolid, border: `1px solid ${colors.borderHi}`, borderRadius: shape.menu, boxShadow: colors.elevationFloating,
        }}>
          {status === 'loading' && <li role="status" style={{ ...small, color: colors.textMuted, padding: `${space.sm}px ${space.md}px` }}>Searching…</li>}
          {status === 'error' && <li role="status" style={{ ...small, color: colors.danger, padding: `${space.sm}px ${space.md}px` }}>Could not search your contacts. You can still add a name.</li>}
          {status === 'ready' && candidates.length === 0 && typed && (
            <li role="status" style={{ ...small, color: colors.textMuted, padding: `${space.sm}px ${space.md}px` }}>No one called “{typed.name}” in your contacts.</li>
          )}
          {candidates.map(p => {
            const sub = [p.role, p.company].filter(Boolean).join(' · ');
            return (
              <li key={p.entity_uuid}>
                <Button colors={colors} variant="bare" size="regular" className="pa-btn--row" onClick={() => pick(p)} style={rowStyle}>
                  <span style={{ fontSize: textSize.caption, flexShrink: 0 }}>{p.display_name}</span>
                  <span style={{ fontSize: textSize.micro, color: colors.textDim, minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                    {[sub, p.email].filter(Boolean).join(' · ')}
                  </span>
                </Button>
              </li>
            );
          })}
          {typed && !typed.badEmail && (
            <li>
              <Button colors={colors} variant="bare" size="regular" className="pa-btn--row" onClick={addTyped} style={rowStyle}>
                <span style={{ fontSize: textSize.caption }}>Add “{typed.name}” as a new name</span>
                {typed.email && <span style={{ fontSize: textSize.micro, color: colors.textDim }}>{typed.email}</span>}
              </Button>
            </li>
          )}
          {typed?.badEmail && <li role="alert" style={{ ...small, color: colors.danger, padding: `${space.sm}px ${space.md}px` }}>That email does not look right.</li>}
        </ul>
      )}
      </div>
      <div role="status" aria-live="polite" style={{ ...small, color: colors.textMutedOnGlass, display: note ? 'block' : 'none' }}>{note}</div>
      {helper && <div style={{ ...small, color: colors.textMutedOnGlass }}>{helper}</div>}
    </div>
  );
}
