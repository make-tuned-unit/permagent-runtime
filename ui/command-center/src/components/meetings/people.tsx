/**
 * People on a meeting: PersonChip (the three things a name can be) and
 * PersonPicker (add someone from the contacts, or by name).
 *
 *   linked     filled pill with initials. ONLY when the attendee is confirmed AND
 *              has an entity: the notes are on that person's page.
 *   suggested  dashed outline, a question and a one-click "Yes". NEVER styled
 *              as linked and never has initials. Yes confirms with the suggested id.
 *   typed      plain outline, muted: a name only.
 */
import { useEffect, useRef, useState, type CSSProperties } from 'react';
import { FiX } from 'react-icons/fi';
import { apiFetch, type MeetingAttendee } from '../../lib/api';
import { font, radius, space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { IconButton } from '../common/IconButton';
import { SearchField } from '../common/Field';
import { Popover } from '../common/Popover';
import { Tooltip } from '../common/Tooltip';
import type { DirectoryPerson } from '../projects/types';
import { initials } from './format';

/** What an attendee is, from the two fields that make a link real. */
export type AttendeeKind = 'linked' | 'suggested' | 'typed';
export function attendeeKind(a: MeetingAttendee): AttendeeKind {
  if (a.confirmed && a.entityUuid) return 'linked';
  if (a.matchKind === 'name_suggestion' && a.suggestedEntityUuid) return 'suggested';
  return 'typed';
}

const chipBase = (): CSSProperties => ({
  display: 'inline-flex', alignItems: 'center', gap: space.sm, height: 24, boxSizing: 'border-box',
  borderRadius: radius.pill, fontSize: textSize.caption, fontFamily: font.body, whiteSpace: 'nowrap',
});

function Disc({ name }: { name: string }) {
  const { colors } = useTheme();
  return (
    <span aria-hidden style={{
      width: 18, height: 18, borderRadius: radius.pill, flexShrink: 0, background: colors.cyanSoft, color: colors.accentText,
      fontSize: textSize.micro, fontWeight: 600, display: 'inline-flex', alignItems: 'center', justifyContent: 'center',
    }}>{initials(name)}</span>
  );
}

export function PersonChip({ kind, name, suggestion, confirming, onOpen, onConfirm, onDismissSuggestion, onRemove, onClick, removeLabel }: {
  kind: AttendeeKind;
  name: string;
  /** The suggested person: name, and role/company for the tooltip. */
  suggestion?: { name: string; detail?: string } | null;
  confirming?: boolean;
  /** Linked: open their page. */
  onOpen?: () => void;
  onConfirm?: () => void;
  onDismissSuggestion?: () => void;
  onRemove?: () => void;
  /** Typed: the chip's own action (opens the link/remove popover). */
  onClick?: () => void;
  removeLabel?: string;
}) {
  const { colors } = useTheme();
  if (kind === 'linked') {
    return (
      <span style={{ display: 'inline-flex', alignItems: 'center', gap: space.xxs }}>
        <Button colors={colors} size="regular" variant="bare" onClick={onOpen} flashSuccess={false}
          aria-label={`${name}, in your contacts. Open their page`}
          style={{ ...chipBase(), '--pa-btn-pad': `0 ${space.lg}px 0 ${space.xxs}px`, '--pa-btn-bg': colors.fillHover, '--pa-btn-border': colors.border, '--pa-btn-fg': colors.text, '--pa-btn-radius': `${radius.pill}px`, border: `1px solid ${colors.border}` } as CSSProperties}>
          <Disc name={name} />{name}
        </Button>
        {onRemove && <span className="ms-unlink"><IconButton colors={colors} size="small" label={removeLabel ?? `Remove ${name} from this meeting`} onClick={onRemove}><FiX size={12} /></IconButton></span>}
      </span>
    );
  }
  if (kind === 'suggested') {
    const sName = suggestion?.name;
    const body = sName ? (
      <span style={{ display: 'inline-flex', alignItems: 'center', gap: space.sm }}>
        <span>{name}</span>
        <span style={{ color: colors.textMuted }}>Is this {sName}?</span>
        <Button colors={colors} size="small" variant="ghostOn" pending={confirming} flashSuccess={false} onClick={onConfirm}
          aria-label={`Yes, ${name} is ${sName}`}>Yes</Button>
      </span>
    ) : (
      // Interim (§2.5): the server has not named the suggested person.
      <span style={{ color: colors.textMuted }}><span style={{ color: colors.text }}>{name}</span>, not linked</span>
    );
    return (
      <span role="group" aria-label={`${name}, not linked`} style={{ ...chipBase(), padding: `0 ${space.xxs}px 0 ${space.lg}px`, border: `1px dashed ${colors.textDim}`, color: colors.text }}>
        {sName && suggestion?.detail ? <Tooltip content={suggestion.detail}>{body}</Tooltip> : body}
        <IconButton colors={colors} size="small" label={sName ? `No, ${name} is not ${sName}` : `Remove ${name} from this meeting`} onClick={onDismissSuggestion}><FiX size={12} /></IconButton>
      </span>
    );
  }
  return (
    <Button colors={colors} size="regular" variant="bare" onClick={onClick} flashSuccess={false}
      aria-label={`${name}, typed in, not in your contacts`}
      style={{ ...chipBase(), '--pa-btn-pad': `0 ${space.lg}px`, '--pa-btn-fg': colors.textMuted, '--pa-btn-radius': `${radius.pill}px`, border: `1px solid ${colors.border}` } as CSSProperties}>
      {name}
    </Button>
  );
}

// ── Picker ───────────────────────────────────────────────────────────────────

const SEARCH_DEBOUNCE_MS = 250;
const LIMIT = 8;
const EMAIL_SHAPE = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;

export function PersonPicker({ open, onClose, anchorRef, exclude, onPick, onAddName, title = 'Add a person' }: {
  open: boolean;
  onClose: () => void;
  anchorRef: React.RefObject<HTMLElement>;
  /** CRM people already listed (entity ids). */
  exclude: string[];
  onPick: (p: { entityUuid: string; displayName: string; email?: string | null }) => void;
  /** A name typed in; an email typed in the field is kept with it. */
  onAddName?: (name: string, email?: string) => void;
  title?: string;
}) {
  const { colors } = useTheme();
  const [q, setQ] = useState('');
  const [rows, setRows] = useState<DirectoryPerson[]>([]);
  const [status, setStatus] = useState<'idle' | 'loading' | 'ready' | 'error'>('idle');
  useEffect(() => { if (!open) { setQ(''); setRows([]); setStatus('idle'); } }, [open]);
  useEffect(() => {
    const text = q.trim();
    if (!open || !text) { setRows([]); setStatus('idle'); return; }
    let live = true;
    const ctl = new AbortController();
    setStatus('loading');
    const t = setTimeout(() => {
      apiFetch<DirectoryPerson[]>(`/api/people?q=${encodeURIComponent(text)}&limit=${LIMIT}`, { signal: ctl.signal })
        .then(r => { if (!Array.isArray(r)) throw new Error('bad'); if (live) { setRows(r); setStatus('ready'); } })
        .catch(() => { if (live) { setRows([]); setStatus('error'); } });
    }, SEARCH_DEBOUNCE_MS);
    return () => { live = false; ctl.abort(); clearTimeout(t); };
  }, [q, open]);
  const inputRef = useRef<HTMLInputElement>(null);
  const shown = rows.filter(p => !(p.is_self === true || p.kind === 'self') && !exclude.includes(p.entity_uuid)).slice(0, LIMIT);
  const text = q.trim();
  const asEmail = EMAIL_SHAPE.test(text);
  const rowStyle = { '--pa-btn-fg': colors.text, '--pa-btn-pad': `0 ${space.md}px`, justifyContent: 'flex-start', width: '100%', textAlign: 'left' } as CSSProperties;
  return (
    <Popover open={open} onClose={onClose} anchorRef={anchorRef} label={title} minWidth={300}>
      <div style={{ display: 'flex', flexDirection: 'column', gap: space.md }}>
        <SearchField ref={inputRef} data-autofocus value={q} onChange={e => setQ(e.target.value)} placeholder={title} aria-label={title} style={{ width: '100%' }} />
        <div role="status" style={{ minHeight: 0 }}>
          {status === 'loading' && <span style={{ fontSize: textSize.caption, color: colors.textMutedOnGlass, padding: `0 ${space.md}px` }}>Searching…</span>}
          {status === 'error' && <span style={{ fontSize: textSize.caption, color: colors.textMutedOnGlass, padding: `0 ${space.md}px` }}>Could not search your contacts. You can still add a name.</span>}
          {status === 'ready' && shown.length === 0 && <span style={{ fontSize: textSize.caption, color: colors.textMutedOnGlass, padding: `0 ${space.md}px` }}>{`No one called "${text}" in your contacts.`}</span>}
        </div>
        {shown.map(p => (
          <Button key={p.entity_uuid} colors={colors} size="regular" variant="bare" flashSuccess={false} style={rowStyle}
            onClick={() => onPick({ entityUuid: p.entity_uuid, displayName: p.display_name, email: p.email })}>
            <span style={{ fontWeight: 600 }}>{p.display_name}</span>
            {(p.role || p.company) && <span style={{ color: colors.textMutedOnGlass, marginLeft: space.md }}>{[p.role, p.company].filter(Boolean).join(', ')}</span>}
          </Button>
        ))}
        {onAddName && text && (
          <Button colors={colors} size="regular" variant="bare" flashSuccess={false} style={rowStyle}
            onClick={() => (asEmail ? onAddName(text.split('@')[0]!, text) : onAddName(text))}>
            {`Add "${text}" as a new name`}
          </Button>
        )}
      </div>
    </Popover>
  );
}
