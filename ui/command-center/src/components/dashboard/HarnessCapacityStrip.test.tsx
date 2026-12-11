import { describe, it, expect } from 'vitest';
import { renderToStaticMarkup } from 'react-dom/server';
import {
  HarnessCapacityStripView,
  formatResetCountdown,
  selectExternalCliWorkers,
  type WorkerCapacityEntry,
} from './HarnessCapacityStrip';

describe('HarnessCapacityStrip', () => {
  it('filters to available external CLI workers sorted by display name', () => {
    const selected = selectExternalCliWorkers({
      codex: { key: 'codex', display_name: 'Codex', engine: 'external_cli', available: true },
      antigravity: { key: 'antigravity', display_name: 'Antigravity', engine: 'external_cli', available: true },
      cursor: { key: 'cursor', display_name: 'Cursor', engine: 'external_cli', available: false },
      permagent: { key: 'permagent', display_name: 'Permagent', engine: 'internal_subagent', available: true },
    });
    expect(selected.map(w => w.key)).toEqual(['antigravity', 'codex']);
  });

  it('formats reset countdown cleanly', () => {
    const base = Date.parse('2026-12-09T01:00:00Z');
    expect(formatResetCountdown('2026-12-09T03:15:00Z', base)).toBe('resets 2h 15m');
    expect(formatResetCountdown('2026-12-09T01:42:00Z', base)).toBe('resets 42m');
    expect(formatResetCountdown(null, base)).toBeNull();
  });

  it('renders nothing when no external CLIs are available', () => {
    const html = renderToStaticMarkup(<HarnessCapacityStripView workers={[]} />);
    expect(html).toBe('');
  });

  it('renders percentage bar and summary for configured CLIs', () => {
    const workers: WorkerCapacityEntry[] = [
      {
        key: 'codex',
        display_name: 'Codex',
        engine: 'external_cli',
        available: true,
        quota: {
          worker_key: 'codex',
          window_5h_pct: 28,
          remaining_5h_pct: 72,
          window_7d_pct: 12,
          remaining_7d_pct: 88,
          resets_at: '2026-12-09T03:00:00Z',
          dispatches_24h: 1,
          status: 'ok',
          source: 'codex_sessions',
          summary: '72% left (5h) · 88% left (7d)',
        },
      },
      {
        key: 'claude_code',
        display_name: 'Claude Code',
        engine: 'external_cli',
        available: true,
        quota: {
          worker_key: 'claude_code',
          tokens_5h: 80_000,
          dispatches_24h: 2,
          status: 'near_limit',
          source: 'claude_sessions',
          summary: '80k tokens in 5h window · 2 dispatches (24h)',
        },
      },
    ];
    const html = renderToStaticMarkup(
      <HarnessCapacityStripView workers={workers} nowMs={Date.parse('2026-12-09T01:00:00Z')} />,
    );
    expect(html).toContain('CLI Capacity');
    expect(html).toContain('Codex');
    expect(html).toContain('72% left · resets 2h');
    expect(html).toContain('Claude Code');
    expect(html).toContain('80k tokens in 5h window');
  });
});
