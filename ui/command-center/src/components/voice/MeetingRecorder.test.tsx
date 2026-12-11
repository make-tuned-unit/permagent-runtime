/**
 * @vitest-environment jsdom
 *
 * The pure helpers behind the meeting surfaces. Their invariants are the
 * honesty rules: never claim a side that is not recording, never claim notes
 * before the write-up says completed, and say what is saved before what failed.
 */
import { describe, it, expect, vi } from 'vitest';

// Never reach for a live daemon token from a unit test.
vi.mock('../../lib/api', () => ({ api: {}, apiFetch: vi.fn() }));

import {
  meetingDraftExportJson, unsavedMeetingExportJson, interimHint, focusables, recordButtonTooltip, afterStatusOf, summaryLeadLines, INTERIM_SILENCE_SECONDS,
} from './MeetingRecorder';
import { appAvailability, describeSources, unavailableAppMessage, type MeetingTriageView } from '../../hooks/useMeetingDictation';
import { sidesLabel } from './SidesIndicator';
import { hintText } from './LiveHint';
import { transcriptLines } from './LivePanel';
import { startBlocker, startCaption, startCaptionParagraphs } from './MeetingStartPopover';
import { OUTCOME_COPY, durationLabel } from './AfterCard';
import { recoveredSummary } from './RecoveredMeetingCard';
import { SYSTEM_SETTING_NAME, startFailureCopy } from './meetingFailureCopy';
import { MAX_DRAFTS } from '../../hooks/useMeetingDictation';
import type { MeetingTriageReceipt } from '../../lib/api';

