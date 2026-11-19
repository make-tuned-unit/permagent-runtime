import { describe, it, expect } from 'vitest';
import {
  applyWarning, buildVocabulary, composeNativeTranscript, insertSegment, levelBar, nativeHint, nativeLines, nativeSidesCaptured,
  ONE_OFF_MS, pruneWarnings, pushLevel, recorderFailureCode, type ActiveWarning, type NativeSegment,
} from './nativeMeeting';
import { hintText } from '../components/voice/LiveHint';
import { allFailureSentences, allWarningSentences, backfillNotice, startFailureCopy, SYSTEM_SETTING_NAME, systemSettingName } from '../components/voice/meetingFailureCopy';

const seg = (track: 'me' | 'them', startMs: number, text: string): NativeSegment => ({ track, startMs, endMs: startMs + 1000, text });
const warnEvent = (code: string, over: Record<string, unknown> = {}) => ({ meetingId: 'm', code, ...over });

describe('segments', () => {
  it('order by start time across tracks, the far side first on a tie, and a repeat replaces', () => {
    let l: NativeSegment[] = [];
    l = insertSegment(l, seg('me', 9000, 'b'));
    l = insertSegment(l, seg('them', 2000, 'a'));
    l = insertSegment(l, seg('me', 2000, 'c'));
    expect(l.map(s => s.text)).toEqual(['a', 'c', 'b']);
    l = insertSegment(l, seg('them', 2000, 'a2'));
    expect(l.map(s => s.text)).toEqual(['a2', 'c', 'b']);
  });
  it('an empty line adds nothing and removes the one it replaces', () => {
    const l = [seg('me', 1000, 'x')];
    expect(insertSegment(l, seg('me', 5000, '  '))).toBe(l);
    expect(insertSegment(l, seg('me', 1000, ''))).toEqual([]);
  });
  it('the note names two speakers only when the other side spoke; a speaker\'s consecutive lines are one paragraph', () => {
    const both = [seg('them', 1000, 'One.'), seg('them', 3000, 'Two.'), seg('me', 5000, 'Three.')];
    expect(composeNativeTranscript(both)).toBe('**Others:** One. Two.\n\n**You:** Three.');
    expect(composeNativeTranscript([seg('me', 1, 'Solo.'), seg('me', 2, 'More.')])).toBe('Solo. More.');
    expect(composeNativeTranscript([])).toBe('');
  });
  it('the live lines carry a clock and only the sides listened to', () => {
    const l = [seg('them', 65_000, 'Hi'), seg('me', 4_000_000, 'Late')];
    expect(nativeLines(l, 'both')).toEqual([{ who: 'Them', text: 'Hi', at: '1:05' }, { who: 'You', text: 'Late', at: '1:06:40' }]);
    expect(nativeLines(l, 'mic').map(x => x.who)).toEqual(['You']);
    expect(nativeLines(l, 'system').map(x => x.who)).toEqual(['Them']);
  });
  it('sides come from what was heard, not what was asked', () => {
    expect(nativeSidesCaptured('both', { captured: { me: true, them: false } }, [])).toBe('mic');
    expect(nativeSidesCaptured('both', { captured: { me: true, them: true } }, [])).toBe('both');
    expect(nativeSidesCaptured('system', null, [seg('them', 1, 'x')])).toBe('system');
    expect(nativeSidesCaptured('both', null, [])).toBeUndefined();
  });
});

describe('vocabulary', () => {
  it('is the typed title and the listed names, deduplicated and bounded; nothing when empty', () => {
    expect(buildVocabulary('  Acme renewal ', ['Dana', ' dana ', 'Marcus', ''])).toEqual({ title: 'Acme renewal', names: ['Dana', 'Marcus'] });
    expect(buildVocabulary('', [])).toBeUndefined();
    expect(buildVocabulary(null, Array.from({ length: 80 }, (_, i) => `Person ${i}`))!.names).toHaveLength(40);
  });
});

describe('levels', () => {
  it('lift quiet speech, clamp, and keep twelve bars', () => {
    expect(levelBar(0.04)).toBeCloseTo(0.2);
    expect(levelBar(4)).toBe(1);
    expect(levelBar(NaN)).toBe(0);
    let bars: number[] = [];
    for (let i = 0; i < 20; i++) bars = pushLevel(bars, i / 20);
    expect(bars).toHaveLength(12);
    expect(bars[11]).toBeCloseTo(0.95);
  });
});

