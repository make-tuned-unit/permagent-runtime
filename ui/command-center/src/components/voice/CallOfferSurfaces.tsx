/**
 * The call offer's surfaces (design docs/design/MEETINGS_CALL_DETECTION_DESIGN_2026-11-18.md §4):
 *
 *   A. `BookmarksSlot`   the Browser's bookmarks row, with the offer laid over it at exactly its height
 *   B. `RailOfferBlock`  a block above the rail's Record row (the rail's flex spacer gives it room)
 *   B'. the rail dot, drawn by MeetingRecorder from `useCallDecision()`
 *
 * One Decider decides which one shows (`callDecider.pickSurface`); these only draw what the
 * store's decision says. An offer has two controls: `Take notes` (the one filled button) and a
 * dismiss. The note after a dismiss has one `bare` button. Nothing here starts a recording:
 * `Take notes` asks the recorder's container to open Start, pre-filled.
 *
 * Words are fixed by the design (§2): "Not recording yet", "Not this one", "Never for ...". No red,
 * nothing pulses, nothing takes focus.
 */
import { useEffect, useRef, useState, type CSSProperties, type ReactNode } from 'react';
import { FiMic, FiX } from 'react-icons/fi';
import { CHROME_GEOM } from '../browser/browserChrome';
import { font, shape, space, textSize, type } from '../../styles/tokens';
import { duration } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { DECLINED_LINE, neverDone, neverLabel, offerCaption, type Decision, type Offer } from '../../lib/callDecider';
import { useCallDecision, useCallOfferStore } from '../../lib/callOfferStore';
import { Button } from '../common/Button';
import { IconButton } from '../common/IconButton';
import { Tooltip } from '../common/Tooltip';
import { Expand, MeetingMotionStyles } from './meetingMotion';

type Receipt = NonNullable<Decision['receipt']>;

/** Mounted while `open`, and for the exit fade after it. */
function useLeaving(open: boolean): { mounted: boolean; leaving: boolean } {
  const { reduceMotion } = useTheme();
  const [mounted, setMounted] = useState(open);
  useEffect(() => {
    if (open) { setMounted(true); return; }
    if (reduceMotion) { setMounted(false); return; }
    const t = setTimeout(() => setMounted(false), duration.exit);
    return () => clearTimeout(t);
  }, [open, reduceMotion]);
  return { mounted: open || mounted, leaving: !open };
}

/** The offer's words, as the one string a screen reader hears when it appears. */
export function offerAnnouncement(o: Offer, first: boolean): string { return `${o.line1}. ${offerCaption(o, first)}`; }

// ── The pieces both surfaces share ───────────────────────────────────────────

interface BodyProps {
  offer: Offer;
  first: boolean;
  onTakeNotes: (anchor: HTMLElement | null) => void;
  onNotThisOne: () => void;
}

/** Strip layout (§4a): glyph, line 1, caption on the same line, spacer, `Take notes`, dismiss. */
export function CallOfferStripBody({ offer, first, onTakeNotes, onNotThisOne }: BodyProps) {
  const { colors } = useTheme();
  const take = useRef<HTMLButtonElement>(null);
  return (
    <>
      <FiMic aria-hidden="true" size={12} style={{ color: colors.textMutedOnGlass, flexShrink: 0 }} />
      <span style={{ ...type.body, fontWeight: 600, color: colors.text, whiteSpace: 'nowrap', overflow: 'hidden', textOverflow: 'ellipsis', minWidth: 0, flexShrink: 1 }}>{offer.line1}</span>
      <span style={{ fontSize: textSize.caption, color: colors.textMutedOnGlass, whiteSpace: 'nowrap', overflow: 'hidden', textOverflow: 'ellipsis', minWidth: 0, flex: '1 1 0' }}>{offerCaption(offer, first)}</span>
      <Button ref={take} colors={colors} variant="primary" size="small" flashSuccess={false} onClick={() => onTakeNotes(take.current)} style={{ flexShrink: 0 }}>Take notes</Button>
      <Tooltip content="Not this one">
        <IconButton colors={colors} size="small" label="Not this one" flashSuccess={false} onClick={onNotThisOne}><FiX size={12} /></IconButton>
      </Tooltip>
    </>
  );
}

