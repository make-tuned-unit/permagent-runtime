import { useSyncExternalStore } from 'react';
import { readLiveConversation, type LiveConversation } from './voiceHandoff';

// WKWebView can miss cross-window storage events. One poll serves the
// detached window's setup screen, mic and orb. Only the orb needs levels.
const listeners = new Set<() => void>();
let live: LiveConversation | null = null;
let timer: number | undefined;

function refresh() {
  const next = document.visibilityState === 'hidden' ? null : readLiveConversation('handsfree');
  if (next?.state === live?.state && next?.level === live?.level) return;
  live = next;
  listeners.forEach(notify => notify());
}

function syncVisibility() {
  window.clearInterval(timer);
  refresh();
  if (document.visibilityState !== 'hidden') timer = window.setInterval(refresh, 200);
}

function subscribe(notify: () => void) {
  listeners.add(notify);
  if (listeners.size === 1) {
    document.addEventListener('visibilitychange', syncVisibility);
    syncVisibility();
  }
  return () => {
    listeners.delete(notify);
    if (listeners.size) return;
    document.removeEventListener('visibilitychange', syncVisibility);
    window.clearInterval(timer);
    live = null;
  };
}

const inactive = () => () => {};

export function useChatVoice<T>(select: (value: LiveConversation | null) => T, enabled = true): T {
  return useSyncExternalStore(enabled ? subscribe : inactive,
    () => select(enabled ? live : null), () => select(null));
}
