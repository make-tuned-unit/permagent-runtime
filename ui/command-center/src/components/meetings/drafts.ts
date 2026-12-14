/**
 * Unsaved summary drafts, parked by meeting id so leaving a meeting (the rail,
 * a link, a crash of the page) does not lose the owner's words. A draft keeps
 * the version token it was based on, so a meeting that changed meanwhile is a
 * conflict on Save, never a silent overwrite. Module-level: it survives the
 * page unmounting, and is forgotten when the app reloads.
 */
export interface ParkedDraft { draft: string; original: string; base: string | null }

const parked = new Map<string, ParkedDraft>();

export const parkDraft = (meetingId: string, d: ParkedDraft): void => { parked.set(meetingId, d); };
export const peekDraft = (meetingId: string): ParkedDraft | null => parked.get(meetingId) ?? null;
export const clearDraft = (meetingId: string): void => { parked.delete(meetingId); };
/** Test hook. */
export const clearAllDrafts = (): void => parked.clear();
