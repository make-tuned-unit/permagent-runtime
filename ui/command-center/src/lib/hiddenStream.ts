/**
 * Buffer only the display of a single channel in a hidden document. Transport,
 * trace and usage accounting continue per frame. Keep a size bound even when
 * the browser throttles timers in the background.
 */
export function createHiddenStream(
  append: (sessionId: string | null, messageId: string, text: string, thinking: string) => void,
) {
  let pending: {
    sessionId: string | null;
    messageId: string;
    thinking: boolean;
    value: string;
    count: number;
    timer: ReturnType<typeof setTimeout>;
  } | null = null;

  function flush() {
    if (!pending) return;
    const batch = pending;
    pending = null;
    clearTimeout(batch.timer);
    document.removeEventListener('visibilitychange', flush);
    window.removeEventListener('focus', flush);
    window.removeEventListener('pagehide', flush);
    append(batch.sessionId, batch.messageId, batch.thinking ? '' : batch.value, batch.thinking ? batch.value : '');
  }

  function push(sessionId: string | null, messageId: string, text: string, reasoning: string) {
    const thinking = !!reasoning;
    if (pending && (pending.sessionId !== sessionId || pending.messageId !== messageId || pending.thinking !== thinking)) {
      flush();
    }
    if (typeof document === 'undefined' || document.visibilityState !== 'hidden' || (text && reasoning)) {
      flush();
      append(sessionId, messageId, text, reasoning);
      return;
    }
    if (!pending) {
      pending = { sessionId, messageId, thinking, value: '', count: 0, timer: setTimeout(flush, 80) };
      document.addEventListener('visibilitychange', flush);
      window.addEventListener('focus', flush);
      window.addEventListener('pagehide', flush);
    }
    pending.value += text || reasoning;
    if (++pending.count >= 32 || pending.value.length >= 64 * 1024) flush();
  }

  return { push, flush };
}
