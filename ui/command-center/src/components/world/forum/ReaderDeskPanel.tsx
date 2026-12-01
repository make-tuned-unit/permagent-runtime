import { useCallback, useEffect, useRef, useState } from 'react';
import { api, readerIngest, type ReaderDigest } from '../../../lib/api';
import { registerDropZone } from '../../../lib/native-drag-drop';
import { useTheme } from '../../../styles/useTheme';
import { Button } from '../../common/Button';
import { Tooltip } from '../../common/Tooltip';
import { TextArea } from '../../common/Field';
import { askFromForum, type ForumDocumentContext } from './forumQuery';

/** The Reader's memory source tag (crates/goose/src/reader/mod.rs READER_SOURCE). */
const READER_SOURCE = 'permagent.reader';
const DROP_ZONE_ID = 'world-reader-desk-drop';
/** Summaries can take about a minute; give a read twice that before stopping it. */
const READ_TIMEOUT_MS = 120_000;
const CONFIRM_TIMEOUT_MS = 10_000;

type Memory = { id: string; key: string | null; text: string; description: string | null; timestamp: string };
type Target = { key: string; title: string; recallQuery?: string; preview?: string };

/** Titles of files read in this app run, by memory key: the Reader stores no
 * filename for a content-hash key, so this is the only place one survives. */
const knownTitles = new Map<string, string>();

/** A human title for a Reader memory. The Reader writes the full text under
 * `reader:file:{sha256}` (no filename) or `doc:{project}:{relative/path}` (the
 * filename is the path tail), so: filename from a doc key, then a title learnt
 * this run, then the description, then the first line of the text. */
