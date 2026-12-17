import { describe, expect, it } from 'vitest';
import type { ChatMessage } from './store';
import { holdLiveTurn, selectDisplayChat, selectHeldIds, ownerMustSee, FRESH_CHAT_MS } from './chatHold';

const at = (n: number) => new Date(2026, 0, 1, 0, n).toISOString();
const user = (id: string, content = 'do it'): ChatMessage => ({ id, role: 'user', content, timestamp: at(1) });
const assistant = (id: string, content: string, over: Partial<ChatMessage> = {}): ChatMessage =>
  ({ id, role: 'assistant', content, timestamp: at(2), ...over });
const call = (id: string, over: Record<string, unknown> = {}) => ({ id, name: 'shell', arguments: {}, ...over });

/** What a surface would draw as prose: every content and thinking it gets. */
const prose = (rows: ChatMessage[]) => rows.filter(m => m.role === 'assistant').flatMap(m => [m.content, m.thinking ?? '']).filter(Boolean);

describe('holdLiveTurn', () => {
  it('returns the very same array when no turn is running', () => {
    const rows = [user('u'), assistant('a', 'Done.')];
    expect(holdLiveTurn(rows, false)).toEqual({ messages: rows, held: new Set() });
    expect(holdLiveTurn(rows, false).messages).toBe(rows);
  });

  it('note, then tool call, then answer: only the note survives, in the strip', () => {
    const note = "The scanner isn't running, so I'm starting it now";
    const live = assistant('live', `${note}\n\nIt is running now.`, {
      tool_calls: [call('t1', { live: true })], liveAnswerStart: note.length + 2, thinking: 'hmm',
    });
    const { messages, held } = holdLiveTurn([user('u'), live], true);
    expect(prose(messages)).toEqual([]); // nothing drawn as a bubble
    expect(messages[1]).toMatchObject({ id: 'live', content: '', holdNote: note });
    expect(messages[1].thinking).toBeUndefined();
    expect(messages[1].tool_calls).toHaveLength(1);
    expect(JSON.stringify(messages)).not.toContain('It is running now');
    expect([...held]).toEqual(['live']);
  });

  it('a note before the FIRST and a text before the SECOND tool call are both notes; text after the last is not', () => {
    const live = assistant('live', 'first note\n\nsecond note\n\nfinal words', {
      tool_calls: [call('t1', { result: 'ok' }), call('t2', { live: true })],
      liveAnswerStart: 'first note\n\nsecond note'.length + 2,
    });
    const { messages } = holdLiveTurn([user('u'), live], true);
    expect(messages[1].holdNote).toBe('first note\n\nsecond note');
    expect(JSON.stringify(messages)).not.toContain('final words');
  });

  it('an answer with no tools shows nothing at all while the turn runs', () => {
    const rows = [user('u'), assistant('live', 'Here is the whole answer', { thinking: 'let me think' })];
    const { messages, held } = holdLiveTurn(rows, true);
    expect(messages.map(m => m.id)).toEqual(['u']);
    expect([...held]).toEqual(['live']);
    // Nothing is dropped from the store: the input rows are untouched.
    expect(rows[1].content).toBe('Here is the whole answer');
    expect(rows[1].thinking).toBe('let me think');
  });

  it('an approval shows at once, with the note written just before the call as its reason', () => {
    const live = assistant('live', 'I will delete the folder\n\nthen report', {
      tool_calls: [call('t1', { live: true, awaitingApproval: true, approvalPrompt: 'Delete?' })],
      liveAnswerStart: 'I will delete the folder'.length + 2,
    });
    expect(ownerMustSee(live)).toBe(true);
    const { messages } = holdLiveTurn([user('u'), live], true);
    expect(messages[1].tool_calls?.[0]).toMatchObject({ awaitingApproval: true, approvalPrompt: 'Delete?' });
    expect(messages[1].content).toBe('I will delete the folder');
    expect(messages[1].holdNote).toBeUndefined();
    expect(JSON.stringify(messages)).not.toContain('then report');
  });

  it('an answered approval keeps its card and note on screen until the turn ends', () => {
    const live = assistant('live', 'I will delete the folder\n\nthen report', {
      tool_calls: [call('t1', { live: true, awaitingApproval: false, result: 'done' })],
      liveNoteStart: 0, liveAnswerStart: 'I will delete the folder'.length + 2,
    });
    const row = holdLiveTurn([user('u'), live], true).messages[1];
    expect(row).toMatchObject({ content: 'I will delete the folder', holdVisible: true });
    expect(row.holdNote).toBeUndefined();
    expect(JSON.stringify(row)).not.toContain('then report');
  });

  it('an approval with no note shows the card as before', () => {
    const live = assistant('live', '', { tool_calls: [call('t1', { live: true, awaitingApproval: true })], liveAnswerStart: 0 });
    expect(holdLiveTurn([user('u'), live], true).messages[1]).toMatchObject({ content: '', holdVisible: true });
  });

  it('only the note of the latest call is its reason; an earlier call\'s note stays out', () => {
    const live = assistant('live', 'first note\n\nreason for this one', {
      tool_calls: [call('t1', { result: 'ok' }), call('t2', { live: true, awaitingApproval: true })],
      liveNoteStart: 'first note'.length + 2, liveAnswerStart: 'first note\n\nreason for this one'.length + 2,
    });
    const row = holdLiveTurn([user('u'), live], true).messages[1];
    expect(row.content).toBe('reason for this one');
  });

  it('an ordinary tool call keeps its note in the strip, not on screen', () => {
    const live = assistant('live', 'checking', { tool_calls: [call('t1', { live: true })], liveNoteStart: 0, liveAnswerStart: 10 });
    expect(holdLiveTurn([user('u'), live], true).messages[1]).toMatchObject({ content: '', holdNote: 'checking' });
  });

  it('the finished turn is laid out exactly as before (identity)', () => {
    const rows = [user('u'), assistant('live', 'note\n\nanswer', { tool_calls: [call('t1', { result: 'ok' })], liveAnswerStart: 6 })];
    expect(holdLiveTurn(rows, false).messages).toBe(rows);
  });

  it('shown text on a tool row never folds into the strip, and its reasoning stays hidden', () => {
    const live = assistant('live', 'shown note\n\nnew words', {
      thinking: 'new reasoning', tool_calls: [call('t1', { live: true })], liveNoteStart: 0, liveAnswerStart: 'shown note'.length + 2,
    });
    const row = holdLiveTurn([user('u'), live], true, { live: 'shown note'.length }).messages[1];
    expect(row).toMatchObject({ content: 'shown note', holdVisible: true });
    expect(row.thinking).toBeUndefined();
  });

  it('a notice in the middle of a turn shows at once (out of credit)', () => {
    const live = assistant('live', 'partial words', { notice: { kind: 'out_of_credit', text: 'Out of credit' } as never });
    const { messages } = holdLiveTurn([user('u'), live], true);
    expect(messages[1].notice).toMatchObject({ text: 'Out of credit' });
    expect(messages[1].content).toBe('');
  });

  it('images show at once; their prose does not', () => {
    const live = assistant('live', 'a chart for you', { images: [{ data: 'x', mimeType: 'image/png' }] as never });
    const { messages } = holdLiveTurn([user('u'), live], true);
    expect(messages[1].images).toHaveLength(1);
    expect(messages[1].content).toBe('');
  });

  it('an error row (system) is never touched', () => {
    const err: ChatMessage = { id: 'e', role: 'system', content: 'Error: boom', timestamp: at(3) };
    const rows = [user('u'), assistant('a', 'x'), err];
    expect(holdLiveTurn(rows, true).messages).toContain(err);
  });

  it('stored rows of a running turn (a reload) follow the same rule', () => {
    const rows = [
      user('u'),
      assistant('s1', 'Checking the scanner'),                       // note, then its tool row
      assistant('s2', '', { tool_calls: [call('t1', { result: 'ok' })] }),
      assistant('s3', 'It is up and running.'),                       // after the last call: held
    ];
    const { messages, held } = holdLiveTurn(rows, true);
    expect(messages.map(m => m.id)).toEqual(['u', 's2']);
    expect(messages[1].holdNote).toBe('Checking the scanner');
    expect(JSON.stringify(messages)).not.toContain('up and running');
    expect([...held]).toEqual(['s3']);
  });

  it('stored text-only rows with no tool call yet are held', () => {
    const rows = [user('u'), assistant('s1', 'Working on it')];
    expect(holdLiveTurn(rows, true).messages.map(m => m.id)).toEqual(['u']);
  });

  it('earlier turns are never affected, and keep their object identity', () => {
    const earlier = [user('u0'), assistant('a0', 'old answer', { tool_calls: [call('t0', { result: 'r' })] }), assistant('a0b', 'old final')];
    const rows = [...earlier, user('u1'), assistant('live', 'new words')];
    const { messages } = holdLiveTurn(rows, true);
    expect(messages.slice(0, 4)).toEqual(earlier.concat(rows[3]));
    earlier.forEach((m, i) => expect(messages[i]).toBe(m));
  });

  it('a stale context link or reasoning of the running turn is withheld too', () => {
    const live = assistant('live', 'hi', { thinking: 'secret', context_attached: { probed_memories: [], recalled_memories: [] } });
    const { messages } = holdLiveTurn([user('u'), live], true);
    expect(messages.map(m => m.id)).toEqual(['u']);
  });
});

