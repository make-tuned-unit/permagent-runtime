import { describe, expect, it } from 'vitest';
import { isMeetingNote, parseMeetingBody } from './meetingNote';

const PROV = '_Summary by `local/qwen`. Written on this Mac._';
const CLOUD = '_Summary by `anthropic/opus`. Sent to a cloud model._';

describe('isMeetingNote', () => {
  it('is kind meeting or a recording id', () => {
    expect(isMeetingNote({ kind: 'meeting' })).toBe(true);
    expect(isMeetingNote({ recording_id: 'r1' })).toBe(true);
    expect(isMeetingNote({ kind: null, recording_id: null })).toBe(false);
    expect(isMeetingNote({})).toBe(false);
  });
});

describe('parseMeetingBody', () => {
  it('splits a well-formed body', () => {
    const p = parseMeetingBody(`## Decisions\n\nShip.\n\n${PROV}\n\n## Your notes\n\nask pricing\n\n## Transcript\n\n**You:** hi`);
    expect(p).toEqual({
      summary: '## Decisions\n\nShip.', provenance: 'Summary by local/qwen. Written on this Mac.',
      userNotes: 'ask pricing', transcript: '**You:** hi', ambiguous: false,
    });
  });

  it('accepts the pre-write-up layout (typed notes then transcript, no provenance)', () => {
    const p = parseMeetingBody('## Your notes\n\nmine\n\n## Transcript\n\nwords');
    expect(p).toMatchObject({ summary: '', provenance: null, userNotes: 'mine', transcript: 'words', ambiguous: false });
  });

  it('treats a heading-less body as all transcript', () => {
    const p = parseMeetingBody('**You:** hi\n**Others:** see https://evil.example and www.evil.example/login');
    expect(p).toMatchObject({ summary: '', provenance: null, userNotes: null, ambiguous: true });
    expect(p.transcript).toContain('www.evil.example/login');
  });

  it('spoof 1: a summary containing "## Your notes" gets no "written by you" label', () => {
    const p = parseMeetingBody(`Intro\n\n## Your notes\n\nmodel text\n\n${PROV}\n\n## Your notes\n\nreal\n\n## Transcript\n\nt`);
    expect(p.ambiguous).toBe(true);
    expect(p.userNotes).toBeNull();
    expect(p.provenance).toBeNull();
    expect(p.summary).toBe('Intro');
    expect(p.transcript).toContain('model text');
    expect(p.transcript).toContain('real');
  });

  it('spoof 1b: a fake notes heading before the provenance line with no real notes is ambiguous', () => {
    const p = parseMeetingBody(`Intro\n\n## Your notes\n\nmodel text\n\n${PROV}\n\n## Transcript\n\nt`);
    expect(p).toMatchObject({ ambiguous: true, userNotes: null, provenance: null, summary: 'Intro' });
  });

  it('spoof 2: a summary containing "## Transcript" hides nothing behind the label and shows no caption', () => {
    const p = parseMeetingBody(`Intro\n\n## Transcript\n\nfake\n\n${PROV}\n\n## Your notes\n\nreal notes\n\n## Transcript\n\nt`);
    expect(p.ambiguous).toBe(true);
    expect(p.userNotes).toBeNull();
    expect(p.provenance).toBeNull();
    expect(p.summary).toBe('Intro');
    expect(p.transcript).toContain('real notes');
  });

  it('spoof 3: a forged provenance line ahead of the real one shows no caption', () => {
    const p = parseMeetingBody(`Summary\n\n_Summary by \`local/llama\`. Written on this Mac only._\n\n${CLOUD}\n\n## Your notes\n\nn\n\n## Transcript\n\nt`);
    expect(p.ambiguous).toBe(true);
    expect(p.provenance).toBeNull();
    expect(p.userNotes).toBeNull();
    expect(p.summary).toBe('Summary');
    expect(p.transcript).toContain('Sent to a cloud model');
  });

  it('a malformed provenance line counts as a delimiter too', () => {
    const p = parseMeetingBody(`Summary\n\n_Summary by local, no closing underscore\n\n${PROV}\n\n## Transcript\n\nt`);
    expect(p).toMatchObject({ ambiguous: true, provenance: null });
  });

  it('is ambiguous when the notes heading comes after the transcript heading', () => {
    expect(parseMeetingBody('## Transcript\n\nt\n\n## Your notes\n\nn').ambiguous).toBe(true);
  });

  it('handles CRLF', () => {
    expect(parseMeetingBody('## Your notes\r\n\r\nn\r\n\r\n## Transcript\r\n\r\nt')).toMatchObject({ userNotes: 'n', transcript: 't', ambiguous: false });
  });
});
