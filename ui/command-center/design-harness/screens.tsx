/**
 * The mockups. Each is a still of one state in
 * docs/design/MEETINGS_EXPERIENCE_DESIGN_2026-11-18.md, built from the app's
 * tokens and its real Button / IconButton / Chip / Field primitives.
 *
 * `data-surface` marks the surface under review; screenshots.mjs counts the
 * interactive controls inside it and scans its text for words the spec bans.
 * People, companies and emails are invented (example.com).
 */
import type { CSSProperties, ReactNode } from 'react';
import {
  FiCheck, FiChevronDown, FiChevronLeft, FiChevronRight, FiMoreHorizontal, FiPlus, FiX,
} from 'react-icons/fi';
import {
  font, radius, readingLeading, shape, shell, space, tabularNums, textSize, type, z,
} from '../src/styles/tokens';
import { useTheme } from '../src/styles/useTheme';
import { Button } from '../src/components/common/Button';
import { IconButton } from '../src/components/common/IconButton';
import { Chip } from '../src/components/common/Chip';
import { SearchField, Select, TextArea, TextField } from '../src/components/common/Field';
import { useGlass } from '../src/components/common/Glass';
import { Skeleton } from '../src/components/common/Skeleton';
import { ProjectBackdrop, Shell } from './Shell';

const noop = () => {};

// ── Small shared pieces ──────────────────────────────────────────────────────

/** A floating glass surface (D1: the floating layer is the only place glass goes). */
function Floating({ children, style, label }: { children: ReactNode; style: CSSProperties; label: string }) {
  const glass = useGlass('panel');
  return (
    <div data-surface role="group" aria-label={label} style={{
      position: 'absolute', zIndex: z.recorder, ...glass,
      borderRadius: shape.popover, padding: space.xxl, boxSizing: 'border-box',
      display: 'flex', flexDirection: 'column', gap: space.xl, fontFamily: font.body,
      ...style,
    }}>
      {children}
    </div>
  );
}

/** One side of the "hearing both sides" indicator: a name and a short level trace. */
function Side({ name, levels, heard }: { name: string; levels: number[]; heard: boolean }) {
  const { colors } = useTheme();
  return (
    <span style={{ display: 'inline-flex', alignItems: 'center', gap: space.sm }}>
      {/* On glass, secondary text is textMutedOnGlass; textDim fails 4.5:1 there. */}
      <span style={{ fontSize: textSize.micro, color: colors.textMutedOnGlass }}>{name}</span>
      <span aria-hidden style={{ display: 'inline-flex', alignItems: 'center', gap: 2, height: 14 }}>
        {levels.map((v, i) => (
          <span key={i} style={{
            width: 2, height: Math.max(2, Math.round(v * 14)), borderRadius: radius.xxs,
            background: colors.text, opacity: heard ? 0.4 + 0.55 * v : 0.3,
          }} />
        ))}
      </span>
    </span>
  );
}

const YOU = [0.2, 0.5, 0.8, 0.45, 0.3, 0.15, 0.1, 0.25, 0.6, 0.4, 0.2, 0.1];
const THEM = [0.1, 0.15, 0.3, 0.7, 0.95, 0.6, 0.8, 0.5, 0.25, 0.4, 0.75, 0.55];
const FLAT = [0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1];

function RecDot() {
  const { colors } = useTheme();
  return <span aria-hidden style={{ width: 8, height: 8, borderRadius: radius.pill, background: colors.dangerStrong, flexShrink: 0 }} />;
}

/** A box you tick. Stand-in for the checkbox the to-do and follow-up rows use. */
function Tick({ label, done }: { label: string; done?: boolean }) {
  const { colors } = useTheme();
  return (
    <span role="checkbox" aria-checked={Boolean(done)} aria-label={label} tabIndex={0} style={{
      width: 16, height: 16, borderRadius: radius.xs, flexShrink: 0, boxSizing: 'border-box',
      border: `1.5px solid ${done ? colors.accentFill : colors.textDim}`,
      background: done ? colors.accentFill : 'transparent', color: colors.onAccentFill,
      display: 'inline-flex', alignItems: 'center', justifyContent: 'center',
    }}>
      {done && <FiCheck size={11} />}
    </span>
  );
}

function Initials({ name }: { name: string }) {
  const { colors } = useTheme();
  const letters = name.split(' ').map(p => p[0]).slice(0, 2).join('');
  return (
    <span aria-hidden style={{
      width: 18, height: 18, borderRadius: radius.pill, flexShrink: 0,
      background: colors.cyanSoft, color: colors.accentText,
      fontSize: textSize.footnote, fontWeight: 600, display: 'inline-flex', alignItems: 'center', justifyContent: 'center',
    }}>{letters}</span>
  );
}

