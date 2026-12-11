import { describe, expect, it } from 'vitest';
import { relativeUpdated } from './ModelFreshness';

describe('relativeUpdated', () => {
  const now = Date.parse('2026-10-12T12:00:00Z');

  it('reads recent, hourly and daily ages', () => {
    expect(relativeUpdated('2026-10-12T11:59:40Z', now)).toBe('updated just now');
    expect(relativeUpdated('2026-10-12T11:30:00Z', now)).toBe('updated 30 min ago');
    expect(relativeUpdated('2026-10-12T09:00:00Z', now)).toBe('updated 3 h ago');
    expect(relativeUpdated('2026-10-08T12:00:00Z', now)).toBe('updated 4 d ago');
  });

  it('returns null for a missing or unreadable time', () => {
    expect(relativeUpdated(null, now)).toBeNull();
    expect(relativeUpdated('not a date', now)).toBeNull();
  });
});