describe('appAvailability', () => {
  const app = { bundleId: 'x.app', name: 'X' };
  it('is available only when the chosen app is in the running list', () => {
    expect(appAvailability(app, [app])).toBe('available');
    expect(appAvailability(app, [{ bundleId: 'y', name: 'Y' }])).toBe('unavailable');
    expect(appAvailability(app, [])).toBe('unavailable');
    expect(appAvailability(app, null)).toBe('unavailable'); // native can't target apps
    expect(appAvailability(app, undefined)).toBe('checking');
  });

  it('explains which kind of unavailable it is', () => {
    expect(unavailableAppMessage(app, [])).toMatch(/“X” isn't running/);
    expect(unavailableAppMessage(app, null)).toMatch(/can't capture a single app/);
  });
});

const APP = { bundleId: 'ai.permagent.record-practice-20261007', name: 'Record Practice' };

describe('source labels name what is actually recording', () => {
  it('describeSources', () => {
    expect(describeSources({ mic: true, system: false, app: null })).toBe('Your microphone');
    expect(describeSources({ mic: true, system: true, app: null })).toBe('Your microphone + all system audio');
    expect(describeSources({ mic: true, system: true, app: APP })).toBe('Your microphone + Record Practice audio');
    expect(describeSources({ mic: false, system: true, app: null })).toBe('All system audio only');
    expect(describeSources({ mic: false, system: true, app: APP })).toBe('Record Practice audio only');
  });

  it('the indicator label never says "you" when the microphone is off, and says both only after both were heard', () => {
    expect(sidesLabel({ sides: 'system', youHeard: true, themHeard: true })).toBe('Hearing them');
    expect(sidesLabel({ sides: 'system', youHeard: true, themHeard: false })).toBe('Listening…');
    expect(sidesLabel({ sides: 'mic', youHeard: true, themHeard: true })).toBe('Hearing you');
    expect(sidesLabel({ sides: 'both', youHeard: false, themHeard: false })).toBe('Listening…');
    expect(sidesLabel({ sides: 'both', youHeard: true, themHeard: false })).toBe('Hearing you');
    expect(sidesLabel({ sides: 'both', youHeard: false, themHeard: true })).toBe('Hearing them');
    expect(sidesLabel({ sides: 'both', youHeard: true, themHeard: true })).toBe('Hearing both sides');
    expect(sidesLabel({ sides: 'both', youHeard: true, themHeard: true, paused: true })).toBe('Not listening');
    expect(sidesLabel({ sides: 'both', youHeard: true, themHeard: true, transitioning: 'pausing' })).toBe('Pausing…');
    expect(sidesLabel({ sides: 'both', youHeard: true, themHeard: true, transitioning: 'resuming' })).toBe('Resuming…');
  });

  it('the Start caption states what is recorded without overclaiming, and always carries the three statements', () => {
    const both = startCaption({ you: true, them: true, canHearOtherSide: true, checking: false });
    expect(both).toMatch(/^Listens to both sides on this Mac, and the sound stays here\./);
    expect(startCaption({ you: true, them: false, canHearOtherSide: true, checking: false })).toMatch(/^Listens to your side/);
    expect(startCaption({ you: false, them: true, canHearOtherSide: true, checking: false })).toMatch(/^Listens to the other side/);
    expect(startCaption({ you: true, them: true, canHearOtherSide: false, checking: false })).toContain('Hearing the other side needs macOS 14.4 or later.');
    expect(startCaption({ you: true, them: true, canHearOtherSide: true, checking: true })).toMatch(/^Getting ready…/);
    // Two paragraphs: the consent sentence stands apart, after "No bot joins the call."
    const [one, two] = startCaptionParagraphs({ you: true, them: true, canHearOtherSide: true, checking: false });
    expect(one.endsWith('No bot joins the call.')).toBe(true);
    expect(two.startsWith('Afterwards the transcript text')).toBe(true);
    for (const c of [both, startCaption({ you: true, them: false, canHearOtherSide: false, checking: true })]) {
      expect(c).toContain('that model may be in the cloud');
      expect(c).toContain('choose a model on this Mac in Settings');
      expect(c.endsWith('Let people know you are recording.')).toBe(true);
    }
  });
});

describe('startBlocker', () => {
  const base = { projectId: 'p', projects: [{ id: 'p', name: 'P' }], readiness: 'ready' as const, listenYou: true, listenThem: false, appProblem: null, canHearOtherSide: true };
  it('is null only when everything Start needs is in place', () => {
    expect(startBlocker(base)).toBeNull();
    expect(startBlocker({ ...base, projectId: null })).toBe('no-project');
    expect(startBlocker({ ...base, projects: [] })).toBe('no-projects');
    expect(startBlocker({ ...base, projects: null })).toBe('no-projects');
    expect(startBlocker({ ...base, readiness: 'checking' })).toBe('checking');
    expect(startBlocker({ ...base, readiness: 'unavailable' })).toBe('not-ready');
    expect(startBlocker({ ...base, listenYou: false })).toBe('no-side');
    expect(startBlocker({ ...base, listenYou: false, listenThem: true, canHearOtherSide: false })).toBe('no-side');
    expect(startBlocker({ ...base, listenThem: true, appProblem: 'Zoom is not open.' })).toBe('app-missing');
  });
});

describe('focusables', () => {
  it('lists tabbable controls in order, skipping disabled and tabindex=-1', () => {
    const root = document.createElement('div');
    root.innerHTML = `
      <input id="a"><button id="b" disabled></button><select id="c"></select>
      <div tabindex="-1" id="d"></div><button id="e"></button><div tabindex="0" id="f"></div>`;
    expect(focusables(root).map(el => el.id)).toEqual(['a', 'c', 'e', 'f']);
  });
});

describe('recordButtonTooltip', () => {
  it('while a meeting is live, points at the meeting instead of claiming to stop it', () => {
    expect(recordButtonTooltip('recording')).toBe('Show the meeting');
    for (const s of ['pausing', 'paused', 'stop-unconfirmed', 'resuming'] as const) expect(recordButtonTooltip(s)).toBe('Show the meeting');
  });

  it('describes the idle, error and saving actions plainly', () => {
    expect(recordButtonTooltip('idle')).toBe('Start a meeting');
    expect(recordButtonTooltip('error')).toBe('Start a meeting');
    expect(recordButtonTooltip('finishing')).toBe('Saving the meeting…');
  });
});

describe('recovery export', () => {
  it('exports the complete saved draft fields as readable JSON', () => {
    const draft = {
      projectId: 'p1', projectName: 'Acme', startedAt: '2026-10-07T10:00:00.000Z',
      parts: ['agenda'], farParts: ['response'], userNotes: 'decision', recordingId: 'record-1',
    };
    expect(JSON.parse(meetingDraftExportJson(draft))).toEqual(draft);
  });

  it('exports the exact frozen in-memory body after a failed note save', () => {
    const current = { title: 'Meeting', body: 'the exact unsaved words', recordingId: 'record-2' };
    expect(JSON.parse(unsavedMeetingExportJson(current))).toEqual(current);
  });

  it('describes a recovered meeting by day and people, and keeps the cap on drafts', () => {
    const d = { projectId: 'p', projectName: 'P', startedAt: '2026-11-16T09:00:00.000Z', parts: [], farParts: [], attendees: [{ displayName: 'Ines Okafor', source: 'manual' as const }], meeting: { title: 't', titleSource: 'auto' as const, endedAt: '2026-11-16T09:41:00.000Z', attendees: [{ displayName: 'Ines Okafor', source: 'manual' as const }] } };
    expect(recoveredSummary(d)).toBe('Monday 16 Nov, 41 min, with Ines Okafor');
    expect(recoveredSummary({ ...d, meeting: undefined, attendees: [] })).toBe('Monday 16 Nov');
    expect(MAX_DRAFTS).toBe(5);
  });
});

describe('interimHint (what the recorder can justify today)', () => {
  const live = { state: 'recording' as const, sources: { mic: true, system: true, app: null }, seconds: INTERIM_SILENCE_SECONDS, near: 1, far: 0, draftPersistenceError: null, systemAudioCode: null, errorCode: null };
  it('waits a minute, names only the side without words, and says "yet"', () => {
    expect(interimHint({ ...live, seconds: INTERIM_SILENCE_SECONDS - 1 })).toBeNull();
    expect(interimHint(live)).toEqual({ code: 'far-silent' });
    expect(hintText({ code: 'far-silent' })).toBe('Not hearing the other side yet. This clears as soon as someone speaks.');
    expect(interimHint({ ...live, near: 0, far: 1 })).toEqual({ code: 'near-silent' });
    expect(hintText({ code: 'near-silent' })).toBe('Not hearing you yet. This clears as soon as you speak.');
    expect(interimHint({ ...live, far: 1 })).toBeNull();
    expect(interimHint({ ...live, sources: { mic: false, system: true, app: null }, far: 1, near: 0 })).toBeNull();
    expect(interimHint({ ...live, sources: { mic: true, system: false, app: null }, far: 0 })).toBeNull();
  });
  it('a failing safety copy, a refused or lost other side, and a failed pause show at once, in that order; a lost stop shows its own line', () => {
    expect(interimHint({ ...live, seconds: 1, draftPersistenceError: 'disk' })).toEqual({ code: 'save-failing' });
    // Today's helper needs Screen Recording, and the line says so.
    expect(interimHint({ ...live, seconds: 1, systemAudioCode: 'other-side-refused' })).toEqual({ code: 'no-system-audio', detail: 'Screen Recording' });
    expect(hintText({ code: 'no-system-audio', detail: 'Screen Recording' })).toBe('Cannot hear the other side. Turn on Screen Recording for Permagent in System Settings. Your side is still being recorded.');
    expect(interimHint({ ...live, seconds: 1, systemAudioCode: 'other-side-failed' })).toEqual({ code: 'other-side-lost' });
    expect(interimHint({ ...live, seconds: 1, errorCode: 'pause-resume-failed' })).toEqual({ code: 'pause-resume-failed' });
    expect(interimHint({ ...live, seconds: 1, draftPersistenceError: 'disk', systemAudioCode: 'other-side-failed' })).toEqual({ code: 'save-failing' });
    expect(interimHint({ ...live, state: 'stop-unconfirmed' })).toEqual({ code: 'stop-unconfirmed' });
  });
  it('while paused nothing is being recorded: the pause line comes first from either code, the other-side lines drop "your side is still being recorded"', () => {
    const paused = { ...live, state: 'paused' as const, seconds: 1 };
    // A failed pause: the hook sets only the system code.
    expect(interimHint({ ...paused, systemAudioCode: 'pause-resume-failed' })).toEqual({ code: 'pause-resume-failed' });
    // A failed resume: both codes, the pause one wins.
    expect(interimHint({ ...paused, systemAudioCode: 'other-side-failed', errorCode: 'pause-resume-failed' })).toEqual({ code: 'pause-resume-failed' });
    expect(hintText({ code: 'pause-resume-failed' })).not.toMatch(/still being recorded/);
    const refused = interimHint({ ...paused, systemAudioCode: 'other-side-refused' })!;
    expect(hintText(refused)).toBe('Cannot hear the other side. Turn on Screen Recording for Permagent in System Settings.');
    const lost = interimHint({ ...paused, systemAudioCode: 'other-side-failed' })!;
    expect(hintText(lost)).toBe('Cannot hear the other side right now.');
    for (const h of [refused, lost, interimHint({ ...paused, errorCode: 'pause-resume-failed' })!]) expect(hintText(h)).not.toMatch(/still being recorded/);
    // Recording: the sentence is true, and stays.
    expect(hintText(interimHint({ ...live, seconds: 1, systemAudioCode: 'other-side-failed' })!)).toContain('Your side is still being recorded.');
  });
  it('a single piece that could not be transcribed is never shown during the call', () => {
    expect(interimHint({ ...live, seconds: 1, errorCode: 'piece-failed' })).toBeNull();
    expect(interimHint({ ...live, seconds: 1, errorCode: 'unknown' })).toBeNull();
  });
  it('is silent outside a live recording', () => {
    expect(interimHint({ ...live, state: 'paused' })).toBeNull();
    expect(interimHint({ ...live, sources: null })).toBeNull();
  });
});

function view(receipt: Partial<MeetingTriageReceipt> | null, over: Partial<MeetingTriageView> = {}): MeetingTriageView {
  return {
    meeting: { projectId: 'p', projectName: 'P', recordingId: 'r', noteId: 'n', savedAt: '2026-10-07T10:00:00.000Z' },
    receipt: receipt && {
      id: 't', projectId: 'p', recordingId: 'r', noteId: 'n', status: 'pending',
      attemptCount: 0, cardIds: [], truncated: false, created: true, ...receipt,
    },
    unavailable: false, stalled: false, error: null, ...over,
  };
}

describe('afterStatusOf', () => {
  it('never says ready before the receipt says completed', () => {
    for (const status of ['pending', 'running'] as const) expect(afterStatusOf(view({ status }))).toBe('writing');
    expect(afterStatusOf(view(null))).toBe('writing');
    expect(afterStatusOf(view({ status: 'completed' }))).toBe('ready');
  });
  it('maps the other outcomes, and says "slow" once polling has given up', () => {
    expect(afterStatusOf(view({ status: 'failed' }))).toBe('failed');
    expect(afterStatusOf(view({ status: 'skipped' }))).toBe('no-model');
    expect(afterStatusOf(view({ status: 'skipped', privacyRoute: 'local_unreachable' }))).toBe('local-unreachable');
    expect(afterStatusOf(view({ status: 'running' }, { stalled: true }))).toBe('slow');
    expect(afterStatusOf(view(null, { unavailable: true }))).toBe('unknown');
  });
});

describe('after card copy', () => {
  it('every outcome says what is saved before anything else could be read as loss, with no machinery words', () => {
    for (const [status, copy] of Object.entries(OUTCOME_COPY)) {
      expect(copy!.body, status).toMatch(/saved|safe|kept as a draft|notes will be on the meeting|Open the meeting|nothing to keep/i);
      expect(`${copy!.line} ${copy!.body}`, status).not.toMatch(/triage|orchestrator|daemon|provenance|receipt|queued|regenerate/i);
    }
    expect(durationLabel(1920)).toBe('32 min');
    expect(durationLabel(20)).toBe('Under a minute');
    expect(durationLabel(undefined)).toBeNull();
  });
  it('summaryLeadLines strips markdown and headings, and stops at two', () => {
    expect(summaryLeadLines('## Decided\n\n- **Renew** for 12 months.\n- Pilot [the add-on](http://x).\n- Third')).toEqual(['Renew for 12 months.', 'Pilot the add-on.']);
    expect(summaryLeadLines('')).toEqual([]);
    expect(summaryLeadLines(null)).toEqual([]);
  });
});

describe('live panel text', () => {
  it('the transcript peek labels each line You or Them from the recorder markers, with no invented times', () => {
    expect(transcriptLines('**Others (system audio):** We will send the agenda.\n\n**You (microphone):** I will share it.'))
      .toEqual([{ who: 'Them', text: 'We will send the agenda.' }, { who: 'You', text: 'I will share it.' }]);
    expect(transcriptLines('')).toEqual([]);
  });
});

describe('the setting\'s name is one constant', () => {
  it('feeds the hint and the failure card, so the switch to "System Audio Recording" is one edit', () => {
    expect(SYSTEM_SETTING_NAME).toBe('Screen Recording');
    expect(interimHint({ state: 'recording', sources: { mic: true, system: true, app: null }, seconds: 1, near: 1, far: 1, draftPersistenceError: null, systemAudioCode: 'other-side-refused', errorCode: null }))
      .toMatchObject({ detail: SYSTEM_SETTING_NAME });
    expect(startFailureCopy('other-side-refused', 0).body).toContain(SYSTEM_SETTING_NAME);
  });
  it('a meeting that stopped by itself keeps its words and says so; a failed start does not claim any', () => {
    const stopped = startFailureCopy('other-side-failed', 600, true);
    expect(stopped.stopped).toBe(true);
    expect(stopped.body.endsWith('What was recorded is kept.')).toBe(true);
    expect(startFailureCopy('other-side-failed', 600, false).body).not.toContain('is kept');
    expect(startFailureCopy('other-side-failed', 0, true).body).not.toContain('is kept');
    expect(startFailureCopy('previous-meeting-closing', 0).body).toBe('Permagent is still closing the last meeting. Try again in a moment.');
  });
});

