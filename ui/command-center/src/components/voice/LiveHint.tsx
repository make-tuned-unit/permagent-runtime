/**
 * LiveHint — the one muted line under the indicator (spec §4b hint table).
 * At most one at a time; a hint that needs the owner carries a warning glyph
 * (never colour alone) and at most one `bare` button. It replaces the label,
 * fades in over `duration.base`, and is never red. Props only.
 */
import { useEffect, useState } from 'react';
import { FiAlertCircle } from 'react-icons/fi';
import { duration, ease, font, space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';

export type HintCode =
  | 'no-system-audio' | 'no-mic' | 'save-failing' | 'mic-switched' | 'mic-gone' | 'gap'
  | 'far-silent' | 'near-silent' | 'audio-error' | 'stop-unconfirmed';

export interface LiveHintValue {
  code: HintCode;
  /** Free text where the line carries one (`audio-error`, the new microphone's name). */
  detail?: string;
  /** One quiet button; `opens` asks the panel to open its Sound section. */
  action?: { label: string; onClick?: () => void; opens?: 'sound' };
}

/** The exact line for a hint (spec wording). Pure; tested. */
export function hintText(h: LiveHintValue): string {
  switch (h.code) {
    case 'no-system-audio': return 'Cannot hear the other side. Turn on System Audio Recording for Permagent in System Settings. Your side is still being recorded.';
    case 'no-mic': return 'Cannot hear you. Check the microphone.';
    case 'save-failing': return 'This Mac is nearly out of space, so there is no safety copy. End the meeting soon.';
    case 'mic-switched': return `Your microphone disconnected.${h.detail ? ` Now using ${h.detail}.` : ''}`;
    case 'mic-gone': return 'No microphone. Plug one in to be heard.';
    case 'gap': return 'Missed a few seconds while reconnecting. Still recording.';
    case 'far-silent': return 'Not hearing the other side yet. This clears as soon as someone speaks.';
    case 'near-silent': return 'Not hearing you yet. This clears as soon as you speak.';
    case 'stop-unconfirmed': return 'Could not confirm the other side stopped recording.';
    case 'audio-error': return h.detail || 'Something stopped the other side from being recorded.';
  }
}

const NEEDS_OWNER: HintCode[] = ['no-system-audio', 'no-mic', 'save-failing', 'mic-gone', 'stop-unconfirmed', 'audio-error'];

export function LiveHint({ hint, onOpen }: { hint: LiveHintValue | null; onOpen?: (section: 'sound') => void }) {
  const { colors, reduceMotion } = useTheme();
  const [shown, setShown] = useState(false);
  const code = hint?.code;
  useEffect(() => {
    setShown(false);
    if (!code) return;
    const r = requestAnimationFrame(() => setShown(true));
    return () => cancelAnimationFrame(r);
  }, [code]);
  if (!hint) return null;
  const alert = NEEDS_OWNER.includes(hint.code);
  const act = hint.action;
  return (
    <div role="status" style={{
      display: 'flex', alignItems: 'flex-start', gap: space.sm, fontFamily: font.body, fontSize: textSize.caption, lineHeight: 1.45,
      color: colors.textMutedOnGlass, opacity: shown || reduceMotion ? 1 : 0,
      transition: reduceMotion ? 'none' : `opacity ${duration.base}ms ${ease.out}`,
    }}>
      {alert && <FiAlertCircle aria-hidden="true" size={12} style={{ color: colors.warning, flexShrink: 0, marginTop: space.xxs }} />}
      <span style={{ minWidth: 0 }}>
        {hintText(hint)}
        {act && (
          <>
            {' '}
            <Button colors={colors} variant="bare" size="small" flashSuccess={false}
              onClick={() => { if (act.opens) onOpen?.(act.opens); act.onClick?.(); }}
              style={{ '--pa-btn-fg': colors.accentText, '--pa-btn-pad': `0 ${space.xs}px`, verticalAlign: 'baseline' } as React.CSSProperties}>
              {act.label}
            </Button>
          </>
        )}
      </span>
    </div>
  );
}
