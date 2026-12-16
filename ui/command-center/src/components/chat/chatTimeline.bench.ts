// @vitest-environment jsdom
// Run with "vitest bench --run src/components/chat/chatTimeline.bench.ts".
// Measures data preparation only. Both paths receive the same prebuilt
// message arrays, excluding transport, store dispatch, React and layout.
import { bench, describe } from 'vitest';
import type { ChatMessage } from '../../lib/store';
import { chatTimeline } from './chatTimeline';

describe('text delta after 2,000 messages', () => {
  const messages: ChatMessage[] = Array.from({ length: 2000 }, (_, i) => ({
    role: i % 2 ? 'assistant' : 'user',
    id: String(i),
    timestamp: new Date(i * 1000).toISOString(),
    content: 'This short message represents an earlier turn.',
  }));
  const next = messages.slice();
  const last = next.length - 1;
  next[last] = { ...next[last], content: 'Here is the latest part of the reply.' };
  const previous = chatTimeline(messages, true);

  bench('rebuild the timeline', () => { chatTimeline(next, true); });
  bench('reuse completed turns', () => { chatTimeline(next, true, previous); });
});
