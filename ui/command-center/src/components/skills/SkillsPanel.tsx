import { useEffect, useState, useMemo, type CSSProperties } from 'react';
import { FiLoader, FiZap, FiSearch, FiGrid, FiList, FiX } from 'react-icons/fi';
import { useCommandCenter } from '../../lib/store';
import { font, radius, space, alpha, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { TextField } from '../common/Field';
import { IconButton } from '../common/IconButton';
import { SkillCard } from './SkillCard';
import type { SkillDraft } from './SkillEditor';
import { SkillDetailPanel } from './SkillDetailPanel';

import { Tooltip } from '../common/Tooltip';
import { GlassView } from '../common/GlassView';
import { SolidPlane } from '../common/SolidPlane';
/**
 * Full Skills Library. Reused as a workspace tool (no chrome) and as the
 * `activePanel:'skills'` overlay — when hosted as an overlay, `onClose` is
 * provided so the surface offers a Close button + Escape to dismiss back to the
 * workspace (mirrors InboxPanel; a workspace host passes nothing and shows no
 * Close affordance).
 */
export function SkillsPanel({ onClose }: { onClose?: () => void } = {}) {
  const { colors } = useTheme();
  const skills = useCommandCenter(s => s.skills);
  const skillsLoading = useCommandCenter(s => s.skillsLoading);
  const skillsError = useCommandCenter(s => s.skillsError);
  const loadSkills = useCommandCenter(s => s.loadSkills);
  const selectedSkillId = useCommandCenter(s => s.selectedSkillId);
  const setSelectedSkillId = useCommandCenter(s => s.setSelectedSkillId);

  // In-memory only. Changing selection keeps unfinished edits in this panel.
  const [drafts] = useState(() => new Map<string, SkillDraft>());
  const [search, setSearch] = useState('');
  const [viewMode, setViewMode] = useState<'list' | 'grid'>('list');

  useEffect(() => {
    loadSkills();
  }, [loadSkills]);

  // Overlay dismissal — Escape closes back to the workspace, but only when
  // hosted as an overlay (onClose provided).
  useEffect(() => {
    if (!onClose) return;
    const h = (e: KeyboardEvent) => { if (e.key === 'Escape') { e.preventDefault(); onClose(); } };
    window.addEventListener('keydown', h);
    return () => window.removeEventListener('keydown', h);
  }, [onClose]);

  const filtered = useMemo(() => {
    if (!search.trim()) return skills;
    const q = search.trim().toLowerCase();
    return skills.filter(s =>
      s.name.toLowerCase().includes(q) ||
      (s.description && s.description.toLowerCase().includes(q))
    );
  }, [skills, search]);

  const selectedSkill = selectedSkillId
    ? skills.find(s => s.id === selectedSkillId) ?? null
    : null;

  // Both header affordances rest muted and come up to full on hover: they are
  // IconButton medium (C8) — the 24px box their '4px' pad round a 13–14px
  // glyph drew, the neutral hover fill (a white 5% wash vanished on silver).

  return (
    <GlassView className="flex h-full">
      {/* Left: Skills list */}
      <div
        className={`flex flex-col ${selectedSkill ? 'w-1/2' : 'w-full'}`}
        style={selectedSkill ? { borderRight: `1px solid ${colors.border}` } : undefined}
      >
        {/* Header */}
        <div
          data-tauri-drag-region
          className="flex items-center justify-between px-6 py-3"
          style={{ borderBottom: `1px solid ${colors.border}` }}
        >
          <span
            className="text-pa-heading"
            style={{ fontFamily: font.display, fontWeight: 600, color: colors.text }}
          >
            Skills Library
          </span>
          <div className="flex items-center gap-2">
            <span
              className="rounded px-1.5 py-0.5 text-pa-caption1"
              style={{ fontFamily: font.mono, backgroundColor: colors.fillSubtle, color: colors.textMuted }}
            >
              {filtered.length}
            </span>
            <Tooltip content={viewMode === 'list' ? 'Grid view' : 'List view'}>
              <IconButton
                colors={colors}
                size="regular"
                type="button"
                onClick={() => setViewMode(viewMode === 'list' ? 'grid' : 'list')}
                label={viewMode === 'list' ? 'Grid view' : 'List view'}
              >
                {viewMode === 'list' ? <FiGrid size={13} /> : <FiList size={13} />}
              </IconButton>
            </Tooltip>
            {onClose && (
              <Tooltip content="Close (Esc)">
                <IconButton
                  colors={colors}
                  size="regular"
                  type="button"
                  onClick={onClose}
                  label="Close skills library"
                >
                  <FiX size={14} />
                </IconButton>
              </Tooltip>
            )}
          </div>
        </div>

        {/* Search */}
        <div className="px-4 py-2" style={{ borderBottom: `1px solid ${colors.border}` }}>
          {/* C8: the Field primitive — a TextField with the search glyph inside
              (kept type=text: type=search would add WebKit's Escape-clears on
              top of this panel's own Escape-closes). Rim, hover rim, and the
              ring on the group; it suppressed its ring with a Tailwind
              focus-outline utility and tinted its border from JS focus
              handlers. */}
          <TextField
            type="text"
            value={search}
            onChange={e => setSearch(e.target.value)}
            aria-label="Search skills"
            placeholder="Search skills..."
            prefix={<FiSearch size={12} />}
            style={{ width: '100%', fontFamily: font.mono }}
          />
        </div>

        {/* Skills list */}
        <div className="flex-1 overflow-y-auto p-4">
          {skills.length > 0 && skillsError && (
            <div role="status" style={{ marginBottom: space.md, color: colors.textMuted, fontSize: textSize.caption }}>
              Couldn’t refresh. Showing the last saved list.{' '}
              <Button type="button" colors={colors} size="small" onClick={async () => {
                await loadSkills();
                return !useCommandCenter.getState().skillsError;
              }}>Retry</Button>
            </div>
          )}
          {skillsLoading && skills.length === 0 ? (
            <div className="flex items-center justify-center h-32" style={{ color: colors.textMuted }}>
              <FiLoader size={16} className="animate-spin mr-2" />
              <span className="text-xs" style={{ fontFamily: font.mono }}>Loading skills...</span>
            </div>
          ) : skillsError && skills.length === 0 ? (
            // A failed load is not an empty library. The copy below is a good
            // invitation and a false statement when the fetch never landed.
            <div
              data-testid="skills-load-error"
              className="flex flex-col items-center justify-center h-full text-xs text-center gap-2"
              style={{ fontFamily: font.mono, color: colors.textMuted }}
            >
              <div style={{ color: colors.danger, fontWeight: 600 }}>Couldn't load your skills</div>
              <div className="text-pa-micro">{skillsError}</div>
              <Button size="regular"
                colors={colors}
                variant="ghostOn"
                type="button"
                onClick={async () => {
                  await loadSkills();
                  // `loadSkills` swallows its own failure into `skillsError`, so
                  // without this the retry would tick "done" over an error that
                  // is still on screen. `false` is the primitive's "it failed".
                  return !useCommandCenter.getState().skillsError;
                }}
                style={{
                  '--pa-btn-bg': colors.cyanSoft,
                  '--pa-btn-fg': colors.accentText,
                  '--pa-btn-border': colors.borderHi,
                  '--pa-btn-bg-hover': alpha(colors.cyan, 0.149),
                  '--pa-btn-border-hover': colors.cyan,
                  '--pa-btn-bg-active': colors.cyanSoft,
                  '--pa-btn-radius': `${radius.sm}px`,
                  '--pa-btn-weight': 600,
                  marginTop: space.xs,
                  fontFamily: font.body,
                  fontSize: textSize.micro,
                  lineHeight: '15px',
                } as CSSProperties}
              >
                Try again
              </Button>
            </div>
          ) : filtered.length === 0 ? (
            <div
              data-testid="skills-empty"
              className="flex flex-col items-center justify-center h-full text-xs text-center gap-2"
              style={{ fontFamily: font.mono, color: colors.textMuted }}
            >
              <FiZap size={24} className="opacity-30" style={{ color: alpha(colors.accentText, 0.4) }} />
              {search.trim() ? (
                <div>No skills match "{search}"</div>
              ) : (
                <>
                  <div>No skills saved yet.</div>
                  <div className="text-pa-micro">Skills are created when your agent detects repeated patterns.</div>
                </>
              )}
            </div>
          ) : viewMode === 'grid' ? (
            <div className="grid grid-cols-2 gap-3">
              {filtered.map(skill => (
                <SkillCard
                  key={skill.id}
                  skill={skill}
                  isSelected={skill.id === selectedSkillId}
                  onSelect={setSelectedSkillId}
                />
              ))}
            </div>
          ) : (
            <div className="space-y-2">
              {filtered.map(skill => (
                <SkillCard
                  key={skill.id}
                  skill={skill}
                  isSelected={skill.id === selectedSkillId}
                  onSelect={setSelectedSkillId}
                />
              ))}
            </div>
          )}
        </div>
      </div>

      {/* Right: Detail panel */}
      {selectedSkill && (
        <div className="w-1/2" style={{ padding: space.xl, display: 'flex' }}>
          <SolidPlane tone="surface" style={{ flex: 1 }}>
            <SkillDetailPanel skill={selectedSkill} drafts={drafts} />
          </SolidPlane>
        </div>
      )}
    </GlassView>
  );
}