/**
 * PersonChip — the three things a name on a meeting can be, told apart by
 * shape before colour:
 *   linked     filled pill with the person's initials: the notes are on their page
 *   suggested  dashed outline with a question and a one-tap "Yes": not linked yet
 *   typed      plain outline, muted, no initials: a name only
 */
function PersonChip({ kind, name, suggestion }: { kind: 'linked' | 'suggested' | 'typed'; name: string; suggestion?: string }) {
  const { colors } = useTheme();
  const base: CSSProperties = {
    display: 'inline-flex', alignItems: 'center', gap: space.sm, height: 24, boxSizing: 'border-box',
    borderRadius: radius.pill, fontSize: textSize.caption, fontFamily: font.body, whiteSpace: 'nowrap',
  };
  if (kind === 'linked') {
    return (
      <span role="button" tabIndex={0} aria-label={`${name}, in your contacts. Open their page`} style={{
        ...base, padding: `0 ${space.lg}px 0 3px`, background: colors.fillHover, border: `1px solid ${colors.border}`, color: colors.text,
      }}>
        <Initials name={name} />{name}
      </span>
    );
  }
  if (kind === 'suggested') {
    return (
      <span style={{ ...base, padding: `0 3px 0 ${space.lg}px`, border: `1px dashed ${colors.textDim}`, color: colors.text }}>
        <span>{name}</span>
        <span style={{ color: colors.textMuted }}>Is this {suggestion}?</span>
        <Button colors={colors} size="small" variant="ghostOn" onClick={noop} aria-label={`Yes, ${name} is ${suggestion}`}>Yes</Button>
        <IconButton colors={colors} size="small" label={`No, ${name} is not ${suggestion}`} onClick={noop}><FiX size={12} /></IconButton>
      </span>
    );
  }
  return (
    <span role="button" tabIndex={0} aria-label={`${name}, typed in, not in your contacts`} style={{
      ...base, padding: `0 ${space.lg}px`, border: `1px solid ${colors.border}`, color: colors.textMuted,
    }}>{name}</span>
  );
}

// ── a. Start ─────────────────────────────────────────────────────────────────

function StartPopover({ options }: { options?: boolean }) {
  const { colors } = useTheme();
  const caption: CSSProperties = { fontSize: textSize.micro, lineHeight: 1.45, color: colors.textMuted };
  const fieldLabel: CSSProperties = { display: 'flex', flexDirection: 'column', gap: space.xs, fontSize: textSize.micro, color: colors.textMuted };
  return (
    <Floating label="New meeting" style={{ left: shell.rail.open + space.md, top: options ? 268 : 420, width: 320 }}>
      <div style={{ ...type.heading }}>New meeting</div>
      <label style={fieldLabel}>
        Notes go to
        <Select value="acme" onChange={noop} wrapperStyle={{ display: 'flex', width: '100%' }}>
          <option value="acme">Acme renewal</option>
        </Select>
      </label>
      <Button colors={colors} variant="primary" size="extraLarge" onClick={noop} style={{ width: '100%', justifyContent: 'center' }}>
        Start
      </Button>
      <div style={caption}>
        Listens to both sides on this Mac, and the sound stays here. No bot joins the call. Afterwards the transcript text is sent to your model to write the notes, and that model may be in the cloud. To keep the text here too, choose a model on this Mac in Settings. Let people know you are recording.
      </div>
      <div style={{ display: 'flex', alignItems: 'center' }}>
        <Button colors={colors} variant="bare" size="regular" onClick={noop} aria-expanded={Boolean(options)}
          style={{ '--pa-btn-fg': colors.textMuted, gap: space.xs, marginLeft: -space.sm } as CSSProperties}>
          {options ? <FiChevronDown size={13} /> : <FiChevronRight size={13} />} Options
        </Button>
      </div>
      {options && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: space.xl }}>
          <label style={fieldLabel}>
            Title
            <TextField value="" onChange={noop} placeholder="Meeting, Wed 18 Nov 2:04 PM" />
          </label>
          <div style={fieldLabel}>
            Who is in it
            <div style={{ display: 'flex', flexWrap: 'wrap', gap: space.sm }}>
              <PersonChip kind="linked" name="Dana Whitfield" />
            </div>
            <SearchField value="" onChange={noop} placeholder="Add a person" aria-label="Add a person to this meeting" />
          </div>
          <div style={fieldLabel}>
            Listen to
            <div style={{ display: 'flex', gap: space.sm }}>
              <Chip kind="filter" pressed onClick={noop}>You</Chip>
              <Chip kind="filter" pressed onClick={noop}>The other side</Chip>
            </div>
          </div>
        </div>
      )}
    </Floating>
  );
}

