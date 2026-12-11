/**
 * DeltaChip: the one "how it changed" chip: arrow, figure, and what it is
 * compared to. Finance's hero tiles and Grow's hero card both wear it (each had
 * a local copy). A plain fill, never glass; the arrow carries direction, the ink
 * carries good/bad, so it never relies on colour alone.
 */
import { FiArrowDownRight, FiArrowUpRight } from 'react-icons/fi';
import { radius, space, tabularNums, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';

export interface DeltaChipProps {
  /** Already formatted, e.g. "+3.8%" or "12". */
  text: string;
  /** Whether the change is good, bad, or neutral for the owner. */
  tone: 'good' | 'bad' | 'flat';
  up: boolean;
  /** What it is compared to, e.g. "in the last 4 weeks". */
  label?: string;
  testId?: string;
}

export function DeltaChip({ text, tone, up, label, testId = 'delta-chip' }: DeltaChipProps) {
  const { colors } = useTheme();
  const ink = tone === 'good' ? colors.success : tone === 'bad' ? colors.danger : colors.textMuted;
  const Arrow = up ? FiArrowUpRight : FiArrowDownRight;
  return (
    <span
      data-testid={testId}
      style={{
        display: 'inline-flex', alignItems: 'center', gap: space.xxs,
        padding: `${space.xxs}px ${space.md}px`, borderRadius: radius.pill,
        background: colors.fillSubtle, color: ink, fontSize: textSize.micro, fontWeight: 600, ...tabularNums,
      }}
    >
      <Arrow size={12} aria-hidden="true" />
      {text}
      {label && <span style={{ color: colors.textMuted, fontWeight: 500, marginLeft: space.xxs }}>{label}</span>}
    </span>
  );
}
