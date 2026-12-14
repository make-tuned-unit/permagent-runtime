/**
 * Screens built from the REAL meetings components (MeetingPage, MeetingsLibrary,
 * PersonMeetingsList), fed fixture data through patched client functions.
 * Nothing leaves the page. People, companies and emails are invented.
 */
import { useEffect, type ReactNode } from 'react';
import { api } from '../src/lib/api';
import { useTheme } from '../src/styles/useTheme';
import { space, type } from '../src/styles/tokens';
import { MeetingPage } from '../src/components/meetings/MeetingPage';
import { MeetingsLibrary } from '../src/components/meetings/MeetingsLibrary';
import { PersonMeetingsList } from '../src/components/meetings/PersonMeetings';
import type { PersonMeeting } from '../src/components/projects/types';
import type { MeetingDetail, MeetingListItem } from '../src/lib/api';
import { PersonDetailModal } from '../src/components/projects/PersonDetailModal';
import { Shell } from './Shell';

const noop = () => {};
const at = (daysAgo: number, h: number, m = 0) => { const d = new Date(); d.setDate(d.getDate() - daysAgo); d.setHours(h, m, 0, 0); return d.toISOString(); };
const err = (status: number) => Object.assign(new Error(`HTTP ${status}`), { status });

const SUMMARY = `## Decided

- Renew for 12 months at the current price. Dana will not go to 24 without a price hold.
- Pilot the reporting add-on in January with Priya's team before it goes on the contract.

## What was discussed

- Seat usage is down about a fifth since the summer. Dana wants the numbers before she signs.
- The reporting gap is the real risk: finance still exports to spreadsheets every Monday.
- Procurement needs the SSO clause checked. Marcus thinks the current wording is out of date.
- Everyone would rather close before the holidays than carry it into January.`;

const meeting = (over: Partial<MeetingDetail> = {}): MeetingDetail => ({
  id: 'm1', projectId: 'p1', projectName: 'Acme renewal', noteId: 'n1', title: 'Acme renewal sync', titleSource: 'auto',
  startedAt: at(0, 14, 4), endedAt: at(0, 14, 36), sides: 'both',
  summaryMarkdown: SUMMARY, userNotes: 'Dana wants 12 months, same price\nreporting add-on: pilot in Jan?\nask Marcus about the SSO clause',
  summaryEdited: false, updatedAt: '2026-11-18T14:40:00.000Z#1', hasTranscript: true,
  provenance: { route: 'cloud_session' },
  attendees: [
    { id: 'a1', displayName: 'Dana Whitfield', entityUuid: 'e1', matchKind: 'manual', confirmed: true },
    { id: 'a2', displayName: 'Priya Raman', entityUuid: 'e2', matchKind: 'email_exact', confirmed: true },
    { id: 'a3', displayName: 'Marcus', matchKind: 'name_suggestion', suggestedEntityUuid: 'e3', suggestedDisplayName: 'Marcus Lee', suggestedCompany: 'Procurement, Acme', linkDeclined: false, confirmed: false },
    { id: 'a4', displayName: 'Sam', matchKind: 'unmatched', confirmed: false },
  ],
  cards: [
    { id: 'c1', title: 'Send the revised 12-month quote', columnName: 'To do', status: 'open', ownerLabel: 'You', ownerEntityUuid: null, due: at(-2, 12) },
    { id: 'c2', title: 'Share seat usage for the last two quarters', columnName: 'To do', status: 'open', ownerLabel: 'Dana Whitfield', ownerEntityUuid: 'e1', due: at(-5, 12) },
    { id: 'c3', title: 'Check the SSO clause against the current policy', columnName: 'To do', status: 'open', ownerLabel: 'Marcus', ownerEntityUuid: null, due: null },
  ],
  people: [
    { entityUuid: 'e1', displayName: 'Dana Whitfield', personMeetingId: 'pm1', notes: 'Wants it signed.', followUpAt: at(-2, 12), followUpNote: 'Send the quote and confirm a start date.', followUpDone: false },
    { entityUuid: 'e2', displayName: 'Priya Raman', personMeetingId: 'pm2', notes: '', followUpAt: at(-6, 12), followUpNote: 'Introduce her to the data team for the pilot.', followUpDone: false },
  ],
  receipt: { status: 'completed' },
  ...over,
});

