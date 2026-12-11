/**
 * The meeting page's state: loading one meeting, editing its summary, and
 * writing it again. The safety rules here were reviewed on the notes panel and
 * are MOVED, not rewritten:
 *
 *  - a summary save always carries the version the editor opened on
 *    (`expectedUpdatedAt`, the opaque token sent back byte for byte); without
 *    one nothing is sent;
 *  - a 409 (or a version the page already knows moved) keeps the draft and
 *    shows the conflict; nothing is saved until the owner chooses;
 *  - "Write again" over an edited summary asks first and sends `force` only
 *    after that answer; a terminal receipt counts as THIS run's result only
 *    once this run was seen pending/running (`attemptCount` is a retry budget,
 *    not a run counter);
 *  - nothing here sends meeting text anywhere as an instruction.
 */
import { useCallback, useEffect, useRef, useState } from 'react';
import { api, type MeetingDetail, type MeetingTriageReceipt } from '../../lib/api';
import { clearDraft, parkDraft, peekDraft, type ParkedDraft } from './drafts';
import { statusOf } from './format';

export type MeetingLoad =
  | { kind: 'loading' }
  | { kind: 'ready' }
  | { kind: 'error' }
  /** 404: the meeting is not there (deleted). */
  | { kind: 'gone' }
  /** 401/405 or a reply that is not a meeting: this service has no meetings routes. */
  | { kind: 'unavailable' };

/** The minimum a meeting reply must be before it is trusted: an object with a version. */
export function validMeeting(m: unknown): m is MeetingDetail {
  if (!m || typeof m !== 'object' || Array.isArray(m)) return false;
  const o = m as Record<string, unknown>;
  const optStr = (v: unknown) => v == null || typeof v === 'string';
  return typeof o.updatedAt === 'string' && o.updatedAt !== '' && optStr(o.summaryMarkdown) && optStr(o.userNotes);
}

export function useMeetingLoad(meetingId: string) {
  const [load, setLoad] = useState<MeetingLoad>({ kind: 'loading' });
  const [m, setM] = useState<MeetingDetail | null>(null);
  const gen = useRef(0);
  const shown = useRef<MeetingDetail | null>(null);
  shown.current = m;

  const reload = useCallback(async (): Promise<MeetingDetail | null> => {
    const g = ++gen.current;
    try {
      const next = await api.getMeeting(meetingId);
      if (g !== gen.current) return null;
      if (!validMeeting(next)) { if (!shown.current) setLoad({ kind: 'unavailable' }); return null; }
      setM(next);
      setLoad({ kind: 'ready' });
      return next;
    } catch (e) {
      if (g !== gen.current) return null;
      const status = statusOf(e);
      // A refresh that fails must not tear down a page that is already showing, unless the meeting is gone.
      if (shown.current && status !== 404) return null;
      setLoad(status === 404 ? { kind: 'gone' } : status === 401 || status === 405 ? { kind: 'unavailable' } : { kind: 'error' });
      return null;
    }
  }, [meetingId]);

  useEffect(() => {
    setM(null);
    setLoad({ kind: 'loading' });
    void reload();
    return () => { gen.current += 1; };
  }, [reload]);

  /** Fold a partial reply (a save's response) into what is shown. */
  const merge = useCallback((patch: Partial<MeetingDetail>) => {
    setM(prev => (prev ? { ...prev, ...patch } : prev));
  }, []);

  return { load, m, reload, merge, setM };
}

// ── Editing the summary ──────────────────────────────────────────────────────

export interface SummaryEdit {
  draft: string;
  /** The text the editor opened on (dirty = draft differs). */
  original: string;
  /** The version token the editor opened on; sent back with Save, never rebuilt. */
  base: string | null;
  phase: 'editing' | 'saving';
  error: string | null;
  /** The service moved under the editor: its version is shown beside the draft. */
  conflict: { server: { text: string; updatedAt: string | null; at?: string } | null; loading: boolean; failed: boolean } | null;
  /** First Cancel/Esc on a dirty draft asks; the second discards. */
  confirmDiscard: boolean;
}

