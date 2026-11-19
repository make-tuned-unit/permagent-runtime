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
/** The setting the NEW recorder needs for the other side (macOS 14.4 and newer). */
export const SYSTEM_AUDIO_SETTING_NAME = 'System Audio Recording';
/** The setting's name on the pipeline in use: the old helper needs Screen Recording, the new recorder System Audio Recording. */
export function systemSettingName(recorder: boolean): string {
  return recorder ? SYSTEM_AUDIO_SETTING_NAME : SYSTEM_SETTING_NAME;
}

const START = 'Could not start the meeting';
const STOPPED = 'Recording stopped';
const PATH = 'System Settings › Privacy & Security';

const BODY: Partial<Record<MeetingFailureCode, string>> = {
  'mic-refused': `Permagent cannot use the microphone. Allow it in ${PATH} › Microphone.`,
  'no-mic': 'Permagent cannot find a microphone. Plug one in, then try again.',
  'mic-busy': 'Permagent could not start the microphone. Another app may be using it. Close that app, then try again.',
  'other-side-refused': `Permagent cannot hear the other side. Turn on ${SYSTEM_SETTING_NAME} for Permagent in ${PATH}, then try again.`,
  'previous-meeting-closing': 'Permagent is still closing the last meeting. Try again in a moment.',
  'end-failed': 'The meeting could not be ended. Try again.',
  'recorder-not-ready': 'Permagent is still getting ready. Try again in a moment.',
  'meeting-lost': 'The meeting could not be found after a reload. Its audio is kept on this Mac.',
  'recorder-failed': 'The recorder did not start. Quit and reopen Permagent, then try again.',
  'recorder-unsupported': 'This version of macOS cannot record the other side. Listen to your side only, or update macOS.',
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
export function startFailureCopy(code: MeetingFailureCode | null, elapsedSeconds: number, draftKept = false, recorder = false, elapsedLabel?: string): FailureCopy & { stopped: boolean } {
  const c: MeetingFailureCode = code ?? 'unknown';
  const stopped = c === 'meeting-lost' || elapsedSeconds > 0 && (c === 'other-side-refused' || c === 'other-side-failed' || c === 'pause-resume-failed' || c === 'recorder-failed');
  const setting = systemSettingName(recorder);
  let body = c === 'other-side-refused'
    ? `Permagent cannot hear the other side. Turn on ${setting} for Permagent in ${PATH}, then try again.`
    : BODY[c] ?? BODY.unknown!;
  // A meeting that stopped by itself says so when its words were kept (pause/resume already says it).
  // A meeting that already ran has no Try again button, so the sentence must not offer one.
  if (stopped && c === 'other-side-refused') body = `Permagent cannot hear the other side. Turn on ${setting} for Permagent in ${PATH}, then start a new meeting.`;
  // B12: a recorder that stops by itself says how far the meeting is saved, and that notes come from it.
  if (stopped && c === 'recorder-failed') body = draftKept && elapsedLabel ? `Everything up to ${elapsedLabel} is saved. Notes will be written from that.` : 'The recorder stopped working. Start a new meeting.';
  if (stopped && c === 'other-side-failed') body = 'Permagent could not listen to the other side. Start a new meeting, or listen to your side only.';
  if (stopped && draftKept && c !== 'pause-resume-failed' && c !== 'recorder-failed' && c !== 'meeting-lost') body = `${body} What was recorded is kept.`;
  return { title: c === 'meeting-lost' ? 'Meeting not found' : stopped ? STOPPED : START, body, stopped };
}

/** What a recovered-meeting card says about why the last action did not work. */
export function recoveredNotice(code: MeetingFailureCode | null): string | null {
  if (code === 'recovery-slots-full') return `${MAX_DRAFTS === 5 ? 'Five' : MAX_DRAFTS} recovered meetings are waiting. Save or delete one before starting another.`;
  if (code === 'recovered-save-failed') return 'Could not save it. Your words are still here.';
  if (code === 'meeting-deleted') return 'This meeting was deleted, so it was not saved. Your words are kept as a draft on this Mac.';
  if (code === 'draft-unwritable') return BODY['draft-unwritable']!;
  return null;
}

/** Every sentence this module can put on screen (the banned-word test walks it). */
export function allFailureSentences(): string[] {
  const codes: MeetingFailureCode[] = ['recorder-failed', 'recorder-unsupported', 'end-failed', 'meeting-lost', 'recorder-not-ready', 'mic-refused', 'no-mic', 'mic-busy', 'other-side-refused', 'other-side-failed', 'nothing-said', 'recovery-slots-full', 'recovered-save-failed', 'single-app-unavailable', 'no-side-chosen', 'pause-resume-failed', 'piece-failed', 'transcription-not-ready', 'draft-unwritable', 'save-failed', 'previous-meeting-closing', 'meeting-deleted', 'unknown'];
  return codes.flatMap(c => [startFailureCopy(c, 0).body, startFailureCopy(c, 30, true).title, startFailureCopy(c, 30, true).body, startFailureCopy(c, 0, false, true).body, startFailureCopy(c, 30, true, true, '0:30').body, recoveredNotice(c) ?? '']).filter(Boolean);
}

/** The one sentence for a recorder warning during the call (hint code, spec §4b). One sentence each, in the
 *  spec's vocabulary. The setting's literal name appears only where the owner has to find it. */
export function warningSentence(code: 'audio-not-saved' | 'transcription-unavailable' | 'falling-behind', detail?: string): string {
  switch (code) {
    case 'audio-not-saved': return 'Permagent can no longer keep the sound of this meeting. The words are still being written.';
    case 'falling-behind': return 'Words are arriving late, and the oldest were skipped. The meeting is still being recorded.';
    case 'transcription-unavailable':
      return detail === 'not-set-up'
        ? 'Transcription is not set up yet, so no words are being written. The meeting is still being recorded.'
        : 'Words are not being written right now. The meeting is still being recorded.';
  }
}

/** What the after card says about stretches that were recorded and not written down. Nothing for none. */
export function backfillNotice(count: number | undefined): string | null {
  if (!count || count < 1) return null;
  return count === 1 ? '1 short stretch was not transcribed.' : `${count} short stretches were not transcribed.`;
}

/** Every warning sentence the hint can show (the banned-word test walks it). */
export function allWarningSentences(): string[] {
  return [
    warningSentence('audio-not-saved'), warningSentence('falling-behind'),
    warningSentence('transcription-unavailable', 'not-set-up'), warningSentence('transcription-unavailable', 'unreachable'),
    backfillNotice(1) ?? '', backfillNotice(3) ?? '',
  ];
}
