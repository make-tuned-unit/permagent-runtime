/**
 * NotesPanel — the Notes panel on a project's Overview.
 *
 * A freeform note composer (optional title + body + Save) over the project's
 * note list (`GET /api/projects/{id}/notes`). Saving POSTs the note, which the
 * backend indexes into the Brain (best-effort) so it becomes recallable +
 * Librarian-enriched, scoped to the project — the same pipeline a dropped
 * document rides. Delete removes the row and best-effort disassociates its
 * Brain memory.
 *
 * Observability (per the #568 empty-body lesson): save/delete/list failures
 * surface inline rather than a silent catch. Styled strictly with the shared
 * Panel shell + theme tokens to match the surrounding Overview panels.
 *
 * Dictation (voice → note text): the mic button records a short clip via the
 * Web Audio API, encodes it to WAV in-browser, and POSTs it to
 * `/api/dictation/transcribe` for local (on-device) Whisper transcription; the
 * returned text is appended to the composer so the user can speak a note
 * instead of typing it (see useDictation). If dictation isn't set up on the
 * install the endpoint answers 503 and the panel shows a gentle setup hint.
 */

import { useCallback, useEffect, useRef, useState, type CSSProperties } from 'react';
import { FiTrash2, FiMic, FiSquare, FiLoader, FiExternalLink, FiCopy, FiCheck, FiChevronRight, FiEdit2, FiRefreshCw } from 'react-icons/fi';
import { api } from '../../lib/api';
import { useCommandCenter } from '../../lib/store';
import { useDictation } from '../../hooks/useDictation';
import { font, radius, space, textSize, transition } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { IconButton } from '../common/IconButton';
import { TextArea, TextField } from '../common/Field';
import { Panel } from './Panel';
import { MarkdownContent } from '../chat/MarkdownContent';
import { parseMeetingBody } from './meetingNote';
import type { Project, ProjectNote } from './types';

