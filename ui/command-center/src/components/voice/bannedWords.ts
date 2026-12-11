/**
 * The words the meeting journey may not show (spec docs/design/MEETINGS_EXPERIENCE_DESIGN_2026-11-18.md §2.1 and
 * the call-detection design §2): the harness scan's machinery words, the clearance suites' list, and the right-hand
 * column of the call-detection vocabulary table. One list for the tests; the harness script keeps its own copy.
 */
export const MEETING_BANNED = /\b(queued|regenerate|far side|microphone track|triage|provenance|receipt|orchestrator|chunk|daemon|sovereign|segment|capture[ds]?|pipeline|payload|entity|sources?|system audio(?! recording))\b|\b(record this call|start recording|detected|meeting detected|mic in use|microphone is active|bot|armed|ignore|snooze|block|blacklist|mute alerts|disable detection|call terminated|meeting ended)\b/i;

/** Words that belong to the call-detection vocabulary and must be present on an offer. */
export const CALL_REQUIRED = ['Not recording yet', 'Take notes', 'Not this one'] as const;