export function useSummaryEdit(opts: {
  meetingId: string;
  m: MeetingDetail | null;
  reload: () => Promise<MeetingDetail | null>;
  merge: (patch: Partial<MeetingDetail>) => void;
}) {
  const { meetingId, m, reload, merge } = opts;
  const [edit, setEdit] = useState<SummaryEdit | null>(null);
  const editRef = useRef<SummaryEdit | null>(null);
  editRef.current = edit;
  const mRef = useRef(m);
  mRef.current = m;

  /** Open the editor, on the summary, or on a parked draft (which keeps the base it was written against). */
  const start = useCallback((restore?: ParkedDraft) => {
    const cur = mRef.current;
    if (!cur || editRef.current) return;
    // While a draft is parked, editing opens THAT draft; nothing is cleared here (only Save, Discard,
    // Use the other one and delete forget a draft).
    restore = restore ?? peekDraft(meetingId) ?? undefined;
    setEdit({
      draft: restore ? restore.draft : cur.summaryMarkdown ?? '',
      original: restore ? restore.original : cur.summaryMarkdown ?? '',
      base: restore ? restore.base : cur.updatedAt ?? null,
      phase: 'editing', error: null, conflict: null, confirmDiscard: false,
    });
  }, [meetingId]);

  // Leaving the page with unsaved words parks them; a restored draft is offered back on return.
  useEffect(() => () => {
    const e = editRef.current;
    if (e && e.draft !== e.original) parkDraft(meetingId, { draft: e.draft, original: e.original, base: e.base });
  }, [meetingId]);

  const setDraft = useCallback((draft: string) => {
    setEdit(e => (e ? { ...e, draft, error: null, confirmDiscard: false } : e));
  }, []);

  const close = useCallback(() => setEdit(null), []);

  /** Cancel button, or Esc (`fromKey`). A held key must never confirm: the
   *  second step of the discard is the button only. */
  const cancel = useCallback((fromKey = false) => {
    const e = editRef.current;
    if (!e || e.phase === 'saving') return;
    if (e.draft === e.original) { setEdit(null); return; }
    if (e.confirmDiscard) { if (!fromKey) { clearDraft(meetingId); setEdit(null); } return; }
    setEdit({ ...e, confirmDiscard: true });
  }, [meetingId]);
  const keepEditing = useCallback(() => setEdit(e => (e ? { ...e, confirmDiscard: false } : e)), []);

  const save = useCallback(async (baseOverride?: string | null) => {
    const cur0 = editRef.current;
    const cur = cur0 && baseOverride ? { ...cur0, base: baseOverride, conflict: null } : cur0;
    if (!cur || cur.phase === 'saving' || cur.draft === cur.original) return;
    // Never write without the version the edit was based on.
    if (!cur.base) {
      setEdit({ ...cur, error: 'This version cannot be saved safely. Copy your draft, reopen the meeting and try again.' });
      return;
    }
    // Changed under the open editor (a reload, another device): do not rebase silently.
    const known = mRef.current;
    if (!baseOverride && known?.updatedAt && known.updatedAt !== cur.base) {
      setEdit({ ...cur, error: null, conflict: { server: { text: known.summaryMarkdown ?? '', updatedAt: known.updatedAt }, loading: false, failed: false } });
      return;
    }
    setEdit({ ...cur, phase: 'saving', error: null, conflict: null });
    const settle = (patch: Partial<SummaryEdit>) =>
      setEdit(e => (e && e.phase === 'saving' ? { ...e, phase: 'editing', ...patch } : e));
    try {
      const saved = await api.updateMeetingSummary(meetingId, cur.draft, cur.base);
      merge({
        ...(saved && typeof saved === 'object' ? saved : {}),
        summaryMarkdown: cur.draft, summaryEdited: true,
      });
      clearDraft(meetingId);
      setEdit(null);
      // Pick up the new version token and anything else the save moved.
      void reload();
    } catch (e) {
      const status = statusOf(e);
      if (status === 409) settle({ conflict: { server: null, loading: false, failed: false } });
      else if (status === 404) settle({ error: 'This meeting was deleted elsewhere. Your draft is still here.' });
      else if (status === 405) settle({ error: 'Editing is not available in this version of Permagent yet. Your draft is still here.' });
      else settle({ error: 'Could not save your changes. Your draft is still here.' });
    }
  }, [meetingId, merge, reload]);

  /** Conflict: load the service's current version beside the draft. */
  const showOther = useCallback(async () => {
    setEdit(e => (e ? { ...e, conflict: { server: null, loading: true, failed: false } } : e));
    try {
      const next = await api.getMeeting(meetingId);
      if (!validMeeting(next)) throw new Error('invalid');
      merge(next);
      setEdit(e => (e ? { ...e, conflict: { server: { text: next.summaryMarkdown ?? '', updatedAt: next.updatedAt ?? null, at: next.updatedAtTime ?? undefined }, loading: false, failed: false } } : e));
    } catch {
      setEdit(e => (e ? { ...e, conflict: { server: null, loading: false, failed: true } } : e));
    }
  }, [meetingId, merge]);

  /** Keep mine: take the service's version as the new base, then save the draft over it. */
  const keepMine = useCallback(() => {
    const other = editRef.current?.conflict?.server?.updatedAt;
    if (!other) return;
    // The owner chose this: the draft is written over the newer version, with that version as its base.
    void save(other);
  }, [save]);

  /** Use the other one: drop the draft and show the newer version. */
  const useOther = useCallback(() => { clearDraft(meetingId); setEdit(null); }, [meetingId]);

  const dirty = edit !== null && edit.draft !== edit.original;
  return { edit, dirty, start, setDraft, close, cancel, keepEditing, save, showOther, keepMine, useOther };
}