import { Tooltip } from '../common/Tooltip';
export function NotesPanel({ project }: { project: Project }) {
  const { colors } = useTheme();
  // White veils vanish on silver — flip to a faint graphite tint there.
  const rowVeil = colors.fillSubtle;
  // `fillSubtle` IS this idiom, tokenised (#1162). The hand-written pair it
  // replaces predates the token and was a shade off on both themes; the token
  // carries the THEME's own ink, so one name reads as a lift on the void and
  // as a shade on the pearl without a conditional here.
  const focusBrainMemory = useCommandCenter(s => s.focusBrainMemory);
  const [notes, setNotes] = useState<ProjectNote[]>([]);
  const [title, setTitle] = useState('');
  const [body, setBody] = useState('');
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [status, setStatus] = useState<'loading' | 'error' | 'ready'>('loading');
  // Notes collapse to their title row so long notes can't turn the panel into
  // an infinite scroll; expansion is per-note.
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  // "Note saved" deep link: expand + scroll + briefly highlight the target
  // note once a loaded list actually contains it (the pending id is held
  // until then — the toast can win the race with the daemon's refetch bump).
  const pendingNote = useCommandCenter(s => s.pendingNoteNavigation);
  const clearPendingNoteNavigation = useCommandCenter(s => s.clearPendingNoteNavigation);
  const [highlightId, setHighlightId] = useState<string | null>(null);
  const rowEls = useRef(new Map<string, HTMLDivElement>());
  useEffect(() => {
    if (!pendingNote || pendingNote.projectId !== project.id) return;
    const { noteId } = pendingNote;
    if (!notes.some(n => n.id === noteId)) return; // hold until it loads
    setExpanded(prev => new Set(prev).add(noteId));
    setHighlightId(noteId);
    clearPendingNoteNavigation();
    requestAnimationFrame(() => {
      rowEls.current.get(noteId)?.scrollIntoView({ behavior: 'smooth', block: 'center' });
    });
    const t = setTimeout(() => setHighlightId(null), 2600);
    return () => clearTimeout(t);
  }, [pendingNote, notes, project.id, clearPendingNoteNavigation]);
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const copiedTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const loadGeneration = useRef(0);

  useEffect(() => () => { if (copiedTimer.current) clearTimeout(copiedTimer.current); }, []);

  // Editing: one note at a time, raw markdown in a plain textarea.
  const [editing, setEditing] = useState<{ id: string; draft: string; error: string | null } | null>(null);
  // Meeting notes whose summary was edited by hand in this session (the list
  // may also say so via `summary_edited`).
  const [editedLocal, setEditedLocal] = useState<Set<string>>(new Set());
  const editingDirty = !!editing && editing.draft !== (notes.find(n => n.id === editing.id)?.body ?? '');
  const confirmDiscard = () => !editingDirty || window.confirm('Discard your unsaved changes to this note?');

  // Closing the window or tab with unsaved edits asks first.
  useEffect(() => {
    if (!editingDirty) return;
    const guard = (e: BeforeUnloadEvent) => { e.preventDefault(); e.returnValue = ''; };
    window.addEventListener('beforeunload', guard);
    return () => window.removeEventListener('beforeunload', guard);
  }, [editingDirty]);

  const startEdit = (note: ProjectNote) => {
    if (editing && editing.id !== note.id && !confirmDiscard()) return;
    setExpanded(prev => new Set(prev).add(note.id));
    setEditing({ id: note.id, draft: note.body, error: null });
  };
  const cancelEdit = () => { if (confirmDiscard()) setEditing(null); };

  // Optimistic: the new body shows at once; a failure restores the old body and
  // reopens the editor with the draft intact.
  const saveEdit = async () => {
    if (!editing) return;
    const { id, draft } = editing;
    const before = notes.find(n => n.id === id);
    if (!before || draft === before.body) { setEditing(null); return; }
    setNotes(prev => prev.map(n => (n.id === id ? { ...n, body: draft } : n)));
    setEditing(null);
    try {
      const saved = await api.updateProjectNote(project.id, id, draft);
      setNotes(prev => prev.map(n => (n.id === id
        ? { ...n, body: draft, updated_at: saved && typeof saved === 'object' && saved.updated_at ? saved.updated_at : n.updated_at }
        : n)));
      setEditedLocal(prev => new Set(prev).add(id));
    } catch (e) {
      setNotes(prev => prev.map(n => (n.id === id ? { ...n, body: before.body } : n)));
      const status = (e as { status?: number }).status;
      setEditing({
        id, draft,
        error: status === 404 || status === 405
          ? 'Editing needs a newer Permagent service'
          : `Couldn't save changes: ${(e as Error).message || 'request failed'}`,
      });
    }
  };

  const toggleExpanded = (id: string) => {
    if (editing?.id === id && expanded.has(id)) {
      if (!confirmDiscard()) return;
      setEditing(null);
    }
    setExpanded(prev => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id); else next.add(id);
      return next;
    });
  };

  // One-click copy of the full note (title + body) — for pasting straight
  // into a coding agent. Mirrors the backend's note_memory_content shape.
  const copyNote = async (note: ProjectNote) => {
    const text = note.title ? `${note.title}\n\n${note.body}` : note.body;
    try {
      await navigator.clipboard.writeText(text);
      setCopiedId(note.id);
      if (copiedTimer.current) clearTimeout(copiedTimer.current);
      copiedTimer.current = setTimeout(() => setCopiedId(null), 1500);
      return true;
    } catch {
      setError("Couldn't copy note to clipboard");
      return false;
    }
  };

  // Dictation: append transcribed speech to the composer body.
  const appendDictation = useCallback((text: string) => {
    setBody(prev => (prev.trim() ? `${prev.trim()} ${text}` : text));
  }, []);
  const { state: dictation, error: dictationError, toggle: toggleDictation } = useDictation(appendDictation);

  // #629 multi-client liveness: `project_changed` (change=notes) from another
  // device refetches this list.
  const projectsRev = useCommandCenter(s => s.projectsRev);

  // Resolves `false` when the load failed (or was superseded) so the retry
  // button can only tick over a load that actually landed.
  const load = useCallback(async () => {
    const generation = ++loadGeneration.current;
    try {
      const nextNotes = await api.listProjectNotes(project.id);
      if (generation !== loadGeneration.current) return false;
      if (!Array.isArray(nextNotes)) throw new Error('Invalid notes response');
      setNotes(nextNotes);
      setStatus('ready');
      return true;
    } catch {
      if (generation !== loadGeneration.current) return false;
      setStatus('error');
      return false;
    }
  }, [project.id]);

  useEffect(() => { load(); }, [load, projectsRev]);

  // Resolves `false` on failure: the error is surfaced inline, so the Save
  // button must not tick over a note that never persisted.
  const save = useCallback(async () => {
    const trimmed = body.trim();
    if (!trimmed || saving) return false;
    setError(null);
    setSaving(true);
    try {
      const created = await api.createProjectNote(project.id, {
        title: title.trim() || undefined,
        body: trimmed,
      });
      // Optimistic prepend (newest first), then clear the composer.
      setNotes(prev => [created, ...prev]);
      setTitle('');
      setBody('');
      return true;
    } catch (e) {
      setError(`Couldn't save note: ${(e as Error).message || 'request failed'}`);
      return false;
    } finally {
      setSaving(false);
    }
  }, [project.id, title, body, saving]);

  const remove = async (note: ProjectNote) => {
    setError(null);
    try {
      const res = await api.deleteProjectNote(project.id, note.id);
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      setNotes(prev => prev.filter(n => n.id !== note.id));
      return true;
    } catch (e) {
      setError(`Couldn't delete note: ${(e as Error).message || 'request failed'}`);
      return false;
    }
  };

  // Close the loop: focus this note's Brain memory. The note's own text is the
  // preview so the Brain renders it even before the Librarian enriches it (fresh,
  // description-less writes aren't in the graph yet); the live graph copy wins
  // once present. `text` mirrors the backend's note_memory_content(title, body).
  const viewInBrain = (note: ProjectNote) => {
    if (!note.memory_key) return;
    const text = note.title ? `${note.title}\n\n${note.body}` : note.body;
    focusBrainMemory({ key: note.memory_key, preview: { text, description: null, timestamp: note.created_at } });
  };

  return (
    <Panel
      title="Notes"
      action={<span style={{ fontSize: textSize.caption1, color: colors.textMuted }}>{notes.length} note{notes.length !== 1 ? 's' : ''}</span>}
    >
      {/* Composer */}
      <div style={{ display: 'flex', flexDirection: 'column', gap: space.sm, marginBottom: notes.length ? 10 : 0 }}>
        {/* C4: the composer fields are the Field primitive (rim, hover rim,
            the global focus ring) — their rings were suppressed inline. */}
        <TextField
          value={title}
          onChange={e => setTitle(e.target.value)}
          aria-label="Note title"
          placeholder="Title (optional)"
          style={{ fontFamily: font.body }}
        />
        <TextArea
          value={body}
          onChange={e => setBody(e.target.value)}
          onKeyDown={e => {
            // Cmd/Ctrl+Enter saves — quick capture without reaching for the mouse.
            if ((e.metaKey || e.ctrlKey) && e.key === 'Enter') { e.preventDefault(); save(); }
          }}
          aria-label="Note content"
          placeholder="Write a note… it lands in your project's Brain."
          rows={3}
          style={{ minHeight: 56, fontFamily: font.body, lineHeight: 1.5 }}
        />
        <div style={{ display: 'flex', alignItems: 'center', gap: space.md }}>
          <Button size="large"
            colors={colors}
            variant="ghostOn"
            onClick={save}
            disabled={!body.trim() || saving}
            style={{
              '--pa-btn-bg': colors.cyanSoft,
              '--pa-btn-border': colors.borderHi,
              '--pa-btn-weight': 600,
              fontFamily: font.body,
            } as CSSProperties}
          >
            {saving ? 'Saving…' : 'Save note'}
          </Button>
          <Tooltip content={dictation === 'recording' ? 'Stop and transcribe'
                : dictation === 'transcribing' ? 'Transcribing…'
                : 'Dictate a note'}>
            {/* A tab stop only while the button is disabled (R2-L). */}
            <span tabIndex={dictation === 'transcribing' ? 0 : -1} style={{ display: 'inline-flex' }}>
              <IconButton
                colors={colors}
                size="large"
                onClick={toggleDictation}
                disabled={dictation === 'transcribing'}
                label="Dictate a note"
                style={{
                  '--pa-btn-bg': dictation === 'recording' ? colors.danger : rowVeil,
                  '--pa-btn-fg': dictation === 'recording' ? colors.textOnAccent : colors.textDim,
                  '--pa-btn-border': dictation === 'recording' ? colors.danger : colors.border,
                  '--pa-btn-bg-hover': dictation === 'recording' ? colors.danger : colors.surfaceHi,
                  '--pa-btn-fg-hover': dictation === 'recording' ? colors.textOnAccent : colors.text,
                  '--pa-btn-border-hover': dictation === 'recording' ? colors.danger : colors.borderHi,
                  // Beside the large Save capsule: the same 28px height.
                } as CSSProperties}
              >
                {dictation === 'transcribing'
                  ? <FiLoader size={13} className="pa-spin" />
                  : dictation === 'recording'
                    ? <FiSquare size={12} />
                    : <FiMic size={13} />}
              </IconButton>
            </span>
          </Tooltip>
          <span style={{ fontSize: textSize.caption1, color: colors.textMuted }}>
            {dictation === 'recording' ? 'Recording — tap to stop'
              : dictation === 'transcribing' ? 'Transcribing…'
              : '⌘↵ to save'}
          </span>
        </div>
      </div>

      {(error || dictationError) && (
        <div style={{ fontSize: textSize.micro, color: colors.danger, marginBottom: space.md }}>{error || dictationError}</div>
      )}

      {status === 'loading' && (
        <div style={{ fontSize: textSize.micro, color: colors.textDim }}>Loading notes…</div>
      )}

      {status === 'error' && (
        <div style={{ display: 'flex', alignItems: 'center', gap: space.lg }}>
          <span style={{ fontSize: textSize.micro, color: colors.danger }}>Couldn't load notes.</span>
          <Button size="legacy"
            colors={colors}
            variant="bare"
            className="hover:underline"
            onClick={load}
            style={{
              '--pa-btn-fg': colors.accentText,
              '--pa-btn-bg-hover': 'transparent',
              '--pa-btn-pad': '0',
              '--pa-btn-weight': 600,
              fontFamily: font.body,
              fontSize: textSize.micro,
            } as CSSProperties}
          >
            Retry
          </Button>
        </div>
      )}

      {status === 'ready' && notes.length > 0 && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: space.sm }}>
          {notes.map(note => {
            const isOpen = expanded.has(note.id);
            return (
              // C4: a hover group — the row's fill steps up the fill ladder
              // (fillSubtle -> fillHover) on hover AND while keyboard focus is
              // in it, instantly; it was a JS border-colour swap with no
              // keyboard path. The border keeps only the 'just saved' cyan
              // highlight and its slow settle.
              <div
                key={note.id}
                ref={el => {
                  if (el) rowEls.current.set(note.id, el);
                  else rowEls.current.delete(note.id);
                }}
                className="pa-hover-group"
                style={{
                  '--pa-hover-bg': rowVeil,
                  '--pa-hover-fill': colors.fillHover,
                  borderRadius: radius.md,
                  border: `1px solid ${highlightId === note.id ? colors.cyan : colors.border}`,
                  transition: 'border-color 600ms',
                } as CSSProperties}
              >
                {/* Keep the disclosure control separate from copy/delete actions. */}
                <div style={{ display: 'flex', alignItems: 'center', gap: space.sm, padding: `${space.md}px ${space.lg}px` }}>
                  <button
                    type="button"
                    className="pa-btn pa-btn--row"
                    aria-expanded={isOpen}
                    aria-label={`${isOpen ? 'Collapse' : 'Expand'} note: ${note.title || firstLine(note.body)}`}
                    aria-controls={isOpen ? `note-body-${note.id}` : undefined}
                    onClick={() => toggleExpanded(note.id)}
                    style={{
                      appearance: 'none', background: 'transparent', border: 0, color: 'inherit',
                      font: 'inherit', textAlign: 'left', padding: 0,
                      display: 'flex', alignItems: 'center', gap: space.sm,
                      flex: 1, minWidth: 0, cursor: 'pointer', userSelect: 'none',
                    }}
                  >
                    <FiChevronRight
                      size={12}
                      style={{
                        color: colors.textDim, flexShrink: 0,
                        transform: isOpen ? 'rotate(90deg)' : 'none', transition: transition('hover', 'transform'),
                      }}
                    />
                    <span style={{
                      flex: 1, minWidth: 0, fontSize: textSize.caption, fontWeight: 600, color: colors.text,
                      whiteSpace: 'nowrap', overflow: 'hidden', textOverflow: 'ellipsis',
                    }}>
                      {note.title || firstLine(note.body)}
                    </span>
                    <span style={{ fontSize: textSize.micro, color: colors.textDim, flexShrink: 0 }}>{relativeTime(note.created_at)}</span>
                  </button>
                  <Tooltip content="Edit note">
                    <IconButton
                      colors={colors}
                      size="small"
                      onClick={() => startEdit(note)}
                      label="Edit note"
                      style={{ '--pa-btn-fg': colors.textMuted, '--pa-btn-fg-hover': colors.accentText } as CSSProperties}
                    >
                      <FiEdit2 size={13} />
                    </IconButton>
                  </Tooltip>
                  <Tooltip content="Copy note">
                    <IconButton
                      colors={colors}
                      size="small"
                      // Deliberately does not hand the promise back: this button
                      // already answers with its own ✓/copy icon swap, so a
                      // spinner and a tick over the top would say it twice.
                      onClick={() => { copyNote(note); }}
                      label="Copy note"
                      style={{
                        '--pa-btn-fg': copiedId === note.id ? colors.accentText : colors.textMuted,
                        '--pa-btn-fg-hover': colors.accentText,
                      } as CSSProperties}
                    >
                      {copiedId === note.id ? <FiCheck size={13} /> : <FiCopy size={13} />}
                    </IconButton>
                  </Tooltip>
                  <Tooltip content="Delete note">
                    <IconButton
                      colors={colors}
                      size="small"
                      onClick={() => { return remove(note); }}
                      label="Delete note"
                      style={{ '--pa-btn-fg-hover': colors.danger } as CSSProperties}
                    >
                      <FiTrash2 size={13} />
                    </IconButton>
                  </Tooltip>
                </div>
                {isOpen && (
                  <div id={`note-body-${note.id}`} style={{ padding: '0 10px 8px 29px' }}>
                    {editing?.id === note.id ? (
                      <div style={{ display: 'flex', flexDirection: 'column', gap: space.sm }}>
                        <TextArea
                          value={editing.draft}
                          onChange={e => setEditing({ ...editing, draft: e.target.value, error: null })}
                          onKeyDown={e => {
                            if ((e.metaKey || e.ctrlKey) && e.key === 'Enter') { e.preventDefault(); void saveEdit(); }
                            if (e.key === 'Escape') { e.preventDefault(); cancelEdit(); }
                          }}
                          aria-label="Edit note content"
                          rows={10}
                          style={{ minHeight: 120, fontFamily: font.mono, fontSize: textSize.caption, lineHeight: 1.5 }}
                        />
                        {editing.error && (
                          <div role="alert" style={{ fontSize: textSize.micro, color: colors.danger }}>{editing.error}</div>
                        )}
                        <div style={{ display: 'flex', gap: space.sm }}>
                          <Button size="regular" colors={colors} variant="ghostOn" onClick={() => { void saveEdit(); }}
                            disabled={!editingDirty}
                            style={{ '--pa-btn-bg': colors.cyanSoft, '--pa-btn-border': colors.borderHi, '--pa-btn-weight': 600, fontFamily: font.body } as CSSProperties}>
                            Save changes
                          </Button>
                          <Button size="regular" colors={colors} variant="ghost" onClick={cancelEdit}>Cancel</Button>
                        </div>
                      </div>
                    ) : (
                      <>
                        <NoteContent note={note} />
                        {parseMeetingBody(note.body) && (note.recording_id || null) && (
                          <WriteAgain
                            projectId={project.id}
                            meetingId={note.recording_id as string}
                            edited={!!note.summary_edited || editedLocal.has(note.id)}
                            onDone={() => { void load(); }}
                          />
                        )}
                      </>
                    )}
                    {note.memory_key && (
                      <div style={{ marginTop: space.xs }}>
                        <Tooltip content="View this note in your Brain">
                          <Button size="legacy"
                            colors={colors}
                            variant="bare"
                            // `contents` dissolves Button's `.pa-btn__label`
                            // wrapper so the label and its icon stay the
                            // button's own centred flex row, gap and all.
                            className="hover:underline"
                            onClick={() => viewInBrain(note)}
                            style={{
                              '--pa-btn-fg': colors.accentText,
                              '--pa-btn-bg-hover': 'transparent',
                              '--pa-btn-pad': '0',
                              '--pa-btn-weight': 600,
                              gap: space.xs,
                              fontFamily: font.body,
                              fontSize: textSize.micro,
                            } as CSSProperties}
                          >
                            View in Brain <FiExternalLink size={9} />
                          </Button>
                        </Tooltip>
                      </div>
                    )}
                  </div>
                )}
              </div>
            );
          })}
        </div>
      )}
    </Panel>
  );
}

