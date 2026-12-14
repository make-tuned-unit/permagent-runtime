# Watcher unattended workflow receipt

Date: 2026-12-02 (UTC)

## Result

An isolated candidate daemon completed its normal unattended Watcher cycle after a synthetic project note was created through the user-facing API. The daemon persisted the observation in project metadata; the Home dashboard aggregation returned it as today's Watcher insight; and the durable briefing API returned a Watcher briefing. No user data, real account, external model, or publishing action was involved.

The model endpoint was a deterministic local HTTP fixture on loopback. The daemon network sandbox allowed only its own local API and that fixture; the external model pricing/catalog lookup was denied by the sandbox. The fixture recorded request metadata only (model, path, message count), not the prompt. The response is synthetic and proves the background loop and result plumbing, not model quality or semantic grounding.

## User-visible surfaces

- Home: `GET /api/dashboard/insights` returned `watcherInsight.isToday: true` with the synthetic insight, project name, and timestamp. `HomeAgentTop` renders this as “The Watcher / Daily insight” (`ui/command-center/src/components/dashboard/HomeAgentTop.tsx`).
- Project overview: persisted `metadata_json.watcher_insights` is rendered by `WatcherInsightsPanel` (`ui/command-center/src/components/projects/ProjectOverview.tsx:291`), under “Changes to Review”. This fixture observation had no named cards, so the panel displayed the observation without a card action.
- Work API: `/api/henry/status` returned one durable Watcher info briefing with the same project and insight. No briefing was duplicated during this one tick.

The fixture note was “Synthetic rollout checklist”. Source currently supplies Watcher with signal counts and latest-change timing rather than note title/body; the fixture answer therefore says a recent note exists and recommends reviewing it, without quoting its contents. It returned no named evidence or cards. The observation is a prompt to inspect the project, not proof that the note itself was semantically analyzed.

## Receipt

- Synthetic project: `01a2386c-f252-7e92-9cff-5162d529178d`
- Note: `01a23886-9c29-7c50-a0a1-57b898e58707`
- Watcher insight created: `2026-12-02T20:53:57.061Z`
- Briefing: `01a23889-12c9-7db0-9e1f-72f99477e701`
- Local fixture request: one `/v1/chat/completions` request, model `watcher-fixture-model`, two messages, no streaming. Sanitized response and readbacks are in `watcher-idle-workflow.receipt.json`.
- Candidate daemon executable SHA-256: `c113a18b37d83c94370117acd3c10aed5dbc8f6edaf18aab8753334a0abe6480`.
- Data root and repo were disposable paths under `/private/tmp/permagent-20261202-run-data` and `/private/tmp/permagent-20261202-run-repo`; repo contained only a synthetic uncommitted fixture. No changes were made to the user's working repository.

## Limits

This was a real daemon timer and persistence/readback path with a mocked local model provider, not a production-provider or real-time scheduling test. We did not wait for a second Watcher daily interval, exercise provider failure UI, or verify a native packaged build. Automatic external price/catalog lookup was attempted by existing startup code but blocked by the daemon's loopback-only network policy; it produced no external connection.
