import { useState, type CSSProperties } from 'react';
import { FiTrash2, FiEdit2, FiX, FiChevronDown, FiChevronRight } from 'react-icons/fi';
import { useCommandCenter, type SkillState } from '../../lib/store';
import { font, space, alpha, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { IconButton } from '../common/IconButton';
import { SkillEditor, type SkillDraft } from './SkillEditor';
import { SkillExecutionHistory } from './SkillExecutionHistory';

import { Tooltip } from '../common/Tooltip';
import { Expand } from '../common/Expand';
interface SkillDetailPanelProps {
  skill: SkillState;
  drafts?: Map<string, SkillDraft>;
}

/** The header's three icon affordances all rest muted and come up to a colour
 *  on hover — the pattern the primitive's `-fg-hover`/`-bg-hover` exists for,
 *  and what the pair of mouse handlers here used to hand-roll. C8: they are
 *  IconButton large (the 28px box their 6px pad round a 13–14px glyph drew);
 *  this carries their hover colours only. */
function iconVars(fg: string, fgHover: string, bgHover: string): CSSProperties {
  return {
    '--pa-btn-fg': fg,
    '--pa-btn-fg-hover': fgHover,
    '--pa-btn-bg-hover': bgHover,
  } as CSSProperties;
}

export function SkillDetailPanel(props: SkillDetailPanelProps) {
  // Bind editor, execution history, and destructive confirmation to one skill.
  return <SkillDetails key={props.skill.id} {...props} />;
}

function SkillDetails({ skill, drafts }: SkillDetailPanelProps) {
  const { colors } = useTheme();
  const deleteSkill = useCommandCenter(s => s.deleteSkill);
  const setSelectedSkillId = useCommandCenter(s => s.setSelectedSkillId);
  const [editing, setEditing] = useState(() => drafts?.has(skill.id) ?? false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [showDefinition, setShowDefinition] = useState(false);
  const [deleteFailed, setDeleteFailed] = useState(false);
  const definitionId = `skill-definition-${skill.id}`;

  // The skill staying put used to be the only sign a delete had failed, and
  // it looks exactly like a delete that was never attempted.
  const handleDelete = async () => {
    setDeleteFailed(false);
    const ok = await deleteSkill(skill.id);
    if (!ok) {
      setDeleteFailed(true);
      return false;
    }
    drafts?.delete(skill.id);
    // The store clears the deleted selection. Never clear a newer selection.
    if (useCommandCenter.getState().selectedSkillId === skill.id) setSelectedSkillId(null);
    return true;
  };

  const dangerVars = {
    '--pa-btn-bg': alpha(colors.danger, 0.2),
    '--pa-btn-fg': colors.danger,
    '--pa-btn-border': 'transparent',
    '--pa-btn-bg-hover': alpha(colors.danger, 0.302),
    '--pa-btn-border-hover': 'transparent',
    '--pa-btn-bg-active': alpha(colors.danger, 0.2),
    fontFamily: font.mono,
  } as CSSProperties;

  return (
    <div className="flex flex-col h-full">
      {/* Header */}
      <div
        className="flex items-center justify-between px-4 py-2.5"
        style={{ borderBottom: `1px solid ${colors.border}` }}
      >
        <div className="flex items-center gap-2 min-w-0">
          <span className="w-2 h-2 rounded-full shrink-0" style={{ background: skill.status === 'active' ? colors.success : colors.textDim }} />
          <span
            className="text-sm truncate"
            style={{ fontFamily: font.display, fontWeight: 600, color: colors.text }}
          >
            {skill.name}
          </span>
        </div>
        <div className="flex items-center gap-1 shrink-0">
          <Tooltip content="Edit skill">
            <IconButton
              colors={colors}
              size="large"
              type="button"
              disabled={editing || confirmDelete}
              onClick={() => setEditing(true)}
              label="Edit skill"
              style={iconVars(colors.textMuted, colors.cyan, colors.cyanSoft)}
            >
              <FiEdit2 size={13} />
            </IconButton>
          </Tooltip>
          <Tooltip content="Delete skill">
            <IconButton
              colors={colors}
              size="large"
              type="button"
              disabled={editing || confirmDelete}
              onClick={() => setConfirmDelete(true)}
              label="Delete skill"
              style={iconVars(colors.textMuted, colors.danger, alpha(colors.danger, 0.102))}
            >
              <FiTrash2 size={13} />
            </IconButton>
          </Tooltip>
          <Tooltip content="Close">
            <IconButton
              colors={colors}
              size="large"
              type="button"
              onClick={() => setSelectedSkillId(null)}
              label="Close skill detail"
              style={iconVars(colors.textMuted, colors.text, colors.fillHover)}
            >
              <FiX size={14} />
            </IconButton>
          </Tooltip>
        </div>
      </div>

      {/* Delete confirmation */}
      {confirmDelete && (
        <div className="mx-4 mt-3 rounded-lg p-3" style={{ border: `1px solid ${alpha(colors.danger, 0.3)}`, background: alpha(colors.danger, 0.06) }}>
          <p className="text-xs mb-2" style={{ fontFamily: font.mono, color: colors.danger }}>Permanently delete “{skill.name}”?</p>
          <div className="flex gap-2">
            <Button colors={colors} type="button" size="regular" onClick={handleDelete} style={dangerVars}>
              Delete
            </Button>
            <Button
              colors={colors}
              variant="bare"
              type="button"
              size="regular"
              onClick={() => { setDeleteFailed(false); setConfirmDelete(false); }}
              style={{ fontFamily: font.mono, color: colors.textMuted }}
            >
              Cancel
            </Button>
          </div>
          {deleteFailed && (
            <p role="alert" className="text-pa-micro mt-2" style={{ fontFamily: font.body, color: colors.danger }}>
              Couldn't delete this skill — it's still here. Try again.
            </p>
          )}
        </div>
      )}

      {/* Content */}
      <div className="flex-1 overflow-y-auto p-4 space-y-4">
        {editing ? (
          <SkillEditor skill={skill} drafts={drafts} onClose={() => setEditing(false)} />
        ) : (
          <>
            {/* Description */}
            {skill.description && (
              <div>
                <label
                  className="block text-pa-micro mb-1"
                  style={{ fontFamily: font.display, fontWeight: 600, color: colors.textMuted }}
                >
                  Description
                </label>
                <p className="text-xs" style={{ fontFamily: font.body, color: colors.text, opacity: 0.8 }}>{skill.description}</p>
              </div>
            )}

            {/* Metadata grid */}
            <div className="grid grid-cols-2 gap-3">
              <MetaField label="Trigger Type" value={skill.trigger_type || 'manual'} />
              <MetaField label="Status" value={skill.status || 'active'} />
              <MetaField label="Usage Count" value={String(skill.usageCount ?? 0)} />
              <MetaField label="Version" value={skill.version || '1'} />
              <MetaField label="Created" value={skill.created_at ? new Date(skill.created_at).toLocaleString() : '--'} />
              <MetaField label="Last Run" value={skill.last_run ? new Date(skill.last_run).toLocaleString() : 'Never'} />
            </div>

            {/* Steps */}
            {skill.steps && skill.steps.length > 0 && (
              <div>
                <label
                  className="block text-pa-micro mb-2"
                  style={{ fontFamily: font.display, fontWeight: 600, color: colors.textMuted }}
                >
                  Steps
                </label>
                <div className="space-y-1.5">
                  {skill.steps.map((step, i) => (
                    <div key={i} className="flex items-start gap-2 rounded p-2" style={{ backgroundColor: colors.fillSubtle }}>
                      <span className="text-pa-caption1 shrink-0 mt-0.5" style={{ fontFamily: font.mono, color: colors.textMuted }}>{i + 1}.</span>
                      <div className="min-w-0">
                        <span className="text-xs" style={{ fontFamily: font.body, color: colors.text }}>{step.action}</span>
                        {step.tool && (
                          <span className="ml-2 text-pa-micro" style={{ fontFamily: font.mono, color: colors.accentText, opacity: 0.7 }}>{step.tool}</span>
                        )}
                        {step.description && (
                          <p className="text-pa-micro mt-0.5" style={{ fontFamily: font.body, color: colors.textMuted }}>{step.description}</p>
                        )}
                      </div>
                    </div>
                  ))}
                </div>
              </div>
            )}

            {/* Definition JSON (collapsible) */}
            <div>
              {/* A disclosure toggle, not an action: there is nothing to await,
                  so the pending floor and the success tick would both be wrong
                  for it. It takes the shared `.pa-btn` interaction rules — which
                  is what it was missing — and keeps being a plain element so the
                  aria-expanded / aria-controls pairing describes it. */}
              <button
                type="button"
                className="pa-btn"
                aria-expanded={showDefinition}
                aria-controls={definitionId}
                onClick={() => setShowDefinition(!showDefinition)}
                style={{
                  '--pa-btn-fg': colors.textMuted,
                  '--pa-btn-fg-hover': colors.text,
                  '--pa-btn-pad': '0',
                  '--pa-btn-weight': 600,
                  fontFamily: font.display,
                  fontSize: textSize.micro,
                  lineHeight: '15px',
                  gap: space.xs,
                } as CSSProperties}
              >
                {showDefinition ? <FiChevronDown size={11} /> : <FiChevronRight size={11} />}
                Definition JSON
              </button>
              <Expand open={showDefinition}>
<pre
                  id={definitionId}
                  className="mt-2 rounded p-3 text-pa-micro overflow-x-auto max-h-64 overflow-y-auto"
                  style={{ fontFamily: font.mono, backgroundColor: colors.bgDeeper, color: colors.textMuted }}
                >
                  {JSON.stringify(skill, null, 2)}
                </pre>
</Expand>
            </div>

            {/* Execution history */}
            <SkillExecutionHistory skillId={skill.id} />
          </>
        )}
      </div>
    </div>
  );
}

function MetaField({ label, value }: { label: string; value: string }) {
  const { colors } = useTheme();
  return (
    <div>
      <label
        className="block text-pa-micro mb-0.5"
        style={{ fontFamily: font.display, fontWeight: 600, color: colors.textMuted }}
      >
        {label}
      </label>
      <span className="text-xs" style={{ fontFamily: font.mono, color: colors.text, opacity: 0.8 }}>{value}</span>
    </div>
  );
}
