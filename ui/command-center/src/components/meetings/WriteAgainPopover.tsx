/**
 * "Write again" (D9, D10): a popover under the header button with one optional
 * instruction. When the owner has edited the notes the button row becomes the
 * replace-my-edits question, answered by buttons only (Enter does nothing).
 * The instruction is typed by the owner for the model; it is never meeting text.
 */
import { useEffect, useRef, useState, type RefObject } from 'react';
import { space, textSize } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { TextField } from '../common/Field';
import { Popover } from '../common/Popover';
import { INSTRUCTION_MAX } from './useMeeting';

export function WriteAgainPopover({ open, onClose, anchorRef, edited, onSubmit }: {
  open: boolean;
  onClose: () => void;
  anchorRef: RefObject<HTMLElement>;
  edited: boolean;
  /** Resolves false when the run did not start (the popover stays). */
  onSubmit: (instruction: string, force: boolean) => Promise<boolean>;
}) {
  const { colors } = useTheme();
  const [text, setText] = useState('');
  const keepRef = useRef<HTMLButtonElement>(null);
  useEffect(() => { if (!open) setText(''); }, [open]);
  useEffect(() => { if (open && edited) keepRef.current?.focus(); }, [open, edited]);
  const over = text.length > INSTRUCTION_MAX;
  const left = INSTRUCTION_MAX - text.length;
  const go = async (force: boolean) => {
    if (over) return;
    const ok = await onSubmit(text, force);
    if (ok) onClose();
  };
  return (
    <Popover open={open} onClose={onClose} anchorRef={anchorRef} placement="bottom-end" label="Write again" minWidth={320}>
      <div style={{ display: 'flex', flexDirection: 'column', gap: space.md, width: 296 }}>
        <label style={{ fontSize: textSize.caption, color: colors.textMutedOnGlass }} htmlFor="ms-instruction">Anything to change?</label>
        <TextField
          id="ms-instruction"
          data-autofocus={edited ? undefined : true}
          value={text}
          invalid={over}
          onChange={e => setText(e.target.value)}
          placeholder="For example: focus on decisions"
          aria-label="Anything to change?"
          onKeyDown={e => {
            if (e.repeat && e.key === 'Enter') { e.preventDefault(); return; }
            if (e.key === 'Enter') { e.preventDefault(); if (!edited) void go(false); }
          }}
        />
        {text.length >= 200 && (
          <span aria-live="polite" style={{ fontSize: textSize.caption, color: over ? colors.dangerOnGlass : colors.textMutedOnGlass }}>
            {over ? `${-left} too many` : `${left} left`}
          </span>
        )}
        {edited ? (
          <div role="alert" style={{ display: 'flex', flexDirection: 'column', gap: space.md }}>
            <span style={{ fontSize: textSize.body, color: colors.text }}>This replaces your edits to the notes.</span>
            <div style={{ display: 'flex', gap: space.md, justifyContent: 'flex-end' }}>
              <Button ref={keepRef} size="regular" colors={colors} variant="ghost" onClick={onClose}>Keep my edits</Button>
              <Button size="regular" colors={colors} variant="ghost" disabled={over} flashSuccess={false} onClick={() => go(true)}>Replace my edits</Button>
            </div>
          </div>
        ) : (
          <div style={{ display: 'flex', justifyContent: 'flex-end' }}>
            <Button size="regular" colors={colors} variant="primary" disabled={over} flashSuccess={false} onClick={() => go(false)}>Write again</Button>
          </div>
        )}
      </div>
    </Popover>
  );
}