const TRANSCRIPT = [
  '**Others:** The Monday export is the part that worries me. Finance is still doing it by hand.',
  '**You:** That is what the reporting add-on replaces. We could run it alongside for a month.',
  "**Others:** Then let us pilot it in January with Priya's team, before it goes on the contract.",
  '**You:** Works for me. I will put that in the quote as a separate line.',
  '**Others:** Good. Marcus, can you look at the SSO wording before then?',
].join('\n');

const row = (id: string, projectId: string, projectName: string, title: string, days: number, h: number, min: number, atts: [string, string][], total: number, own: number, fu: number, status: MeetingListItem['status'], hasSummary = true): MeetingListItem => ({
  id, projectId, projectName, title, startedAt: at(days, h, 0), endedAt: at(days, h, min), occurredAt: at(days, h, 0), durationMs: min * 60_000,
  attendees: atts.map(([entityUuid, displayName]) => ({ entityUuid, displayName })), attendeeCount: total, confirmedAttendeeCount: atts.length,
  hasSummary, openTodoCount: own + 1, openOwnTodoCount: own, openFollowUpCount: fu, status, noteId: `n-${id}`, createdAt: at(days, h, 0),
} as MeetingListItem);
const LIST: MeetingListItem[] = [
  row('m1', 'p1', 'Acme renewal', 'Acme renewal sync', 0, 14, 32, [['e1', 'Dana Whitfield'], ['e2', 'Priya Raman']], 4, 2, 1, 'completed'),
  row('m2', 'p2', 'Northwind launch', 'Standup', 0, 9, 14, [['e4', 'Leo Marsh'], ['e5', 'Ines Okafor']], 2, 0, 0, 'running', false),
  row('m3', 'p3', 'Hiring', 'Hiring debrief: data engineer', 1, 16, 41, [['e5', 'Ines Okafor']], 1, 1, 0, 'completed'),
  row('m4', 'p2', 'Northwind launch', 'Northwind launch checklist', 1, 11, 55, [['e4', 'Leo Marsh'], ['e6', 'Tomas Brandt']], 2, 0, 0, 'completed'),
  row('m5', 'p1', 'Acme renewal', 'Pricing call with Dana', 6, 10, 27, [['e1', 'Dana Whitfield']], 1, 0, 0, 'completed'),
  row('m6', 'p4', 'Company', 'Quarterly review', 8, 15, 68, [['e2', 'Priya Raman'], ['e4', 'Leo Marsh']], 6, 1, 1, 'completed'),
  row('m7', 'p2', 'Northwind launch', 'Intro: Tomas Brandt', 9, 13, 22, [['e6', 'Tomas Brandt']], 1, 0, 0, 'completed'),
];

const PEOPLE = [
  { entity_uuid: 'e7', display_name: 'Sam Jones', role: 'CFO', company: 'Acme' },
  { entity_uuid: 'e8', display_name: 'Sam Patel', role: 'Engineer', company: 'Northwind' },
  { entity_uuid: 'e9', display_name: 'Samira Haddad', role: 'Designer', company: 'Hiring' },
];

/** Patch the client the components call. Reset per screen. */
function patch(m: MeetingDetail | null, list: MeetingListItem[] | 'empty', extra: Record<string, unknown> = {}) {
  Object.assign(api, {
    getMeeting: async () => { if (!m) throw err(404); return m; },
    getMeetingTranscript: async () => ({ transcript: TRANSCRIPT }),
    getMeetingTriage: async () => ({ status: m?.receipt?.status ?? 'completed' }),
    listMeetings: async (q: { q?: string; person?: string }) => {
      if (list === 'empty') return { meetings: [] };
      const needle = (q?.q ?? '').toLowerCase();
      let rows = needle
        ? list.filter(x => x.title.toLowerCase().includes(needle) || x.attendees?.some(p => p.displayName.toLowerCase().includes(needle)) || x.projectName?.toLowerCase().includes(needle))
        : list;
      if (q?.person) rows = rows.filter(x => x.attendees?.some(p => p.entityUuid === q.person));
      return { meetings: rows };
    },
    searchPeople: async (text: string) => PEOPLE.filter(p => p.display_name.toLowerCase().includes(text.toLowerCase())),
    updateMeetingSummary: async () => { throw err(409); },
    ...extra,
  });
}

