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
import { FiTrash2, FiMic, FiSquare, FiLoader, FiExternalLink, FiCopy, FiCheck, FiChevronRight, FiEdit2, FiRefreshCw } from 'react-icons/fi';
import { api, type MeetingParts } from '../../lib/api';
import { useCommandCenter } from '../../lib/store';
import { useDictation } from '../../hooks/useDictation';
import { font, radius, space, textSize, transition } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { IconButton } from '../common/IconButton';
import { TextArea, TextField } from '../common/Field';
import { Panel } from './Panel';
import { MarkdownContent } from '../chat/MarkdownContent';
import { isMeetingNote, parseMeetingBody } from './meetingNote';
import type { Project, ProjectNote } from './types';

import { Tooltip } from '../common/Tooltip';

type PartsState = { kind: 'server'; m: MeetingParts } | { kind: 'legacy'; status?: number };

/** The minimum a meeting response must be before it is trusted: an object with a version. */
function validMeetingParts(m: unknown): m is MeetingParts {
  if (!m || typeof m !== 'object' || Array.isArray(m)) return false;
  const o = m as Record<string, unknown>;
  const optStr = (v: unknown) => v == null || typeof v === 'string';
  return typeof o.updatedAt === 'string' && o.updatedAt !== '' && optStr(o.summaryMarkdown) && optStr(o.userNotes);
}
/** `key` is the note's `updated_at` the parts were fetched for. */
interface PartsEntry { key: string; state: PartsState }

