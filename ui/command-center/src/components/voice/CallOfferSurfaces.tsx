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
import { useEffect, useLayoutEffect, useRef, useState, type CSSProperties, type ReactElement, type ReactNode } from 'react';
import { FiMic, FiX } from 'react-icons/fi';
import { CHROME_GEOM } from '../browser/browserChrome';
import { font, shape, space, textSize, type } from '../../styles/tokens';
import { duration } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { DECLINED_LINE, neverDone, neverLabel, offerCaption, type Decision, type Offer } from '../../lib/callDecider';
import { useCallOfferStore } from '../../lib/callOfferStore';
import { Button } from '../common/Button';
import { IconButton } from '../common/IconButton';
import { Tooltip } from '../common/Tooltip';
import { Presence } from '../common/Presence';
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
  /** The Start popover is open: its Start is the one filled accent, so `Take notes` steps back to ghost. */
  startOpen?: boolean;
  onTakeNotes: (anchor: HTMLElement | null) => void;
  onNotThisOne: () => void;
}

/** Strip layout (§4a): glyph, line 1, caption on the same line, spacer, `Take notes`, dismiss. */
export function CallOfferStripBody({ offer, first, startOpen, onTakeNotes, onNotThisOne }: BodyProps) {
  const { colors } = useTheme();
  const take = useRef<HTMLButtonElement>(null);
  return (
    <>
      <FiMic aria-hidden="true" size={12} style={{ color: colors.textMutedOnGlass, flexShrink: 0 }} />
      {/* The live region is the words only: the buttons are not read out each time it changes. */}
      <span role="status" aria-live="polite" style={{ display: 'flex', alignItems: 'baseline', gap: space.md, flex: '1 1 0', minWidth: 0 }}>
        <span style={{ ...type.body, fontWeight: 600, color: colors.text, whiteSpace: 'nowrap', overflow: 'hidden', textOverflow: 'ellipsis', minWidth: 0, flexShrink: 1 }}>{offer.line1}</span>
        <span style={{ fontSize: textSize.caption, color: colors.textMutedOnGlass, whiteSpace: 'nowrap', overflow: 'hidden', textOverflow: 'ellipsis', minWidth: 0, flex: '1 1 0' }}>{offerCaption(offer, first)}</span>
      </span>
      <Button ref={take} colors={colors} variant={startOpen ? 'ghost' : 'primary'} size="small" flashSuccess={false} onClick={() => onTakeNotes(take.current)} style={{ flexShrink: 0 }}>Take notes</Button>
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
      <span role="status" aria-live="polite" style={{ fontSize: textSize.caption, color: colors.textMutedOnGlass, whiteSpace: 'nowrap', overflow: 'hidden', textOverflow: 'ellipsis', minWidth: 0 }}>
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
  const offer = useCallOfferStore(s => (s.decision.surface === 'tab-strip' ? s.decision.offer : null));
  const note = useCallOfferStore(s => (s.decision.receipt?.surface === 'tab-strip' ? s.decision.receipt : null));
  const first = useCallOfferStore(s => s.decision.firstOffer);
  const startOpen = useCallOfferStore(s => s.state.env.startOpen);
  const shown = Boolean(offer || note);
  const { mounted, leaving } = useLeaving(shown);
  // Remember the last content so the row can leave holding what it said.
  const last = useRef<{ offer: Offer | null; note: Receipt | null; first: boolean }>({ offer: null, note: null, first: false });
  if (shown) last.current = { offer, note, first };
  const { offer: o, note: n, first: wasFirst } = last.current;
  const slot = useRef<HTMLDivElement>(null);
  // The offer grows out of the calling tab: its origin is that tab's x (design 4g, rule 1).
  const [originX, setOriginX] = useState<number | null>(null);
  const tabId = (o ?? n?.offer)?.webviewId;
  useLayoutEffect(() => {
    if (!shown || !tabId || !slot.current) return;
    const tab = document.querySelector<HTMLElement>(`[data-tab-webview="${tabId}"]`);
    if (!tab) { setOriginX(null); return; }
    const t = tab.getBoundingClientRect(); const r = slot.current.getBoundingClientRect();
    setOriginX(Math.max(0, t.left + t.width / 2 - r.left));
  }, [shown, tabId]);
  const hidden = { inert: '' } as Record<string, string>;
  const origin = `${originX ?? 24}px center`;
  return (
    <div ref={slot} style={{ position: 'relative' }} data-bookmarks-slot="">
      <div aria-hidden={shown ? true : undefined} {...(shown ? hidden : {})} style={{ opacity: shown ? 0 : 1, transition: `opacity ${duration.exit}ms ease-out` }}>{children}</div>
      {mounted && (o || n) && (
        <div
          data-surface="call-offer" data-surface-kind="tab-strip"
          className={leaving ? 'pa-mtg-fadeout' : 'pa-mtg-fade'}
          style={{
            position: 'absolute', inset: 0, display: 'flex', alignItems: 'center', gap: STRIP_ROW_PAD.gap,
            padding: `${STRIP_ROW_PAD.y}px ${STRIP_ROW_PAD.x}px`, boxSizing: 'border-box',
            borderBottom: `1px solid ${colors.border}`, fontFamily: font.body, minWidth: 0,
          }}
        >
          <MeetingMotionStyles />
          {/* Enter: scale 0.97 to 1 from the calling tab; leave: opacity and scale 0.98. The note swaps by opacity alone. */}
          <div
            key={n ? n.phase : 'offer'}
            className={n ? 'pa-mtg-fade' : leaving ? 'pa-mtg-out' : 'pa-mtg-in'}
            style={{ display: 'flex', alignItems: 'center', gap: STRIP_ROW_PAD.gap, flex: 1, minWidth: 0, '--pa-mtg-origin': origin } as CSSProperties}
          >
            {n ? <CallNoteStripBody note={n} onNever={() => useCallOfferStore.getState().never()} />
              : o && <CallOfferStripBody offer={o} first={wasFirst} startOpen={startOpen} onTakeNotes={a => useCallOfferStore.getState().takeNotes(o, a)} onNotThisOne={() => useCallOfferStore.getState().dismiss(o)} />}
          </div>
        </div>
      )}
    </div>
  );
}

// ── B. The rail block ───────────────────────────────────────────────────────

/** Block layout (§3.3): line 1, caption, then `Take notes` (flex 1) and the dismiss. After a dismiss the same block holds the
 *  note, centred in the height the offer had (`keepHeight`), so nothing around it moves. */
export function CallOfferBlockBody({ offer, first, startOpen, note, keepHeight, onTakeNotes, onNotThisOne, onNever }: Partial<BodyProps> & { offer: Offer; first: boolean; note?: Receipt | null; keepHeight?: number | null; onNever?: () => void }) {
  const { colors } = useTheme();
  const done = note?.phase === 'never';
  const line = (children: ReactNode, st: CSSProperties) => <div style={{ whiteSpace: 'nowrap', overflow: 'hidden', textOverflow: 'ellipsis', ...st }}>{children}</div>;
  if (note) {
    // §4e: the note is caption size in `textMuted`, with the one `bare` button under it.
    return (
      <div style={{ display: 'flex', flexDirection: 'column', justifyContent: 'center', gap: space.md, minWidth: 0, minHeight: keepHeight ?? undefined }}>
        <div role="status" aria-live="polite" style={{ fontSize: textSize.caption, lineHeight: 1.4, color: colors.textMuted }}>{done ? neverDone(note.offer.never) : DECLINED_LINE}</div>
        {!done && (
          <div style={{ display: 'flex' }}>
            <Button colors={colors} variant="bare" size="small" flashSuccess={false} onClick={onNever} style={{ '--pa-btn-fg': colors.accentText, '--pa-btn-pad': '0', minWidth: 0 } as CSSProperties}>{neverLabel(note.offer.never)}</Button>
          </div>
        )}
      </div>
    );
  }
  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: space.md, minWidth: 0 }}>
      <div role="status" aria-live="polite" style={{ display: 'flex', flexDirection: 'column', gap: space.md, minWidth: 0 }}>
        <div style={{ display: 'flex', alignItems: 'center', gap: space.sm, minWidth: 0 }}>
          <FiMic aria-hidden="true" size={12} style={{ color: colors.textMuted, flexShrink: 0 }} />
          {line(offer.line1, { ...type.body, fontWeight: 600, color: colors.text, minWidth: 0 })}
        </div>
        {line(offerCaption(offer, first), { fontSize: textSize.caption, color: colors.textMuted, whiteSpace: 'normal' })}
      </div>
      <div style={{ display: 'flex', alignItems: 'center', gap: space.md }}>
        <Button colors={colors} variant={startOpen ? 'ghost' : 'primary'} size="small" flashSuccess={false} onClick={() => onTakeNotes?.(null)} style={{ flex: 1, justifyContent: 'center' }}>Take notes</Button>
        <Tooltip content="Not this one">
          <IconButton colors={colors} size="small" label="Not this one" flashSuccess={false} onClick={() => onNotThisOne?.()}><FiX size={12} /></IconButton>
        </Tooltip>
      </div>
    </div>
  );
}

