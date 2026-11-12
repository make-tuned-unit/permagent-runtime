/**
 * @vitest-environment jsdom
 *
 * History → Sessions header: the insights body must never throw in render.
 * The daemon answers `{ totalSessions, totalTokens }` (camelCase); this header
 * read `total_sessions` and crashed the History view into its error boundary.
 */

import { describe, expect, it } from 'vitest';
import { normalizeInsights } from './SessionsList';

describe('hist_ normalizeInsights', () => {
  it('reads the snake_case pair', () => {
    expect(normalizeInsights({ total_sessions: 2, total_tokens: 100 }))
      .toEqual({ total_sessions: 2, total_tokens: 100 });
  });

  it('reads the camelCase pair the daemon actually sends', () => {
    expect(normalizeInsights({ totalSessions: 1204, totalTokens: 345694905 }))
      .toEqual({ total_sessions: 1204, total_tokens: 345694905 });
  });

  it('falls back to zero tokens when only the session count is present', () => {
    expect(normalizeInsights({ totalSessions: 3 })).toEqual({ total_sessions: 3, total_tokens: 0 });
  });

  it('returns null, not a throw, for an unrecognised or empty body', () => {
    expect(normalizeInsights(null)).toBeNull();
    expect(normalizeInsights(undefined)).toBeNull();
    expect(normalizeInsights('nope')).toBeNull();
    expect(normalizeInsights({})).toBeNull();
    expect(normalizeInsights({ total_sessions: null, total_tokens: null })).toBeNull();
  });
});