/** Collapsed-row label for an untitled note: its first non-empty line. */
function firstLine(body: string): string {
  const line = body.split('\n').find(l => l.trim());
  return line ? line.trim() : '(empty note)';
}

/** Compact relative time ("just now", "3h ago", "2d ago"), falling back to a
 *  date for older notes. The backend stores an ISO-8601 UTC timestamp. */
function relativeTime(iso: string): string {
  const then = new Date(iso.endsWith('Z') || iso.includes('+') ? iso : `${iso}Z`).getTime();
  if (Number.isNaN(then)) return iso;
  const secs = Math.max(0, Math.floor((Date.now() - then) / 1000));
  if (secs < 45) return 'just now';
  const mins = Math.floor(secs / 60);
  if (mins < 60) return `${mins}m ago`;
  const hrs = Math.floor(mins / 60);
  if (hrs < 24) return `${hrs}h ago`;
  const days = Math.floor(hrs / 24);
  if (days < 7) return `${days}d ago`;
  try {
    return new Date(then).toLocaleDateString(undefined, { year: 'numeric', month: 'short', day: 'numeric' });
  } catch {
    return iso;
  }
}

/** A note body: markdown for ordinary notes; for a meeting note the summary,
 *  a quiet provenance caption, the user's own notes, and the transcript behind
 *  a disclosure that renders nothing until opened. */
