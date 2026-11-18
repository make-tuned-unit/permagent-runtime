/**
 * Parsing a saved meeting note body into its parts.
 *
 * Layout (see `composeMeetingBody` in useMeetingDictation.ts and
 * `provenance_line` in meeting_writeup.rs): the write-up summary, an italic
 * provenance line (`_Summary by \`provider/model\`. …_`), then `## Your notes`
 * (the user's own typed words) and `## Transcript` (can be tens of thousands of
 * words). A note with no `## Transcript` heading is not treated as a meeting.
 */

export interface MeetingNoteParts {
  /** Write-up markdown without the provenance line. */
  summary: string;
  /** The provenance sentence as plain text (no underscores / backticks), if present. */
  provenance: string | null;
  /** The user's typed notes, verbatim markdown, if any. */
  userNotes: string | null;
  transcript: string;
}

const HEADING_NOTES = /^##[ \t]+Your notes[ \t]*$/m;
const HEADING_TRANSCRIPT = /^##[ \t]+Transcript[ \t]*$/m;
const PROVENANCE = /^_(Summary by [^\n]*)_[ \t]*$/m;

/** The meeting layout, or null for an ordinary note. */
export function parseMeetingBody(body: string): MeetingNoteParts | null {
  const t = HEADING_TRANSCRIPT.exec(body);
  if (!t) return null;
  const head = body.slice(0, t.index);
  const transcript = body.slice(t.index + t[0].length).trim();
  const n = HEADING_NOTES.exec(head);
  let summary = n ? head.slice(0, n.index) : head;
  const userNotes = n ? head.slice(n.index + n[0].length).trim() || null : null;
  let provenance: string | null = null;
  const p = PROVENANCE.exec(summary);
  if (p) {
    provenance = p[1].replace(/`/g, '').trim();
    summary = summary.slice(0, p.index) + summary.slice(p.index + p[0].length);
  }
  return { summary: summary.trim(), provenance, userNotes, transcript };
}