/** The note after a dismiss (§3.9), on the strip: one line and one `bare` button. */
export function CallNoteStripBody({ note, onNever }: { note: Receipt; onNever: () => void }) {
  const { colors } = useTheme();
  const done = note.phase === 'never';
  return (
    <>
      <span style={{ fontSize: textSize.caption, color: colors.textMutedOnGlass, whiteSpace: 'nowrap', overflow: 'hidden', textOverflow: 'ellipsis', minWidth: 0 }}>
        {done ? neverDone(note.offer.never) : DECLINED_LINE}
      </span>
      <span style={{ flex: 1 }} />
      {!done && <Button colors={colors} variant="bare" size="small" flashSuccess={false} onClick={onNever} style={{ '--pa-btn-fg': colors.accentText, flexShrink: 0 } as CSSProperties}>{neverLabel(note.offer.never)}</Button>}
    </>
  );
}

// ── A. The browser's bookmarks slot ─────────────────────────────────────────

/** The row the offer takes over: the bookmarks row's own padding around one 20px control. */
export const STRIP_ROW_PAD = { y: CHROME_GEOM.bookmarksPadY, x: CHROME_GEOM.bookmarksPadX, gap: space.md } as const;

/**
 * Wraps the bookmarks row. While the offer (or its note) is on the strip the bookmarks row stays
 * mounted, invisible and inert, and keeps setting the row's height; the offer lies over it, so the
 * call's rectangle cannot move by a pixel (design principle 4).
 */
export function BookmarksSlot({ children }: { children: ReactNode }) {
  const { colors } = useTheme();
  const decision = useCallDecision();
  const act = useCallOfferStore();
  const offer = decision.surface === 'tab-strip' ? decision.offer : null;
  const note = decision.receipt?.surface === 'tab-strip' ? decision.receipt : null;
  const shown = Boolean(offer || note);
  const { mounted, leaving } = useLeaving(shown);
  // Remember the last content so the row can fade out holding what it said.
  const last = useRef<{ offer: Offer | null; note: Receipt | null; first: boolean }>({ offer: null, note: null, first: false });
  if (shown) last.current = { offer, note, first: decision.firstOffer };
  const { offer: o, note: n, first } = last.current;
  const hidden = { inert: '' } as Record<string, string>;
  return (
    <div style={{ position: 'relative' }} data-bookmarks-slot="">
      <div aria-hidden={shown ? true : undefined} {...(shown ? hidden : {})} style={{ opacity: shown ? 0 : 1, transition: `opacity ${duration.exit}ms ease-out` }}>{children}</div>
      {mounted && (o || n) && (
        <div
          data-surface="call-offer" data-surface-kind="tab-strip"
          role="status" aria-live="polite"
          className={leaving ? 'pa-mtg-fadeout' : 'pa-mtg-fade'}
          style={{
            position: 'absolute', inset: 0, display: 'flex', alignItems: 'center', gap: STRIP_ROW_PAD.gap,
            padding: `${STRIP_ROW_PAD.y}px ${STRIP_ROW_PAD.x}px`, boxSizing: 'border-box',
            borderBottom: `1px solid ${colors.border}`, fontFamily: font.body, minWidth: 0,
          }}
        >
          <MeetingMotionStyles />
          <div key={n ? n.phase : 'offer'} className="pa-mtg-fade" style={{ display: 'flex', alignItems: 'center', gap: STRIP_ROW_PAD.gap, flex: 1, minWidth: 0, '--pa-mtg-origin': 'left center' } as CSSProperties}>
            {n ? <CallNoteStripBody note={n} onNever={act.never} />
              : o && <CallOfferStripBody offer={o} first={first} onTakeNotes={a => act.takeNotes(o, a)} onNotThisOne={() => act.dismiss(o)} />}
          </div>
        </div>
      )}
    </div>
  );
}

// ── B. The rail block ───────────────────────────────────────────────────────

