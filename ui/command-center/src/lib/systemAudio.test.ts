import { describe, it, expect } from 'vitest';
import { normalizeAppList, normalizeStopResult, normalizeStopReceipt } from './systemAudio';

describe('normalizeAppList', () => {
  it('keeps well-formed apps, sorted by name, falling back to the bundle id for a blank name', () => {
    expect(normalizeAppList([
      { bundleId: 'us.zoom.xos', name: 'Zoom' },
      { bundleId: 'ai.permagent.record-practice-20261007', name: 'Record Practice' },
      { bundleId: 'com.example.blank', name: '  ' },
      { bundleId: '', name: 'No id' },
      { name: 'Missing id' },
      null,
      'nope',
    ])).toEqual([
      { bundleId: 'com.example.blank', name: 'com.example.blank' },
      { bundleId: 'ai.permagent.record-practice-20261007', name: 'Record Practice' },
      { bundleId: 'us.zoom.xos', name: 'Zoom' },
    ]);
  });

  it('treats a non-array as no apps', () => {
    expect(normalizeAppList(null)).toEqual([]);
    expect(normalizeAppList({})).toEqual([]);
  });
});

describe('normalizeStopResult', () => {
  it('passes a newer native\'s unread chunk list through', () => {
    expect(normalizeStopResult(['/t/sysaudio_0001.wav', '/t/sysaudio_0002.wav']))
      .toEqual(['/t/sysaudio_0001.wav', '/t/sysaudio_0002.wav']);
  });

  it('reports an older native (null / unit) as null, not as "none left"', () => {
    expect(normalizeStopResult(null)).toBeNull();
    expect(normalizeStopResult(undefined)).toBeNull();
  });

  it('keeps an empty list distinct from null', () => {
    expect(normalizeStopResult([])).toEqual([]);
  });

  it('drops anything that is not a usable path', () => {
    expect(normalizeStopResult(['/t/a.wav', 3, '', '  ', null])).toEqual(['/t/a.wav']);
  });
});

describe('normalizeStopReceipt', () => {
  it('preserves a completed tail alongside a failed final flush', () => {
    expect(normalizeStopReceipt({unreadPaths: ['/t/sysaudio_0001.wav'], error: 'exit 7'}))
      .toEqual({unreadPaths: ['/t/sysaudio_0001.wav'], shutdownConfirmed: false, tailComplete: false, error: 'exit 7'});
  });
  it('keeps confirmed shutdown separate from an incomplete final tail', () => {
    expect(normalizeStopReceipt({
      unreadPaths: ['/t/sysaudio_0001.wav'], shutdownConfirmed: true, tailComplete: false, error: 'helper exited 2',
    })).toEqual({
      unreadPaths: ['/t/sysaudio_0001.wav'], shutdownConfirmed: true, tailComplete: false, error: 'helper exited 2',
    });
  });
  it('turns status-only failure receipts into actionable errors', () => {
    const unconfirmed = normalizeStopReceipt({ unreadPaths: [], shutdownConfirmed: false, tailComplete: false, error: null });
    expect(unconfirmed.shutdownConfirmed).toBe(false);
    expect(unconfirmed.error).toContain('unconfirmed');
    const incomplete = normalizeStopReceipt({ unreadPaths: [], shutdownConfirmed: true, tailComplete: false, error: null });
    expect(incomplete.shutdownConfirmed).toBe(true);
    expect(incomplete.error).toContain('incomplete');
    expect(normalizeStopReceipt({ unreadPaths: [], shutdownConfirmed: false, tailComplete: false, error: '' }).error)
      .toContain('unconfirmed');
    expect(normalizeStopReceipt({ unreadPaths: [], shutdownConfirmed: false, tailComplete: false, error: '  ' }).error)
      .toContain('unconfirmed');
    expect(normalizeStopReceipt({ unreadPaths: [], shutdownConfirmed: true, tailComplete: true, error: 'contradiction' }).error)
      .toContain('invalid stop receipt');
  });
  it('accepts legacy arrays and unit while distinguishing no unread paths from unknown', () => {
    expect(normalizeStopReceipt([])).toEqual({unreadPaths: [], shutdownConfirmed: true, tailComplete: true, error: null});
    expect(normalizeStopReceipt(['/t/a.wav'])).toEqual({unreadPaths: ['/t/a.wav'], shutdownConfirmed: true, tailComplete: true, error: null});
    expect(normalizeStopReceipt(null)).toEqual({unreadPaths: null, shutdownConfirmed: true, tailComplete: true, error: null});
    expect(normalizeStopReceipt(undefined)).toEqual({unreadPaths: null, shutdownConfirmed: true, tailComplete: true, error: null});
  });
  it('never treats a malformed receipt as a clean successful stop', () => {
    for (const raw of [{}, {unreadPaths: [], error: 7}, {unreadPaths: [], error: null, tailComplete: 7}, {unreadPaths: null, error: null}, 7]) {
      expect(normalizeStopReceipt(raw).error).toContain('invalid stop receipt');
    }
  });
});