// ── b. In the call ───────────────────────────────────────────────────────────

const NOTES = 'Dana wants 12 months, same price\nreporting add-on: pilot in Jan?\nask Marcus about the SSO clause';

function LiveBody({ hint }: { hint?: boolean }) {
  const { colors } = useTheme();
  return (
    <>
      <div style={{ display: 'flex', alignItems: 'center', gap: space.md }}>
        <RecDot />
        <Button colors={colors} variant="bare" size="regular" onClick={noop} aria-label="Rename meeting: Acme renewal sync"
          style={{ '--pa-btn-weight': 700, marginLeft: -space.sm, minWidth: 0 } as CSSProperties}>
          Acme renewal sync
        </Button>
        <span style={{ flex: 1 }} />
        <span style={{ ...tabularNums, fontSize: textSize.caption, color: colors.textMuted }}>{hint ? '0:24' : '12:04'}</span>
      </div>
      <div role="status" style={{ display: 'flex', alignItems: 'center', gap: space.xxl }}>
        <Side name="You" levels={YOU} heard />
        <Side name="Them" levels={hint ? FLAT : THEM} heard={!hint} />
        <span style={{ flex: 1 }} />
        {!hint && <span style={{ fontSize: textSize.micro, color: colors.textMuted }}>Hearing both sides</span>}
      </div>
      {hint && (
        <div role="status" style={{ fontSize: textSize.caption, lineHeight: 1.45, color: colors.textMuted }}>
          Not hearing the other side yet. This clears as soon as someone speaks.
        </div>
      )}
      <TextArea value={hint ? '' : NOTES} onChange={noop} aria-label="Your notes"
        placeholder="Jot what matters. Your notes shape the write-up."
        style={{ width: '100%', height: 112, resize: 'none', lineHeight: 1.6, fontFamily: font.body }} />
      <div style={{ display: 'flex', alignItems: 'center', gap: space.md }}>
        <Button colors={colors} variant="primary" size="large" onClick={noop}>End meeting</Button>
        <span style={{ flex: 1 }} />
        <IconButton colors={colors} size="large" label="More: pause, people, transcript, microphone" onClick={noop}>
          <FiMoreHorizontal size={16} />
        </IconButton>
      </div>
    </>
  );
}

function LivePanel({ hint }: { hint?: boolean }) {
  return (
    <Floating label="Meeting in progress" style={{ right: space.xxl, bottom: space.xxl, width: 360 }}>
      <LiveBody hint={hint} />
    </Floating>
  );
}

/** The same panel when the chat dock is open: a flat block in the dock's
 *  column (the dock is opaque content, so no glass and no shadow), because
 *  the in-app browser paints over anything that floats. */
function DockedLive() {
  const { colors } = useTheme();
  const bubble = (mine: boolean, text: string) => (
    <div style={{
      alignSelf: mine ? 'flex-end' : 'flex-start', maxWidth: '86%', padding: `${space.md}px ${space.xl}px`, borderRadius: shape.card,
      background: mine ? colors.userBubble : colors.surface, color: mine ? colors.userBubbleText : colors.text,
      fontSize: textSize.body, lineHeight: readingLeading,
    }}>{text}</div>
  );
  return (
    <div style={{ display: 'flex', flex: 1, minHeight: 0 }}>
      <div style={{ flex: 1, minWidth: 0, display: 'flex', flexDirection: 'column' }}><ProjectBackdrop /></div>
      <div style={{ width: 380, flexShrink: 0, display: 'flex', flexDirection: 'column', background: colors.bg, borderLeft: `1px solid ${colors.border}` }}>
        <div style={{ minHeight: 64, boxSizing: 'border-box', padding: `${space.xxl}px`, borderBottom: `1px solid ${colors.border}`, ...type.headline, display: 'flex', alignItems: 'center' }}>Chat</div>
        <div aria-hidden style={{ flex: 1, minHeight: 0, padding: space.xxl, display: 'flex', flexDirection: 'column', gap: space.lg, justifyContent: 'flex-end' }}>
          {bubble(true, 'What did we agree with Dana last week?')}
          {bubble(false, 'On 12 November you agreed to hold the current price if Acme signs for 12 months.')}
        </div>
        <div data-surface role="group" aria-label="Meeting in progress" style={{
          margin: `0 ${space.xl}px ${space.xl}px`, padding: space.xl, borderRadius: shape.card,
          background: colors.surface, border: `1px solid ${colors.border}`,
          display: 'flex', flexDirection: 'column', gap: space.xl,
        }}>
          <LiveBody />
        </div>
        <div aria-hidden style={{ margin: `0 ${space.xl}px ${space.xl}px`, height: 36, borderRadius: shape.card, background: colors.inputBg, border: `1px solid ${colors.border}`, display: 'flex', alignItems: 'center', padding: `0 ${space.xl}px`, fontSize: textSize.body, color: colors.textDim }}>
          Message your agent
        </div>
      </div>
    </div>
  );
}

