import { useCallback, useRef, useState, type CSSProperties } from 'react';
import { FiMoreVertical } from 'react-icons/fi';
import { radius } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { Menu, MenuItem } from '../common/Popover';

import { Tooltip } from '../common/Tooltip';
export interface MenuItem {
  label: string;
  icon: React.ReactNode;
  onClick: () => void;
  danger?: boolean;
  /** Acts at once with no confirm (not destructive): never the menu's first
   *  focus (R2-M3). */
  mutating?: boolean;
}

interface Props {
  items: MenuItem[];
}

export function DashboardOverflowMenu({ items }: Props) {
  const { colors } = useTheme();
  const [open, setOpen] = useState(false);
  const trigger = useRef<HTMLButtonElement>(null);
  const close = useCallback(() => setOpen(false), []);

  // B7: the shared Menu primitive (portal, panel glass, enter/exit motion,
  // Escape / outside press, arrow keys, instant highlight) replaced a
  // hand-rolled absolutely-positioned card at z 20 with its own listeners.
  return (
    <div style={{ position: 'relative' }}>
      <Tooltip content="More actions">
        <Button size="legacy"
          ref={trigger}
          colors={colors}
          type="button"
          onClick={() => setOpen(o => !o)}
          aria-label="More actions"
          aria-haspopup="menu"
          aria-expanded={open}
          style={{
            '--pa-btn-bg': colors.surface,
            '--pa-btn-fg': colors.textMuted,
            '--pa-btn-border': colors.border,
            '--pa-btn-bg-hover': colors.surfaceHi,
            '--pa-btn-fg-hover': colors.text,
            '--pa-btn-border-hover': colors.borderHi,
            '--pa-btn-bg-active': colors.surface,
            '--pa-btn-pad': '0',
            '--pa-btn-radius': `${radius.md}px`,
            width: 28, height: 28,
          } as CSSProperties}
        >
          <FiMoreVertical size={14} />
        </Button>
      </Tooltip>

      <Menu open={open} onClose={close} anchorRef={trigger} placement="bottom-end" label="More actions">
        {items.map((item, i) => (
          <MenuItem key={i} icon={item.icon} destructive={item.danger} noAutofocus={item.mutating} onSelect={item.onClick}>
            {item.label}
          </MenuItem>
        ))}
      </Menu>
    </div>
  );
}
