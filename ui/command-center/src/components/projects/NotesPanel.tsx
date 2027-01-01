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

import { Fragment, useCallback, useEffect, useRef, useState, type CSSProperties } from 'react';
import { FiTrash2, FiMic, FiSquare, FiLoader, FiExternalLink, FiCopy, FiCheck, FiChevronRight, FiEdit2 } from 'react-icons/fi';
import { api } from '../../lib/api';
import { useCommandCenter } from '../../lib/store';
import { useDictation } from '../../hooks/useDictation';
import { font, radius, space, textSize, transition } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { ConfirmDialog } from '../common/ConfirmDialog';
import { IconButton } from '../common/IconButton';
import { TextArea, TextField } from '../common/Field';
import { Panel } from './Panel';
import { MarkdownContent } from '../chat/MarkdownContent';
import { isMeetingNote, parseMeetingBody } from './meetingNote';
import type { Project, ProjectNote } from './types';

import { Tooltip } from '../common/Tooltip';

interface EditingState {
  id: string;
  kind: 'note';
  draft: string;
  /** The text the editor opened on (dirty = draft differs). */
  original: string;
  /** The service version (`updated_at`) the editor opened on; sent back with Save. */
  baseUpdatedAt: string | null;
  phase: 'editing' | 'saving';
  error: string | null;
  /** The service moved under the editor: its version is shown beside the draft. */
  conflict: { server: { text: string; updatedAt: string | null } | null; loading: boolean; failed: boolean } | null;
  /** First Cancel/Esc on a dirty draft asks; the second discards. */
  confirmDiscard: boolean;
}
/** The version an edit is based on: the service's opaque token when it sends one, else `updated_at`. */
function versionOf(n: ProjectNote): string | null {
  return n.versionToken ?? n.updated_at ?? null;
}
function newEditing(id: string, text: string, baseUpdatedAt: string | null): EditingState {
  return { id, kind: 'note', draft: text, original: text, baseUpdatedAt, phase: 'editing', error: null, conflict: null, confirmDiscard: false };
}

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
  const [confirmDelete, setConfirmDelete] = useState<ProjectNote | null>(null);
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const copiedTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const loadGeneration = useRef(0);

  useEffect(() => () => { if (copiedTimer.current) clearTimeout(copiedTimer.current); }, []);

  // ── Opening a meeting ──────────────────────────────────────────────────────
  // A meeting note's row opens the meeting page (`openMeeting(meetingId, noteId)`).
  // The page needs the meetings routes; a service without them (401/404/405)
  // keeps the note readable here, in place, as before (the fail-closed body
  // parse). A 404 is remembered per recording; only a 401/405 says the whole
  // route is missing.
  const openMeetingPage = useCommandCenter(s => s.openMeeting);
  const routeMissing = useRef(false);
  const missing = useRef(new Set<string>());
  const [legacyOpen, setLegacyOpen] = useState<Set<string>>(new Set());
  const [opening, setOpening] = useState<string | null>(null);
  const openMeeting = useCallback(async (note: ProjectNote) => {
    const meetingId = note.recording_id as string;
    const legacy = () => setLegacyOpen(prev => { const n = new Set(prev); if (n.has(note.id)) n.delete(note.id); else n.add(note.id); return n; });
    if (routeMissing.current || missing.current.has(meetingId)) { legacy(); return; }
    setRowNotice(n => (n?.id === note.id ? null : n));
    setOpening(note.id);
    try {
      const m = await api.getMeeting(meetingId);
      if (!m || typeof m !== 'object' || typeof (m as { updatedAt?: unknown }).updatedAt !== 'string') { missing.current.add(meetingId); legacy(); return; }
      openMeetingPage(meetingId, note.id, note.title);
    } catch (e) {
      const status = (e as { status?: number }).status;
      if (status === 401 || status === 405) { routeMissing.current = true; legacy(); }
      else if (status === 404) { missing.current.add(meetingId); legacy(); }
      else setRowNotice({ id: note.id, text: "Couldn't open this meeting. Try again." });
    } finally { setOpening(null); }
  }, [openMeetingPage]);

  // ── Editing ───────────────────────────────────────────────────────────────
  // One note at a time. A meeting note edits ONLY its summary (through the
  // summary route); every other note edits its body. The editor holds the
  // version it was opened on; a save sends it back and a mismatch is a
  // conflict, never a silent overwrite. The editor stays open ("Saving…")
  // until the request settles.
  const [editing, setEditing] = useState<EditingState | null>(null);
  // Unsaved drafts of notes the user moved away from, by note id.
  const [parked, setParked] = useState<Record<string, EditingState>>({});
  const editingRef = useRef<EditingState | null>(null);
  editingRef.current = editing;
  // A message about one note's Edit, shown in that note's row.
  const [rowNotice, setRowNotice] = useState<{ id: string; text: string } | null>(null);
  const editorRef = useRef<HTMLTextAreaElement>(null);
  const [focusEditFor, setFocusEditFor] = useState<string | null>(null);

  // Focus: into the textarea when an editor opens; back to the note's Edit
  // button when it closes.
  useEffect(() => { if (editing?.id) editorRef.current?.focus(); }, [editing?.id]);
  useEffect(() => {
    if (!focusEditFor) return;
    rowEls.current.get(focusEditFor)?.querySelector<HTMLElement>('[aria-label="Edit note"]')?.focus();
    setFocusEditFor(null);
  }, [focusEditFor]);

  // Park a dirty editor (its draft survives switching away and back).
  const parkCurrent = () => {
    const cur = editingRef.current;
    if (!cur || cur.phase === 'saving') return;
    if (cur.draft !== cur.original) setParked(prev => ({ ...prev, [cur.id]: { ...cur, confirmDiscard: false } }));
  };
  const dropParked = (id: string) =>
    setParked(prev => { if (!(id in prev)) return prev; const { [id]: _drop, ...rest } = prev; return rest; });
  const closeEditor = (id: string) => {
    setEditing(null);
    dropParked(id);
    setFocusEditFor(id);
  };
  const editStarting = useRef(new Set<string>());
  const startEdit = async (note: ProjectNote) => {
    if (editingRef.current?.phase === 'saving' || isMeetingNote(note)) return;
    // A second click while the first one's fetch is in flight does nothing.
    if (editStarting.current.has(note.id)) return;
    editStarting.current.add(note.id);
    try { await startEditInner(note); } finally { editStarting.current.delete(note.id); }
  };
  const startEditInner = async (note: ProjectNote) => {
    if (editingRef.current?.id === note.id) { editorRef.current?.focus(); return; }
    setRowNotice(null);
    const resume = parked[note.id];
    let next: EditingState;
    if (resume) {
      next = resume;
    } else {
      next = newEditing(note.id, note.body, versionOf(note));
    }
    // Read the editor as it is NOW (typing may have happened during the fetch)
    // and park it through that, never from the state captured at click time.
    const cur = editingRef.current;
    if (cur?.phase === 'saving') return;
    if (cur && cur.draft !== cur.original) {
      const keep = { ...cur, confirmDiscard: false };
      setParked(prev => ({ ...prev, [keep.id]: keep }));
    }
    setError(null);
    setExpanded(prev => new Set(prev).add(note.id));
    dropParked(note.id);
    setEditing(next);
  };

  /** Cancel button, or Esc (`fromKey`). A held key must never confirm: the
   *  second step of the discard is the button only. */
  const requestCancel = (fromKey = false) => {
    if (!editing || editing.phase === 'saving') return;
    if (editing.draft === editing.original) { closeEditor(editing.id); return; }
    if (editing.confirmDiscard) { if (!fromKey) closeEditor(editing.id); return; }
    setEditing({ ...editing, confirmDiscard: true });
  };

  /** The version of the edited text the panel currently knows the service holds. */
  const knownVersion = (e: EditingState): { text: string; updatedAt: string | null } | null => {
    const n = notes.find(x => x.id === e.id);
    return n ? { text: n.body, updatedAt: versionOf(n) } : null;
  };

  const saveEdit = async () => {
    const cur = editing;
    if (!cur || cur.phase === 'saving' || cur.draft === cur.original) return;
    const id = cur.id;
    const note = notes.find(n => n.id === id);
    if (!note) { setEditing({ ...cur, error: 'This note was deleted elsewhere. Your draft is kept here.' }); return; }
    // Never write without the version the edit was based on.
    const base = cur.baseUpdatedAt;
    if (!base) {
      setEditing({ ...cur, error: "This version can't be saved safely. Copy your draft, reload the note and try again." });
      return;
    }
    // Changed under the open editor (a reload, another device): do not rebase silently.
    const known = knownVersion(cur);
    if (known && known.updatedAt && known.updatedAt !== base) {
      setEditing({ ...cur, error: null, conflict: { server: known, loading: false, failed: false } });
      return;
    }
    setEditing({ ...cur, phase: 'saving', error: null, conflict: null });
    const settle = (patch: Partial<EditingState>) =>
      setEditing(e => (e && e.id === id && e.phase === 'saving' ? { ...e, phase: 'editing', ...patch } : e));
    try {
      {
        const saved = await api.updateProjectNote(project.id, id, cur.draft, base);
        const newVersion = saved && typeof saved === 'object' && (saved.versionToken || saved.updated_at) ? (saved.versionToken ?? saved.updated_at) : null;
        setNotes(prev => prev.map(n => (n.id === id ? {
          ...n, body: cur.draft, updated_at: saved?.updated_at ?? n.updated_at,
          ...(newVersion && saved?.versionToken ? { versionToken: saved.versionToken } : {}),
        } : n)));
        if (!newVersion) void load(); // never guess the new version
      }
      setEditing(e => (e && e.id === id ? null : e));
      dropParked(id);
      setFocusEditFor(id);
    } catch (e) {
      const status = (e as { status?: number }).status;
      if (status === 409) {
        settle({ conflict: { server: null, loading: false, failed: false } });
      } else if (status === 422) {
        // A meeting note is edited on its meeting page (reason: meeting_note).
        settle({ error: 'A meeting is edited on its meeting page.' });
      } else if (status === 404 || status === 405) {
        // Distinguish "deleted elsewhere" from "this service has no such route".
        let gone = false;
        try {
          const list = await api.listProjectNotes(project.id);
          gone = Array.isArray(list) && !list.some(n => n.id === id);
        } catch { /* cannot tell: assume the route is missing */ }
        settle({ error: gone ? 'This note was deleted elsewhere. Your draft is kept here.' : 'Editing is not available in this version of Permagent yet. Your draft is still here.' });
      } else {
        settle({ error: "Couldn't save changes. Your draft is still here." });
      }
    }
  };

  // Conflict: load the service's current version beside the draft.
  const reloadConflict = async () => {
    const cur = editing;
    if (!cur) return;
    const id = cur.id;
    const patch = (c: EditingState['conflict'], error: string | null = null) =>
      setEditing(e => (e && e.id === id ? { ...e, conflict: c, error } : e));
    patch({ server: null, loading: true, failed: false });
    try {
      {
        const list = await api.listProjectNotes(project.id);
        const fresh = Array.isArray(list) ? list.find(n => n.id === id) : undefined;
        if (!fresh) { patch(null, 'This note was deleted elsewhere. Your draft is kept here.'); return; }
        setNotes(list);
        patch({ server: { text: fresh.body, updatedAt: versionOf(fresh) }, loading: false, failed: false });
      }
    } catch {
      patch({ server: null, loading: false, failed: true });
    }
  };
  // Keep my draft: take the service's version as the new base, so the next Save is deliberate.
  const keepDraftOverServer = () => {
    setEditing(e => (e && e.conflict?.server ? { ...e, baseUpdatedAt: e.conflict.server.updatedAt, conflict: null } : e));
  };

  const toggleExpanded = (id: string) => {
    setRowNotice(n => (n?.id === id ? null : n));
    if (editing?.id === id && expanded.has(id)) {
      if (editing.phase === 'saving') return;
      // Collapsing keeps a dirty draft (no prompt); Edit brings it back.
      parkCurrent();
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
  const {
    state: dictation, error: dictationError, toggle: toggleDictation,
    retry: retryDictation, discard: discardDictation,
  } = useDictation(appendDictation);
  // `unsent` too: the last recording has to be sent or discarded first.
  const micDisabled = dictation === 'transcribing' || dictation === 'unsent';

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
      setError("Couldn't delete the note. Try again.");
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
                : dictation === 'unsent' ? 'Try again or discard your last recording first'
                : 'Dictate a note'}>
            {/* A tab stop only while the button is disabled (R2-L). */}
            <span tabIndex={micDisabled ? 0 : -1} style={{ display: 'inline-flex' }}>
              <IconButton
                colors={colors}
                size="large"
                onClick={toggleDictation}
                disabled={micDisabled}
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

      {error && (
        <div style={{ fontSize: textSize.micro, color: colors.danger, marginBottom: space.md }}>{error}</div>
      )}

      {dictationError && (
        <div className="pa-enter" style={{ fontSize: textSize.micro, color: colors.danger, marginBottom: space.md }}>{dictationError}</div>
      )}

      {dictation === 'unsent' && (
        <div className="pa-enter" style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: space.lg, marginBottom: space.md }}>
          <span style={{ fontSize: textSize.micro, color: colors.textMuted }}>Your recording is kept while Notes stays open.</span>
          {([['Try again', retryDictation], ['Discard', discardDictation]] as const).map(([label, act]) => (
            <Button key={label} size="small"
              hitArea={label === 'Discard' ? 'none' : 'auto'}
              colors={colors}
              variant="bare"
              className="hover:underline"
              onClick={() => { void act(); }}
              style={{
                '--pa-btn-fg': colors.accentText,
                '--pa-btn-bg-hover': 'transparent',
                '--pa-btn-pad': '0',
                '--pa-btn-weight': 600,
                fontFamily: font.body,
                fontSize: textSize.micro,
              } as CSSProperties}
            >
              {label}
            </Button>
          ))}
        </div>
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
            const meetingRow = isMeetingNote(note) && !!note.recording_id;
            const isOpen = meetingRow ? legacyOpen.has(note.id) : expanded.has(note.id);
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
                    aria-expanded={meetingRow && !legacyOpen.has(note.id) ? undefined : isOpen}
                    aria-label={meetingRow && !legacyOpen.has(note.id)
                      ? `Open meeting: ${note.title || firstLine(note.body)}`
                      : `${isOpen ? 'Collapse' : 'Expand'} note: ${note.title || firstLine(note.body)}`}
                    aria-controls={!(meetingRow && !legacyOpen.has(note.id)) && isOpen ? `note-body-${note.id}` : undefined}
                    aria-busy={opening === note.id || undefined}
                    onClick={() => { if (meetingRow) { void openMeeting(note); } else toggleExpanded(note.id); }}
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
                    {meetingRow && !legacyOpen.has(note.id) && (
                      <span style={{ fontSize: textSize.micro, color: colors.accentText, flexShrink: 0, fontWeight: 600 }}>Open meeting</span>
                    )}
                  </button>
                  {/* A meeting is edited on its page; this row only opens it. */}
                  {!meetingRow && (
                    <Tooltip content={parked[note.id] ? 'Edit note (unsaved draft kept)' : 'Edit note'}>
                      <IconButton
                        colors={colors}
                        size="small"
                        onClick={() => { void startEdit(note); }}
                        disabled={editing?.phase === 'saving' && editing.id !== note.id}
                        label="Edit note"
                        style={{ '--pa-btn-fg': colors.textMuted, '--pa-btn-fg-hover': colors.accentText } as CSSProperties}
                      >
                        <FiEdit2 size={13} />
                      </IconButton>
                    </Tooltip>
                  )}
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
                  {/* A meeting is deleted on its meeting page: a note's own delete would leave the meeting, its transcript and its people's rows behind. */}
                  {!meetingRow && (
                  <Tooltip content="Delete note">
                    <IconButton
                      colors={colors}
                      size="small"
                      onClick={() => { setConfirmDelete(note); }}
                      label="Delete note"
                      style={{ '--pa-btn-fg-hover': colors.danger } as CSSProperties}
                    >
                      <FiTrash2 size={13} />
                    </IconButton>
                  </Tooltip>
                  )}
                </div>
                {!isOpen && rowNotice?.id === note.id && (
                  <div role="alert" style={{ fontSize: textSize.micro, color: colors.danger, padding: `0 ${space.lg}px ${space.md}px 29px` }}>{rowNotice.text}</div>
                )}
                {isOpen && (
                  <div id={`note-body-${note.id}`} hidden={!isOpen} style={{ padding: '0 10px 8px 29px' }}>
                    {editing?.id === note.id ? (
                      <NoteEditor
                        editing={editing}
                        textareaRef={editorRef}
                        onDraft={draft => setEditing(e => (e && e.id === note.id ? { ...e, draft, error: null, confirmDiscard: false } : e))}
                        onSave={() => { void saveEdit(); }}
                        onCancel={requestCancel}
                        onReload={() => { void reloadConflict(); }}
                        onKeepDraft={keepDraftOverServer}
                      />
                    ) : (
                      <>
                        {rowNotice?.id === note.id && (
                          <div role="alert" style={{ fontSize: textSize.micro, color: colors.danger, marginBottom: space.xs }}>{rowNotice.text}</div>
                        )}
                        {parked[note.id] && (
                          <div style={{ fontSize: textSize.micro, color: colors.textMuted, marginBottom: space.xs }}>
                            You have an unsaved draft of this note. Choose Edit to continue it.
                          </div>
                        )}
                        <NoteContent note={note} />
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
      {confirmDelete && (
        <ConfirmDialog
          title="Delete this note?"
          consequence="The note is removed from this project and its Brain memory. This cannot be undone."
          confirmLabel="Delete note"
          failureLabel="Could not delete the note"
          onConfirm={async () => {
            const ok = await remove(confirmDelete);
            if (ok) setConfirmDelete(null);
            return ok;
          }}
          onCancel={() => setConfirmDelete(null)}
        />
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


/** The editor for one ordinary note, with its Saving and conflict states. (A
 *  meeting's summary is edited on the meeting page.) */
function NoteEditor({ editing, textareaRef, onDraft, onSave, onCancel, onReload, onKeepDraft }: {
  editing: EditingState;
  textareaRef: React.RefObject<HTMLTextAreaElement>;
  onDraft: (draft: string) => void;
  onSave: () => void;
  onCancel: (fromKey?: boolean) => void;
  onReload: () => void;
  onKeepDraft: () => void;
}) {
  const { colors } = useTheme();
  const saving = editing.phase === 'saving';
  const dirty = editing.draft !== editing.original;
  const c = editing.conflict;
  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: space.sm }}>
      <TextArea
        ref={textareaRef}
        value={editing.draft}
        readOnly={saving}
        onChange={e => onDraft(e.target.value)}
        onKeyDown={e => {
          if (e.repeat && (e.key === 'Enter' || e.key === 'Escape')) { e.preventDefault(); return; }
          if ((e.metaKey || e.ctrlKey) && e.key === 'Enter') { e.preventDefault(); onSave(); }
          if (e.key === 'Escape') { e.preventDefault(); onCancel(true); }
        }}
        aria-label="Edit note content"
        rows={10}
        style={{ minHeight: 120, fontFamily: font.mono, fontSize: textSize.caption, lineHeight: 1.5 }}
      />
      {editing.error && (
        <div role="alert" style={{ fontSize: textSize.micro, color: colors.danger }}>{editing.error}</div>
      )}
      {c && (
        <div role="alert" style={{
          display: 'flex', flexDirection: 'column', gap: space.xs, padding: `${space.xs}px ${space.md}px`,
          borderLeft: `2px solid ${colors.danger}`, background: colors.fillSubtle, borderRadius: radius.sm,
          fontSize: textSize.micro, color: colors.text,
        }}>
          <span>This note changed since you opened it. Your draft is kept.</span>
          {c.failed && <span style={{ color: colors.danger }}>Couldn't reload the current version.</span>}
          {!c.server && (
            <div>
              <Button size="regular" colors={colors} variant="ghost" disabled={c.loading} onClick={onReload}>
                {c.loading ? 'Reloading…' : 'Reload'}
              </Button>
            </div>
          )}
          {c.server && (
            <>
              <section aria-label="Current version">
                <div style={{ fontWeight: 600, color: colors.textMuted }}>Current version</div>
                <div style={{ whiteSpace: 'pre-wrap', overflowWrap: 'anywhere', maxHeight: 200, overflowY: 'auto', color: colors.textMuted }}>
                  {c.server.text || '(empty)'}
                </div>
              </section>
              <div>
                <Button size="regular" colors={colors} variant="ghost" onClick={onKeepDraft}>
                  Use my draft
                </Button>
                <span style={{ marginLeft: space.sm, color: colors.textDim }}>
                  Your next Save will replace the newer version.
                </span>
              </div>
            </>
          )}
        </div>
      )}
      <div style={{ display: 'flex', gap: space.sm }}>
        <Button size="regular" colors={colors} variant="ghostOn" onClick={onSave}
          disabled={!dirty || saving || !!(c && c.loading)}
          style={{ '--pa-btn-bg': colors.cyanSoft, '--pa-btn-border': colors.borderHi, '--pa-btn-weight': 600, fontFamily: font.body } as CSSProperties}>
          {saving ? 'Saving…' : 'Save changes'}
        </Button>
        <Button size="regular" colors={colors} variant="ghost" onClick={() => onCancel(false)} disabled={saving}
          style={editing.confirmDiscard ? ({ '--pa-btn-fg': colors.danger } as CSSProperties) : undefined}>
          {editing.confirmDiscard ? 'Discard changes — sure?' : 'Cancel'}
        </Button>
      </div>
    </div>
  );
}

/** A note body: markdown for ordinary notes. A meeting note is shown here ONLY
 *  when the service has no meetings routes (the fail-closed body parse): the
 *  summary, your notes, and the transcript behind a disclosure. Everything is
 *  untrusted text: no remote images, only http(s) links, no tag stripping. */
function NoteContent({ note }: { note: ProjectNote }) {
  const { colors } = useTheme();
  const text = { fontSize: textSize.caption, color: colors.textMuted, lineHeight: 1.5, overflowWrap: 'anywhere' as const };
  if (!isMeetingNote(note)) return <div style={text}><MarkdownContent untrusted content={note.body} /></div>;
  const legacy = parseMeetingBody(note.body);
  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: space.sm }}>
      {legacy.summary && <div style={text}><MarkdownContent untrusted content={legacy.summary} /></div>}
      {legacy.provenance && <div style={{ fontSize: textSize.micro, color: colors.textDim }}>{legacy.provenance}</div>}
      {legacy.userNotes && (
        <section aria-label="Your notes">
          <div style={{ fontSize: textSize.micro, fontWeight: 600, color: colors.textMuted, marginBottom: space.xs }}>Your notes</div>
          <div style={{ ...text, color: colors.text }}><MarkdownContent untrusted content={legacy.userNotes} /></div>
        </section>
      )}
      <TranscriptDisclosure text={legacy.transcript} style={text} />
    </div>
  );
}

const TRANSCRIPT_LABEL = /^\*\*(You|Others):\*\*[ \t]?/;

/** Transcript text is other people's speech: plain text, with only a leading
 *  speaker label emphasised by simple string handling (never as markdown). */
function renderTranscript(transcript: string) {
  return transcript.split('\n').map((line, i) => {
    const m = TRANSCRIPT_LABEL.exec(line);
    return (
      <Fragment key={i}>
        {i > 0 ? '\n' : ''}
        {m ? <><strong>{m[1]}:</strong>{' '}{line.slice(m[0].length)}</> : line}
      </Fragment>
    );
  });
}

/** The transcript behind a disclosure (legacy fallback only). */
function TranscriptDisclosure({ text: content, style }: { text: string; style: CSSProperties }) {
  const { colors } = useTheme();
  const [open, setOpen] = useState(false);
  return (
    <div>
      <button
        type="button"
        className="pa-btn pa-btn--row"
        aria-expanded={open}
        onClick={() => setOpen(v => !v)}
        style={{
          appearance: 'none', background: 'transparent', border: 0, padding: 0, cursor: 'pointer',
          font: 'inherit', fontSize: textSize.micro, fontWeight: 600, color: colors.accentText,
          display: 'inline-flex', alignItems: 'center', gap: space.xs,
        }}
      >
        <FiChevronRight size={11} style={{ transform: open ? 'rotate(90deg)' : 'none' }} />
        {open ? 'Hide transcript' : 'Show transcript'}
      </button>
      {open && (
        <div role="region" aria-label="Transcript" tabIndex={0}
          style={{ ...style, marginTop: space.xs, whiteSpace: 'pre-wrap', maxHeight: 360, overflowY: 'auto' }}>
          {content ? renderTranscript(content) : '(empty)'}
        </div>
      )}
    </div>
  );
}