// ── Write again ──────────────────────────────────────────────────────────────

export const INSTRUCTION_MAX = 240;
const POLL_MS = 2000;
const POLL_MAX = 90; // ~3 minutes at 2 s; after that the watch carries on slowly
const POLL_SLOW_MS = 15000;
const ACTIVE = ['pending', 'running'];

export type WriteAgainPhase = 'idle' | 'running' | 'stalled';
export interface WriteAgainMessage { text: string; error: boolean }

/** The sentence for a finished run, from the receipt's structured fields only. */
export function outcomeMessage(r: Partial<MeetingTriageReceipt>): WriteAgainMessage {
  if (r.status === 'completed') {
    if (r.summaryConflict) return { text: 'Your edit arrived while the notes were being written. Your version was kept.', error: false };
    if (r.summaryKept) return { text: 'Your version was kept.', error: false };
    return { text: 'Written again.', error: false };
  }
  if (r.privacyRoute === 'local_unreachable') {
    return { text: 'The notes were not written. The model on this Mac did not answer. Nothing was sent anywhere. The current notes are unchanged.', error: true };
  }
  if (r.status === 'skipped') {
    return { text: 'The notes were not written, because no model is set up for this. The current notes are unchanged.', error: true };
  }
  return { text: 'Could not write the notes again. The current notes are unchanged.', error: true };
}

