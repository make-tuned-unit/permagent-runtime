# Session activity summary benchmark receipt

This is a reproducible synthetic microbenchmark, not a measurement of the user's database or a promise about deployed latency. It uses a generated in-memory SQLite database and generated message text only. It does not open `~/.permagent/spectral/permagent.db`.

## Reproduction

From the repository root:

```sh
python3 scripts/bench_session_activity_summary.py
```

The script compares the rich list query shape (JSON extraction, first-user lookup, goal/project scalar lookups, and whole-message-table count aggregation) with the scalar activity query shape (selected activity columns and indexed per-session counts). It warms both query shapes, then reports the median and all five measured runs. Default data: 1,341 eligible user sessions, 1,341 excluded subagent sessions, and 80 generated messages per session (214,560 total).

Script SHA-256: `da40a099cd4ab7ebb6ebe9e87da85c2f88c1a36c53eaa9d7ffc400ecfb30acd8`

Environment: Python 3.15.0, SQLite 3.54.1.

## Recorded output

```text
SYNTHETIC ONLY: in-memory SQLite; generated records; no user database or message text read
sessions=2682 eligible=1341 excluded=1341 messages=214560
default_types: returned_rows=1341
  rich_summary_median_ms=9.89 runs_ms=[9.82, 10.03, 9.89, 9.6, 10.15]
  activity_summary_median_ms=2.61 runs_ms=[2.64, 2.62, 2.61, 2.61, 2.61]
full_list: returned_rows=2682
  rich_summary_median_ms=15.59 runs_ms=[15.12, 16.96, 15.59, 16.39, 15.32]
  activity_summary_median_ms=5.62 runs_ms=[5.71, 6.23, 5.62, 5.43, 5.33]
```

These timings establish only the relative behavior of this generated workload on this Python/SQLite build. Filesystem I/O, production data shape, contention, machine load, SQLx overhead, and the live database's project/session distribution are not represented.

## Caller read-set review

The compact projection is used only where the caller reads these fields:

- `routes/dashboard.rs` `/api/dashboard`: `id`, `name`, `session_type`, `created_at`, `updated_at`, `message_count`; the in-flight helper checks the latter three relevant fields.
- `routes/dashboard.rs` insights: `created_at`, `updated_at`, `session_type`, `name`.
- `routes/henry_status.rs` and `routes/dashboard_cards.rs` Henry status: `id`, `name`, `session_type`, `created_at`, `updated_at`.
- `agent_state_tick.rs`: `id`, `session_type`, `updated_at`.
- `dashboard_cards.rs` week headline and small multiples: `created_at` only.
- `routes/runs.rs` active session entries: `id`, `name`, `session_type`, `created_at`, `updated_at`.
- `app_perception.rs` observe sessions: `name`, `session_type`, `updated_at`, `message_count`; observe overview uses only the returned row count.

All of these callers use the same default User + Scheduled filter. The new query preserves `updated_at DESC` ordering, name-to-description fallback, timestamps, and `COUNT(*)` over all messages per returned session. Rich History/session-list and voice callers retain `SessionSummary` because they may need its naming, goal, project, or first-user-message metadata.
