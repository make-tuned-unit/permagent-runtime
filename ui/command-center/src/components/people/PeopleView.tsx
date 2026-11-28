import './peopleLayout.css';
/**
 * People — a first-class tab, same header as every other top-level view.
 *
 * Until this existed, People was a pill toggle above Projects. That made the
 * Projects header inconsistent with Build/Grow/Automate (which wear ViewHeader
 * alone) and hid the directory behind a sub-view. Graph is the default: you
 * sit at the center, people cluster by project around you, and an edge runs
 * from you to each contact. Shared-project edges between people are the first
 * glimpse of connections that do not run through you. List is the original
 * directory, kept as the other mode of this one tab.
 */

import { useEffect, useRef, useState, type CSSProperties } from 'react';
import { font, radius, space, type } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { useCommandCenter } from '../../lib/store';
import { apiFetch } from '../../lib/api';
import { useWorkspaceVisible } from '../../lib/workspaceVisibility';
import { ViewHeader } from '../common/ViewHeader';
import { Button } from '../common/Button';
import { calendarImportLine, type CalendarImportPhase } from './calendarImport';
import { PersonDetailModal } from '../projects/PersonDetailModal';
import type { Person } from '../projects/types';
import { PeopleDirectory } from './PeopleDirectory';
import { PeopleGraph } from './PeopleGraphCanvas';
import { matchPendingPerson } from './personNavigation';

import { Tooltip } from '../common/Tooltip';
import { GlassView } from '../common/GlassView';
type PeopleMode = 'graph' | 'list';

/** One calendar import per mount. A dev double-invoked effect (StrictMode) or a
 *  quick remount shares the in-flight/just-finished request instead of POSTing
 *  again; an explicit retry (`force`) always sends a new one. */
let calendarImportRun: { at: number; promise: Promise<{ imported: number }> } | null = null;
const CALENDAR_IMPORT_REUSE_MS = 2000;
function importCalendarOnce(force: boolean): Promise<{ imported: number }> {
  const now = Date.now();
  if (!force && calendarImportRun && now - calendarImportRun.at < CALENDAR_IMPORT_REUSE_MS) {
    return calendarImportRun.promise;
  }
  const promise = apiFetch<{ imported: number }>('/api/people/calendar/import', { method: 'POST' });
  calendarImportRun = { at: now, promise };
  promise.catch(() => { if (calendarImportRun?.promise === promise) calendarImportRun = null; });
  return promise;
}

/** Reset the mount-level request coalescer between isolated component tests. */
export function resetCalendarImportForTest() { calendarImportRun = null; }

export function PeopleView() {
  useTheme();
  const workspaceVisible = useWorkspaceVisible();
  // The network is the entry view. List is a temporary working view, so a
  // previous visit (including the legacy saved List choice) cannot hide it.
  const [mode, setMode] = useState<PeopleMode>('graph');
  const personDetail = useCommandCenter(s => s.personDetail);
  const closePersonDetail = useCommandCenter(s => s.closePersonDetail);
  const openPersonDetail = useCommandCenter(s => s.openPersonDetail);
  const patchPersonDetail = useCommandCenter(s => s.patchPersonDetail);
  const bumpPeople = useCommandCenter(s => s.bumpPeople);
  const peopleRev = useCommandCenter(s => s.peopleRev);
  const pendingPersonNavigation = useCommandCenter(s => s.pendingPersonNavigation);
  const setPendingPersonNavigation = useCommandCenter(s => s.setPendingPersonNavigation);
  const selected = personDetail && personDetail.projectId == null ? personDetail : null;

  // Reading the user's calendar is not a background detail — it is personal
  // data pulled without being asked, on every mount. It now says it happened,
  // and a failure says so instead of being swallowed.
  const [calendar, setCalendar] = useState<CalendarImportPhase>({ phase: 'importing' });
  const [calendarRun, setCalendarRun] = useState(0);
  const calendarPromise = useRef<{ run: number; promise: Promise<{ imported: number }> } | null>(null);
  const appliedCalendarRun = useRef<number | null>(null);

  useEffect(() => {
    if (!workspaceVisible) return;
    let cancelled = false;
    setCalendar({ phase: 'importing' });
    (async () => {
      try {
        const pending = calendarPromise.current;
        const promise = pending?.run === calendarRun
          ? pending.promise
          : importCalendarOnce(calendarRun > 0);
        calendarPromise.current = { run: calendarRun, promise };
        const res = await promise;
        if (cancelled) return;
        const imported = Number(res?.imported) || 0;
        setCalendar({ phase: 'done', imported, at: Date.now() });
        if (imported > 0 && appliedCalendarRun.current !== calendarRun) {
          appliedCalendarRun.current = calendarRun;
          bumpPeople();
        }
      } catch (e) {
        if (cancelled) return;
        setCalendar({
          phase: 'failed',
          message: e instanceof Error ? e.message : 'the daemon did not answer',
        });
      }
    })();
    return () => { cancelled = true; };
  }, [workspaceVisible, bumpPeople, calendarRun]);

  useEffect(() => {
    if (!workspaceVisible || !selected) return;
    let cancelled = false;
    (async () => {
      try {
        const people = await apiFetch<Person[]>('/api/people');
        if (cancelled || !Array.isArray(people)) return;
        const fresh = people.find(p => p.entity_uuid === selected.person.entity_uuid);
        if (fresh) patchPersonDetail(fresh);
      } catch { /* drop — a failed refresh must not loop */ }
    })();
    return () => { cancelled = true; };
  }, [workspaceVisible, peopleRev]); // eslint-disable-line react-hooks/exhaustive-deps

  useEffect(() => {
    if (!workspaceVisible || !pendingPersonNavigation) return;
    let cancelled = false;
    (async () => {
      try {
        const people = await apiFetch<Person[]>('/api/people');
        if (cancelled) return;
        const match = Array.isArray(people)
          ? matchPendingPerson(people, pendingPersonNavigation)
          : null;
        if (match) openPersonDetail(null, match);
      } catch { /* drop — a missing directory must not loop */ }
      if (!cancelled) setPendingPersonNavigation(null);
    })();
    return () => { cancelled = true; };
  }, [workspaceVisible, pendingPersonNavigation, openPersonDetail, setPendingPersonNavigation]);

  const switchMode = (next: PeopleMode) => {
    setMode(next);
  };

  return (
    <GlassView className="pa-people-view" style={{
      containerType: 'inline-size',
      width: '100%',
      height: '100%',
      display: 'flex',
      flexDirection: 'column',
    }}>
      <ViewHeader
        title="People"
        subtitle="Your connections, shared projects, and follow-ups."
        afterTitle={<ModeToggle mode={mode} onChange={switchMode} />}
        actions={<CalendarImportNote state={calendar} onRetry={() => setCalendarRun(n => n + 1)} />}
      />
      <div className={selected ? 'pa-people-workspace has-person' : 'pa-people-workspace'} style={{ position: 'relative', flex: 1, minHeight: 0, display: 'flex' }}>
        <div className="pa-people-main" style={{ flex: 1, minWidth: 0, overflow: mode === 'list' ? 'auto' : 'hidden' }}>
          {mode === 'graph' ? <PeopleGraph /> : <PeopleDirectory />}
        </div>
        {selected && (
          <PersonDetailModal
            key={selected.person.entity_uuid}
            variant="inline"
            projectId={null}
            person={selected.person}
            association={selected.association}
            onClose={closePersonDetail}
          />
        )}
      </div>
    </GlassView>
  );
}

