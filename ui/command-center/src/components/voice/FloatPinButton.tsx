import { useEffect, useState } from 'react';
import type { CSSProperties } from 'react';
import { FiMapPin } from 'react-icons/fi';
import { getFloatMode, setFloatMode, subscribeFloatMode } from '../../lib/floatHenry';
import { Button } from '../common/Button';
import { useTheme } from '../../styles/useTheme';
import { space } from '../../styles/tokens';

/** Shared, visible pin control for the default World and legacy World HUD. */
export function FloatPinButton({ className, style }: { className?: string; style?: CSSProperties }) {
  const { colors } = useTheme();
  const [pinned, setPinned] = useState(() => getFloatMode() === 'pinned');
  useEffect(() => subscribeFloatMode(() => setPinned(getFloatMode() === 'pinned')), []);
  const label = pinned ? 'Unpin avatar from the desktop' : 'Pin avatar on the desktop';
  return (
    <Button
      type="button"
      colors={colors}
      variant="ghost"
      size="small"
      className={className}
      style={{ display: 'inline-flex', alignItems: 'center', gap: space.xs, ...style }}
      aria-label={label}
      aria-pressed={pinned}
      title={label}
      flashSuccess={false}
      onClick={() => setFloatMode(pinned ? 'voice-only' : 'pinned')}
    >
      <FiMapPin aria-hidden="true" size={14} /><span>{pinned ? 'Unpin avatar' : 'Pin avatar'}</span>
    </Button>
  );
}
