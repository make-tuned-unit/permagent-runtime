import { RelationshipMeter, isFading } from './RelationshipSignal';
/**
 * PeopleDirectory — the global people surface.
 *
 * Until this existed there was no way to see everyone. People lived in exactly
 * two places and nothing aggregated them: `PeoplePanel`, which renders only
 * inside one project's Overview and lists only `project_people` rows, and the
 * Brain's entity graph. On the live corpus that left **15 of 24 people with no
 * project association at all** — reachable from no UI whatsoever. That integer
 * is what this component exists to move, and it is readable:
 *
 *   sqlite3 ~/.permagent/spectral/permagent.db "select count(*) from people p \
 *     where not exists (select 1 from project_people pp \
 *                       where pp.entity_uuid = p.entity_uuid)"
 *
 * Reads `GET /api/people/directory` (every person + their project chips, two
 * queries server-side). The search box is **debounced**: unlike the associate
 * picker's live search over `GET /api/people`, this endpoint also runs the graph
 * attribute overlay over every row and logs a latency line per call, so a
 * per-keystroke fetch would flood both the brain read and the daemon log.
 *
 * Re-fetches on `peopleRev`, which `livenessSync` bumps on `person_changed` —
 * so a person created on another client (or the phone) lands here.
 */

import { useCallback, useEffect, useMemo, useRef, useState, type CSSProperties } from 'react';
import { FiSliders } from 'react-icons/fi';
import { apiFetch } from '../../lib/api';
import { useCommandCenter } from '../../lib/store';
import { useWorkspaceVisible } from '../../lib/workspaceVisibility';
import { font, radius, space, textSize, pageInset } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { GlassView } from '../common/GlassView';
import { SolidPlane } from '../common/SolidPlane';
import { contactLabel, isFollowUpDue, isQuiet } from './contactAge';
import { isOrganisation, isSelf, noInteractionsRecorded } from './peopleKind';
import type { DirectoryPerson } from '../projects/types';
import { Button } from '../common/Button';
import { TextField } from '../common/Field';
import { IconButton } from '../common/IconButton';
import { Chip } from '../common/Chip';
import { StateBlock } from '../common/StateBlock';
import { Tooltip } from '../common/Tooltip';

type Status = 'loading' | 'error' | 'ready';

/**
 * Flag likely duplicates without acting on them.
 *
 * Prefix-match only, and deliberately so. Two richer rules were tried against
 * the real 24-row corpus and dropped: matching on shared surname flags
 * "Leanne Dixon" / "Liam Dixon" (two different people, one family), and
 * matching on email domain can never fire at all — the graph overlay clears the
 * people-table columns and refills only from `entity_fields`, so `email` is null
 * on the wire for every person nobody has manually edited.
 *
 * This is a *label*, never an action — but not for the reason this comment used
 * to give. It claimed no merge primitive existed anywhere in the codebase, and
 * that stopped being true: `MergePersonPanel` implements a full three-step
 * merge with an undo, reachable from the person detail modal. The real reason
 * is placement. Merging is a decision made while looking at both people, which
 * is what the detail modal shows and a directory row does not.
 *
 * Its job here is to make a false split visible; a directory is the first
 * surface where duplicates become obvious and it must not look broken when
 * they appear.
 */
function initialsOf(name: string): string {
  const parts = name.trim().split(/\s+/).filter(Boolean);
  if (parts.length === 0) return '?';
  return ((parts[0][0] ?? '') + (parts.length > 1 ? parts[parts.length - 1][0] : parts[0][1] ?? '')).toUpperCase();
}

function duplicateIds(people: DirectoryPerson[]): Set<string> {
  const norm = (s: string) => s.trim().toLowerCase().replace(/\s+/g, ' ');
  const flagged = new Set<string>();
  for (let i = 0; i < people.length; i++) {
    for (let j = i + 1; j < people.length; j++) {
      const a = norm(people[i].display_name);
      const b = norm(people[j].display_name);
      if (!a || !b || a === b) continue;
      const [short, long] = a.length < b.length ? [a, b] : [b, a];
      if (long.startsWith(`${short} `)) {
        flagged.add(people[i].entity_uuid);
        flagged.add(people[j].entity_uuid);
      }
    }
  }
  return flagged;
}