// ── c. Just after ────────────────────────────────────────────────────────────

function AfterCard({ writing }: { writing?: boolean }) {
  const { colors } = useTheme();
  const label: CSSProperties = { ...type.label, color: colors.textMuted };
  const line: CSSProperties = { fontSize: textSize.body, lineHeight: readingLeading, color: colors.text };
  const todo = (text: string, who: string, due: string) => (
    <div key={text} style={{ display: 'flex', alignItems: 'baseline', gap: space.md, ...line }}>
      <span style={{ flex: 1, minWidth: 0 }}>{text}</span>
      <span style={{ fontSize: textSize.caption, color: colors.textMuted, flexShrink: 0 }}>{who}, {due}</span>
    </div>
  );
  return (
    <Floating label={writing ? 'Writing your notes' : 'Notes are ready'} style={{ right: space.xxl, bottom: space.xxl, width: 360 }}>
      <div style={{ display: 'flex', alignItems: 'baseline', gap: space.md }}>
        <span style={{ ...type.headline, flex: 1, minWidth: 0 }}>Acme renewal sync</span>
        <span style={{ ...tabularNums, fontSize: textSize.caption, color: colors.textMuted }}>32 min</span>
      </div>
      {writing ? (
        <>
          <div role="status" style={{ fontSize: textSize.body, color: colors.text }}>Writing your notes…</div>
          {/* .pa-skeleton defaults to white-alpha fills, invisible on the light theme: hand it the theme's own. */}
          <div aria-hidden style={{ display: 'flex', flexDirection: 'column', gap: space.md, '--pa-skel-base': colors.fillHover, '--pa-skel-shine': colors.fillActive } as CSSProperties}>
            <Skeleton width="34%" height={10} />
            <Skeleton width="92%" height={10} />
            <Skeleton width="78%" height={10} />
            <Skeleton width="28%" height={10} style={{ marginTop: space.sm }} />
            <Skeleton width="86%" height={10} />
            <Skeleton width="64%" height={10} />
          </div>
          <div style={{ fontSize: textSize.micro, lineHeight: 1.45, color: colors.textMuted }}>
            The recording and your notes are saved. This usually takes under a minute, and you can carry on.
          </div>
          <div style={{ display: 'flex', alignItems: 'center', gap: space.md }}>
            <Button colors={colors} variant="ghost" size="large" onClick={noop}>Open meeting</Button>
          </div>
        </>
      ) : (
        <>
          <div style={{ display: 'flex', flexDirection: 'column', gap: space.xs }}>
            <div style={label}>Decided</div>
            <div style={line}>Renew for 12 months at the current price.</div>
            <div style={line}>Pilot the reporting add-on in January.</div>
          </div>
          <div style={{ display: 'flex', flexDirection: 'column', gap: space.xs }}>
            <div style={label}>To do</div>
            {todo('Send the revised quote', 'You', 'Fri')}
            {todo('Share seat usage numbers', 'Dana', 'Mon')}
            {todo('Check the SSO clause', 'Marcus', 'no date')}
            <div style={{ fontSize: textSize.caption, color: colors.textMuted }}>and 1 more, plus 2 follow-ups</div>
          </div>
          <div style={{ display: 'flex', alignItems: 'center', gap: space.md }}>
            <Button colors={colors} variant="primary" size="large" onClick={noop}>Open notes</Button>
            <span style={{ flex: 1 }} />
            <Button colors={colors} variant="bare" size="regular" onClick={noop} style={{ '--pa-btn-fg': colors.textMuted } as CSSProperties}>Dismiss</Button>
          </div>
        </>
      )}
    </Floating>
  );
}

// ── d. The meeting page ──────────────────────────────────────────────────────

function Heading({ children, aside }: { children: ReactNode; aside?: ReactNode }) {
  const { colors } = useTheme();
  return (
    <div style={{ display: 'flex', alignItems: 'baseline', gap: space.md, marginBottom: space.md }}>
      <h3 style={{ ...type.heading, margin: 0, color: colors.text }}>{children}</h3>
      {aside}
    </div>
  );
}

