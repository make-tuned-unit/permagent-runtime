import { useState, type CSSProperties } from 'react';
import { FiChevronRight } from 'react-icons/fi';
import { font, space, textSize, transition } from '../../styles/tokens';
import { Expand } from '../common/Expand';
import { useTheme } from '../../styles/useTheme';

/**
 * Reasoning disclosure — the model's "thinking" content, shown the way premium
 * agent products do (Claude, Vercel AI Elements): a collapsible block that
 * stays collapsed by default so a long internal trace cannot dominate the
 * conversation. The user can open it when they want the detail.
 *
 * `hasAnswer` is derived from whether the message has text yet — no streaming
 * state needs to be plumbed down.
 */
export function ReasoningBlock({ thinking, hasAnswer }: { thinking: string; hasAnswer: boolean }) {
  const { colors } = useTheme();
  const [open, setOpen] = useState(false);

  const label = hasAnswer ? 'Reasoning' : 'Thinking…';

  return (
    <div style={{ marginBottom: space.md }}>
      {/* Disclosure toggle, not an action: there is nothing to await, so the
          pending floor and success tick of the Button primitive are wrong for
          it and `Button` would displace the aria-expanded/aria-controls pairing
          that actually describes what this does. It still opts into the shared
          `.pa-btn` interaction rules — hover, press give — which an inline
          `style` object cannot express at all. (Precedent: the pick-row
          toggles in FinanceView.) */}
      <button
        type="button"
        className="pa-btn"
        onClick={() => setOpen(o => !o)}
        aria-expanded={open}
        style={{
          '--pa-btn-fg': colors.textDim,
          '--pa-btn-fg-hover': colors.textMuted,
          '--pa-btn-bg-hover': 'transparent',
          '--pa-btn-pad': '2px 0',
          gap: space.sm,
          fontFamily: font.mono,
          fontSize: textSize.micro,
        } as CSSProperties}
      >
        <span style={{ color: colors.accentText, opacity: hasAnswer ? 0.65 : 1 }}>✦</span>
        <span>{label}</span>
        <FiChevronRight
          size={9}
          style={{ transform: open ? 'rotate(90deg)' : 'none', transition: transition('hover', 'transform'), opacity: 0.55 }}
        />
      </button>

      <Expand open={open}>
        <div
          style={{
            marginTop: space.xs,
            paddingLeft: space.lg,
            borderLeft: `2px solid ${colors.borderHi}`,
            fontFamily: font.body,
            fontSize: 12.5,
            lineHeight: 1.6,
            color: colors.textMuted,
            whiteSpace: 'pre-wrap',
            overflowWrap: 'break-word',
            wordBreak: 'break-word',
          }}
        >
          {thinking}
        </div>
      </Expand>
    </div>
  );
}