// ── drive: scripted clicks and typing, once the real component has mounted ──
type Step = { wait?: number; click?: string; clickStarts?: string; clickLabel?: string; key?: { key: string; meta?: boolean }; type?: { selector: string; value: string } };
function Drive({ steps, children }: { steps: Step[]; children: ReactNode }) {
  useEffect(() => {
    let cancelled = false;
    (async () => {
      for (const s of steps) {
        if (cancelled) return;
        await new Promise(r => setTimeout(r, s.wait ?? 120));
        if (s.click) [...document.querySelectorAll<HTMLElement>('button, [role="menuitem"]')].find(b => b.textContent?.trim() === s.click)?.click();
        if (s.clickStarts) [...document.querySelectorAll<HTMLElement>('button')].find(b => b.textContent?.trim().startsWith(s.clickStarts!))?.click();
        if (s.clickLabel) document.querySelector<HTMLElement>(`[aria-label="${s.clickLabel}"]`)?.click();
        if (s.key) document.dispatchEvent(new KeyboardEvent('keydown', { key: s.key.key, metaKey: s.key.meta, bubbles: true }));
        if (s.type) {
          const el = document.querySelector<HTMLInputElement | HTMLTextAreaElement>(s.type.selector);
          if (el) {
            const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
            Object.getOwnPropertyDescriptor(proto, 'value')!.set!.call(el, s.type.value);
            el.dispatchEvent(new Event('input', { bubbles: true }));
          }
        }
      }
      document.body.setAttribute('data-driven', 'done');
    })();
    return () => { cancelled = true; };
  }, [steps]);
  return <>{children}</>;
}

