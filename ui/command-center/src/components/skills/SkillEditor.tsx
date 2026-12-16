import { useId, useState, type CSSProperties } from 'react';
import { FiCheck, FiX } from 'react-icons/fi';
import { useCommandCenter, type SkillState } from '../../lib/store';
import { font, alpha } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { TextArea, TextField } from '../common/Field';

export type SkillDraft = { name: string; description: string };

interface SkillEditorProps {
  drafts?: Map<string, SkillDraft>;
  skill: SkillState;
  onClose: () => void;
}

export function SkillEditor({ skill, onClose, drafts }: SkillEditorProps) {
  const { colors } = useTheme();
  const updateSkill = useCommandCenter(s => s.updateSkill);
  const fieldId = useId();
  const [draft, setDraft] = useState<SkillDraft>(() => drafts?.get(skill.id)
    ?? { name: skill.name, description: skill.description || '' });
  const { name, description } = draft;
  const edit = (patch: Partial<SkillDraft>) => {
    const next = { ...draft, ...patch };
    setDraft(next);
    drafts?.set(skill.id, next);
    setError(null);
  };
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const hasChanges = name !== skill.name || description !== (skill.description || '');

  // Returns the outcome so the Button primitive never ticks over a save that
  // did not land — `updateSkill` swallows its own error into `ok`.
  const handleSave = async () => {
    if (!hasChanges || !name.trim()) return false;
    setSaving(true);
    setError(null);
    try {
      const ok = await updateSkill(skill.id, { name: name.trim(), description: description.trim() });
      if (ok) {
        if (drafts?.get(skill.id) === draft) drafts.delete(skill.id);
        onClose();
        return true;
      }
    } catch { /* Keep this draft and offer the same recovery as a refused update. */ }
    finally { setSaving(false); }
    setError('Could not save. Your edits are still here. Try again.');
    return false;
  };

  // C8: the fields are the Field primitive (rim, hover rim, the global ring
  // hard on the edge, an AA placeholder). They suppressed their ring with
  // a Tailwind focus-outline suppression and tinted the border from JS focus
  // handlers; the injected ::placeholder rule is gone with them.
  return (
    <div className="space-y-3">
      <div>
        <label htmlFor={`${fieldId}-name`}
          className="block text-pa-micro mb-1"
          style={{ fontFamily: font.display, fontWeight: 600, color: colors.textMuted }}
        >
          Name
        </label>
        <TextField id={`${fieldId}-name`} readOnly={saving}
          type="text"
          value={name}
          onChange={e => edit({ name: e.target.value })}
          style={{ width: '100%' }}
          placeholder="Skill name"
        />
      </div>
      <div>
        <label htmlFor={`${fieldId}-description`}
          className="block text-pa-micro mb-1"
          style={{ fontFamily: font.display, fontWeight: 600, color: colors.textMuted }}
        >
          Description
        </label>
        <TextArea id={`${fieldId}-description`} readOnly={saving}
          value={description}
          onChange={e => edit({ description: e.target.value })}
          rows={3}
          style={{ width: '100%', resize: 'none' }}
          placeholder="What does this skill do?"
        />
      </div>
      <div className="flex items-center gap-2">
        <Button
          colors={colors}
          variant="ghostOn"
          type="button"
          onClick={handleSave}
          disabled={!hasChanges || !name.trim() || saving}
          size="regular"
          style={{
            '--pa-btn-bg': colors.cyanSoft,
            '--pa-btn-fg': colors.accentText,
            '--pa-btn-border': 'transparent',
            '--pa-btn-bg-hover': alpha(colors.cyan, 0.302),
            '--pa-btn-border-hover': 'transparent',
            '--pa-btn-bg-active': colors.cyanSoft,
            fontFamily: font.mono,
          } as CSSProperties}
        >
          {/* `Button` folds its children into one label span, so the icon and
              the word keep their own row to hold the `gap-1` they had. */}
          <span className="inline-flex items-center gap-1">
            <FiCheck size={12} />
            {saving ? 'Saving...' : 'Save'}
          </span>
        </Button>
        <Button
          colors={colors}
          variant="bare"
          type="button"
          disabled={saving}
          onClick={() => { drafts?.delete(skill.id); onClose(); }}
          size="regular"
          style={{
            '--pa-btn-fg': colors.textMuted,
            '--pa-btn-fg-hover': colors.text,
            // The neutral hover fill token (a white 5% wash vanished on silver).
            '--pa-btn-bg-hover': colors.fillHover,
            fontFamily: font.mono,
          } as CSSProperties}
        >
          <span className="inline-flex items-center gap-1">
            <FiX size={12} />
            Cancel
          </span>
        </Button>
      </div>
      {error && (
        <p role="alert" className="text-pa-micro" style={{ fontFamily: font.mono, color: colors.danger }}>{error}</p>
      )}
    </div>
  );
}
