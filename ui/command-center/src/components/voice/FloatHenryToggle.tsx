import type { CSSProperties } from 'react';
import { FiMonitor } from 'react-icons/fi';
import { setFloatOpen, useFloatOpen } from '../../lib/floatHenry';
import { useCommandCenter } from '../../lib/store';
import { Button } from '../common/Button';
import { Tooltip } from '../common/Tooltip';
import { useWorldPanelOpen } from '../../lib/floatHenryState';
import { useTheme } from '../../styles/useTheme';
import { radius, space } from '../../styles/tokens';

/**
 * The one control that opens and closes the floating avatar. It is a plain
 * toggle on the owner's persisted choice: nothing else changes that state.
 * `icon` sits in the chat dock header; `labelled` sits in the World headers.
 */
export function FloatHenryToggle({ variant = 'labelled', className, style }: { variant?: 'icon' | 'labelled'; className?: string; style?: CSSProperties }) {
  const { colors } = useTheme();
  const agentName = useCommandCenter(s => s.agentName);
  const open = useFloatOpen();
  // One constant accessible name: `aria-pressed` carries the owner's choice.
  // The tooltip carries the state in words, including World's temporary hide.
  const label = `${agentName} on desktop`;
  const worldVisible = useWorldPanelOpen();
  const tip = open
    ? worldVisible ? `${agentName} is in World right now` : `Hide ${agentName}`
    : `Show ${agentName} on your desktop`;
  const toggle = () => setFloatOpen(!open);

  if (variant === 'icon') {
    return (
      <Tooltip content={tip}>
        <Button
          size="legacy"
          colors={colors}
          className={className}
          aria-label={label}
          aria-pressed={open}
          flashSuccess={false}
          onClick={toggle}
          style={{
            '--pa-btn-bg': open ? colors.cyanSoft : 'transparent',
            '--pa-btn-fg': open ? colors.accentText : colors.textMuted,
            '--pa-btn-border': open ? colors.cyan : colors.border,
            '--pa-btn-fg-hover': open ? colors.accentText : colors.text,
            '--pa-btn-pad': '0',
            '--pa-btn-radius': `${radius.sm}px`,
            width: 28,
            height: 28,
            ...style,
          } as CSSProperties}
        >
          <FiMonitor size={14} aria-hidden="true" />
        </Button>
      </Tooltip>
    );
  }
  return (
    <Button
      type="button"
      colors={colors}
      variant="ghost"
      size="small"
      className={className}
      style={{
        display: 'inline-flex', alignItems: 'center', gap: space.xs,
        ...(open ? { '--pa-btn-fg': colors.accentText } as CSSProperties : null),
        ...style,
      }}
      aria-label={`Float ${agentName} outside World`}
      aria-pressed={open}
      title={tip}
      flashSuccess={false}
      onClick={toggle}
    >
      <FiMonitor aria-hidden="true" size={14} /><span>Float {agentName} outside World</span>
    </Button>
  );
}
