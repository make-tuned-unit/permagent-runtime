import { type CSSProperties } from 'react';
import { FiChevronRight } from 'react-icons/fi';
import { useTheme } from '../../styles/useTheme';
import { IconButton } from '../common/IconButton';

import { Tooltip } from '../common/Tooltip';
export function CycleTabsButton({ pane, onCycle }: { pane: 'terminal' | 'browser'; onCycle: () => void }) {
  const { colors } = useTheme();
  return (
    <Tooltip content={`Cycle ${pane} tabs (Tab when pane is selected)`}>
      {/* C7: a glyph button — IconButton large (28x28 capsule; was a
          '6px 10px' bare box), its accent hover ink kept. */}
      <IconButton
        colors={colors}
        size="large"
        type="button"
        onClick={onCycle}
        label={`Cycle ${pane} tabs`}
        style={{ '--pa-btn-fg-hover': colors.accentText } as CSSProperties}
      >
        <FiChevronRight size={13} aria-hidden="true" />
      </IconButton>
    </Tooltip>
  );
}
