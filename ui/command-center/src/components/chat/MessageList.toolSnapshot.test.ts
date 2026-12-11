import { describe, expect, it } from 'vitest';
import { toolSnapshot } from './MessageList';
import type { ChatMessage } from '../../lib/store';

const msg = (id: string, calls: NonNullable<ChatMessage['tool_calls']>): ChatMessage =>
  ({ id, role: 'assistant', content: 'x', timestamp: '2026-11-25T00:00:00Z', tool_calls: calls });

describe('the motion feed follows the same truth as the card', () => {
  it('a result-less call from history is not running while a later turn streams', () => {
    const snap = toolSnapshot([msg('old', [{ id: 'a', name: 't', arguments: {} }])], true);
    expect(snap.entities).toEqual([]);
    expect(snap.terminalIds).toEqual([]);
  });
  it('a live call is running only while streaming', () => {
    const m = msg('live', [{ id: 'a', name: 't', arguments: {}, live: true }]);
    expect(toolSnapshot([m], true).entities).toEqual([{ id: 'live:a', revision: 'running' }]);
    expect(toolSnapshot([m], false).entities).toEqual([]);
  });
  it('a call waiting for approval feeds no running entity', () => {
    const snap = toolSnapshot([msg('live', [{ id: 'a', name: 't', arguments: {}, live: true, awaitingApproval: true }])], true);
    expect(snap.entities).toEqual([]);
  });
  it('a result is a confirmed finish', () => {
    const snap = toolSnapshot([msg('live', [{ id: 'a', name: 't', arguments: {}, live: true, result: 'ok', success: true }])], true);
    expect(snap.entities).toEqual([]);
    expect(snap.terminalIds).toEqual(['live:a']);
  });
});
