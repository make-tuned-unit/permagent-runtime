/**
 * Editing the summary in place (D5-D7b): one borderless text area in the
 * page's own type, a row under it with Save (the one filled button) and Cancel.
 * A failed save shakes the row once and says why; a 409 is not a shake, it is
 * the conflict state (the draft is safe, the other version can be shown).
 */
import { useEffect, useRef } from 'react';
import { FiAlertCircle } from 'react-icons/fi';
import { font, readingLeading, space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { TextArea } from '../common/Field';
import type { SummaryEdit } from './useMeeting';
import './meetings.css';

export function SummaryEditor({ edit, onDraft, onSave, onCancel, onKeepEditing, onShowOther, onKeepMine, onUseOther }: {
  edit: SummaryEdit;
  onDraft: (v: string) => void;
  onSave: () => void;
  onCancel: (fromKey?: boolean) => void;
  onKeepEditing: () => void;
  onShowOther: () => void;
  onKeepMine: () => void;
  onUseOther: () => void;
}) {
  const { colors } = useTheme();
  const ref = useRef<HTMLTextAreaElement>(null);
  useEffect(() => { ref.current?.focus(); }, []);
  const saving = edit.phase === 'saving';
  const dirty = edit.draft !== edit.original;
  const c = edit.conflict;
  // A failed save (not a conflict) shakes the action row once, with its text.
  // The animation restarts in place (no remount), so focus stays on the button.
  const rowRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const el = rowRef.current;
    if (!edit.error || !el) return;
    el.classList.remove('ms-shake');
    void el.offsetWidth;
    el.classList.add('ms-shake');
  }, [edit.error]);
  const note = { display: 'flex', gap: space.md, alignItems: 'flex-start', fontSize: textSize.body, lineHeight: 1.4, color: colors.text } as const;
  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: space.xl }}>
      <TextArea
        ref={ref}
        value={edit.draft}
        readOnly={saving}
        onChange={e => onDraft(e.target.value)}
        onKeyDown={e => {
          if (e.repeat && (e.key === 'Enter' || e.key === 'Escape')) { e.preventDefault(); return; }
          if ((e.metaKey || e.ctrlKey) && e.key === 'Enter') { e.preventDefault(); onSave(); }
          if (e.key === 'Escape') { e.preventDefault(); onCancel(true); }
        }}
        aria-label="Edit the notes"
        rows={14}
        style={{ fontFamily: font.body, fontSize: textSize.heading, lineHeight: readingLeading, border: 'none', background: 'transparent', padding: `${space.md}px ${space.lg}px`, margin: `-${space.md}px -${space.lg}px`, width: `calc(100% + ${2 * space.lg}px)`, boxShadow: 'none', resize: 'none', fieldSizing: 'content', minHeight: `${14 * 1.45 * textSize.heading}px` } as React.CSSProperties}
      />
      {edit.error && (
        <div role="alert" style={{ ...note, color: colors.danger }}>
          <FiAlertCircle size={14} aria-hidden style={{ marginTop: space.xxs, flexShrink: 0 }} />{edit.error}
        </div>
      )}
      {c && (
        <div role="alert" style={note}>
          <FiAlertCircle size={14} aria-hidden style={{ marginTop: space.xxs, flexShrink: 0, color: colors.warning }} />
          <span>
            This changed somewhere else while you were editing. Your draft is safe.
            {c.failed && <span style={{ color: colors.danger }}> Could not load the other version.</span>}
          </span>
        </div>
      )}
      {edit.confirmDiscard ? (
        <div role="alert" style={{ display: 'flex', alignItems: 'center', gap: space.md, flexWrap: 'wrap', fontSize: textSize.body }}>
          <span>Discard your changes?</span>
          <Button size="regular" colors={colors} variant="ghost" onClick={onKeepEditing}>Keep editing</Button>
          <Button size="regular" colors={colors} variant="ghost" onClick={() => onCancel(false)}
            style={{ '--pa-btn-fg': colors.danger } as React.CSSProperties}>Discard</Button>
        </div>
      ) : (
        <div ref={rowRef} style={{ display: 'flex', alignItems: 'center', gap: space.md, flexWrap: 'wrap' }}>
          {c?.server ? (
            <>
              <Button key="keep" size="regular" colors={colors} variant="primary" onClick={onKeepMine}>Keep mine</Button>
              <Button key="other" size="regular" colors={colors} variant="ghost" onClick={onUseOther}>Use the other one</Button>
            </>
          ) : c ? (
            <Button key="show" size="regular" colors={colors} variant="ghost" disabled={c.loading} onClick={onShowOther}>
              {c.loading ? 'Loading…' : 'Show the other version'}
            </Button>
          ) : (
            <Button key="save" size="regular" colors={colors} variant="primary" onClick={onSave} disabled={!dirty || saving} pending={saving} flashSuccess={false}>
              {saving ? 'Saving…' : 'Save'}
            </Button>
          )}
          <Button size="regular" colors={colors} variant="ghost" disabled={saving} onClick={() => onCancel(false)}>Cancel</Button>
          {!c && <span style={{ fontSize: textSize.caption, color: colors.textMuted }}>⌘↵ to save</span>}
        </div>
      )}
    </div>
  );
}