interface EditingState {
  id: string;
  kind: 'meeting' | 'note';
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
function newEditing(id: string, kind: 'meeting' | 'note', text: string, baseUpdatedAt: string | null): EditingState {
  return { id, kind, draft: text, original: text, baseUpdatedAt, phase: 'editing', error: null, conflict: null, confirmDiscard: false };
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
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const copiedTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const loadGeneration = useRef(0);

  useEffect(() => () => { if (copiedTimer.current) clearTimeout(copiedTimer.current); }, []);

  // ── Meeting parts ─────────────────────────────────────────────────────────
  // A meeting note renders from structured parts (`GET /api/meetings/{id}`),
  // fetched when the note is opened. A service without the route leaves the
  // note on the fail-closed body parse ('legacy'); a legacy meeting cannot be
  // edited (its summary has no route to be written through).
  const [parts, setParts] = useState<Record<string, PartsEntry>>({});
  const partsInflight = useRef(new Set<string>());
  // Once a service answers 401/404/405 for the meetings route it is remembered
  // as unavailable for this panel's life: no more probing on every open.
  // A 404 is remembered per recording (that meeting falls back, the others keep
  // the structured view); only a 401/405 says the whole route is missing.
  const partsUnavailable = useRef(false);
  const partsMissing = useRef(new Set<string>());
  const fetchParts = useCallback(async (note: ProjectNote): Promise<PartsState> => {
    if (partsUnavailable.current || partsMissing.current.has(note.recording_id as string)) return { kind: 'legacy', status: 404 };
    try {
      const m = await api.getMeeting(note.recording_id as string);
      if (validMeetingParts(m)) return { kind: 'server', m };
      return { kind: 'legacy', status: 404 }; // wrapped, partial or version-less: not usable
    } catch (e) {
      const status = (e as { status?: number }).status;
      if (status === 401 || status === 405) partsUnavailable.current = true;
      else if (status === 404) partsMissing.current.add(note.recording_id as string);
      return { kind: 'legacy', status };
    }
  }, []);
  useEffect(() => {
    for (const note of notes) {
      if (!expanded.has(note.id) || !isMeetingNote(note) || !note.recording_id) continue;
      const key = note.updated_at;
      if (parts[note.id]?.key === key) continue;
      const flight = `${note.id}|${key}`;
      if (partsInflight.current.has(flight)) continue;
      partsInflight.current.add(flight);
      void fetchParts(note).then(state => {
        partsInflight.current.delete(flight);
        setParts(prev => ({ ...prev, [note.id]: { key, state } }));
      });
    }
  }, [notes, expanded, parts, fetchParts]);

  // ── Per-note write-up state ───────────────────────────────────────────────
  // Notes whose write-up is running (reported by their WriteAgain control).
  const [running, setRunning] = useState<Set<string>>(new Set());
  const setRunningFor = useCallback((id: string, on: boolean) => {
    setRunning(prev => {
      if (prev.has(id) === on) return prev;
      const next = new Set(prev);
      if (on) next.add(id); else next.delete(id);
      return next;
    });
  }, []);

  // ── Editing ───────────────────────────────────────────────────────────────
  // One note at a time. A meeting note edits ONLY its summary (through the
  // summary route); every other note edits its body. The editor holds the
  // version it was opened on; a save sends it back and a mismatch is a
  // conflict, never a silent overwrite. The editor stays open ("Saving…")
  // until the request settles.
  const [editing, setEditing] = useState<EditingState | null>(null);
  // Unsaved drafts of notes the user moved away from, by note id.
  const [parked, setParked] = useState<Record<string, EditingState>>({});
  // Meeting notes whose summary was edited by hand in this session (the list
  // may also say so via `summary_edited`).
  const [editedLocal, setEditedLocal] = useState<Set<string>>(new Set());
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
    if (editingRef.current?.phase === 'saving' || running.has(note.id)) return;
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
    } else if (isMeetingNote(note)) {
      setExpanded(prev => new Set(prev).add(note.id)); // so a notice shows in the row
      const state: PartsState = note.recording_id ? await fetchParts(note) : { kind: 'legacy', status: 404 };
      if (state.kind !== 'server') {
        const missing = state.status === undefined ? false : (state.status === 404 || state.status === 405 || state.status === 401);
        setRowNotice({
          id: note.id,
          text: missing
            ? 'Editing a meeting needs a newer Permagent service'
            : "Couldn't open this meeting for editing. Try again.",
        });
        return;
      }
      setParts(prev => ({ ...prev, [note.id]: { key: note.updated_at, state } }));
      next = newEditing(note.id, 'meeting', state.m.summaryMarkdown ?? '', state.m.updatedAt ?? null);
    } else {
      next = newEditing(note.id, 'note', note.body, note.updated_at ?? null);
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
    if (e.kind === 'meeting') {
      const st = parts[e.id]?.state;
      return st?.kind === 'server' ? { text: st.m.summaryMarkdown ?? '', updatedAt: st.m.updatedAt ?? null } : null;
    }
    const n = notes.find(x => x.id === e.id);
    return n ? { text: n.body, updatedAt: n.updated_at ?? null } : null;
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
      if (cur.kind === 'meeting') {
        const saved = await api.updateMeetingSummary(note.recording_id as string, cur.draft, base);
        setParts(prev => {
          const old = prev[id];
          const base = old?.state.kind === 'server' ? old.state.m : {};
          const m: MeetingParts = { ...base, ...(saved && typeof saved === 'object' ? saved : {}), summaryMarkdown: cur.draft, summaryEdited: true };
          return { ...prev, [id]: { key: old?.key ?? note.updated_at, state: { kind: 'server', m } } };
        });
        setEditedLocal(prev => new Set(prev).add(id));
        void load();
      } else {
        const saved = await api.updateProjectNote(project.id, id, cur.draft, base);
        const newVersion = saved && typeof saved === 'object' && saved.updated_at ? saved.updated_at : null;
        setNotes(prev => prev.map(n => (n.id === id ? { ...n, body: cur.draft, updated_at: newVersion ?? n.updated_at } : n)));
        if (!newVersion) void load(); // never guess the new version
      }
      setEditing(e => (e && e.id === id ? null : e));
      dropParked(id);
      setFocusEditFor(id);
    } catch (e) {
      const status = (e as { status?: number }).status;
      if (status === 409) {
        settle({ conflict: { server: null, loading: false, failed: false } });
      } else if (status === 404 || status === 405) {
        // Distinguish "deleted elsewhere" from "this service has no such route".
        let gone = false;
        try {
          const list = await api.listProjectNotes(project.id);
          gone = Array.isArray(list) && !list.some(n => n.id === id);
        } catch { /* cannot tell: assume the route is missing */ }
        settle({ error: gone ? 'This note was deleted elsewhere. Your draft is kept here.' : 'Editing needs a newer Permagent service' });
      } else {
        settle({ error: `Couldn't save changes: ${(e as Error).message || 'request failed'}` });
      }
    }
  };

  // Conflict: load the service's current version beside the draft.
  const reloadConflict = async () => {
    const cur = editing;
    if (!cur) return;
    const id = cur.id;
    const note = notes.find(n => n.id === id);
    const patch = (c: EditingState['conflict'], error: string | null = null) =>
      setEditing(e => (e && e.id === id ? { ...e, conflict: c, error } : e));
    patch({ server: null, loading: true, failed: false });
    try {
      if (cur.kind === 'meeting') {
        const m = await api.getMeeting(note?.recording_id as string);
        setParts(prev => ({ ...prev, [id]: { key: prev[id]?.key ?? note?.updated_at ?? '', state: { kind: 'server', m } } }));
        patch({ server: { text: m.summaryMarkdown ?? '', updatedAt: m.updatedAt ?? null }, loading: false, failed: false });
      } else {
        const list = await api.listProjectNotes(project.id);
        const fresh = Array.isArray(list) ? list.find(n => n.id === id) : undefined;
        if (!fresh) { patch(null, 'This note was deleted elsewhere. Your draft is kept here.'); return; }
        setNotes(list);
        patch({ server: { text: fresh.body, updatedAt: fresh.updated_at ?? null }, loading: false, failed: false });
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
    // A transient fetch failure must not pin a note to the fallback.
    setParts(prev => (prev[id]?.state.kind === 'legacy' ? Object.fromEntries(Object.entries(prev).filter(([k]) => k !== id)) : prev));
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
                  <Tooltip content={running.has(note.id) ? 'Editing is off while the write-up runs'
                        : parked[note.id] ? 'Edit note (unsaved draft kept)' : 'Edit note'}>
                    <IconButton
                      colors={colors}
                      size="small"
                      onClick={() => { void startEdit(note); }}
                      disabled={running.has(note.id) || (editing?.phase === 'saving' && editing.id !== note.id)}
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
                {(isOpen || running.has(note.id)) && (
                  // A running write-up keeps its control mounted (hidden) when the
                  // note is collapsed, so polling and the Edit lock carry on.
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
                        <NoteContent note={note} parts={parts[note.id]} />
                      </>
                    )}
                    {isMeetingNote(note) && note.recording_id && (
                      <WriteAgain
                        projectId={project.id}
                        meetingId={note.recording_id}
                        noteId={note.id}
                        edited={!!note.summary_edited || editedLocal.has(note.id) || serverSummaryEdited(parts[note.id])}
                        blocked={editing?.id === note.id}
                        onRunningChange={on => setRunningFor(note.id, on)}
                        onDone={() => { void load(); }}
                      />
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

function serverSummaryEdited(entry: PartsEntry | undefined): boolean {
  return entry?.state.kind === 'server' && !!entry.state.m.summaryEdited;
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


const ROUTE_STATEMENT: Record<string, string> = {
  local_only: 'Written on-device.',
  trusted_pool: 'Written on a trusted machine in your device pool.',
  cloud_session: 'Written via your configured session provider.',
  unknown: 'Write-up provenance was not recorded.',
  local_unreachable: 'The local model was unreachable.',
  skipped: 'No write-up was made.',
};

/** The caption under a summary, built from structured provenance fields (never from note text). */
function provenanceCaption(p: MeetingParts['provenance']): string | null {
  if (!p) return null;
  const who = [p.provider, p.model].filter(Boolean).join('/');
  const route = p.route ? (ROUTE_STATEMENT[p.route] ?? `Route: ${p.route}`) : '';
  const text = [who ? `Summary by ${who}.` : '', route].filter(Boolean).join(' ');
  return text || null;
}

/** The editor for one note (or one meeting's summary), with its Saving and conflict states. */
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
  const meeting = editing.kind === 'meeting';
  const c = editing.conflict;
  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: space.sm }}>
      {meeting && (
        <div style={{ fontSize: textSize.micro, color: colors.textDim }}>
          Only the summary is editable here. Your notes and the transcript stay as recorded.
        </div>
      )}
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
        aria-label={meeting ? 'Edit summary content' : 'Edit note content'}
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
          <span>{`This ${meeting ? 'summary' : 'note'} changed since you opened it. Your draft is kept.`}</span>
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

/** A note body: markdown for ordinary notes; for a meeting note the summary,
 *  a quiet provenance caption, the user's own notes, and the transcript behind
 *  a disclosure that renders nothing until opened. Everything is untrusted
 *  text: no remote images, only http(s) links, no tag stripping. */
function NoteContent({ note, parts }: { note: ProjectNote; parts: PartsEntry | undefined }) {
  const { colors } = useTheme();
  const text = { fontSize: textSize.caption, color: colors.textMuted, lineHeight: 1.5, overflowWrap: 'anywhere' as const };
  if (!isMeetingNote(note)) return <div style={text}><MarkdownContent untrusted content={note.body} /></div>;
  if (note.recording_id && !parts) {
    return <div role="status" style={{ fontSize: textSize.micro, color: colors.textDim }}>Loading meeting…</div>;
  }
  const server = parts?.state.kind === 'server' ? parts.state.m : null;
  if (server) {
    const caption = provenanceCaption(server.provenance);
    const summary = server.summaryMarkdown?.trim() || '';
    const notes = server.userNotes?.trim() || '';
    const meetingId = note.recording_id as string;
    return (
      <MeetingView
        text={text}
        summary={summary}
        emptySummary="No write-up yet."
        caption={caption}
        edited={!!server.summaryEdited}
        userNotes={notes || null}
        transcript={server.hasTranscript === false ? { none: true } : { load: () => api.getMeetingTranscript(meetingId).then(r => r.transcript ?? ''), key: server.updatedAt ?? note.updated_at }}
      />
    );
  }
  // Fallback: the service has no structured parts. The parse fails closed.
  const legacy = parseMeetingBody(note.body);
  return (
    <MeetingView
      text={text}
      summary={legacy.summary}
      emptySummary={null}
      caption={legacy.provenance}
      edited={false}
      userNotes={legacy.userNotes}
      transcript={{ text: legacy.transcript }}
    />
  );
}

type TranscriptSource = { none: true } | { text: string } | { load: () => Promise<string>; key: string };

function MeetingView({ text, summary, emptySummary, caption, edited, userNotes, transcript }: {
  text: CSSProperties; summary: string; emptySummary: string | null; caption: string | null; edited: boolean;
  userNotes: string | null; transcript: TranscriptSource;
}) {
  const { colors } = useTheme();
  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: space.sm }}>
      {summary
        ? <div style={text}><MarkdownContent untrusted content={summary} /></div>
        : emptySummary && <div style={{ fontSize: textSize.micro, color: colors.textDim }}>{emptySummary}</div>}
      {caption && <div style={{ fontSize: textSize.micro, color: colors.textDim }}>{caption}</div>}
      {edited && <div style={{ fontSize: textSize.micro, color: colors.textDim }}>You edited this summary.</div>}
      {userNotes && (
        <section aria-label="Your notes" style={{
          borderLeft: `2px solid ${colors.cyan}`, padding: `${space.xs}px ${space.md}px`,
          background: colors.fillSubtle, borderRadius: radius.sm,
        }}>
          <div style={{ fontSize: textSize.micro, fontWeight: 600, color: colors.accentText, marginBottom: space.xs }}>
            Your notes · written by you
          </div>
          <div style={{ ...text, color: colors.text }}><MarkdownContent untrusted content={userNotes} /></div>
        </section>
      )}
      {'none' in transcript
        ? <div style={{ fontSize: textSize.micro, color: colors.textDim }}>No transcript was saved.</div>
        : <TranscriptDisclosure source={transcript} text={text} />}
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

/** The transcript behind a disclosure; fetched only when first opened. */
function TranscriptDisclosure({ source, text }: { source: Exclude<TranscriptSource, { none: true }>; text: CSSProperties }) {
  const { colors } = useTheme();
  const [open, setOpen] = useState(false);
  const [fetched, setFetched] = useState<{ key: string; text: string } | null>(null);
  const [status, setStatus] = useState<'idle' | 'loading' | 'error'>('idle');
  const load = 'load' in source ? source.load : null;
  const key = 'load' in source ? source.key : '';
  const loadRef = useRef(load);
  loadRef.current = load;
  useEffect(() => {
    if (!open || !loadRef.current || status !== 'idle' || fetched?.key === key) return;
    setStatus('loading');
    loadRef.current().then(
      t => { setFetched({ key, text: t }); setStatus('idle'); },
      () => setStatus('error'),
    );
  }, [open, key, status, fetched]);
  const content = 'text' in source ? source.text : fetched?.text ?? null;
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
      {open && status === 'loading' && (
        <div role="status" style={{ fontSize: textSize.micro, color: colors.textDim, marginTop: space.xs }}>Loading transcript…</div>
      )}
      {open && status === 'error' && (
        <div role="alert" style={{ fontSize: textSize.micro, color: colors.danger, marginTop: space.xs }}>
          Couldn't load the transcript.{' '}
          <Button size="regular" colors={colors} variant="bare" className="hover:underline" onClick={() => setStatus('idle')}
            style={{ '--pa-btn-fg': colors.accentText, '--pa-btn-bg-hover': 'transparent', '--pa-btn-pad': '0', '--pa-btn-weight': 600,
              fontFamily: font.body, fontSize: textSize.micro, display: 'inline-flex' } as CSSProperties}>
            Try again
          </Button>
        </div>
      )}
      {open && content !== null && (
        <div
          role="region"
          aria-label="Transcript"
          tabIndex={0}
          style={{ ...text, marginTop: space.xs, whiteSpace: 'pre-wrap', maxHeight: 360, overflowY: 'auto' }}
        >
          {content ? renderTranscript(content) : '(empty)'}
        </div>
      )}
    </div>
  );
}

const INSTRUCTION_MAX = 240;
const POLL_MS = 2000;
const POLL_MAX = 90; // ~3 minutes per watch; "Check again" starts another
const ACTIVE_STATUS = ['pending', 'running'];

/** "Write again" for a meeting note: optional one-time instruction, then the
 *  write-up re-runs for the same recording; progress comes from the triage
 *  receipt and the note list refreshes when it settles. A job already running
 *  (another device, an earlier visit) is picked up on mount. */
function WriteAgain({ projectId, meetingId, noteId, edited, blocked, onRunningChange, onDone }: {
  projectId: string; meetingId: string; noteId: string; edited: boolean; blocked: boolean;
  onRunningChange: (running: boolean) => void; onDone: () => void;
}) {
  const { colors } = useTheme();
  const [open, setOpen] = useState(false);
  const [instruction, setInstruction] = useState('');
  const [phase, setPhase] = useState<'idle' | 'running' | 'stalled'>('idle');
  const [message, setMessage] = useState<{ text: string; error: boolean } | null>(null);
  const [confirmReplace, setConfirmReplace] = useState(false);
  const alive = useRef(true);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  // A terminal receipt counts as THIS run's result only once this run has been
  // seen pending/running (the POST's own receipt counts) — never by comparing
  // `attemptCount`, which is a retry budget the server resets, not a run counter.
  const seenActive = useRef(false);
  // Which mount-time read is current (StrictMode runs the effect twice).
  const mountGen = useRef(0);
  const toggleRef = useRef<HTMLButtonElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const cb = useRef({ onDone, onRunningChange });
  cb.current = { onDone, onRunningChange };

  const tooLong = instruction.length > INSTRUCTION_MAX;

  const poll = useCallback((attempt: number) => {
    timer.current = setTimeout(async () => {
      if (!alive.current) return;
      try {
        const r = await api.getMeetingTriage(projectId, meetingId);
        if (!alive.current) return;
        if (ACTIVE_STATUS.includes(r.status)) seenActive.current = true;
        const terminal = r.status === 'completed' || r.status === 'failed' || r.status === 'skipped';
        if (terminal && seenActive.current) {
          setPhase('idle');
          const detail = r.lastError ? `: ${String(r.lastError).replace(/\s+/g, ' ').slice(0, 160)}` : '.';
          setMessage(r.status === 'completed'
            ? (r.summaryConflict
              ? { text: 'Your edit arrived while it was writing — your version was kept.', error: false }
              : r.summaryKept
                ? { text: 'Your edited summary was kept.', error: false }
                : { text: 'Write-up updated.', error: false })
            : { text: `Write-up ${r.status}${detail}`, error: true });
          cb.current.onDone();
          return;
        }
      } catch { /* keep polling until the budget runs out */ }
      if (attempt >= POLL_MAX) {
        setPhase('stalled');
        setMessage({ text: 'Still running. This is taking longer than usual.', error: false });
        return;
      }
      poll(attempt + 1);
    }, POLL_MS);
  }, [projectId, meetingId]);

  useEffect(() => {
    // Set true here, not only at creation: StrictMode runs cleanup and then the
    // effect again on the same instance.
    alive.current = true;
    const gen = ++mountGen.current;
    void (async () => {
      try {
        const r = await api.getMeetingTriage(projectId, meetingId);
        // A superseded effect run (StrictMode) must not start a second poll chain.
        if (!alive.current || mountGen.current !== gen) return;
        if (ACTIVE_STATUS.includes(r.status)) {
          seenActive.current = true;
          if (timer.current) clearTimeout(timer.current);
          setPhase('running');
          poll(1);
        }
      } catch { /* no receipt: nothing is running */ }
    })();
    return () => { alive.current = false; mountGen.current += 1; if (timer.current) clearTimeout(timer.current); };
  }, [projectId, meetingId, poll]);

  // Stalled does not lock Edit: the server guards the write.
  useEffect(() => { cb.current.onRunningChange(phase === 'running'); }, [phase]);
  useEffect(() => { if (open) inputRef.current?.focus(); }, [open]);
  useEffect(() => { if (blocked) { setOpen(false); setConfirmReplace(false); } }, [blocked]);

  const start = async (force: boolean) => {
    if (tooLong || phase !== 'idle' || blocked) return;
    setMessage(null);
    setConfirmReplace(false);
    seenActive.current = false;
    setPhase('running');
    try {
      const trimmed = instruction.trim();
      await api.regenerateMeeting(meetingId, trimmed || undefined, force || undefined);
      // The service answers with the receipt already pending/running for THIS
      // run (or, for an older one with no receipt, we fall back to taking the
      // first terminal status): either way the first terminal status from here
      // is this run's result.
      seenActive.current = true;
      setOpen(false);
      setInstruction('');
      poll(1);
    } catch (e) {
      const status = (e as { status?: number }).status;
      if (status === 409) {
        // Already running (or refused): attach to the job only if one is active.
        let r: Awaited<ReturnType<typeof api.getMeetingTriage>> | null = null;
        try { r = await api.getMeetingTriage(projectId, meetingId); } catch { /* unknown */ }
        if (r && ACTIVE_STATUS.includes(r.status)) {
          seenActive.current = true;
          setMessage({ text: 'A write-up is already running. Following it.', error: false });
          setOpen(false);
          poll(1);
          return;
        }
        setPhase('idle');
        setMessage({ text: "The write-up wasn't started. The summary may have changed elsewhere; the note is reloading, then try again.", error: true });
        cb.current.onDone(); // the note refreshes so the next try sees the edited summary
        return;
      }
      // The server may have accepted the run even though the answer was lost.
      if (status !== 404 && status !== 405) {
        try {
          const r = await api.getMeetingTriage(projectId, meetingId);
          if (ACTIVE_STATUS.includes(r.status)) {
            seenActive.current = true;
            setMessage({ text: 'The write-up started. Following it.', error: false });
            setOpen(false);
            poll(1);
            return;
          }
        } catch { /* cannot tell: report the failure */ }
      }
      setPhase('idle');
      setMessage({
        text: status === 404 || status === 405
          ? 'Writing again needs a newer Permagent service'
          : `Couldn't start the write-up: ${(e as Error).message || 'request failed'}`,
        error: true,
      });
    }
  };

  const submit = () => {
    if (tooLong || phase !== 'idle' || blocked) return;
    if (edited && !confirmReplace) { setConfirmReplace(true); return; }
    void start(edited);
  };

  const closeField = () => { setOpen(false); setConfirmReplace(false); toggleRef.current?.focus(); };

  return (
    <div data-note={noteId} style={{ marginTop: space.sm, display: 'flex', flexDirection: 'column', gap: space.xs }}>
      <div style={{ display: 'flex', alignItems: 'center', gap: space.sm }}>
        <Button size="regular" colors={colors} variant="bare" className="hover:underline"
          ref={toggleRef}
          disabled={phase !== 'idle' || blocked}
          aria-expanded={open}
          onClick={() => setOpen(v => !v)}
          style={{ '--pa-btn-fg': colors.accentText, '--pa-btn-bg-hover': 'transparent', '--pa-btn-pad': '0', '--pa-btn-weight': 600,
            gap: space.xs, fontFamily: font.body, fontSize: textSize.micro } as CSSProperties}>
          {phase !== 'idle' ? <FiLoader size={10} className="pa-spin" /> : <FiRefreshCw size={10} />}
          {phase !== 'idle' ? 'Writing…' : 'Write again'}
        </Button>
        {phase === 'stalled' && (
          <Button size="regular" colors={colors} variant="bare" className="hover:underline"
            onClick={() => { setPhase('running'); setMessage(null); poll(1); }}
            style={{ '--pa-btn-fg': colors.accentText, '--pa-btn-bg-hover': 'transparent', '--pa-btn-pad': '0', '--pa-btn-weight': 600,
              fontFamily: font.body, fontSize: textSize.micro } as CSSProperties}>
            Check again
          </Button>
        )}
        {message && (
          <span role={message.error ? 'alert' : 'status'}
            style={{ fontSize: textSize.micro, color: message.error ? colors.danger : colors.textMuted }}>{message.text}</span>
        )}
      </div>
      {open && phase === 'idle' && !blocked && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: space.xs }}>
          <TextField
            ref={inputRef}
            value={instruction}
            onChange={e => { setInstruction(e.target.value); setConfirmReplace(false); }}
            onKeyDown={e => {
              if (e.repeat && (e.key === 'Enter' || e.key === 'Escape')) { e.preventDefault(); return; }
              // The second step of the replace-confirm is a button only.
              if (e.key === 'Enter') { e.preventDefault(); if (!confirmReplace) submit(); }
              if (e.key === 'Escape') { e.preventDefault(); closeField(); }
            }}
            aria-label="Instruction for this write-up (optional)"
            placeholder="Optional, one time: e.g. focus on decisions"
            invalid={tooLong}
          />
          {confirmReplace ? (
            <div role="alert" style={{ display: 'flex', alignItems: 'center', gap: space.md, flexWrap: 'wrap', fontSize: textSize.micro, color: colors.text }}>
              <span>This replaces your edits to the summary.</span>
              <Button size="regular" colors={colors} variant="ghostOn" onClick={() => { void start(true); }}>Replace my edits</Button>
              <Button size="regular" colors={colors} variant="ghost" onClick={closeField}>Keep my edits</Button>
            </div>
          ) : (
            <div style={{ display: 'flex', alignItems: 'center', gap: space.md }}>
              <Button size="regular" colors={colors} variant="ghostOn" disabled={tooLong} onClick={submit}>
                Rewrite summary
              </Button>
              <span aria-live="polite" style={{ fontSize: textSize.micro, color: tooLong ? colors.danger : colors.textDim }}>
                {instruction.length}/{INSTRUCTION_MAX}
              </span>
            </div>
          )}
        </div>
      )}
    </div>
  );
}