function NoteContent({ note }: { note: ProjectNote }) {
  const { colors } = useTheme();
  const [showTranscript, setShowTranscript] = useState(false);
  const meeting = parseMeetingBody(note.body);
  const text = { fontSize: textSize.caption, color: colors.textMuted, lineHeight: 1.5, overflowWrap: 'anywhere' as const };
  if (!meeting) return <div style={text}><MarkdownContent content={note.body} /></div>;
  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: space.sm }}>
      {meeting.summary && <div style={text}><MarkdownContent content={meeting.summary} /></div>}
      {meeting.provenance && (
        <div style={{ fontSize: textSize.micro, color: colors.textDim }}>{meeting.provenance}</div>
      )}
      {meeting.userNotes && (
        <section aria-label="Your notes" style={{
          borderLeft: `2px solid ${colors.cyan}`, padding: `${space.xs}px ${space.md}px`,
          background: colors.fillSubtle, borderRadius: radius.sm,
        }}>
          <div style={{ fontSize: textSize.micro, fontWeight: 600, color: colors.accentText, marginBottom: space.xs }}>
            Your notes · written by you
          </div>
          <div style={{ ...text, color: colors.text }}><MarkdownContent content={meeting.userNotes} /></div>
        </section>
      )}
      <div>
        <button
          type="button"
          className="pa-btn pa-btn--row"
          aria-expanded={showTranscript}
          onClick={() => setShowTranscript(v => !v)}
          style={{
            appearance: 'none', background: 'transparent', border: 0, padding: 0, cursor: 'pointer',
            font: 'inherit', fontSize: textSize.micro, fontWeight: 600, color: colors.accentText,
            display: 'inline-flex', alignItems: 'center', gap: space.xs,
          }}
        >
          <FiChevronRight size={11} style={{ transform: showTranscript ? 'rotate(90deg)' : 'none' }} />
          {showTranscript ? 'Hide transcript' : 'Show transcript'}
        </button>
        {showTranscript && (
          <div
            role="region"
            aria-label="Transcript"
            tabIndex={0}
            style={{ ...text, marginTop: space.xs, whiteSpace: 'pre-wrap', maxHeight: 360, overflowY: 'auto' }}
          >
            {meeting.transcript}
          </div>
        )}
      </div>
    </div>
  );
}

