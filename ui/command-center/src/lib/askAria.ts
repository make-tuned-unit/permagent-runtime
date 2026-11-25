/**
 * "Ask <agent> about this": the existing chat entry, nothing new behind it
 * (live containers, Phase 3, 2026-11-24).
 *
 * It PREFILLS the chat draft with a plain question about the thing on screen
 * and opens the chat dock. Nothing is sent: the owner reads the draft, edits
 * it and sends it themselves, so the action never speaks for them. An
 * existing draft is kept (the question is added after it).
 */
import { useCommandCenter } from './store';

export function askAbout(question: string): void {
  const state = useCommandCenter.getState();
  const existing = state.chatDraft?.text ?? '';
  // A second click must not stack the same question again.
  if (!existing.includes(question)) state.setChatDraft({ text: [existing, question].filter(Boolean).join('\n\n') });
  state.openChatDock();
}
