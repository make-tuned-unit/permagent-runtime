/**
 * One sentence per failure code (hook `MeetingFailureCode`), in the spec's
 * vocabulary (§2.1). The container maps a code to these; it never shows the
 * recorder's own prose and never pattern-matches it. Where the spec has copy
 * (§4a to §4c) it is used verbatim; the rest are plain sentences for the
 * designer to confirm. Open System Settings is not offered: nothing in the
 * webview can open the Microphone or Screen Recording pane yet (only the
 * Calendars pane has a native command), so the path is given in words.
 */
import { MAX_DRAFTS, type MeetingFailureCode } from '../../hooks/useMeetingDictation';

export interface FailureCopy { title: string; body: string }

/** The macOS setting today's capture helper needs for the other side. One edit
 *  switches every sentence to "System Audio Recording" when the new helper lands. */
export const SYSTEM_SETTING_NAME = 'Screen Recording';

const START = 'Could not start the meeting';
const STOPPED = 'Recording stopped';
const PATH = 'System Settings › Privacy & Security';

const BODY: Partial<Record<MeetingFailureCode, string>> = {
  'mic-refused': `Permagent cannot use the microphone. Allow it in ${PATH} › Microphone.`,
  'no-mic': 'Permagent cannot find a microphone. Plug one in, then try again.',
  'mic-busy': 'Permagent could not start the microphone. Another app may be using it. Close that app, then try again.',
  'other-side-refused': `Permagent cannot hear the other side. Turn on ${SYSTEM_SETTING_NAME} for Permagent in ${PATH}, then try again.`,
  'previous-meeting-closing': 'Permagent is still closing the last meeting. Try again in a moment.',
  'other-side-failed': 'Permagent could not listen to the other side. Try again, or listen to your side only.',
  'single-app-unavailable': 'That app is not open. Open it, or choose Everything this Mac plays.',
  'no-side-chosen': 'Choose at least one side to listen to.',
  'pause-resume-failed': 'Everything recorded so far and your notes are kept as a draft on this Mac.',
  'transcription-not-ready': 'Transcription is not set up on this Mac yet.',
  'draft-unwritable': 'Permagent could not make a safety copy of the meeting. Free some space on this Mac, then try again.',
  'save-failed': 'The meeting could not be saved.',
  unknown: 'Something went wrong with the meeting. Try again.',
};

/** The B12 card for a failed start, or a meeting that stopped by itself
 *  (`elapsedSeconds` > 0 and the cause is on the other side or in pause/resume). */
export function startFailureCopy(code: MeetingFailureCode | null, elapsedSeconds: number, draftKept = false): FailureCopy & { stopped: boolean } {
  const c: MeetingFailureCode = code ?? 'unknown';
  const stopped = elapsedSeconds > 0 && (c === 'other-side-refused' || c === 'other-side-failed' || c === 'pause-resume-failed');
  let body = BODY[c] ?? BODY.unknown!;
  // A meeting that stopped by itself says so when its words were kept (pause/resume already says it).
  // A meeting that already ran has no Try again button, so the sentence must not offer one.
  if (stopped && c === 'other-side-refused') body = `Permagent cannot hear the other side. Turn on ${SYSTEM_SETTING_NAME} for Permagent in ${PATH}, then start a new meeting.`;
  if (stopped && c === 'other-side-failed') body = 'Permagent could not listen to the other side. Start a new meeting, or listen to your side only.';
  if (stopped && draftKept && c !== 'pause-resume-failed') body = `${body} What was recorded is kept.`;
  return { title: stopped ? STOPPED : START, body, stopped };
}

/** What a recovered-meeting card says about why the last action did not work. */
export function recoveredNotice(code: MeetingFailureCode | null): string | null {
  if (code === 'recovery-slots-full') return `${MAX_DRAFTS === 5 ? 'Five' : MAX_DRAFTS} recovered meetings are waiting. Save or delete one before starting another.`;
  if (code === 'recovered-save-failed') return 'Could not save it. Your words are still here.';
  if (code === 'meeting-deleted') return 'This meeting was deleted on another device, so it was not saved. Your words are kept as a draft on this Mac.';
  if (code === 'draft-unwritable') return BODY['draft-unwritable']!;
  return null;
}

/** Every sentence this module can put on screen (the banned-word test walks it). */
export function allFailureSentences(): string[] {
  const codes: MeetingFailureCode[] = ['mic-refused', 'no-mic', 'mic-busy', 'other-side-refused', 'other-side-failed', 'nothing-said', 'recovery-slots-full', 'recovered-save-failed', 'single-app-unavailable', 'no-side-chosen', 'pause-resume-failed', 'piece-failed', 'transcription-not-ready', 'draft-unwritable', 'save-failed', 'previous-meeting-closing', 'meeting-deleted', 'unknown'];
  return codes.flatMap(c => [startFailureCopy(c, 0).body, startFailureCopy(c, 30, true).title, startFailureCopy(c, 30, true).body, recoveredNotice(c) ?? '']).filter(Boolean);
}
