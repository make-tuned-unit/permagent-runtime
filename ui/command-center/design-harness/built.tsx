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
    { id: 'a3', displayName: 'Marcus', matchKind: 'name_suggestion', suggestedEntityUuid: 'e3', suggestedName: 'Marcus Lee', suggestedDetail: 'Procurement, Acme', confirmed: false },
    { id: 'a4', displayName: 'Sam', matchKind: 'unmatched', confirmed: false },
  ],
  cards: [
    { id: 'c1', title: 'Send the revised 12-month quote', status: 'open', ownerIsYou: true, due: at(-2, 12) },
    { id: 'c2', title: 'Share seat usage for the last two quarters', status: 'open', ownerName: 'Dana Whitfield', due: at(-5, 12) },
    { id: 'c3', title: 'Check the SSO clause against the current policy', status: 'open', ownerName: 'Marcus' },
  ],
  people: [
    { entityUuid: 'e1', displayName: 'Dana Whitfield', personMeetingId: 'pm1', followUp: { text: 'Send the quote and confirm a start date.', due: at(-2, 12), done: false } },
    { entityUuid: 'e2', displayName: 'Priya Raman', personMeetingId: 'pm2', followUp: { text: 'Introduce her to the data team for the pilot.', due: at(-6, 12), done: false } },
  ],
  triage: { status: 'completed' },
  ...over,
});

const TRANSCRIPT = [
  '**Others:** The Monday export is the part that worries me. Finance is still doing it by hand.',
  '**You:** That is what the reporting add-on replaces. We could run it alongside for a month.',
  "**Others:** Then let us pilot it in January with Priya's team, before it goes on the contract.",
  '**You:** Works for me. I will put that in the quote as a separate line.',
  '**Others:** Good. Marcus, can you look at the SSO wording before then?',
].join('\n');

const LIST: MeetingListItem[] = [
  { id: 'm1', projectId: 'p1', projectName: 'Acme renewal', title: 'Acme renewal sync', startedAt: at(0, 14, 4), endedAt: at(0, 14, 36), people: [{ name: 'Dana Whitfield', linked: true, entityUuid: 'e1' }, { name: 'Priya Raman', linked: true, entityUuid: 'e2' }, { name: 'Marcus', linked: false }, { name: 'Sam', linked: false }], openCount: 3, writeup: 'ready' },
  { id: 'm2', projectId: 'p2', projectName: 'Northwind launch', title: 'Standup', startedAt: at(0, 9, 30), endedAt: at(0, 9, 44), people: [{ name: 'Leo Marsh', linked: true, entityUuid: 'e4' }, { name: 'Ines Okafor', linked: true, entityUuid: 'e5' }], writeup: 'writing' },
  { id: 'm3', projectId: 'p3', projectName: 'Hiring', title: 'Hiring debrief: data engineer', startedAt: at(1, 16, 15), endedAt: at(1, 16, 56), people: [{ name: 'Ines Okafor', linked: true, entityUuid: 'e5' }], openCount: 1, writeup: 'ready' },
  { id: 'm4', projectId: 'p2', projectName: 'Northwind launch', title: 'Northwind launch checklist', startedAt: at(1, 11), endedAt: at(1, 11, 55), people: [{ name: 'Leo Marsh', linked: true, entityUuid: 'e4' }, { name: 'Tomas Brandt', linked: true, entityUuid: 'e6' }], writeup: 'ready' },
  { id: 'm5', projectId: 'p1', projectName: 'Acme renewal', title: 'Pricing call with Dana', startedAt: at(6, 10), endedAt: at(6, 10, 27), people: [{ name: 'Dana Whitfield', linked: true, entityUuid: 'e1' }], writeup: 'ready' },
  { id: 'm6', projectId: 'p4', projectName: 'Company', title: 'Quarterly review', startedAt: at(8, 15), endedAt: at(8, 16, 8), people: [{ name: 'Priya Raman', linked: true, entityUuid: 'e2' }, { name: 'Leo Marsh', linked: true, entityUuid: 'e4' }, { name: 'A', linked: false }, { name: 'B', linked: false }, { name: 'C', linked: false }, { name: 'D', linked: false }], openCount: 2, writeup: 'ready' },
  { id: 'm7', projectId: 'p2', projectName: 'Northwind launch', title: 'Intro: Tomas Brandt', startedAt: at(9, 13), endedAt: at(9, 13, 22), people: [{ name: 'Tomas Brandt', linked: true, entityUuid: 'e6' }], writeup: 'ready' },
];