function Page({ m, steps = [], extra, width, titleHint }: { m: MeetingDetail | null; steps?: Step[]; extra?: Record<string, unknown>; width?: number; titleHint?: boolean }) {
  patch(m, LIST, extra);
  return (
    <Shell at="meetings">
      <Drive steps={steps}>
        <div data-surface style={{ flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column', width: width ?? undefined, maxWidth: '100%' }}><MeetingPage meetingId="m1" onBack={noop} initialTitle={titleHint ? 'Acme renewal sync' : undefined} /></div>
      </Drive>
    </Shell>
  );
}

function Library({ list, steps = [], extra }: { list: MeetingListItem[] | 'empty'; steps?: Step[]; extra?: Record<string, unknown> }) {
  patch(null, list, extra);
  return (
    <Shell at="meetings">
      <Drive steps={steps}>
        <div data-surface style={{ flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column' }}><MeetingsLibrary onOpen={noop} /></div>
      </Drive>
    </Shell>
  );
}

const PERSON_ROWS: PersonMeeting[] = [
  { id: 'r1', entity_uuid: 'e1', meeting_id: 'm1', title: 'Acme renewal sync', starts_at: at(0, 14, 4), ends_at: null, notes: 'Wants the renewal signed before the holidays. Will not go to 24 months without a price hold. Asked for seat usage before she signs.', calendar_synced: false, project_id: 'p1', follow_up_at: at(-2, 12), follow_up_note: 'Send the quote and confirm a start date.', follow_up_done: false, calendar_uid: null, created_at: 't', updated_at: 't' },
  { id: 'r2', entity_uuid: 'e1', meeting_id: 'm5', title: 'Pricing call with Dana', starts_at: at(6, 10), ends_at: null, notes: 'Open to holding the current price for a 12-month term.', calendar_synced: false, project_id: 'p1', follow_up_at: null, follow_up_note: '', follow_up_done: false, calendar_uid: null, created_at: 't', updated_at: 't' },
  { id: 'r3', entity_uuid: 'e1', meeting_id: 'm8', title: 'Kickoff', starts_at: at(60, 10), ends_at: null, notes: '', calendar_synced: false, project_id: 'p1', follow_up_at: null, follow_up_note: '', follow_up_done: false, calendar_uid: null, created_at: 't', updated_at: 't' },
  { id: 'r4', entity_uuid: 'e1', title: 'Coffee', starts_at: at(90, 10), ends_at: null, notes: 'Typed note.', calendar_synced: false, project_id: null, follow_up_at: null, follow_up_note: '', follow_up_done: false, calendar_uid: null, created_at: 't', updated_at: 't' },
  { id: 'r5', entity_uuid: 'e1', title: 'Intro', starts_at: at(120, 10), ends_at: null, notes: '', calendar_synced: false, project_id: null, follow_up_at: null, follow_up_note: '', follow_up_done: false, calendar_uid: null, created_at: 't', updated_at: 't' },
];

function PersonSection() {
  const { colors } = useTheme();
  return (
    <Shell at="projects">
      <div data-surface style={{ flex: 1, display: 'flex', justifyContent: 'center', alignItems: 'flex-start', padding: space.huge, background: colors.bg }}>
        <div style={{ width: 520, background: colors.surface, border: `1px solid ${colors.border}`, borderRadius: 12, padding: space.xxl }}>
          <div style={{ ...type.label, color: colors.textDim, marginBottom: space.md }}>Meetings</div>
          <PersonMeetingsList rows={PERSON_ROWS} firstName="Dana" onFollowUpDone={noop} owed={[{ id: 'c2', title: 'Share seat usage for the last two quarters', projectId: 'p1', columnName: 'To do', due: at(-5, 12), meetingId: 'm1', meetingTitle: 'Acme renewal sync' }]} />
        </div>
      </div>
    </Shell>
  );
}

/** The real PersonDetailModal: its requests are answered in the page (nothing leaves it). */
function PersonModalScreen() {
  const { colors } = useTheme();
  // A placeholder token so the client sends its requests, which are answered below and go nowhere.
  try { localStorage.setItem('permagent-daemon-token', 'harness-placeholder'); } catch { /* storage blocked: the modal shows its error states */ }
  const json = (body: unknown) => Promise.resolve(new Response(JSON.stringify(body), { status: 200, headers: { 'Content-Type': 'application/json' } }));
  const realFetch = window.fetch.bind(window);
  window.fetch = ((input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (/\/api\/people\/e1\/meetings(\?|$)/.test(url)) return json(PERSON_ROWS);
    if (/\/api\/people\/e1\/owed/.test(url)) return json({ cards: [{ id: 'c2', title: 'Share seat usage for the last two quarters', projectId: 'p1', columnName: 'To do', due: at(-5, 12), meetingId: 'm1', meetingTitle: 'Acme renewal sync' }] });
    if (/\/api\/(people|projects)/.test(url)) return json([]);
    return realFetch(input, init);
  }) as typeof window.fetch;
  const person = { entity_uuid: 'e1', canonical_id: 'person:dana', display_name: 'Dana Whitfield', role: 'Head of Operations', company: 'Acme', email: 'dana@example.com', phone: null, notes: null, last_contact_at: null, birthday: null, relationship_strength: null, how_met: null, linkedin: null, x_handle: null, facebook: null, instagram: null, personal_site: null, photo_url: null, find_online_hints: null, created_at: 't', updated_at: 't' };
  return (
    <Shell at="projects">
      <div data-surface style={{ flex: 1, minHeight: 0, overflow: 'auto', background: colors.bg }}>
        <PersonDetailModal variant="inline" projectId={null} person={person as never} onClose={noop} />
      </div>
    </Shell>
  );
}

export interface BuiltU3Screen { name: string; render: () => JSX.Element }
export const BUILT_U3: Record<string, BuiltU3Screen> = {
  'u3-page': { name: 'U3 meeting page', render: () => <Page m={meeting()} /> },
  'u3-page-transcript': { name: 'U3 meeting page, transcript open', render: () => <Page m={meeting()} steps={[{ wait: 400, click: 'Transcript32 min, both sides' }]} /> },
  'u3-page-writing': { name: 'U3 meeting page, writing', render: () => <Page m={meeting({ summaryMarkdown: null, receipt: { status: 'running' } })} /> },
  'u3-page-conflict': {
    name: 'U3 meeting page, changed elsewhere',
    render: () => <Page m={meeting()} steps={[
      { wait: 400, key: { key: 'e', meta: true } },
      { type: { selector: 'textarea[aria-label="Edit the notes"]', value: SUMMARY.replace('12 months', '12 months (24 only with a price hold)') } },
      { click: 'Save' },
    ]} />,
  },
  'u3-page-suggestion': {
    name: 'U3 meeting page, suggestion not yet named',
    render: () => <Page m={meeting({ attendees: meeting().attendees!.map(a => (a.id === 'a3' ? { ...a, suggestedDisplayName: null, suggestedCompany: null } : a)) })} />,
  },
  'u3-page-more': { name: 'U3 meeting page, More menu', render: () => <Page m={meeting()} steps={[{ wait: 400, clickLabel: 'More' }]} /> },
  'u3-page-delete': { name: 'U3 meeting page, delete', render: () => <Page m={meeting()} steps={[{ wait: 400, clickLabel: 'More' }, { click: 'Delete meeting…' }]} /> },
  'u3-page-write-again': { name: 'U3 meeting page, Write again', render: () => <Page m={meeting()} steps={[{ wait: 400, click: 'Write again' }, { type: { selector: '[data-popover] input', value: 'focus on decisions' } }]} /> },
  'u3-page-write-again-edited': { name: 'U3 meeting page, Write again over an edit', render: () => <Page m={meeting({ summaryEdited: true })} steps={[{ wait: 400, click: 'Write again' }]} /> },
  'u3-page-narrow': { name: 'U3 meeting page, one column', render: () => <Page m={meeting()} width={760} /> },
  'u3-page-loading': { name: 'U3 meeting page, loading with the real title', render: () => <Page m={meeting()} extra={{ getMeeting: () => new Promise(() => {}) }} titleHint /> },
  'u3-page-not-written': { name: 'U3 meeting page, notes not written', render: () => <Page m={meeting({ summaryMarkdown: null, receipt: { status: 'failed' } })} /> },
  'u3-page-editing': { name: 'U3 meeting page, editing', render: () => <Page m={meeting()} steps={[{ wait: 400, key: { key: 'e', meta: true } }]} /> },
  'u3-page-conflict-other': {
    name: 'U3 meeting page, conflict with the other version',
    render: () => {
      let calls = 0;
      return <Page m={meeting()} extra={{ getMeeting: async () => (++calls > 1 ? meeting({ summaryMarkdown: SUMMARY.replace('at the current price', 'with a price hold to 2028'), updatedAt: '2026-11-18T14:50:00.000Z#2', updatedAtTime: at(0, 14, 41) }) : meeting()) }} steps={[
        { wait: 400, key: { key: 'e', meta: true } },
        { type: { selector: 'textarea[aria-label="Edit the notes"]', value: SUMMARY.replace('12 months', '12 months (24 only with a price hold)') } },
        { click: 'Save' }, { wait: 300, click: 'Show the other version' },
      ]} />;
    },
  },
  'u3-page-rename': { name: 'U3 meeting page, rename', render: () => <Page m={meeting()} steps={[{ wait: 400, clickLabel: 'More' }, { click: 'Rename…' }, { type: { selector: 'input[aria-label="Meeting title"]', value: 'Acme renewal call' } }]} /> },
  'u3-page-linked-popover': { name: 'U3 meeting page, linked person', render: () => <Page m={meeting()} steps={[{ wait: 400, clickLabel: 'Dana Whitfield, in your contacts' }]} /> },
  'u3-page-typed-popover': { name: 'U3 meeting page, typed-in person', render: () => <Page m={meeting()} steps={[{ wait: 400, clickLabel: 'Sam, typed in, not in your contacts' }]} /> },
  'u3-page-picker': { name: 'U3 meeting page, person picker', render: () => <Page m={meeting()} steps={[{ wait: 400, clickLabel: 'Add a person' }, { type: { selector: '[data-popover] input[type="search"]', value: 'sam' } }, { wait: 700 }]} /> },
  'u3-library-filter': { name: 'U3 library, filters', render: () => <Library list={LIST} steps={[{ wait: 400, clickLabel: 'Filter by person, project or date' }]} /> },
  'u3-library-chips': {
    name: 'U3 library, filter chips',
    render: () => <Library list={LIST} steps={[{ wait: 400, type: { selector: 'input[type="search"]', value: 'dana' } }, { wait: 600, clickStarts: 'Dana Whitfield' }, { wait: 500 }]} />,
  },
  'u3-library-nothing': { name: 'U3 library, nothing found', render: () => <Library list={LIST} steps={[{ wait: 400, type: { selector: 'input[type="search"]', value: 'zzzz' } }, { wait: 700 }]} /> },
  'u3-library-older': {
    name: 'U3 library, show older',
    render: () => <Library list={LIST} extra={{ listMeetings: async () => ({ meetings: LIST, truncated: true, next: { before: 'x', beforeId: 'y' } }) }} />,
  },
  'u3-library-error': { name: 'U3 library, could not load', render: () => <Library list={LIST} extra={{ listMeetings: async () => { throw err(500); } }} /> },
  'u3-library-unavailable': { name: 'U3 library, older service', render: () => <Library list={LIST} extra={{ listMeetings: async () => { throw err(404); } }} /> },
  'u3-person-modal': { name: 'U3 person page, in the real modal', render: () => <PersonModalScreen /> },
  'u3-library': { name: 'U3 library', render: () => <Library list={LIST} /> },
  'u3-library-empty': { name: 'U3 library, first run', render: () => <Library list="empty" /> },
  'u3-library-search': {
    name: 'U3 library, search',
    render: () => <Library list={LIST} steps={[{ wait: 400, type: { selector: 'input[type="search"]', value: 'dana' } }, { wait: 700 }]} />,
  },
  'u3-person': { name: 'U3 person page meetings', render: () => <PersonSection /> },
};