/** A summary line. When the line has a known moment, the time sits in the
 *  right gutter and opens the transcript at that moment. */
function Point({ children, at, current }: { children: ReactNode; at?: string; current?: boolean }) {
  const { colors } = useTheme();
  return (
    <li style={{ display: 'flex', alignItems: 'baseline', gap: space.lg, marginBottom: space.md, listStyle: 'none' }}>
      <span aria-hidden style={{ width: 5, height: 5, borderRadius: radius.pill, background: colors.textDim, flexShrink: 0, transform: 'translateY(-3px)' }} />
      <span style={{ flex: 1, minWidth: 0, fontSize: textSize.heading, lineHeight: readingLeading, color: colors.text }}>{children}</span>
      <span style={{ width: 44, flexShrink: 0, textAlign: 'right' }}>
        {at && (
          <Button colors={colors} variant="bare" size="small" onClick={noop} aria-label={`Open the transcript at ${at}`}
            style={{ '--pa-btn-fg': current ? colors.accentText : colors.textDim, '--pa-btn-fg-hover': colors.accentText, '--pa-btn-pad': '0 4px', ...tabularNums } as CSSProperties}>
            {at}
          </Button>
        )}
      </span>
    </li>
  );
}

function TodoRow({ text, who, due, agent, sent }: { text: string; who: string; due: string; agent?: boolean; sent?: boolean }) {
  const { colors } = useTheme();
  return (
    <div style={{ display: 'flex', alignItems: 'flex-start', gap: space.lg, padding: `${space.md}px 0`, borderTop: `1px solid ${colors.border}` }}>
      <span style={{ paddingTop: 1 }}><Tick label={`Done: ${text}`} /></span>
      <div style={{ flex: 1, minWidth: 0 }}>
        <div style={{ fontSize: textSize.body, lineHeight: 1.4, color: colors.text }}>{text}</div>
        <div style={{ fontSize: textSize.caption, color: colors.textMuted, marginTop: space.xxs, display: 'flex', gap: space.md, alignItems: 'center', flexWrap: 'wrap' }}>
          <span>{who}</span><span>{due}</span>
          {sent && <Chip kind="state" tone="accent" quiet>With your agent</Chip>}
        </div>
        {agent && (
          <div style={{ marginTop: space.md }}>
            <Button colors={colors} variant="ghost" size="small" onClick={noop}>Send to agent</Button>
          </div>
        )}
      </div>
    </div>
  );
}

function FollowUpRow({ who, text, due }: { who: string; text: string; due: string }) {
  const { colors } = useTheme();
  return (
    <div style={{ display: 'flex', alignItems: 'flex-start', gap: space.lg, padding: `${space.md}px 0`, borderTop: `1px solid ${colors.border}` }}>
      <span style={{ paddingTop: 1 }}><Tick label={`Done: follow up with ${who}`} /></span>
      <div style={{ flex: 1, minWidth: 0 }}>
        <div style={{ fontSize: textSize.body, lineHeight: 1.4, color: colors.text }}><span style={{ fontWeight: 600 }}>{who}</span></div>
        <div style={{ fontSize: textSize.body, lineHeight: 1.4, color: colors.text }}>{text}</div>
        <div style={{ fontSize: textSize.caption, color: colors.textMuted, marginTop: space.xxs }}>{due}</div>
      </div>
    </div>
  );
}

function Tucked({ label, meta }: { label: string; meta: string }) {
  const { colors } = useTheme();
  return (
    <button type="button" className="pa-btn pa-btn--row" aria-expanded={false} style={{
      appearance: 'none', background: 'transparent', border: 0, borderTop: `1px solid ${colors.border}`, borderRadius: 0,
      width: '100%', padding: `${space.xl}px 0`, display: 'flex', alignItems: 'center', justifyContent: 'flex-start', gap: space.md, cursor: 'pointer',
      font: 'inherit', fontFamily: font.body, fontSize: textSize.body, color: colors.text, textAlign: 'left',
    }}>
      <FiChevronRight size={13} style={{ color: colors.textDim, flexShrink: 0 }} />
      <span style={{ fontWeight: 600 }}>{label}</span>
      <span style={{ color: colors.textMuted, fontSize: textSize.caption }}>{meta}</span>
    </button>
  );
}

const LINES: Array<[string, 'You' | 'Them', string, boolean?]> = [
  ['18:21', 'Them', 'The Monday export is the part that worries me. Finance is still doing it by hand.'],
  ['18:40', 'You', 'That is what the reporting add-on replaces. We could run it alongside for a month.'],
  ['19:05', 'Them', 'Then let us pilot it in January with Priya’s team, before it goes on the contract.', true],
  ['19:19', 'You', 'Works for me. I will put that in the quote as a separate line.'],
  ['19:33', 'Them', 'Good. Marcus, can you look at the SSO wording before then?'],
];