describe('warnings', () => {
  const now = 1_000_000;
  it('info is the flag, not the code', () => {
    expect(applyWarning([], warnEvent('segments-not-stored', { info: true }), now)).toEqual([]);
    expect(applyWarning([], warnEvent('no-mic', { info: true }), now)).toEqual([]);
    expect(applyWarning([], warnEvent('segments-not-stored'), now)).toHaveLength(1);
  });
  it('cleared takes back; a restart takes back what it owns; a finished restart leaves a six-second line', () => {
    let l = applyWarning([], warnEvent('far-side-quiet'), now);
    l = applyWarning(l, warnEvent('no-system-audio', { detail: 'tap-create' }), now);
    l = applyWarning(l, warnEvent('audio-not-saved'), now);
    l = applyWarning(l, warnEvent('recorder-restarting'), now);
    expect(l.map(w => w.code)).toEqual(['audio-not-saved', 'recorder-restarting']);
    l = applyWarning(l, warnEvent('recorder-restarting', { cleared: true }), now + 1000);
    expect(l.map(w => w.code)).toEqual(['audio-not-saved', 'gap']);
    expect(pruneWarnings(l, now + 1000 + ONE_OFF_MS - 1)).toBe(l);
    expect(pruneWarnings(l, now + 1000 + ONE_OFF_MS).map(w => w.code)).toEqual(['audio-not-saved']);
  });
  it('a repeat refreshes instead of stacking; the quiet-during-the-call code is not shown', () => {
    let l = applyWarning([], warnEvent('gap', { track: 'me', ms: 1 }), now);
    l = applyWarning(l, warnEvent('gap', { track: 'me', ms: 9 }), now + 500);
    expect(l).toHaveLength(1);
    expect(applyWarning(l, warnEvent('transcription-failed', { detail: 'busy' }), now)).toBe(l);
    // Spec 4b: nothing is said during the call about words that were not written; the count comes after, from the receipt.
    expect(applyWarning(l, warnEvent('falling-behind', { track: 'them' }), now)).toBe(l);
  });
});

describe('the one hint', () => {
  const base = { sides: 'both' as const, paused: false, now: 100_000, heard: { you: true, them: true, since: 0 }, settingName: 'System Audio Recording' };
  const w = (code: string, detail?: string, since = 90_000): ActiveWarning => ({ code, ...(detail ? { detail } : {}), since });
  it('nothing standing, nothing shown', () => expect(nativeHint({ ...base, warnings: [] })).toBeNull());
  it('the setting only when a tap could not be made; any other cause is not the owner\'s setting', () => {
    expect(nativeHint({ ...base, warnings: [w('no-system-audio', 'tap-create')] })).toEqual({ code: 'no-system-audio', detail: 'System Audio Recording' });
    expect(nativeHint({ ...base, warnings: [w('no-system-audio', 'no-output-device')] })).toEqual({ code: 'other-side-lost' });
    expect(nativeHint({ ...base, paused: true, warnings: [w('no-system-audio', 'tap-create')] })).toMatchObject({ paused: true });
  });
  it('the first present wins, in the spec\'s order', () => {
    expect(nativeHint({ ...base, warnings: [w('far-side-quiet'), w('no-mic'), w('no-system-audio', 'tap-create')] })!.code).toBe('no-system-audio');
    expect(nativeHint({ ...base, warnings: [w('far-side-quiet'), w('gap')] })!.code).toBe('gap');
    expect(nativeHint({ ...base, warnings: [w('transcription-unavailable', 'not-set-up'), w('gap')] })).toEqual({ code: 'transcription-unavailable', detail: 'not-set-up' });
  });
  it('the far side being quiet offers Check sound only after a minute', () => {
    expect(nativeHint({ ...base, warnings: [w('far-side-quiet', undefined, 95_000)] })).toEqual({ code: 'far-silent' });
    expect(nativeHint({ ...base, warnings: [w('far-side-quiet', undefined, 40_000)] })).toMatchObject({ code: 'far-silent', action: { label: 'Check sound', opens: 'sound' } });
    // Not offered for a microphone-only meeting.
    expect(nativeHint({ ...base, sides: 'mic', warnings: [w('far-side-quiet')] })).toBeNull();
  });
  it('not hearing you comes from the levels: after 20 s, never while paused, never for a system-only meeting', () => {
    const quiet = { ...base, warnings: [], heard: { you: false, them: true, since: 70_000 } };
    expect(nativeHint(quiet)).toEqual({ code: 'near-silent' });
    expect(nativeHint({ ...quiet, heard: { ...quiet.heard, since: 95_000 } })).toBeNull();
    expect(nativeHint({ ...quiet, heard: { ...quiet.heard, since: 20_000 } })).toMatchObject({ action: { label: 'Choose microphone' } });
    expect(nativeHint({ ...quiet, paused: true })).toBeNull();
    expect(nativeHint({ ...quiet, sides: 'system' })).toBeNull();
  });
});