describe('selectDisplayChat', () => {
  type In = Parameters<typeof selectDisplayChat>[0];
  const base = (chatMessages: ChatMessage[], over: Partial<In> = {}): In =>
    ({ chatMessages, isStreaming: true, chatSessionId: 's', chatActiveKnown: true, ...over });

  it('holds while a turn runs', () => {
    expect(prose(selectDisplayChat(base([user('u'), assistant('a', 'words')])))).toEqual([]);
  });

  it('releases everything in one piece when the turn ends (Finish or Stop)', () => {
    const rows = [user('u'), assistant('a', 'words', { thinking: 'why' })];
    expect(selectDisplayChat(base(rows, { isStreaming: false }))).toBe(rows);
  });

  it('text already shown stays; only what comes after it is held (outage release, adopted turn)', () => {
    const rows = [user('u'), assistant('a', 'partial and more')];
    const out = selectDisplayChat(base(rows, { _holdShown: { a: 'partial'.length } }));
    expect(out[1].content).toBe('partial');
    expect([...selectHeldIds(base(rows, { _holdShown: { a: 'partial'.length } }))]).toEqual(['a']);
    // fully shown: the very same rows, nothing held
    expect(selectDisplayChat(base(rows, { _holdShown: { a: 99 } }))).toBe(rows);
  });

  it('keeps the same references while only withheld text changes (no re-render per delta)', () => {
    const tool = [call('t1', { live: true })];
    const a = [user('u'), assistant('live', 'note', { tool_calls: tool, liveAnswerStart: 6 })];
    const first = selectDisplayChat(base(a));
    const b = [a[0], { ...a[1], content: 'note\n\nan', } as ChatMessage];
    expect(selectDisplayChat(base(b))).toBe(first);
    const c = [a[0], { ...b[1], content: 'note\n\nan answer' } as ChatMessage];
    expect(selectDisplayChat(base(c))).toBe(first);
    expect(selectHeldIds(base(c))).toEqual(new Set(['live']));
  });

  it('changes the reference when something visible changes (a tool result)', () => {
    const a = [user('u'), assistant('live', 'note', { tool_calls: [call('t1', { live: true })], liveAnswerStart: 6 })];
    const first = selectDisplayChat(base(a));
    const b = [a[0], { ...a[1], tool_calls: [call('t1', { result: 'ok' })] } as ChatMessage];
    expect(selectDisplayChat(base(b))).not.toBe(first);
  });

  describe('an older daemon that does not report running turns with the session', () => {
    const rows = [
      user('u'),
      assistant('s1', 'Checking', { tool_calls: [call('t1', { result: 'ok' })] }),
      assistant('s2', 'Trailing text'),
    ];
    const attached = (over: Partial<In> = {}) => base(rows, { isStreaming: false, chatActiveKnown: false, _holdAttachPending: true, chatSessionUpdatedAt: Date.now(), ...over });

    it('holds only the text after the latest tool call, of a chat that changed moments ago', () => {
      const out = selectDisplayChat(attached());
      expect(out.map(m => m.id)).toEqual(['u', 's1']);
      expect(out[1]).toBe(rows[1]); // everything up to the tool call is untouched
    });

    it('does nothing once the daemon has said what is running', () => {
      expect(selectDisplayChat(attached({ chatActiveKnown: true }))).toBe(rows);
    });

    it('does nothing once the short wait has run out', () => {
      expect(selectDisplayChat(attached({ _holdAttachPending: false }))).toBe(rows);
    });

    it('never touches a finished chat that is old: opening it cannot blink', () => {
      expect(selectDisplayChat(attached({ chatSessionUpdatedAt: Date.now() - FRESH_CHAT_MS - 1000 }))).toBe(rows);
      expect(selectDisplayChat(attached({ chatSessionUpdatedAt: null }))).toBe(rows);
    });
  });
});