const INSTRUCTION_MAX = 240;
const POLL_MS = 2000;
const POLL_MAX = 90; // ~3 minutes

/** "Write again" for a meeting note: optional one-time instruction, then the
 *  write-up re-runs for the same recording; progress comes from the triage
 *  receipt and the note list refreshes when it settles. */
function WriteAgain({ projectId, meetingId, edited, onDone }: {
  projectId: string; meetingId: string; edited: boolean; onDone: () => void;
}) {
  const { colors } = useTheme();
  const [open, setOpen] = useState(false);
  const [instruction, setInstruction] = useState('');
  const [phase, setPhase] = useState<'idle' | 'running'>('idle');
  const [message, setMessage] = useState<string | null>(null);
  const alive = useRef(true);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  useEffect(() => () => { alive.current = false; if (timer.current) clearTimeout(timer.current); }, []);

  const tooLong = instruction.length > INSTRUCTION_MAX;

  const poll = (attempt: number) => {
    timer.current = setTimeout(async () => {
      if (!alive.current) return;
      try {
        const r = await api.getMeetingTriage(projectId, meetingId);
        if (!alive.current) return;
        if (r.status === 'completed' || r.status === 'failed' || r.status === 'skipped') {
          setPhase('idle');
          setMessage(r.status === 'completed' ? 'Write-up updated.' : `Write-up ${r.status}${r.lastError ? `: ${r.lastError}` : '.'}`);
          onDone();
          return;
        }
      } catch { /* keep polling until the budget runs out */ }
      if (attempt >= POLL_MAX) {
        setPhase('idle');
        setMessage('Still working — check back shortly.');
        onDone();
        return;
      }
      poll(attempt + 1);
    }, POLL_MS);
  };

  const submit = async () => {
    if (tooLong || phase === 'running') return;
    if (edited && !window.confirm('This replaces your edits to the summary. Write again?')) return;
    setMessage(null);
    setPhase('running');
    try {
      const trimmed = instruction.trim();
      await api.regenerateMeeting(meetingId, trimmed || undefined);
      setOpen(false);
      setInstruction('');
      poll(1);
    } catch (e) {
      setPhase('idle');
      const status = (e as { status?: number }).status;
      setMessage(status === 404 || status === 405
        ? 'Writing again needs a newer Permagent service'
        : `Couldn't start the write-up: ${(e as Error).message || 'request failed'}`);
    }
  };

  return (
    <div style={{ marginTop: space.sm, display: 'flex', flexDirection: 'column', gap: space.xs }}>
      <div style={{ display: 'flex', alignItems: 'center', gap: space.sm }}>
        <Button size="legacy" colors={colors} variant="bare" className="hover:underline"
          disabled={phase === 'running'}
          aria-expanded={open}
          onClick={() => setOpen(v => !v)}
          style={{ '--pa-btn-fg': colors.accentText, '--pa-btn-bg-hover': 'transparent', '--pa-btn-pad': '0', '--pa-btn-weight': 600,
            gap: space.xs, fontFamily: font.body, fontSize: textSize.micro } as CSSProperties}>
          {phase === 'running' ? <FiLoader size={10} className="pa-spin" /> : <FiRefreshCw size={10} />}
          {phase === 'running' ? 'Writing…' : 'Write again'}
        </Button>
        {message && <span role="status" style={{ fontSize: textSize.micro, color: colors.textMuted }}>{message}</span>}
      </div>
      {open && phase !== 'running' && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: space.xs }}>
          <TextField
            value={instruction}
            onChange={e => setInstruction(e.target.value)}
            onKeyDown={e => { if (e.key === 'Enter') { e.preventDefault(); void submit(); } }}
            aria-label="Instruction for this write-up (optional)"
            placeholder="Optional, one time: e.g. focus on decisions"
            invalid={tooLong}
          />
          <div style={{ display: 'flex', alignItems: 'center', gap: space.md }}>
            <Button size="regular" colors={colors} variant="ghostOn" disabled={tooLong} onClick={() => { void submit(); }}>
              Rewrite summary
            </Button>
            <span aria-live="polite" style={{ fontSize: textSize.micro, color: tooLong ? colors.danger : colors.textDim }}>
              {instruction.length}/{INSTRUCTION_MAX}
            </span>
          </div>
        </div>
      )}
    </div>
  );
}
