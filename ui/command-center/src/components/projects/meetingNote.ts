/**
 * Meeting notes: what counts as one, and the FALLBACK way to split a saved
 * body into parts when the service cannot hand them over as structured fields
 * (`GET /api/meetings/{id}`, Contract v2).
 *
 * Layout of a legacy body (see `composeMeetingBody` in useMeetingDictation.ts
 * and `provenance_line` in meeting_writeup.rs): the write-up summary, an italic
 * provenance line (`_Summary by \`provider/model\`. …_`), then `## Your notes`
 * (the user's own typed words) and `## Transcript`.
 *
 * Those delimiters are IN-BAND: the model that wrote the summary, and the
 * people whose speech is the transcript, can produce the same lines. So the
 * parse fails closed. Any delimiter or provenance line that occurs more than
 * once, or out of order, or a body with no `## Transcript` heading at all, is
 * `ambiguous`: no "written by you" label and no provenance caption can be
 * trusted, the summary area is only the text before the FIRST delimiter, and
 * everything after it is plain text behind the transcript disclosure. A body
 * with no transcript heading is all transcript (a meeting saved with no typed
 * notes is just the transcript).
 */

import type { ProjectNote } from './types';

/** A meeting note iff the service says so, or it carries a recording id. */
export function isMeetingNote(note: Pick<ProjectNote, 'kind' | 'recording_id'>): boolean {
  return note.kind === 'meeting' || !!note.recording_id;
}

export interface MeetingNoteParts {
  /** Write-up markdown (untrusted) without the provenance line. */
  summary: string;
  /** The provenance sentence as plain text, only when the layout is unambiguous. */
  provenance: string | null;
  /** The user's typed notes (untrusted markdown), only when the layout is unambiguous. */
  userNotes: string | null;
  /** Always rendered as plain text. */
  transcript: string;
  /** True when the in-band delimiters cannot be trusted. */
  ambiguous: boolean;
}

const HEADING_NOTES = /^##[ \t]+Your notes[ \t]*$/gm;
const HEADING_TRANSCRIPT = /^##[ \t]+Transcript[ \t]*$/gm;
const PROVENANCE = /^_(Summary by [^\n]*)_[ \t]*$/gm;
/** Any line that opens like a provenance line, well-formed or not. */
const PROVENANCE_START = /^_Summary by /gm;

function matches(re: RegExp, text: string): RegExpExecArray[] {
  return Array.from(text.matchAll(new RegExp(re.source, re.flags)));
}

export function parseMeetingBody(raw: string): MeetingNoteParts {
  const body = raw.replace(/\r\n?/g, '\n');
  const transcriptHeads = matches(HEADING_TRANSCRIPT, body);
  if (transcriptHeads.length === 0) {
    return { summary: '', provenance: null, userNotes: null, transcript: body.trim(), ambiguous: true };
  }
  const notesHeads = matches(HEADING_NOTES, body);
  const provLines = matches(PROVENANCE, body);
  const provStarts = matches(PROVENANCE_START, body);

  const t = transcriptHeads[0];
  const n = notesHeads[0];
  const p = provLines[0];
  const consistent =
    transcriptHeads.length === 1 &&
    notesHeads.length <= 1 &&
    provLines.length <= 1 &&
    provStarts.length === provLines.length &&
    (!n || n.index < t.index) &&
    (!p || p.index < (n ? n.index : t.index));

  if (!consistent) {
    const cuts = [t.index, n?.index, provStarts[0]?.index].filter((i): i is number => typeof i === 'number');
    const first = Math.min(...cuts);
    return {
      summary: body.slice(0, first).trim(),
      provenance: null,
      userNotes: null,
      transcript: body.slice(first).trim(),
      ambiguous: true,
    };
  }

  const head = body.slice(0, t.index);
  const transcript = body.slice(t.index + t[0].length).trim();
  let summary = n ? head.slice(0, n.index) : head;
  const userNotes = n ? head.slice(n.index + n[0].length).trim() || null : null;
  let provenance: string | null = null;
  if (p) {
    provenance = p[1].replace(/`/g, '').trim();
    summary = summary.slice(0, p.index) + summary.slice(p.index + p[0].length);
  }
  return { summary: summary.trim(), provenance, userNotes, transcript, ambiguous: false };
}