/** The block above Record. `open` is the rail's own expanded state: collapsed, the dot takes over. */
export function RailOfferBlock({ open }: { open: boolean }) {
  const { colors } = useTheme();
  const offer = useCallOfferStore(s => (open && s.decision.surface === 'rail-block' ? s.decision.offer : null));
  const note = useCallOfferStore(s => (open && s.decision.receipt?.surface === 'rail-block' ? s.decision.receipt : null));
  const first = useCallOfferStore(s => s.decision.firstOffer);
  const startOpen = useCallOfferStore(s => s.state.env.startOpen);
  const shown = Boolean(offer || note);
  const last = useRef<{ offer: Offer | null; note: Receipt | null; first: boolean }>({ offer: null, note: null, first: false });
  if (shown) last.current = { offer, note, first };
  const { offer: o, note: n, first: wasFirst } = last.current;
  const subject = n ? n.offer : o;
  // The height the offer's body had, so its note keeps the block the same size.
  const bodyRef = useRef<HTMLDivElement>(null);
  const [offerHeight, setOfferHeight] = useState<number | null>(null);
  useLayoutEffect(() => { if (offer && bodyRef.current) setOfferHeight(bodyRef.current.offsetHeight); });
  return (
    <Expand open={shown}>
      <MeetingMotionStyles />
      {subject && (
        <div
          data-surface="call-offer" data-surface-kind="rail-block"
          className={shown ? 'pa-mtg-in' : 'pa-mtg-out'}
          style={{
            margin: `0 ${space.md}px ${space.xs}px`, padding: space.xl, boxSizing: 'border-box',
            background: colors.fillSubtle, border: `1px solid ${colors.border}`, borderRadius: shape.card,
            fontFamily: font.body, '--pa-mtg-origin': 'top left', '--pa-mtg-delay': '120ms',
          } as CSSProperties}
        >
          <div ref={bodyRef} key={n ? n.phase : 'offer'} className="pa-mtg-fade">
            <CallOfferBlockBody
              offer={subject} first={wasFirst} startOpen={startOpen} note={n} keepHeight={offerHeight}
              onTakeNotes={() => o && useCallOfferStore.getState().takeNotes(o, null)} onNotThisOne={() => o && useCallOfferStore.getState().dismiss(o)}
              onNever={() => useCallOfferStore.getState().never()}
            />
          </div>
        </div>
      )}
    </Expand>
  );
}

/** Minimum free height the block needs; below it the dot is used (design §4b). */
export const RAIL_BLOCK_MIN_SPACE = 132;

// ── Small things that come and go: the tab glyph, the rail dot, the calendar line ──────────────
// Rule 6: opacity only, 200 ms in, `exit` out; reduced motion is the Presence primitive's (it mounts and unmounts at once).

/** Holds the last value while `value` is null, so the thing can leave showing what it showed. */
export function useLastValue<T>(value: T | null): T | null {
  const last = useRef<T | null>(value);
  if (value !== null) last.current = value;
  return value ?? last.current;
}

/** Fades `children` in, and out again, as `show` changes. The child must be one element that takes className. */
export function FadePresence({ show, children }: { show: boolean; children: ReactElement }) {
  return <Presence show={show} enterClass="pa-mtg-fade" exitClass="pa-mtg-fadeout">{children}</Presence>;
}