export function readerDocTitle(memory: Pick<Memory, 'key' | 'text' | 'description'>): string {
  const key = memory.key ?? '';
  if (key.startsWith('doc:')) {
    const rel = key.split(':').slice(2).join(':');
    const name = rel.split('/').filter(Boolean).pop();
    if (name) return name;
  }
  const known = knownTitles.get(key);
  if (known) return known;
  const description = memory.description?.trim();
  if (description) return description.length > 80 ? `${description.slice(0, 79)}…` : description;
  const firstLine = memory.text.split('\n').map(line => line.replace(/^[#>*\-\s]+/, '').trim()).find(Boolean);
  if (firstLine) return firstLine.length > 80 ? `${firstLine.slice(0, 79)}…` : firstLine;
  return 'Untitled document';
}

/** Where a memory most likely came from. Only `doc:` keys (project re-index) are
 * distinguishable: statements, inbox files, project uploads and drops all share
 * `reader:file:{sha}` and the Reader stores no origin. */
export const isProjectDocKey = (key: string | null) => !!key && key.startsWith('doc:');
/** Rows a person gave The Reader come first; project re-index rows (`doc:`) fill what is left. */
export function pickRecentRows<T extends { key: string | null }>(rows: T[], max = 10): T[] {
  return [...rows.filter(r => !isProjectDocKey(r.key)), ...rows.filter(r => isProjectDocKey(r.key))].slice(0, max);
}

const defaultQuestion = (title: string) => `Explain the key claim, supporting evidence and unresolved questions of "${title}".`;
const formatDate = (iso: string) => { const d = new Date(iso); return Number.isNaN(d.getTime()) ? '' : d.toLocaleDateString(); };

type Props = {
  /** Name shown to the orchestrator as the character being viewed. */
  agentName: string;
  voice?: string;
  /** Called after a document question was sent, so the desk can show the conversation. */
  onAsked?: () => void;
  onOpenChat?: () => void;
};

/** The Reader Workbench: one box, one list, one action. */
export function ReaderDeskPanel({ agentName, voice, onAsked, onOpenChat }: Props) {
  const { colors } = useTheme();
  const boxRef = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const [dragging, setDragging] = useState(false);
  const [busyName, setBusyName] = useState<string | null>(null);
  const [error, setError] = useState('');
  const [result, setResult] = useState<{ name: string; kind: 'OCR' | 'document'; digest: ReaderDigest; saved: boolean } | null>(null);
  const [announce, setAnnounce] = useState('');
  const busyRef = useRef(false);
  const busyNameRef = useRef('');
  const readSeq = useRef(0);
  const pickEpoch = useRef(0);
  const [recent, setRecent] = useState<{ status: 'loading' | 'ready' | 'error'; rows: Memory[]; message: string }>({ status: 'loading', rows: [], message: '' });
  const [target, setTarget] = useState<Target | null>(null);
  const [question, setQuestion] = useState('');
  const [asking, setAsking] = useState(false);
  const [askError, setAskError] = useState('');
  const mounted = useRef(true);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);

  const loadRecent = useCallback(async () => {
    setRecent(r => ({ ...r, status: 'loading', message: '' }));
    try {
      const res = await api.getBrainMemories({ source: READER_SOURCE, limit: 30 });
      if (mounted.current) setRecent({ status: 'ready', rows: pickRecentRows(res.memories), message: '' });
    } catch (e) {
      if (mounted.current) setRecent({ status: 'error', rows: [], message: e instanceof Error ? e.message : 'The Brain did not answer.' });
    }
  }, []);
  useEffect(() => { void loadRecent(); }, [loadRecent]);

  const ingest = useCallback(async (file: File) => {
    if (busyRef.current) { setAnnounce(`Still reading ${busyNameRef.current}…`); return; } // one read at a time
    busyRef.current = true; busyNameRef.current = file.name;
    const controller = new AbortController();
    let timedOut = false;
    const timer = setTimeout(() => { timedOut = true; controller.abort(); }, READ_TIMEOUT_MS);
    const seq = ++readSeq.current;
    const epochAtStart = pickEpoch.current;
    const current = () => mounted.current && seq === readSeq.current;
    setError(''); setResult(null); setAskError(''); setBusyName(file.name); setAnnounce(`Reading ${file.name}…`);
    try {
      const digest = await readerIngest(file, { signal: controller.signal });
      if (!current()) return;
      let saved = false;
      if (!digest.is_visual) {
        if (digest.already_ingested) saved = true;
        else {
          // Existence only; the body is discarded, and a slow Brain just means "not confirmed".
          const check = new AbortController();
          const checkTimer = setTimeout(() => check.abort(), CONFIRM_TIMEOUT_MS);
          try { await api.brainMemoryExists(digest.memory_key, check.signal); saved = true; } catch { saved = false; } finally { clearTimeout(checkTimer); }
        }
      }
      if (!current()) return;
      setResult({ name: file.name, kind: file.type.startsWith('image/') ? 'OCR' : 'document', digest, saved });
      if (!digest.is_visual) {
        knownTitles.set(digest.memory_key, file.name);
        // A row the user picked while this read ran keeps the selection.
        if (pickEpoch.current === epochAtStart) setTarget({ key: digest.memory_key, title: file.name, recallQuery: digest.recall_query });
        setAnnounce(saved ? `Saved ${file.name} to your Brain.` : `Read ${file.name}, but your Brain did not confirm it was saved.`);
      } else {
        if (pickEpoch.current === epochAtStart) setTarget(null);
        setAnnounce(`Nothing stored from ${file.name}.`);
      }
      void loadRecent();
    } catch (e) {
      if (current()) { const m = timedOut ? 'It took longer than two minutes, so the Reader stopped. Try again, or try a smaller file.' : e instanceof Error && e.message ? e.message : 'The Reader could not read this file.'; setError(m); setAnnounce(`The Reader could not read ${file.name}. ${m}`); }
    } finally {
      clearTimeout(timer);
      if (seq === readSeq.current) { busyRef.current = false; if (mounted.current) setBusyName(null); }
    }
  }, [loadRecent]);
  const ingestRef = useRef(ingest);
  ingestRef.current = ingest;

  const takeFiles = useCallback((files: File[]) => {
    if (files.length === 0) return;
    void ingestRef.current(files[0]);
  }, []);

  useEffect(() => registerDropZone({
    id: DROP_ZONE_ID,
    getElement: () => boxRef.current,
    priority: 10, // the Reader's own box wins over the chat zone under it
    onEnter: () => { if (!busyRef.current) setDragging(true); },
    onLeave: () => setDragging(false),
    onDrop: async (_paths, readFiles) => {
      setDragging(false);
      takeFiles(await readFiles());
    },
  }), [takeFiles]);

  useEffect(() => { if (target) setQuestion(defaultQuestion(target.title)); setAskError(''); }, [target?.key]); // eslint-disable-line react-hooks/exhaustive-deps

  const ask = async () => {
    if (!target || !question.trim()) return;
    setAsking(true); setAskError('');
    const documentContext: ForumDocumentContext = { title: target.title, memoryKey: target.key, recallQuery: target.recallQuery };
    try {
      await askFromForum(question, agentName, '', voice, 'query', documentContext);
      if (mounted.current) onAsked?.();
    } catch (e) {
      if (mounted.current) setAskError(e instanceof Error ? e.message : 'Could not send your question.');
    } finally {
      if (mounted.current) setAsking(false);
    }
  };

  const digest = result?.digest;
  return <section className="reader-desk" aria-label="The Reader workbench">
    <h3>Read a document</h3>
    <p>The Reader reads documents and screenshots on this Mac (OCR, PDF, DOCX, text) and saves their text to your Brain (very large files are truncated), so your orchestrator can answer from it.</p>
    <div
      ref={boxRef}
      className="reader-desk-box"
      data-dragging={dragging || undefined}
      role="button"
      tabIndex={0}
      aria-label="Choose a document or screenshot for The Reader, or drop one here"
      aria-busy={busyName !== null}
      aria-disabled={busyName !== null || undefined}
      onClick={() => { if (!busyRef.current) inputRef.current?.click(); }}
      onKeyDown={e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); if (!busyRef.current) inputRef.current?.click(); } }}
      onDragOver={e => { if (e.dataTransfer.types.includes('Files')) { e.preventDefault(); if (!busyRef.current) setDragging(true); } }}
      onDragLeave={() => setDragging(false)}
      onDrop={e => { e.preventDefault(); setDragging(false); takeFiles(Array.from(e.dataTransfer.files ?? [])); }}
    >
      <b>{busyName ? `Reading ${busyName}…` : dragging ? 'Drop to read' : 'Drop a file here, or choose one'}</b>
      <span>PDF, DOCX, text, or a screenshot. One file at a time.</span>
    </div>
    <input
      ref={inputRef}
      type="file"
      className="reader-desk-input"
      aria-label="Choose a file for The Reader"
      tabIndex={-1}
      hidden
      onChange={e => { takeFiles(Array.from(e.target.files ?? [])); e.target.value = ''; }}
    />
    <div className="reader-desk-live sr-only" role="status">{announce}</div>
    {error && <p className="reader-desk-error pa-receipt-in">The Reader could not read this file. {error}</p>}
    {result && digest && <div className="reader-desk-result pa-receipt-in" data-testid="reader-digest">
      <b>{result.name}</b>
      {digest.is_visual
        ? <p>The Reader found too little text in this picture to store, so nothing was added to your Brain. To ask about the picture itself, attach it in Chat.</p>
        : <ul>
          <li>{result.kind === 'OCR' ? 'Read with on-device OCR' : 'Read as document text'}</li>
          <li>{digest.char_count.toLocaleString()} characters · about {digest.token_count.toLocaleString()} tokens</li>
          <li>{digest.already_ingested ? 'Already in your Brain; it was not read again.' : result.saved ? 'Saved to your Brain.' : "Read, but your Brain didn't confirm it was saved, so a question may not find it."}</li>
          <li>Memory key: <code>{digest.memory_key}</code></li>
        </ul>}
      {digest.summary.trim() && <p className="reader-desk-summary">{digest.is_visual ? 'Text the Reader did find: ' : 'Summary: '}{digest.summary.trim()}</p>}
      {digest.is_visual && onOpenChat && <Button colors={colors} flashSuccess={false} onClick={onOpenChat}>Open Chat ↗</Button>}
    </div>}

    <h4>Recently read</h4>
    {recent.status === 'loading' && <p role="status" className="reader-desk-note">Loading…</p>}
    {recent.status === 'error' && <div role="alert" className="reader-desk-error">
      <p>Could not load recent documents. {recent.message}</p>
      <Button colors={colors} flashSuccess={false} onClick={() => void loadRecent()}>Try again</Button>
    </div>}
    {recent.status === 'ready' && recent.rows.length === 0 && <p className="reader-desk-note">No documents read yet.</p>}
    {recent.status === 'ready' && recent.rows.length > 0 && <ul className="reader-desk-list" aria-label="Recently read documents">
      {recent.rows.map(row => {
        const key = row.key ?? row.id;
        const title = readerDocTitle(row);
        const selected = target?.key === key;
        return <li key={row.id}><Tooltip content={title} placement="top"><Button colors={colors} variant="bare" flashSuccess={false} aria-pressed={selected} disabled={!row.key} onClick={() => { pickEpoch.current++; setTarget(selected ? null : { key, title, preview: row.text }); }}>
          <span>{title}</span><small>{isProjectDocKey(row.key) ? 'Project document · ' : ''}{formatDate(row.timestamp)}</small>
        </Button></Tooltip></li>;
      })}
    </ul>}

    {target && <div className="reader-desk-ask pa-receipt-in">
      <b>{target.title}</b>
      {target.preview && <p className="reader-desk-preview">{target.preview.trim().slice(0, 400)}{target.preview.trim().length > 400 ? '…' : ''}</p>}
      <label className="field-label" htmlFor="reader-desk-question">Your question</label>
      <TextArea id="reader-desk-question" rows={5} value={question} onChange={e => setQuestion(e.target.value)} />
      <Button colors={colors} variant="primary" flashSuccess={false} className="forum-primary" disabled={asking || !question.trim()} onClick={() => void ask()}>Ask about this document ↗</Button>
      <p className="reader-desk-note">Your first question here starts a new conversation; follow-ups continue it. Your orchestrator loads the document from your Brain.</p>
      {askError && <p className="reader-desk-error" role="alert">{askError}</p>}
    </div>}
  </section>;
}
