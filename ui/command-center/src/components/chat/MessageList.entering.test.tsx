/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { turnSlotKeys } from './MessageList';
import { resetEnteringIds, useEnteringIds } from '../common/useEnteringIds';
import type { ChatMessage } from '../../lib/store';

(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
const m = (id: string, role: ChatMessage['role']): ChatMessage => ({ id, role, content: id, timestamp: '2026-11-25T00:00:00Z' });

describe('turnSlotKeys', () => {
  it('gives every assistant row of one turn the same key, and a new turn new keys', () => {
    expect(turnSlotKeys([m('u1', 'user'), m('a1', 'assistant'), m('a2', 'assistant'), m('a3', 'assistant'), m('u2', 'user'), m('b1', 'assistant')]))
      .toEqual(['1:user', '1:assistant', '1:assistant', '1:assistant', '2:user', '2:assistant']);
  });
});

describe('the entrance never replays when Finish splits the live reply', () => {
  let seen: ReadonlySet<string> = new Set();
  function H({ ids }: { ids: string[] }) { seen = useEnteringIds('s', ids); return null; }
  beforeEach(() => { vi.useFakeTimers(); resetEnteringIds(); });
  afterEach(() => { vi.useRealTimers(); });
  it('a new reply enters once; its rehydrated, split rows do not', () => {
    const host = document.createElement('div'); document.body.append(host);
    const root = createRoot(host);
    const keys = (list: ChatMessage[]) => [...new Set(turnSlotKeys(list))];
    const history = [m('u1', 'user'), m('a1', 'assistant')];
    act(() => root.render(<H ids={keys(history)} />)); // baseline
    const live = [...history, m('u2', 'user'), m('live', 'assistant')];
    act(() => root.render(<H ids={keys(live)} />));
    expect([...seen].sort()).toEqual(['2:assistant', '2:user']);
    act(() => { vi.advanceTimersByTime(2000); });
    expect([...seen]).toEqual([]);
    // Finish: the one live row becomes three
    const finished = [...history, m('u2', 'user'), m('d1', 'assistant'), m('d2', 'assistant'), m('d3', 'assistant')];
    act(() => root.render(<H ids={keys(finished)} />));
    expect([...seen]).toEqual([]);
    act(() => root.unmount()); host.remove();
  });
});
