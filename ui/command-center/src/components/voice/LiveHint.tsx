/**
 * LiveHint — the one muted line under the indicator (spec §4b hint table).
 * At most one at a time; a hint that needs the owner carries a warning glyph
 * (never colour alone) and at most one `bare` button. It replaces the label,
 * fades in over `duration.base`, and is never red. Props only.
 */
import { useEffect, useState } from 'react';
import { FiAlertCircle } from 'react-icons/fi';
import { duration, ease, font, space, tabularNums, textSize } from '../../styles/tokens';
import { CALL_OVER_LINE, countdownLine } from '../../lib/callDecider';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { warningSentence } from './meetingFailureCopy';

export type HintCode =
  | 'no-system-audio' | 'no-mic' | 'save-failing' | 'mic-switched' | 'mic-gone' | 'gap'
  | 'far-silent' | 'near-silent' | 'other-side-lost' | 'pause-resume-failed' | 'stop-unconfirmed'
  | 'audio-not-saved' | 'transcription-unavailable' | 'falling-behind' | 'end-failed'
  // Call detection (design 4d): plain muted text, never an alert.
  | 'tab-closed' | 'call-over';

export interface LiveHintValue {
  code: HintCode;
  /** Free text where the line carries one (the new microphone's name, or the macOS setting that needs turning on; for `tab-closed`, the seconds left). */
  detail?: string;
  /** The meeting is paused: nothing is being recorded, so "Your side is still being recorded" is dropped. */
  paused?: boolean;
  /** One quiet button; `opens` asks the panel to open its Sound section. */
  action?: { label: string; onClick?: () => void; opens?: 'sound' };
}

/** The exact line for a hint (spec wording). Pure; tested. */
export function hintText(h: LiveHintValue): string {
  switch (h.code) {
    case 'no-system-audio':
      // The recorder's setting has the longer name: "for Permagent" goes so the line fits two lines at 360px.
      return h.detail === 'System Audio Recording'
        ? `Cannot hear them. Turn on System Audio Recording in System Settings.${h.paused ? '' : ' Your side is still recorded.'}`
        : `Cannot hear the other side. Turn on ${h.detail ?? 'System Audio Recording'} for Permagent in System Settings.${h.paused ? '' : ' Your side is still being recorded.'}`;
    case 'no-mic': return 'Cannot hear you. Check the microphone.';
    case 'save-failing': return 'This Mac is nearly out of space, so there is no safety copy. End the meeting soon.';
    case 'mic-switched': return `Your microphone disconnected.${h.detail ? ` Now using ${h.detail}.` : ''}`;
    case 'mic-gone': return 'No microphone. Plug one in to be heard.';
    case 'gap': return 'Missed a few seconds while reconnecting. Still recording.';
    case 'far-silent': return 'Not hearing the other side yet. This clears as soon as someone speaks.';
    case 'near-silent': return 'Not hearing you yet. This clears as soon as you speak.';
    case 'stop-unconfirmed': return 'Could not confirm the other side stopped recording.';
    case 'other-side-lost': return h.paused ? 'Cannot hear the other side right now.' : 'Cannot hear the other side right now. Your side is still being recorded.';
    case 'pause-resume-failed': return 'Could not pause or resume the recording. What was recorded so far and your notes are kept.';
    case 'end-failed': return 'Could not end the meeting. Try End meeting again.';
    case 'tab-closed': return countdownLine(Math.max(1, Number(h.detail) || 8));
    case 'call-over': return CALL_OVER_LINE;
    case 'audio-not-saved': case 'transcription-unavailable': case 'falling-behind': return warningSentence(h.code, h.detail);
  }
}

const NEEDS_OWNER: HintCode[] = ['no-system-audio', 'no-mic', 'save-failing', 'mic-gone', 'stop-unconfirmed', 'other-side-lost', 'pause-resume-failed', 'audio-not-saved', 'transcription-unavailable', 'end-failed'];

export function LiveHint({ hint, onOpen }: { hint: LiveHintValue | null; onOpen?: (section: 'sound') => void }) {
  const { colors, reduceMotion } = useTheme();
  // The line clears with the same 200ms fade it arrives with: keep the last
  // hint mounted (invisible) until the fade has run.
  const [kept, setKept] = useState<LiveHintValue | null>(hint);
  const [shown, setShown] = useState(false);
  const code = hint?.code;
  useEffect(() => {
    if (hint) { setKept(hint); setShown(false); const r = requestAnimationFrame(() => setShown(true)); return () => cancelAnimationFrame(r); }
    setShown(false);
    if (reduceMotion) { setKept(null); return; }
    const t = setTimeout(() => setKept(null), duration.base);
    return () => clearTimeout(t);
  }, [code, reduceMotion]); // eslint-disable-line react-hooks/exhaustive-deps
  const show = hint ?? kept;
  if (!show) return null;
  const alert = NEEDS_OWNER.includes(show.code);
  const act = show.action;
  const visible = hint ? shown || reduceMotion : false;
  return (
    <div role="status" style={{
      display: 'flex', alignItems: 'flex-start', gap: space.sm, fontFamily: font.body, fontSize: textSize.caption, lineHeight: 1.45,
      color: colors.textMutedOnGlass, opacity: visible ? 1 : 0,
      ...(show.code === 'tab-closed' ? tabularNums : null),
      transition: reduceMotion ? 'none' : `opacity ${duration.base}ms ${ease.out}`,
    }}>
      {alert && <FiAlertCircle aria-hidden="true" size={12} style={{ color: colors.warning, flexShrink: 0, marginTop: space.xxs }} />}
      <span style={{ minWidth: 0 }}>
        {hintText(show)}
        {act && (
          <>
            {' '}
            <Button colors={colors} variant="bare" size="small" flashSuccess={false}
              onClick={() => { if (act.opens) onOpen?.(act.opens); act.onClick?.(); }}
              style={{ '--pa-btn-fg': colors.accentText, '--pa-btn-pad': '0', verticalAlign: 'baseline' } as React.CSSProperties}>
              {act.label}
            </Button>
          </>
        )}
      </span>
    </div>
  );
}