/** Block layout (§3.3): line 1, caption, then `Take notes` (flex 1) and the dismiss. */
export function CallOfferBlockBody({ offer, first, note, onTakeNotes, onNotThisOne, onNever }: Partial<BodyProps> & { offer: Offer; first: boolean; note?: Receipt | null; onNever?: () => void }) {
  const { colors } = useTheme();
  const done = note?.phase === 'never';
  const line = (children: ReactNode, s: CSSProperties) => <div style={{ whiteSpace: 'nowrap', overflow: 'hidden', textOverflow: 'ellipsis', ...s }}>{children}</div>;
  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: space.md, minWidth: 0 }}>
      {note ? (
        <>
          {line(done ? neverDone(note.offer.never) : DECLINED_LINE, { ...type.body, fontWeight: 600, color: colors.text })}
          {/* The block keeps its size: the second line holds the one button, or a blank of the same height. */}
          <div style={{ minHeight: 20, display: 'flex', alignItems: 'center' }}>
            {!done && <Button colors={colors} variant="bare" size="small" flashSuccess={false} onClick={onNever} style={{ '--pa-btn-fg': colors.accentText, '--pa-btn-pad': '0', minWidth: 0 } as CSSProperties}>{neverLabel(note.offer.never)}</Button>}
          </div>
          <div aria-hidden style={{ height: 20 }} />
        </>
      ) : (
        <>
          <div style={{ display: 'flex', alignItems: 'center', gap: space.sm, minWidth: 0 }}>
            <FiMic aria-hidden="true" size={12} style={{ color: colors.textMuted, flexShrink: 0 }} />
            {line(offer.line1, { ...type.body, fontWeight: 600, color: colors.text, minWidth: 0 })}
          </div>
          {line(offerCaption(offer, first), { fontSize: textSize.caption, color: colors.textMuted, whiteSpace: 'normal' })}
          <div style={{ display: 'flex', alignItems: 'center', gap: space.md }}>
            <Button colors={colors} variant="primary" size="small" flashSuccess={false} onClick={() => onTakeNotes?.(null)} style={{ flex: 1, justifyContent: 'center' }}>Take notes</Button>
            <Tooltip content="Not this one">
              <IconButton colors={colors} size="small" label="Not this one" flashSuccess={false} onClick={() => onNotThisOne?.()}><FiX size={12} /></IconButton>
            </Tooltip>
          </div>
        </>
      )}
    </div>
  );
}

/** The block above Record. `open` is the rail's own expanded state: collapsed, the dot takes over. */
export function RailOfferBlock({ open }: { open: boolean }) {
  const { colors } = useTheme();
  const decision = useCallDecision();
  const act = useCallOfferStore();
  const offer = open && decision.surface === 'rail-block' ? decision.offer : null;
  const note = open && decision.receipt?.surface === 'rail-block' ? decision.receipt : null;
  const shown = Boolean(offer || note);
  const last = useRef<{ offer: Offer | null; note: Receipt | null; first: boolean }>({ offer: null, note: null, first: false });
  if (shown) last.current = { offer, note, first: decision.firstOffer };
  const { offer: o, note: n, first } = last.current;
  const body = n ?? null;
  const subject = n ? n.offer : o;
  return (
    <Expand open={shown}>
      <MeetingMotionStyles />
      {subject && (
        <div
          data-surface="call-offer" data-surface-kind="rail-block"
          role="status" aria-live="polite"
          className="pa-mtg-in"
          style={{
            margin: `0 ${space.md}px ${space.xs}px`, padding: space.xl, boxSizing: 'border-box',
            background: colors.fillSubtle, border: `1px solid ${colors.border}`, borderRadius: shape.card,
            fontFamily: font.body, '--pa-mtg-origin': 'top left', '--pa-mtg-delay': '120ms',
          } as CSSProperties}
        >
          <div key={body ? body.phase : 'offer'} className="pa-mtg-fade">
            <CallOfferBlockBody
              offer={subject} first={first} note={body}
              onTakeNotes={() => o && act.takeNotes(o, null)} onNotThisOne={() => o && act.dismiss(o)} onNever={act.never}
            />
          </div>
        </div>
      )}
    </Expand>
  );
}

/** Minimum free height the block needs; below it the dot is used (design §4b). */
export const RAIL_BLOCK_MIN_SPACE = 132;