/** The transcript, opened from a summary line: it takes the side column's
 *  place, scrolled to that moment, with the line it came from marked. */
function TranscriptDrawer() {
  const { colors } = useTheme();
  return (
    <aside aria-label="Transcript" style={{ minWidth: 0 }}>
      <div style={{ display: 'flex', alignItems: 'center', gap: space.md, marginBottom: space.md }}>
        <h3 style={{ ...type.heading, margin: 0, flex: 1 }}>Transcript</h3>
        <IconButton colors={colors} size="regular" label="Close transcript" onClick={noop}><FiX size={14} /></IconButton>
      </div>
      <SearchField value="" onChange={noop} placeholder="Find in this meeting" aria-label="Find in this meeting" style={{ width: '100%' }} />
      <div style={{ marginTop: space.xl, display: 'flex', flexDirection: 'column' }}>
        {LINES.map(([at, who, text, hit]) => (
          <div key={at} style={{
            display: 'flex', gap: space.lg, padding: `${space.md}px ${space.md}px`, margin: `0 -${space.md}px`, borderRadius: radius.sm,
            background: hit ? colors.cyanSoft : 'transparent',
          }}>
            <span style={{ ...tabularNums, width: 36, flexShrink: 0, fontSize: textSize.caption, color: colors.textDim, paddingTop: 2 }}>{at}</span>
            <span style={{ fontSize: textSize.body, lineHeight: readingLeading, color: colors.text }}>
              <span style={{ fontWeight: 600 }}>{who}</span>{' '}{text}
            </span>
          </div>
        ))}
      </div>
    </aside>
  );
}

function MeetingPage({ transcript }: { transcript?: boolean }) {
  const { colors } = useTheme();
  return (
    <div data-surface style={{ display: 'flex', flexDirection: 'column', flex: 1, minHeight: 0, background: colors.bg }}>
      <div style={{ display: 'flex', alignItems: 'center', gap: space.md, padding: `${space.xxl}px ${space.huge}px`, minHeight: 64, boxSizing: 'border-box', borderBottom: `1px solid ${colors.border}` }}>
        <Button colors={colors} variant="bare" size="regular" onClick={noop} style={{ '--pa-btn-fg': colors.textMuted, gap: space.xs, marginLeft: -space.sm } as CSSProperties}>
          <FiChevronLeft size={14} /> Meetings
        </Button>
        <span style={{ flex: 1 }} />
        <Button colors={colors} variant="ghost" size="regular" onClick={noop}>Write again</Button>
        <IconButton colors={colors} size="regular" label="More: edit, copy, rename, delete" onClick={noop}><FiMoreHorizontal size={14} /></IconButton>
      </div>
      <div style={{ flex: 1, minHeight: 0, overflow: 'hidden', padding: `${space.huge}px ${space.huge}px ${space.huge}px` }}>
        <div style={{ maxWidth: 968, margin: '0 auto', display: 'grid', gridTemplateColumns: 'minmax(0, 1fr) 300px', columnGap: 48, alignItems: 'start' }}>
          <div style={{ gridColumn: '1 / span 2', marginBottom: space.huge }}>
            <h1 style={{ ...type.display, margin: 0 }}>Acme renewal sync</h1>
            <div style={{ display: 'flex', gap: space.xxl, fontSize: textSize.body, color: colors.textMuted, marginTop: space.sm }}>
              <span>Today, 2:04 PM</span><span>32 min</span><span>Acme renewal</span>
            </div>
            <div style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: space.md, marginTop: space.xl }}>
              <PersonChip kind="linked" name="Dana Whitfield" />
              <PersonChip kind="linked" name="Priya Raman" />
              <PersonChip kind="suggested" name="Marcus" suggestion="Marcus Lee" />
              <PersonChip kind="typed" name="Sam" />
              <IconButton colors={colors} size="regular" label="Add a person" onClick={noop}><FiPlus size={14} /></IconButton>
            </div>
          </div>

          <article style={{ minWidth: 0 }}>
            <Heading>Decided</Heading>
            <ul style={{ margin: `0 0 ${space.huge}px`, padding: 0 }}>
              <Point at="12:40">Renew for 12 months at the current price. Dana will not go to 24 without a price hold.</Point>
              <Point at="19:05" current={transcript}>Pilot the reporting add-on in January with Priya’s team before it goes on the contract.</Point>
            </ul>
            <Heading>What was discussed</Heading>
            <ul style={{ margin: `0 0 ${space.huge}px`, padding: 0 }}>
              <Point at="04:12">Seat usage is down about a fifth since the summer. Dana wants the numbers before she signs.</Point>
              <Point at="16:30">The reporting gap is the real risk: finance still exports to spreadsheets every Monday.</Point>
              <Point at="24:48">Procurement needs the SSO clause checked. Marcus thinks the current wording is out of date.</Point>
              <Point>Everyone would rather close before the holidays than carry it into January.</Point>
            </ul>
            <div style={{ fontSize: textSize.caption, color: colors.textMuted, marginBottom: space.xl }}>
              Written by your cloud model from the transcript and your notes.
            </div>
            <Tucked label="Your notes" meta="3 lines" />
            <Tucked label="Transcript" meta="32 min, both sides" />
          </article>

          {transcript ? <TranscriptDrawer /> : (
            <aside style={{ minWidth: 0 }}>
              <Heading>To-dos</Heading>
              <div style={{ marginBottom: space.huge, borderBottom: `1px solid ${colors.border}` }}>
                <TodoRow text="Send the revised 12-month quote" who="You" due="Fri 20 Nov" agent />
                <TodoRow text="Share seat usage for the last two quarters" who="Dana Whitfield" due="Mon 23 Nov" />
                <TodoRow text="Check the SSO clause against the current policy" who="Marcus" due="No date" />
              </div>
              <Heading>Follow-ups</Heading>
              <div style={{ borderBottom: `1px solid ${colors.border}` }}>
                <FollowUpRow who="Dana Whitfield" text="Send the quote and confirm a start date." due="Fri 20 Nov" />
                <FollowUpRow who="Priya Raman" text="Introduce her to the data team for the pilot." due="Next week" />
              </div>
            </aside>
          )}
        </div>
      </div>
    </div>
  );
}

