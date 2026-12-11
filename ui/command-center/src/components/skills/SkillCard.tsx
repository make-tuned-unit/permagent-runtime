import type { CSSProperties } from 'react';
import { FiZap, FiClock } from 'react-icons/fi';
import type { SkillState } from '../../lib/store';
import { font, alpha } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { cardAttrs } from '../common/Card';

/** H1: the skill status enum's display labels; anything else shows as sent. */
const SKILL_STATUS_LABEL: Record<string, string> = { active: 'Active', paused: 'Paused', draft: 'Draft', archived: 'Archived', disabled: 'Disabled' };

interface SkillCardProps {
  skill: SkillState;
  isSelected: boolean;
  onSelect: (id: string) => void;
}

export function SkillCard({ skill, isSelected, onSelect }: SkillCardProps) {
  const { colors } = useTheme();
  const isActive = skill.status === 'active';

  return (
    // C8: the row recipe's states by class (`.pa-row`, index.css) — an
    // instant hover / press fill over the card's own fill (none while it is
    // the selected card, whose tint is not repainted), no press scale, the
    // global ring drawn inside — instead of two mouse handlers tinting the
    // border (no keyboard path). Element, click and selection unchanged.
    <button
      onClick={() => onSelect(skill.id)}
      className="pa-row w-full text-left rounded-lg p-4 cursor-pointer"
      data-interactive="true"
      {...cardAttrs}
      style={{
        outline: isSelected ? `1.5px solid ${colors.borderHi}` : undefined, outlineOffset: -1,
        border: `1px solid ${isSelected ? alpha(colors.cyan, 0.502) : colors.border}`,
        // The card keeps its 8px corner (`.pa-row`'s own default, 6, would
        // beat the Tailwind rounded-lg class, which comes earlier).
        '--pa-row-radius': 'var(--pa-radius-md, 8px)',
        '--pa-row-bg': isSelected ? alpha(colors.cyan, 0.051) : colors.surface,
        '--pa-row-hover': isSelected ? 'transparent' : colors.fillHover,
        '--pa-row-active': isSelected ? 'transparent' : colors.fillActive,
        boxShadow: colors.cardShadow,
      } as CSSProperties}
    >
      <div className="flex items-start gap-3">
        <div className="flex-1 min-w-0">
          <div className="flex items-center gap-2 mb-1">
            <span className="w-1.5 h-1.5 rounded-full shrink-0" style={{ background: isActive ? colors.success : colors.textDim }} />
            <h3 className="text-sm truncate" style={{ fontFamily: font.display, fontWeight: 600, color: colors.text }}>{skill.name}</h3>
          </div>
          {skill.description && (
            <p className="text-xs mb-2 line-clamp-2 pl-3.5" style={{ fontFamily: font.body, color: colors.textMuted }}>{skill.description}</p>
          )}
          <div className="flex items-center gap-3 text-pa-micro pl-3.5" style={{ fontFamily: font.mono, color: colors.textMuted }}>
            {skill.trigger_type && (
              <span className="flex items-center gap-1">
                <FiZap size={9} />
                {skill.trigger_type}
              </span>
            )}
            {skill.usageCount !== undefined && (
              <span>{skill.usageCount} runs</span>
            )}
            {skill.last_run && (
              <span className="flex items-center gap-1">
                <FiClock size={9} />
                {new Date(skill.last_run).toLocaleDateString()}
              </span>
            )}
          </div>
        </div>
        {skill.status && (
          <span className="shrink-0 rounded px-1.5 py-0.5 text-pa-micro" style={{
            fontFamily: font.mono,
            color: skill.status === 'active' ? colors.success : skill.status === 'paused' ? colors.warning : colors.textMuted,
            background: alpha(skill.status === 'active' ? colors.success : skill.status === 'paused' ? colors.warning : colors.textMuted, 0.12),
          }}>
            {SKILL_STATUS_LABEL[skill.status] ?? skill.status}
          </span>
        )}
      </div>
    </button>
  );
}