describe('failure codes and the words on screen', () => {
  it('maps every reason and start rejection to a code', () => {
    expect(recorderFailureCode('mic-permission')).toBe('mic-refused');
    expect(recorderFailureCode('unsupported-os')).toBe('recorder-unsupported');
    expect(recorderFailureCode('system-audio-unavailable')).toBe('recorder-unsupported');
    for (const r of ['helper-arguments', 'helper-refused', 'spawn-failed', 'helper-crashed', 'helper-missing']) expect(recorderFailureCode(r)).toBe('recorder-failed');
    expect(recorderFailureCode('audio-folder')).toBe('draft-unwritable');
    expect(recorderFailureCode('already-recording')).toBe('previous-meeting-closing');
    expect(recorderFailureCode('invalid-vocabulary')).toBe('unknown');
    expect(recorderFailureCode(undefined)).toBe('unknown');
  });
  it('the other side\'s setting is named for the pipeline in use', () => {
    expect(systemSettingName(false)).toBe(SYSTEM_SETTING_NAME);
    expect(SYSTEM_SETTING_NAME).toBe('Screen Recording');
    expect(startFailureCopy('other-side-refused', 0, false, true).body).toContain('System Audio Recording');
    expect(startFailureCopy('other-side-refused', 0, false, false).body).toContain('Screen Recording');
    expect(startFailureCopy('other-side-refused', 0).body).toContain('Screen Recording');
    expect(hintText({ code: 'no-system-audio', detail: systemSettingName(true) })).toContain('Cannot hear them. Turn on System Audio Recording in System Settings.');
    expect(hintText({ code: 'no-system-audio', detail: 'Screen Recording' })).toContain('Turn on Screen Recording for Permagent in System Settings.');
  });
  it('a recorder that stopped mid-meeting says so; a recorder that never started says that', () => {
    expect(startFailureCopy('recorder-failed', 0).title).toBe('Could not start the meeting');
    expect(startFailureCopy('recorder-failed', 600, true).title).toBe('Recording stopped');
    expect(startFailureCopy('recorder-failed', 600, true).stopped).toBe(true);
  });
  it('the backfill count is one plain sentence, and nothing for none', () => {
    expect(backfillNotice(0)).toBeNull();
    expect(backfillNotice(undefined)).toBeNull();
    expect(backfillNotice(1)).toBe('1 short stretch was not transcribed.');
    expect(backfillNotice(4)).toBe('4 short stretches were not transcribed.');
  });
  it('no sentence the recorder can put on screen uses a banned word (the harness scan\'s list, plus the spec\'s)', () => {
    const BANNED = /\b(triage|provenance|receipt|orchestrator|chunk|daemon|sovereign|segment|capture[ds]?|pipeline|payload|entity|queued|regenerate|sources?|far side|microphone track|system audio(?! recording))\b/i;
    const hints = (['audio-not-saved', 'transcription-unavailable', 'end-failed', 'near-silent', 'far-silent', 'gap', 'mic-switched', 'other-side-lost'] as const)
      .flatMap(code => [hintText({ code }), hintText({ code, detail: 'not-set-up' }), hintText({ code, paused: true })]);
    for (const sentence of [...allFailureSentences(), ...allWarningSentences(), ...hints, hintText({ code: 'no-system-audio', detail: 'System Audio Recording' })]) {
      expect(sentence, sentence).not.toMatch(BANNED);
      expect(sentence.length, sentence).toBeGreaterThan(0);
    }
  });
});