export function PeopleDirectory() {
  const { colors } = useTheme();
  const workspaceVisible = useWorkspaceVisible();
  const rowVeil = colors.fillSubtle;
  /** The surface's three text affordances (+ Add person / Add / Retry). They
   *  are ink on nothing, so hover brightens the ink rather than painting a box
   *  the label never had. */
  const linkVars = (): CSSProperties => ({
    '--pa-btn-fg': colors.accentText,
    '--pa-btn-fg-hover': colors.accentText,
    '--pa-btn-bg-hover': 'transparent',
    '--pa-btn-bg-active': 'transparent',
    '--pa-btn-pad': '0',
    '--pa-btn-weight': 400,
    fontFamily: font.body,
    fontSize: textSize.micro,
  } as CSSProperties);
  const openPersonDetail = useCommandCenter(s => s.openPersonDetail);
  const bumpPeople = useCommandCenter(s => s.bumpPeople);
  const peopleRev = useCommandCenter(s => s.peopleRev);
  const setPendingSettingsSection = useCommandCenter(s => s.setPendingSettingsSection);
  const setActivePanel = useCommandCenter(s => s.setActivePanel);
  // The "You" row's small edit affordance — same deep-link shape
  // `openAgentSettings` uses for a worker persona (store.ts), reused here
  // rather than duplicated since it is exactly "open Settings on a pane".
  const openOwnerPreferences = useCallback(() => {
    setPendingSettingsSection('preferences');
    setActivePanel('settings');
  }, [setPendingSettingsSection, setActivePanel]);

  const [people, setPeople] = useState<DirectoryPerson[]>([]);
  const [status, setStatus] = useState<Status>('loading');
  const [query, setQuery] = useState('');
  const [debouncedQuery, setDebouncedQuery] = useState('');
  const [adding, setAdding] = useState(false);
  const [newName, setNewName] = useState('');
  const [addError, setAddError] = useState<string | null>(null);
  const [addBusy, setAddBusy] = useState(false);
  const [strengthSort, setStrengthSort] = useState(false);
  const [cohort, setCohort] = useState<'all' | 'quiet' | 'followup' | 'fading'>('all');
  /**
   * True when rows came back but every attribute is null — the shape of a
   * Brain-down daemon, because the overlay clears the columns and then returns
   * early. Without this the directory renders a list of bare names that looks
   * exactly like data loss.
   */
  const [attributesBlank, setAttributesBlank] = useState(false);
  const loadGeneration = useRef(0);

  useEffect(() => {
    const t = setTimeout(() => setDebouncedQuery(query), 200);
    return () => clearTimeout(t);
  }, [query]);

  /** Resolves whether this load landed. The Retry button awaits it, and this
   *  swallows its failure into `status`, so it has to say so. */
  const load = useCallback(async (): Promise<boolean> => {
    const generation = ++loadGeneration.current;
    try {
      const suffix = debouncedQuery.trim()
        ? `?q=${encodeURIComponent(debouncedQuery.trim())}`
        : '';
      const rows = await apiFetch<DirectoryPerson[]>(`/api/people/directory${suffix}`);
      if (generation !== loadGeneration.current) return false;
      if (!Array.isArray(rows)) throw new Error('Invalid directory response');
      setPeople(rows);
      setAttributesBlank(
        rows.length > 0 &&
          rows.every(p => !p.role && !p.company && !p.email && !p.phone),
      );
      setStatus('ready');
      return true;
    } catch {
      if (generation !== loadGeneration.current) return false;
      setStatus('error');
      return false;
    }
  }, [debouncedQuery]);

  useEffect(() => {
    if (!workspaceVisible) return;
    void load();
    return () => { loadGeneration.current++; };
  }, [load, peopleRev, workspaceVisible]);

  // Self is never a "duplicate contact" of themself — it is the same person as
  // whatever other record carries their name, and flagging it just repeats
  // what `isSelf` already renders as "You".
  const duplicates = useMemo(() => duplicateIds(people.filter(p => !isSelf(p))), [people]);
  const unassignedCount = useMemo(
    () => people.filter(p => p.projects.length === 0).length,
    [people],
  );
  const quietCount = useMemo(() => people.filter(p => isQuiet(p.last_contact_at)).length, [people]);
  const followUpCount = useMemo(
    () => people.filter(p => isFollowUpDue(p.next_follow_up_at)).length,
    [people],
  );
  // Organisations chip (P3): only shown once the backend actually sends a
  // `kind` the directory can filter on — with none, the chip would just be a
  // button that always shows everyone, which is worse than not having it.
  const orgCount = useMemo(() => people.filter(isOrganisation).length, [people]);
  const [orgsOnly, setOrgsOnly] = useState(false);
  // P2: when not one contact has a recorded interaction, 36 identical "never"
  // rows say nothing a single banner doesn't — so the banner replaces them.
  const noInteractions = useMemo(() => noInteractionsRecorded(people), [people]);
  const visible = useMemo(() => {
    const filtered = people.filter(p => {
      if (orgsOnly && !isOrganisation(p)) return false;
      if (cohort === 'fading') return !isSelf(p) && isFading(p.relationship_signal);
      if (cohort === 'quiet') return isQuiet(p.last_contact_at);
      if (cohort === 'followup') return isFollowUpDue(p.next_follow_up_at);
      return true;
    });
    return [...filtered].sort((a, b) => {
      if (strengthSort) return (b.relationship_signal?.score ?? -1) - (a.relationship_signal?.score ?? -1) || a.display_name.localeCompare(b.display_name);
      const aDue = isFollowUpDue(a.next_follow_up_at) ? 0 : 1;
      const bDue = isFollowUpDue(b.next_follow_up_at) ? 0 : 1;
      if (aDue !== bDue) return aDue - bDue;
      const aQ = isQuiet(a.last_contact_at) ? 0 : 1;
      const bQ = isQuiet(b.last_contact_at) ? 0 : 1;
      if (aQ !== bQ) return aQ - bQ;
      return a.display_name.localeCompare(b.display_name);
    });
  }, [people, cohort, orgsOnly, strengthSort]);

  /** Resolves false when nothing was added — the failure is swallowed into
   *  `addError` below, so the button must not tick over the top of it. */
  const addPerson = async (): Promise<boolean> => {
    const name = newName.trim();
    if (!name) return false;
    setAddBusy(true);
    setAddError(null);
    try {
      const res = await apiFetch<{ person: DirectoryPerson; created: boolean }>(
        '/api/people',
        {
          // snake_case: the People endpoints carry no serde rename_all.
          method: 'POST',
          body: JSON.stringify({ display_name: name }),
        },
      );
      setAdding(false);
      setNewName('');
      bumpPeople();
      if (!res.created) {
        // Not an error, but never a silent success either — the caller asked for
        // a new person and got an existing one.
        setAddError(`"${res.person.display_name}" already exists — opening them.`);
      }
      openPersonDetail(null, { ...res.person });
      return true;
    } catch (e) {
      const err = e as Error & { status?: number };
      const code = err.status ? `${err.status} ` : '';
      setAddError(`Couldn't add ${name}: ${code}${err.message || 'request failed'}`);
      return false;
    } finally {
      setAddBusy(false);
    }
  };

  return (
    <GlassView style={{ padding: `${space.xxxl}px ${pageInset.x}px`, display: 'flex', flexDirection: 'column', gap: space.xxl, maxWidth: 1120, width: '100%', marginInline: 'auto', boxSizing: 'border-box' }}>
      <div style={{ display: 'flex', alignItems: 'center', gap: space.xl }}>
        <TextField
          value={query}
          onChange={e => setQuery(e.target.value)}
          placeholder="Search people…"
          style={{ flex: 1, maxWidth: 320 }}
        />
        <span style={{ flex: 1 }} />
        <Button size="legacy"
          colors={colors}
          variant="bare"
          onClick={() => {
            setAddError(null);
            setAdding(v => !v);
          }}
          className="hover:underline"
          style={linkVars()}
        >
          {adding ? 'Cancel' : '+ Add person'}
        </Button>
      </div>

      {adding && (
        <div style={{ display: 'flex', gap: space.md, alignItems: 'center' }}>
          <TextField
            autoFocus
            value={newName}
            onChange={e => setNewName(e.target.value)}
            onKeyDown={e => {
              // R3: Enter that commits an IME composition is not "add".
              if (e.nativeEvent.isComposing || e.keyCode === 229) return;
              if (e.key === 'Enter') addPerson();
            }}
            placeholder="Full name"
          />
          <Button size="legacy"
            colors={colors}
            variant="bare"
            onClick={addPerson}
            disabled={addBusy || !newName.trim()}
            className="hover:underline"
            style={{ ...linkVars(), '--pa-btn-weight': 600 } as CSSProperties}
          >
            {addBusy ? 'Adding…' : 'Add'}
          </Button>
        </div>
      )}

      {addError && <div style={{ fontSize: textSize.micro, color: colors.textDim }}>{addError}</div>}

      {attributesBlank && status === 'ready' && (
        <div style={{ fontSize: textSize.micro, color: colors.textDim }}>
          Showing names only — the Brain isn't available, so roles, companies and
          contact details can't be read right now.
        </div>
      )}

      {noInteractions && status === 'ready' && (
        <div data-testid="no-interactions-banner" style={{ fontSize: textSize.micro, color: colors.textDim }}>
          No interactions recorded yet.
        </div>
      )}

      {status === 'loading' ? (
        <div style={{ fontSize: textSize.micro, color: colors.textDim }}>Loading people…</div>
      ) : status === 'error' ? (
        // R2/R7: the same failed-vs-empty distinction as Projects and the
        // Dashboard now reads the same way here — one shared component
        // instead of a fourth hand-rolled "couldn't load" row.
        <StateBlock
          tone="error"
          title="Couldn't load people."
          onRetry={load}
          compact
        />
      ) : people.length === 0 ? (
        <StateBlock
          tone="empty"
          title={debouncedQuery.trim() ? 'No people match that search.' : 'No people yet.'}
          detail={debouncedQuery.trim() ? undefined : 'Add a person to start building the directory.'}
          compact
        />
      ) : (
        <>
          <div style={{ display: 'flex', alignItems: 'center', gap: space.lg, flexWrap: 'wrap' }}>
            <div style={{ fontSize: textSize.micro, color: colors.textDim, fontFamily: font.mono }}>
              {visible.length} {visible.length === 1 ? 'person' : 'people'}
              {unassignedCount > 0 && ` · ${unassignedCount} in no project`}
            </div>
            <span style={{ flex: 1 }} />
            {/* Filters, and now typed as filters: `kind="filter"` renders a
                button that reports `aria-pressed`, which these carried no way
                of announcing when they were hand-rolled. */}
            {([
              ['all', 'All'],
              ['fading', 'Fading'],
              ['quiet', `Quiet${quietCount ? ` ${quietCount}` : ''}`],
              ['followup', `Follow-up${followUpCount ? ` ${followUpCount}` : ''}`],
            ] as const).map(([key, label]) => (
              <Chip
                key={key}
                kind="filter"
                tone="accent"
                pressed={cohort === key}
                onClick={() => setCohort(key)}
                data-testid={`people-cohort-${key}`}
              >
                {label}
              </Chip>
            ))}
            {/* P3: only appears once the backend actually sends a `kind` this
                can filter on — an org chip that always shows everyone (or
                always shows none) is worse than no chip. */}
            <Chip kind="filter" tone="accent" pressed={strengthSort} onClick={() => setStrengthSort(v => !v)} data-testid="people-sort-strength">Strength</Chip>
            {orgCount > 0 && (
              <Chip
                kind="filter"
                tone="accent"
                pressed={orgsOnly}
                onClick={() => setOrgsOnly(v => !v)}
                data-testid="people-filter-organisations"
              >
                {`Organisations ${orgCount}`}
              </Chip>
            )}
          </div>
          {/* R2: a cohort/organisations filter that matches nobody must say
              so — the row list simply rendering nothing (as it did before)
              is indistinguishable from a slow load or a broken filter. */}
          {visible.length === 0 ? (
            <StateBlock tone="empty" title="No one matches this filter." compact />
          ) : (
          <SolidPlane tone="surface" radius={radius.lg} padding={space.sm}>
          <div style={{ display: 'flex', flexDirection: 'column', gap: space.xs }}>
            {visible.map(p => (
              // Rows are usually a single Button (the row IS the button). The
              // "You" row is the one exception: it carries a second, small
              // action ("Edit in Settings" — R5, one click from where the
              // agent's own understanding of "who you are" is mentioned), so
              // it needs a sibling rather than a child — two nested `<button>`
              // elements would be invalid HTML and would break the row's own
              // click target along with it.
              <div key={p.entity_uuid} style={{ display: 'flex', gap: space.xs, alignItems: 'stretch' }}>
              <Button
                colors={colors}
                data-testid={isOrganisation(p) ? 'people-row-organisation' : 'people-row-person'}
                onClick={() => openPersonDetail(null, p)}
                size="large"
                className="pa-btn--row"
                style={{
                  // A full-width row: the row corner it had, not the large
                  // size's capsule; no press scale (.pa-btn--row).
                  '--pa-btn-radius': `${radius.sm}px`,
                  '--pa-btn-bg': rowVeil,
                  '--pa-btn-fg': colors.text,
                  '--pa-btn-border': colors.border,
                  '--pa-btn-bg-hover': colors.surfaceHi,
                  '--pa-btn-border-hover': colors.borderHi,
                  '--pa-btn-fg-hover': colors.text,
                  '--pa-btn-bg-active': colors.surface,
                  '--pa-btn-weight': 400,
                  flex: 1,
                  minWidth: 0,
                  gap: space.lg,
                  textAlign: 'left',
                  fontFamily: font.body,
                } as CSSProperties}
              >
                {/* P5/R6: the same shape convention the Brain graph's own key
                    teaches — round is a person, square is an organisation —
                    reused here so "what kind of row is this" reads the same
                    way on both surfaces (one concept, one visual language). */}
                <span aria-hidden data-testid="people-row-initials" style={{
                  width: 24, height: 24, flexShrink: 0, display: 'inline-flex', alignItems: 'center', justifyContent: 'center',
                  borderRadius: isOrganisation(p) ? radius.sm : radius.pill,
                  background: colors.fillHover, color: isOrganisation(p) ? colors.warningText : colors.textMuted,
                  fontSize: textSize.micro, fontWeight: 700, fontFamily: font.body,
                }}>{isSelf(p) ? 'Y' : initialsOf(p.display_name)}</span>
                {/* The name never wraps and keeps its own width; the role and
                    company give way first (one clipped line, full text on
                    hover), so a docked panel cannot stack a name over two
                    lines beside a long title. */}
                <span style={{ fontSize: textSize.caption, fontWeight: 600, flexShrink: 0, maxWidth: '40%', whiteSpace: 'nowrap', overflow: 'hidden', textOverflow: 'ellipsis' }}>
                  {isSelf(p) ? 'You' : p.display_name}
                </span>
                {(p.role || p.company) && (
                  <Tooltip content={[p.role, p.company].filter(Boolean).join(' · ')}>
                    <span style={{ fontSize: textSize.micro, color: colors.textDim, flex: '0 1 auto', minWidth: 0, whiteSpace: 'nowrap', overflow: 'hidden', textOverflow: 'ellipsis' }}>
                      {[p.role, p.company].filter(Boolean).join(' · ')}
                    </span>
                  </Tooltip>
                )}
                {/* A flag, not a status: nothing is watching for this to change
                    and it will say the same thing tomorrow. `kind="static"`
                    draws it as the outline it is, so it cannot be mistaken for
                    something live sitting in the same row. */}
                {duplicates.has(p.entity_uuid) && (
                  <Chip
                    kind="static"
                    title="Another person has a very similar name. Nothing has been merged."
                  >
                    possible duplicate
                  </Chip>
                )}
                {isFollowUpDue(p.next_follow_up_at) && (
                  <Chip kind="static" tone="accent" title="A follow-up on this person is due">
                    follow up
                  </Chip>
                )}
                <span style={{ flex: 1 }} />
                {!isSelf(p) && <RelationshipMeter signal={p.relationship_signal} />}
                {/* P2: the banner above already says nobody has a recorded
                    interaction — repeating "never" on every one of N rows
                    added nothing, so it is only drawn once something has one. */}
                {!noInteractions && (
                  <span style={{ display: 'inline-flex', alignItems: 'center', gap: space.sm, fontSize: textSize.micro, color: isFollowUpDue(p.next_follow_up_at) ? colors.warningText : isQuiet(p.last_contact_at) ? colors.stale : colors.successText, fontFamily: font.mono }}>
                    <span aria-hidden style={{ width: 6, height: 6, borderRadius: '50%', background: isFollowUpDue(p.next_follow_up_at) ? colors.warning : isQuiet(p.last_contact_at) ? colors.stale : colors.success }} />
                    {contactLabel(p.last_contact_at)}
                  </span>
                )}
                {p.projects.length === 0 ? (
                  <span style={{ fontSize: textSize.micro, color: colors.textDim, fontFamily: font.mono }}>
                    no project
                  </span>
                ) : (
                  <span style={{ display: 'flex', gap: space.xs }}>
                    {p.projects.map(pr => (
                      // A label on a row that is itself the button — the chip
                      // does not navigate, the row does.
                      <Chip key={pr.project_id} kind="static">
                        {pr.project_name}
                      </Chip>
                    ))}
                  </span>
                )}
              </Button>
              {isSelf(p) && (
                <Tooltip content="Edit in Settings">
                  {/* Sits beside the large (28px capsule) row as its square
                      partner; keeps the row's hairline so the pair reads as
                      one row. */}
                  <IconButton
                    colors={colors}
                    size="large"
                    label="Edit in Settings"
                    data-testid="people-row-self-edit-in-settings"
                    onClick={() => openOwnerPreferences()}
                    style={{
                      '--pa-btn-border': colors.border,
                      '--pa-btn-border-hover': colors.borderHi,
                    } as CSSProperties}
                  >
                    <FiSliders size={13} aria-hidden />
                  </IconButton>
                </Tooltip>
              )}
              </div>
            ))}
          </div>
          </SolidPlane>
          )}
        </>
      )}
    </GlassView>
  );
}
