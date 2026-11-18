/**
 * TickBox — the box the owner ticks on a to-do or a follow-up. A real
 * checkbox (Space toggles, the global focus ring applies), drawn at 16px with
 * a 24px hit area. While a write is in flight it keeps its state at 60%.
 */
import { FiCheck } from 'react-icons/fi';
import { radius } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';

export function TickBox({ checked, onChange, label, pending }: {
  checked: boolean;
  onChange: (next: boolean) => void;
  /** The accessible name: it says what is being ticked. */
  label: string;
  pending?: boolean;
}) {
  const { colors } = useTheme();
  return (
    <label style={{
      position: 'relative', width: 24, height: 24, margin: '-4px 0 -4px -4px', flexShrink: 0,
      display: 'inline-flex', alignItems: 'center', justifyContent: 'center',
      cursor: pending ? 'progress' : 'pointer', opacity: pending ? 0.6 : 1,
    }}>
      <input
        type="checkbox"
        checked={checked}
        disabled={pending}
        aria-label={label}
        onChange={e => onChange(e.target.checked)}
        style={{
          appearance: 'none', WebkitAppearance: 'none', margin: 0, width: 16, height: 16, boxSizing: 'border-box',
          borderRadius: radius.xs, cursor: 'inherit',
          border: `1.5px solid ${checked ? colors.accentFill : colors.textDim}`,
          background: checked ? colors.accentFill : 'transparent',
        }}
      />
      {checked && <FiCheck aria-hidden size={11} style={{ position: 'absolute', color: colors.onAccentFill, pointerEvents: 'none' }} />}
    </label>
  );
}
