/**
 * One roster row per derived agent-health state, shaped like the daemon's
 * flattened health fields. Shared by the panel's test and the design harness
 * so the screenshot shows exactly what the test asserts.
 */
import type { BackgroundWorker, RosterResponse } from '../../../lib/agentsApi';

export function healthRoster(now: number): RosterResponse {
  const daysAgo = (n: number) => new Date(now - n * 86_400_000).toISOString();
  const worker = (id: string, name: string, extra: Partial<BackgroundWorker>): BackgroundWorker => ({
    id,
    display_name: name,
    summary: `${name} does its job.`,
    what_it_does: `${name} does its job`,
    why_it_matters: 'It matters',
    state_source: 'queryable',
    live_state: { status: 'ok', value: 'idle' },
    dispatchable: false,
    gate: null,
    ...extra,
  });
  return {
    workers: [
      worker('growth_measurement', 'Growth measurement', {
        health_state: 'healthy',
        last_success_at: daysAgo(2),
        last_attempt_at: daysAgo(0),
        consecutive_failures: 0,
        expected_cadence: 'daily',
      }),
      worker('forecaster', 'Forecaster', {
        health_state: 'late',
        last_success_at: daysAgo(21),
        last_attempt_at: daysAgo(21),
        expected_cadence: 'weekly',
      }),
      worker('council', 'Council', {
        health_state: 'failing',
        last_error_class: 'over_budget',
        last_error_label: 'refused: over budget',
        last_success_at: daysAgo(13),
        failing_since: daysAgo(6),
        last_attempt_at: daysAgo(0),
        consecutive_failures: 140,
        expected_cadence: 'weekly',
        gate: { config_key: 'council_enabled', enabled: true },
      }),
      worker('playbook', 'Playbook', {
        health_state: 'failing',
        last_error_class: 'model_missing',
        last_error_label: 'its model is missing',
        last_success_at: daysAgo(7),
        failing_since: daysAgo(6),
        last_attempt_at: daysAgo(0),
        consecutive_failures: 161,
        expected_cadence: 'daily',
        gate: { config_key: 'playbook_enabled', enabled: true },
      }),
      worker('librarian', 'Librarian', { health_state: 'disabled' }),
      worker('financier', 'Financier', { health_state: 'disabled', off_reason: 'not set up' }),
      worker('onboarding_coach', 'Onboarding coach', {
        health_state: 'healthy',
        last_success_at: daysAgo(2),
        last_artifact: 'feature hint offered',
      }),
      worker('scheduler', 'Scheduler', {
        health_state: 'paused',
        paused_at: '2026-11-12T10:00:00Z',
        consecutive_failures: 3,
      }),
      worker('concierge', 'Concierge', {
        health_state: 'never_run',
        gate: { config_key: 'concierge_enabled', enabled: true },
      }),
      worker('watcher', 'Watcher', {}), // an older daemon: no health fields at all
    ],
    dispatch_roster: [],
    capabilities: [],
    pipelines: [
      { id: 'transcription', display_name: 'Dictation', health_state: 'never_run' },
      {
        id: 'meeting_transcription',
        display_name: 'Meeting transcription',
        health_state: 'failing',
        last_error_label: 'could not transcribe',
        failing_since: daysAgo(3),
      },
      {
        id: 'briefings',
        display_name: 'Briefings',
        health_state: 'failing',
        last_error_label: 'briefings are piling up unread',
        failing_since: daysAgo(30),
      },
    ],
  };
}