// ── e. The library ───────────────────────────────────────────────────────────

interface Row { title: string; people: string; project: string; when: string; mins: string; open?: string; writing?: boolean }

const TODAY: Row[] = [
  { title: 'Acme renewal sync', people: 'Dana Whitfield, Priya Raman and 2 others', project: 'Acme renewal', when: '2:04 PM', mins: '32 min', open: '3 to do' },
  { title: 'Standup', people: 'Leo Marsh, Ines Okafor', project: 'Northwind launch', when: '9:30 AM', mins: '14 min', writing: true },
];
const YESTERDAY: Row[] = [
  { title: 'Hiring debrief: data engineer', people: 'Ines Okafor', project: 'Hiring', when: '4:15 PM', mins: '41 min', open: '1 to do' },
  { title: 'Northwind launch checklist', people: 'Leo Marsh, Tomas Brandt', project: 'Northwind launch', when: '11:00 AM', mins: '55 min' },
];
const LAST_WEEK: Row[] = [
  { title: 'Pricing call with Dana', people: 'Dana Whitfield', project: 'Acme renewal', when: 'Thu 12 Nov', mins: '27 min' },
  { title: 'Quarterly review', people: 'Priya Raman, Leo Marsh and 4 others', project: 'Company', when: 'Tue 10 Nov', mins: '1 hr 8 min', open: '2 to do' },
  { title: 'Intro: Tomas Brandt', people: 'Tomas Brandt', project: 'Northwind launch', when: 'Mon 9 Nov', mins: '22 min' },
];