export function useWriteAgain(opts: {
  projectId: string | undefined;
  meetingId: string;
  /** The summary was edited by the owner (needs the replace-my-edits answer). */
  edited: boolean;
  onDone: () => void;
}) {
  const { projectId, meetingId, edited } = opts;
  const [phase, setPhase] = useState<WriteAgainPhase>('idle');
  const [message, setMessage] = useState<WriteAgainMessage | null>(null);
  const alive = useRef(true);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const clearTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const seenActive = useRef(false);
  const mountGen = useRef(0);
  const cb = useRef(opts);
  cb.current = opts;

  const say = useCallback((msg: WriteAgainMessage | null, ms = 6000) => {
    if (clearTimer.current) clearTimeout(clearTimer.current);
    setMessage(msg);
    // Failures stay until the next action; the good news clears itself.
    if (msg && !msg.error) clearTimer.current = setTimeout(() => setMessage(null), ms);
  }, []);

  const poll = useCallback((attempt: number) => {
    timer.current = setTimeout(async () => {
      if (!alive.current || !cb.current.projectId) return;
      try {
        const r = await api.getMeetingTriage(cb.current.projectId, meetingId);
        if (!alive.current) return;
        if (ACTIVE.includes(r.status)) seenActive.current = true;
        const terminal = r.status === 'completed' || r.status === 'failed' || r.status === 'skipped';
        if (terminal && seenActive.current) {
          setPhase('idle');
          const kept = r.summaryKept || r.summaryConflict;
          say(outcomeMessage(r), kept ? 8000 : 6000);
          cb.current.onDone();
          return;
        }
      } catch { /* keep polling until the budget runs out */ }
      if (attempt === POLL_MAX) {
        // Slow, not stopped: a run that finishes later still ends this state.
        setPhase('stalled');
        say({ text: 'Still writing. This one is taking longer than usual.', error: false }, 600000);
      }
      poll(attempt + 1);
    }, attempt >= POLL_MAX ? POLL_SLOW_MS : POLL_MS);
  }, [meetingId, say]);

  // A run already going (another device, an earlier visit) is picked up on mount.
  useEffect(() => {
    alive.current = true;
    const gen = ++mountGen.current;
    if (!projectId) return;
    void (async () => {
      try {
        const r = await api.getMeetingTriage(projectId, meetingId);
        if (!alive.current || mountGen.current !== gen) return;
        if (ACTIVE.includes(r.status)) {
          seenActive.current = true;
          if (timer.current) clearTimeout(timer.current);
          setPhase('running');
          poll(1);
        }
      } catch { /* no receipt: nothing is running */ }
    })();
    return () => {
      alive.current = false; mountGen.current += 1;
      if (timer.current) clearTimeout(timer.current);
      if (clearTimer.current) clearTimeout(clearTimer.current);
    };
  }, [projectId, meetingId, poll]);

  /** Start a run. Returns false when it did not start (so the popover can stay). */
  const start = useCallback(async (instruction: string, force: boolean): Promise<boolean> => {
    if (instruction.length > INSTRUCTION_MAX || phase !== 'idle') return false;
    say(null);
    seenActive.current = false;
    setPhase('running');
    const attach = async (text: string): Promise<boolean> => {
      let r: Awaited<ReturnType<typeof api.getMeetingTriage>> | null = null;
      try { if (projectId) r = await api.getMeetingTriage(projectId, meetingId); } catch { /* unknown */ }
      if (r && ACTIVE.includes(r.status)) {
        seenActive.current = true;
        say({ text, error: false }, 600000);
        poll(1);
        return true;
      }
      return false;
    };
    try {
      const trimmed = instruction.trim();
      await api.regenerateMeeting(meetingId, trimmed || undefined, force || undefined);
      // The service answers with the receipt already pending/running for THIS
      // run: the first terminal status from here is this run's result.
      seenActive.current = true;
      poll(1);
      return true;
    } catch (e) {
      const status = statusOf(e);
      if (status === 409) {
        // Already running (or refused): attach to the job only if one is active.
        if (await attach('The notes are already being written. This will update when they are done.')) return true;
        setPhase('idle');
        say({ text: 'The notes were not written again. The meeting may have changed elsewhere; it is reloading, then try again.', error: true });
        cb.current.onDone();
        return false;
      }
      // The server may have accepted the run even though the answer was lost.
      if (status !== 404 && status !== 405 && await attach('Writing again…')) return true;
      setPhase('idle');
      say(status === 404 || status === 405
        ? { text: 'Writing again is not available in this version of Permagent yet.', error: true }
        : { text: 'Could not write the notes again. The current notes are unchanged.', error: true });
      return false;
    }
  }, [meetingId, phase, poll, projectId, say]);

  const checkAgain = useCallback(() => {
    if (timer.current) clearTimeout(timer.current); // never two chains
    setPhase('running'); say(null); poll(1);
  }, [poll, say]);

  return { phase, message, start, checkAgain, edited };
}
