import { type CSSProperties } from 'react';
import { FiX, FiFile } from 'react-icons/fi';
import { font } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';

import { Tooltip } from '../common/Tooltip';
interface AttachmentChipProps {
  filename: string;
  onRemove: () => void;
}

export function AttachmentChip({ filename, onRemove }: AttachmentChipProps) {
  const { colors } = useTheme();
  return (
    <div
      className="flex items-center gap-1.5 rounded-md px-2 py-1 text-pa-micro max-w-[200px]"
      style={{ fontFamily: font.mono, color: colors.text, backgroundColor: colors.surface, border: `1px solid ${colors.border}` }}
    >
      <FiFile size={12} className="shrink-0" style={{ color: colors.textMuted }} />
      <span className="truncate">{filename}</span>
      <Tooltip content="Remove attachment">
        <Button size="legacy"
          colors={colors}
          variant="bare"
          onClick={onRemove}
          aria-label={`Remove ${filename}`}
          className="shrink-0 ml-0.5"
          style={{
            '--pa-btn-fg': colors.textMuted,
            '--pa-btn-fg-hover': colors.danger,
            '--pa-btn-bg-hover': 'transparent',
            '--pa-btn-pad': '0',
          } as CSSProperties}
        >
          <FiX size={12} />
        </Button>
      </Tooltip>
    </div>
  );
}