/**
 * One quiet line for the import that runs behind this tab. It is a caption,
 * not a banner: the acknowledgment belongs on screen, but it is not news.
 */
function CalendarImportNote({
  state,
  onRetry,
}: {
  state: CalendarImportPhase;
  onRetry: () => void;
}) {
  const { colors } = useTheme();
  const line = calendarImportLine(state);
  return (
    <div style={{ display: 'inline-flex', alignItems: 'center', gap: space.md }}>
      <Tooltip content={line.title}>
        <span tabIndex={0}>
          <span
            data-testid="people-calendar-note"
            style={{
              ...type.micro,
              color: line.tone === 'warning' ? colors.warning : colors.textMuted,
              cursor: line.title ? 'help' : undefined,
            }}
          >
            {line.text}
          </span>
        </span>
      </Tooltip>
      {line.retry && (
        <Button colors={colors} type="button" size="regular" flashSuccess={false} onClick={onRetry}>
          Retry
        </Button>
      )}
    </div>
  );
}

function ModeToggle({ mode, onChange }: { mode: PeopleMode; onChange: (m: PeopleMode) => void }) {
  const { colors } = useTheme();
  const tabs: { key: PeopleMode; label: string }[] = [
    { key: 'graph', label: 'Graph' },
    { key: 'list', label: 'List' },
  ];
  return (
    <div style={{
      display: 'inline-flex', gap: space.xxs, padding: space.xxs, borderRadius: radius.md,
      // The segmented strip's own fill (as SegmentedControl): the white-alpha
      // wash it had vanished on silver, leaving a white thumb with no track.
      background: colors.bgDeeper, border: `1px solid ${colors.border}`,
    }} role="group" aria-label="People view">
      {tabs.map(t => {
        const active = mode === t.key;
        return (
          <Button
            key={t.key}
            colors={colors}
            variant="bare"
            size="small"
            aria-pressed={active}
            onClick={() => onChange(t.key)}
            // The segmented selection model (R1-H2, as segmentedTab()): the
            // chosen segment is the raised thumb with the label in `text`;
            // the others sit on the neutral fill ladder. The small control's
            // corner (6) is concentric in the 8px strip with its 2px inset.
            style={{
              '--pa-btn-bg': active ? colors.selectionThumb : 'transparent',
              '--pa-btn-fg': active ? colors.text : colors.textMuted,
              '--pa-btn-border': 'transparent',
              '--pa-btn-bg-hover': active ? colors.selectionThumb : colors.fillHover,
              '--pa-btn-fg-hover': colors.text,
              '--pa-btn-border-hover': 'transparent',
              '--pa-btn-bg-active': active ? colors.selectionThumb : colors.fillActive,
              '--pa-btn-weight': active ? 600 : 500,
              boxShadow: active ? colors.cardShadow : 'none',
              fontFamily: font.body,
            } as CSSProperties}
          >
            {t.label}
          </Button>
        );
      })}
    </div>
  );
}
