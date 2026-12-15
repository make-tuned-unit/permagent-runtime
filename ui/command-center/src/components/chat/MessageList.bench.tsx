// @vitest-environment jsdom
// Run with vitest bench --run --maxWorkers=1 src/components/chat/MessageList.bench.tsx.
// Measures a synchronous store update through React commit. Excludes the
// network, timed reveals, browser layout, paint and the initial mount.
import { bench, describe, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { flushSync } from 'react-dom';
import { useCommandCenter, type ChatMessage } from '../../lib/store';
import { MessageList } from './MessageList';

vi.mock('../settings/useSettings', () => ({ usePersona: () => ({ data: undefined }) }));
vi.mock('../../lib/useVoices', () => ({ useVoicePreview: () => ({}) }));

describe('mounted transcript with 1,000 messages', () => {
  const original = useCommandCenter.getState();
  const host = document.createElement('div');
  let root: Root;
  const rows: ChatMessage[] = Array.from({ length: 1000 }, (_, i) => ({
    role: i % 2 ? 'assistant' : 'user', id: String(i),
    timestamp: new Date(i * 1000).toISOString(), content: 'An earlier message.',
  }));
  const next = rows.slice();
  next[999] = { ...rows[999], content: 'An earlier message. More text.' };
  let flip = false;

  function setup() {
    flip = false;
    document.body.append(host);
    useCommandCenter.setState({
      chatSessionId: 'bench', chatHistoryLoaded: true, chatMessages: rows,
      isStreaming: true, _streamingMessageId: '999', chatDockOpen: false,
    });
    root = createRoot(host);
    flushSync(() => root.render(<MessageList />));
    if (host.querySelectorAll('[data-message-role]').length !== rows.length) throw Error('Missing transcript');
  }

  function teardown() {
    root.unmount();
    host.remove();
    useCommandCenter.setState(original);
  }

  bench('replace the live reply', () => {
    flip = !flip;
    flushSync(() => useCommandCenter.setState({ chatMessages: flip ? next : rows }));
  }, { setup, teardown });

  bench('unrelated store update', () => {
    flip = !flip;
    flushSync(() => useCommandCenter.setState({ chatDockOpen: flip }));
  }, { setup, teardown });
});
