/**
 * TickBox — the box the owner ticks on a to-do or a follow-up. A checkbox by
 * role (`role="checkbox"` + `aria-checked`, Space and Enter toggle, the global
 * focus ring applies), drawn at 16px inside the Button primitive's 24px hit
 * area. While a write is in flight it keeps its state at 60%.
 */
import type { CSSProperties } from 'react';
import { FiCheck } from 'react-icons/fi';
import { radius, space } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';

export function TickBox({ checked, onChange, label, pending }: {
  checked: boolean;
  onChange: (next: boolean) => void;
  /** The accessible name: it says what is being ticked. */
  label: string;
  pending?: boolean;
}) {
  const { colors } = useTheme();
  return (
    <Button
      colors={colors} variant="bare" size="regular" flashSuccess={false}
      role="checkbox" aria-checked={checked} aria-label={label}
      disabled={pending}
      onClick={() => onChange(!checked)}
      style={{ '--pa-btn-pad': '0', '--pa-btn-bg-hover': 'transparent', width: 24, minWidth: 24, marginLeft: -space.xs, opacity: pending ? 0.6 : 1 } as CSSProperties}
    >
      <span style={{
        width: 16, height: 16, boxSizing: 'border-box', borderRadius: radius.xs, display: 'inline-flex', alignItems: 'center', justifyContent: 'center',
        border: `1.5px solid ${checked ? colors.accentFill : colors.textDim}`, background: checked ? colors.accentFill : 'transparent', color: colors.onAccentFill,
      }}>
        {checked && <FiCheck aria-hidden size={11} />}
      </span>
    </Button>
  );
}