function MeetingRow({ r, first }: { r: Row; first: boolean }) {
  const { colors } = useTheme();
  return (
    <div role="link" tabIndex={0} aria-label={`${r.title}, ${r.when}`} className="pa-row" data-interactive="true" style={{
      display: 'flex', alignItems: 'center', gap: space.xxl, padding: `${space.lg}px ${space.xl}px`,
      borderTop: first ? 'none' : `1px solid ${colors.border}`, margin: `0 -${space.xl}px`, borderRadius: 0,
    }}>
      <div style={{ flex: 1, minWidth: 0 }}>
        <div style={{ fontSize: textSize.body, fontWeight: 600, color: colors.text, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{r.title}</div>
        <div style={{ fontSize: textSize.caption, color: colors.textMuted, marginTop: space.xxs, display: 'flex', gap: space.xl }}>
          <span>{r.people}</span><span style={{ color: colors.textDim }}>{r.project}</span>
        </div>
      </div>
      {r.writing && <Chip kind="state" tone="accent" quiet>Writing notes</Chip>}
      {r.open && <span style={{ fontSize: textSize.caption, color: colors.text, flexShrink: 0 }}>{r.open}</span>}
      <div style={{ width: 132, textAlign: 'right', flexShrink: 0, ...tabularNums }}>
        <div style={{ fontSize: textSize.caption, color: colors.text }}>{r.when}</div>
        <div style={{ fontSize: textSize.caption, color: colors.textDim, marginTop: space.xxs }}>{r.mins}</div>
      </div>
    </div>
  );
}

function Group({ label, rows }: { label: string; rows: Row[] }) {
  const { colors } = useTheme();
  return (
    <section style={{ marginBottom: space.huge }}>
      <div style={{ ...type.label, color: colors.textMuted, marginBottom: space.sm }}>{label}</div>
      {rows.map((r, i) => <MeetingRow key={r.title} r={r} first={i === 0} />)}
    </section>
  );
}

function Library({ empty }: { empty?: boolean }) {
  const { colors } = useTheme();
  return (
    <div data-surface style={{ display: 'flex', flexDirection: 'column', flex: 1, minHeight: 0, background: colors.bg }}>
      <div style={{ display: 'flex', alignItems: 'center', gap: space.xl, padding: `${space.xxl}px ${space.huge}px`, minHeight: 64, boxSizing: 'border-box', borderBottom: `1px solid ${colors.border}` }}>
        <div style={{ flex: 1, minWidth: 0 }}>
          <div style={{ ...type.title }}>Meetings</div>
        </div>
        {!empty && (
          <SearchField value="" onChange={noop} placeholder="Search by person, project or words said" aria-label="Search meetings" style={{ width: 300 }} />
        )}
        <Button colors={colors} variant="primary" size="large" onClick={noop}>New meeting</Button>
      </div>
      {empty ? (
        <div style={{ flex: 1, display: 'flex', alignItems: 'center', justifyContent: 'center' }}>
          <div style={{ maxWidth: 420 }}>
            <div style={{ ...type.title2, fontWeight: 600, color: colors.text }}>No meetings yet</div>
            <div style={{ fontSize: textSize.body, lineHeight: readingLeading, color: colors.textMuted, marginTop: space.md }}>
              Start one before your next call. Permagent listens on this Mac, no bot joins, and the notes, to-dos and follow-ups land here when you finish.
            </div>
          </div>
        </div>
      ) : (
        <div style={{ flex: 1, minHeight: 0, overflow: 'hidden', padding: `${space.huge}px ${space.huge}px 0` }}>
          <div style={{ maxWidth: 820, margin: '0 auto' }}>
            <Group label="Today" rows={TODAY} />
            <Group label="Yesterday" rows={YESTERDAY} />
            <Group label="Last week" rows={LAST_WEEK} />
          </div>
        </div>
      )}
    </div>
  );
}

// ── The catalogue ────────────────────────────────────────────────────────────

export interface Screen { name: string; render: () => JSX.Element }

export const SCREENS: Record<string, Screen> = {
  start: {
    name: 'a. Start',
    render: () => <Shell at="record" overlay={<StartPopover />}><ProjectBackdrop /></Shell>,
  },
  'start-options': {
    name: 'a. Start, options open',
    render: () => <Shell at="record" overlay={<StartPopover options />}><ProjectBackdrop /></Shell>,
  },
  live: {
    name: 'b. In the call, resting',
    render: () => <Shell at="projects" recording="12:04" overlay={<LivePanel />}><ProjectBackdrop /></Shell>,
  },
  'live-hint': {
    name: 'b. In the call, not hearing the other side yet',
    render: () => <Shell at="projects" recording="0:24" overlay={<LivePanel hint />}><ProjectBackdrop /></Shell>,
  },
  'live-docked': {
    name: 'b. In the call, docked beside chat',
    render: () => <Shell at="projects" recording="12:04"><DockedLive /></Shell>,
  },
  'after-writing': {
    name: 'c. Just after, writing',
    render: () => <Shell at="projects" overlay={<AfterCard writing />}><ProjectBackdrop /></Shell>,
  },
  after: {
    name: 'c. Just after, notes ready',
    render: () => <Shell at="projects" overlay={<AfterCard />}><ProjectBackdrop /></Shell>,
  },
  page: {
    name: 'd. Meeting page',
    render: () => <Shell at="meetings"><MeetingPage /></Shell>,
  },
  'page-transcript': {
    name: 'd. Meeting page, transcript opened from a line',
    render: () => <Shell at="meetings"><MeetingPage transcript /></Shell>,
  },
  library: {
    name: 'e. Library',
    render: () => <Shell at="meetings"><Library /></Shell>,
  },
  'library-empty': {
    name: 'e. Library, first run',
    render: () => <Shell at="meetings"><Library empty /></Shell>,
  },
};
