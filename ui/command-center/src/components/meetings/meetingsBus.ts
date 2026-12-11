/**
 * What the library needs to hear from a meeting page while both are mounted:
 * a deleted meeting leaves the list, a renamed or re-written one is updated in
 * place. (The library stays mounted behind the page so its search, filters,
 * pages and scroll survive Back.)
 */
import type { MeetingListItem } from '../../lib/api';

export type MeetingsEvent =
  | { type: 'deleted'; id: string }
  | { type: 'patched'; id: string; patch: Partial<MeetingListItem> };

const listeners = new Set<(e: MeetingsEvent) => void>();

export function onMeetingsEvent(fn: (e: MeetingsEvent) => void): () => void {
  listeners.add(fn);
  return () => { listeners.delete(fn); };
}
export const notifyMeetingDeleted = (id: string): void => listeners.forEach(fn => fn({ type: 'deleted', id }));
export const notifyMeetingPatched = (id: string, patch: Partial<MeetingListItem>): void => listeners.forEach(fn => fn({ type: 'patched', id, patch }));
