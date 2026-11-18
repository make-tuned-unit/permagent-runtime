/**
 * MeetingAttendeesField — "Who is in this meeting?" for the recorder picker
 * and the live panel (people join late, so it stays editable while recording).
 *
 * Two ways in: search the CRM (`GET /api/people?q=`, debounced) and pick a
 * person — the entry then carries their `entityUuid` — or add someone who is
 * not in the list by name (email optional). A typed-in entry NEVER carries an
 * `entityUuid`: whether an email matches exactly one person is the server's
 * decision, and this field does not claim a link it was not given.
 *
 * Zero attendees is valid. A failed directory search is a message beside the
 * field, never a block: the manual form works without the directory.
 */

import { useCallback, useEffect, useId, useRef, useState, type CSSProperties } from 'react';
import { FiX } from 'react-icons/fi';
import { apiFetch } from '../../lib/api';
import { font, radius, space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { attendeeKey, sameAttendee, type MeetingAttendeeInput } from '../../hooks/useMeetingDictation';
import { Button } from '../common/Button';
import { IconButton } from '../common/IconButton';
import { TextField } from '../common/Field';
import type { DirectoryPerson } from '../projects/types';

/** Quiet time after a keystroke before the directory is asked. Exported for tests. */
export const PEOPLE_SEARCH_DEBOUNCE_MS = 250;
const MAX_RESULTS = 6;
/** Most rows asked of (and kept from) the directory per search. */
const FETCH_LIMIT = 12;
const EMAIL_SHAPE = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;

export interface MeetingAttendeesFieldProps {
  attendees: MeetingAttendeeInput[];
  /** Returns false when the entry duplicates someone already listed. */
  onAdd: (a: { entityUuid?: string; displayName: string; email?: string | null }) => boolean;
  onRemove: (key: string) => void;
  /** One short line under the field. */
  helper?: string;
}

export function MeetingAttendeesField({ attendees, onAdd, onRemove, helper }: MeetingAttendeesFieldProps) {
  const { colors } = useTheme();
  const headingId = useId();
  const [query, setQuery] = useState('');
  const [results, setResults] = useState<DirectoryPerson[]>([]);
  const [status, setStatus] = useState<'idle' | 'loading' | 'error' | 'ready'>('idle');
  const [note, setNote] = useState<string | null>(null);
  const [manualOpen, setManualOpen] = useState(false);
  const [name, setName] = useState('');
  const [email, setEmail] = useState('');
  const [manualError, setManualError] = useState<string | null>(null);
  const nameRef = useRef<HTMLInputElement | null>(null);
  const searchRef = useRef<HTMLInputElement | null>(null);
  const manualId = useId();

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

  const pick = useCallback((p: DirectoryPerson) => {
    // A typed-in entry with this person's email but another name stays listed.
    const kept = attendees.find(a => !a.entityUuid && a.email && p.email
      && a.email.trim().toLowerCase() === p.email.trim().toLowerCase()
      && a.displayName.trim().toLowerCase() !== p.display_name.trim().toLowerCase());
    const added = onAdd({ entityUuid: p.entity_uuid, displayName: p.display_name, email: p.email });
    setNote(!added ? `${p.display_name} is already listed.`
      : kept ? `Kept the typed-in ${kept.displayName} as well: same email, different name.` : null);
    if (added) { setQuery(''); setResults([]); setStatus('idle'); }
    searchRef.current?.focus();
  }, [onAdd, attendees]);

  const addManual = useCallback(() => {
    const n = name.trim();
    const e = email.trim();
    if (!n) { setManualError('Enter a name.'); nameRef.current?.focus(); return; }
    if (e && !EMAIL_SHAPE.test(e)) { setManualError('That email does not look right — fix it or leave it blank.'); return; }
    const added = onAdd({ displayName: n, email: e || null });
    if (!added) {
      setManualError(e ? 'Someone with that email is already listed.' : `A person named ${n} with no email is already listed.`);
      return;
    }
    setName(''); setEmail(''); setManualError(null); setNote(null);
    nameRef.current?.focus();
  }, [name, email, onAdd]);

  const small: CSSProperties = { fontSize: textSize.micro, lineHeight: 1.5 };

  return (
    <div role="group" aria-labelledby={headingId} style={{ display: 'flex', flexDirection: 'column', gap: space.sm }}>
      <div id={headingId} style={{ fontSize: textSize.micro, fontWeight: 600, color: colors.text }}>
        Who is in this meeting? <span style={{ fontWeight: 400, color: colors.textDim }}>Optional</span>
      </div>

      {attendees.length > 0 && (
        <ul aria-label="People in this meeting" style={{ listStyle: 'none', margin: 0, padding: 0, display: 'flex', flexWrap: 'wrap', gap: space.sm }}>
          {attendees.map(a => (
            <li key={attendeeKey(a)} style={{
              display: 'inline-flex', alignItems: 'center', gap: space.xs, maxWidth: '100%',
              padding: `${space.xxs}px ${space.xs}px ${space.xxs}px ${space.md}px`,
              border: `1px solid ${colors.border}`, borderRadius: radius.pill, background: colors.cyanSoft,
              fontSize: textSize.micro, color: colors.text, fontFamily: font.body,
            }}>
              <span style={{ minWidth: 0, display: 'inline-flex', flexDirection: 'column', lineHeight: 1.3 }}>
                <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{a.displayName}</span>
                <span style={{ color: colors.textDim, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                  {[a.email, a.entityUuid ? 'In your contacts' : 'Typed in'].filter(Boolean).join(' · ')}
                </span>
              </span>
              <IconButton colors={colors} size="small"
                label={`Remove ${a.displayName}${a.email ? ` (${a.email})` : ''}`}
                onClick={() => { onRemove(attendeeKey(a)); searchRef.current?.focus(); }}>
                <FiX size={12} />
              </IconButton>
            </li>
          ))}
        </ul>
      )}

      <TextField
        ref={searchRef}
        value={query}
        onChange={e => { setQuery(e.target.value); setNote(null); }}
        placeholder="Search people…"
        aria-label="Search people to add to this meeting"
      />
      <div role="status" aria-live="polite" style={{ ...small, color: status === 'error' ? colors.danger : colors.textDim }}>
        {status === 'loading' && 'Searching…'}
        {status === 'error' && "Couldn't search people right now. You can still add someone by name below."}
        {status === 'ready' && candidates.length === 0 && 'No one matches that.'}
        {status === 'ready' && candidates.length > 0 && `${candidates.length} ${candidates.length === 1 ? 'person' : 'people'} found.`}
        {note}
      </div>
      {candidates.length > 0 && (
        <ul aria-label="People found" style={{ listStyle: 'none', margin: 0, padding: 0, display: 'flex', flexDirection: 'column', gap: space.xxs, maxHeight: 150, overflowY: 'auto' }}>
          {candidates.map(p => {
            const sub = [p.role, p.company].filter(Boolean).join(' · ');
            return (
              <li key={p.entity_uuid}>
                <Button
                  colors={colors}
                  variant="bare"
                  size="regular"
                  className="pa-btn--row"
                  onClick={() => pick(p)}
                  style={{
                    '--pa-btn-fg': colors.text,
                    '--pa-btn-bg-hover': colors.cyanSoft,
                    '--pa-btn-weight': 'inherit',
                    alignItems: 'center', justifyContent: 'flex-start', gap: space.md,
                    textAlign: 'left', width: '100%', fontFamily: font.body,
                  } as CSSProperties}
                >
                  <span style={{ fontSize: textSize.caption, flexShrink: 0 }}>{p.display_name}</span>
                  <span style={{ fontSize: textSize.micro, color: colors.textDim, minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                    {[sub, p.email].filter(Boolean).join(' · ')}
                  </span>
                </Button>
              </li>
            );
          })}
        </ul>
      )}

      <div>
        <Button size="regular" colors={colors} flashSuccess={false} aria-expanded={manualOpen} aria-controls={manualOpen ? manualId : undefined}
          onClick={() => {
            if (manualOpen) { setManualOpen(false); setManualError(null); return; }
            setManualOpen(true);
            requestAnimationFrame(() => nameRef.current?.focus());
          }}>
          Add someone not in the list
        </Button>
      </div>
      {manualOpen && (
        <div id={manualId} role="group" aria-label="Add someone not in the list" style={{ display: 'flex', flexDirection: 'column', gap: space.sm }}>
          <TextField
            ref={nameRef}
            value={name}
            maxLength={120}
            onChange={e => { setName(e.target.value); setManualError(null); }}
            onKeyDown={e => { if (e.key === 'Enter') { e.preventDefault(); addManual(); } }}
            placeholder="Name (required)"
            aria-label="Name"
            aria-required="true"
            autoComplete="off"
          />
          <TextField
            type="email"
            value={email}
            maxLength={254}
            onChange={e => { setEmail(e.target.value); setManualError(null); }}
            onKeyDown={e => { if (e.key === 'Enter') { e.preventDefault(); addManual(); } }}
            placeholder="Email (optional)"
            aria-label="Email"
            autoComplete="off"
          />
          {manualError && <div role="alert" style={{ ...small, color: colors.danger }}>{manualError}</div>}
          <div style={{ display: 'flex', gap: space.md }}>
            <Button size="regular" colors={colors} flashSuccess={false} onClick={addManual}>Add</Button>
            <Button size="regular" colors={colors} flashSuccess={false}
              onClick={() => { setManualOpen(false); setManualError(null); requestAnimationFrame(() => searchRef.current?.focus()); }}>Done</Button>
          </div>
        </div>
      )}

      {helper && <div style={{ ...small, color: colors.textMuted }}>{helper}</div>}
    </div>
  );
}