/** Patch the client the components call. Reset per screen. */
function patch(m: MeetingDetail | null, list: MeetingListItem[] | 'empty', extra: Record<string, unknown> = {}) {
  Object.assign(api, {
    getMeeting: async () => { if (!m) throw err(404); return m; },
    getMeetingTranscript: async () => ({ transcript: TRANSCRIPT }),
    getMeetingTriage: async () => ({ status: m?.triage?.status ?? 'completed' }),
    listMeetings: async (q: { q?: string }) => {
      if (list === 'empty') return { meetings: [] };
      const needle = (q?.q ?? '').toLowerCase();
      return { meetings: needle ? list.filter(x => x.title.toLowerCase().includes(needle) || x.people?.some(p => p.name.toLowerCase().includes(needle)) || x.projectName?.toLowerCase().includes(needle)) : list };
    },
    updateMeetingSummary: async () => { throw err(409); },
    ...extra,
  });
}

// ── drive: scripted clicks and typing, once the real component has mounted ──
type Step = { wait?: number; click?: string; clickLabel?: string; key?: { key: string; meta?: boolean }; type?: { selector: string; value: string } };
function Drive({ steps, children }: { steps: Step[]; children: ReactNode }) {
  useEffect(() => {
    let cancelled = false;
    (async () => {
      for (const s of steps) {
        if (cancelled) return;
        await new Promise(r => setTimeout(r, s.wait ?? 120));
        if (s.click) [...document.querySelectorAll<HTMLElement>('button, [role="menuitem"]')].find(b => b.textContent?.trim() === s.click)?.click();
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

function Page({ m, steps = [], extra }: { m: MeetingDetail | null; steps?: Step[]; extra?: Record<string, unknown> }) {
  patch(m, LIST, extra);
  return (
    <Shell at="meetings">
      <Drive steps={steps}>
        <div data-surface style={{ flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column' }}><MeetingPage meetingId="m1" onBack={noop} /></div>
      </Drive>
    </Shell>
  );
}

function Library({ list, steps = [] }: { list: MeetingListItem[] | 'empty'; steps?: Step[] }) {
  patch(null, list);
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
          <PersonMeetingsList rows={PERSON_ROWS} firstName="Dana" onFollowUpDone={noop} />
        </div>
      </div>
    </Shell>
  );
}

export interface BuiltScreen { name: string; render: () => JSX.Element }
export const BUILT: Record<string, BuiltScreen> = {
  'u3-page': { name: 'U3 meeting page', render: () => <Page m={meeting()} /> },
  'u3-page-transcript': { name: 'U3 meeting page, transcript open', render: () => <Page m={meeting()} steps={[{ wait: 400, click: 'Transcript32 min, both sides' }]} /> },
  'u3-page-writing': { name: 'U3 meeting page, writing', render: () => <Page m={meeting({ summaryMarkdown: null, triage: { status: 'running' } })} /> },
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
    render: () => <Page m={meeting({ attendees: meeting().attendees!.map(a => (a.id === 'a3' ? { ...a, suggestedName: null, suggestedDetail: null } : a)) })} />,
  },
  'u3-library': { name: 'U3 library', render: () => <Library list={LIST} /> },
  'u3-library-empty': { name: 'U3 library, first run', render: () => <Library list="empty" /> },
  'u3-library-search': {
    name: 'U3 library, search',
    render: () => <Library list={LIST} steps={[{ wait: 400, type: { selector: 'input[type="search"]', value: 'dana' } }, { wait: 700 }]} />,
  },
  'u3-person': { name: 'U3 person page meetings', render: () => <PersonSection /> },
};
