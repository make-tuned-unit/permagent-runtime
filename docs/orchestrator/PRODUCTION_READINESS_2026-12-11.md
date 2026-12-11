# December release candidate

Use PR [#1213](https://github.com/make-tuned-unit/permagent-runtime/pull/1213) for the current product. It combines the December release fixes with the quota and quiet-chat branches, the local model and budget work, and the desktop, daemon, and mobile readiness fixes. Historical worktrees remain separate.

## Release decision

Hold the production tag until the dependency, distribution, and device checks below pass on the candidate being shipped. A local build or a check from a different commit does not establish that result.

| Priority | Work | Evidence required to close |
| --- | --- | --- |
| 1 | Resolve the advisory gate against both Cargo lockfiles. Follow compatible updates with separate migrations for native SQLite, archive and Office readers, MCP transport, and crypto providers. Upgrade SQLite's two parent libraries together so they select one native SQLite library. | The existing advisory policy passes for the workspace and standalone Tauri shell. Exercise database migration and restore, document import, MCP connection and cancellation, and updater signature verification with the new dependencies. |
| 2 | Run the PR checks on the exact integrated revision. Keep the Linux and macOS workspace results, standalone Tauri tests, iOS fixture suite, and Command Center tests with the candidate. | Passing required checks on the PR head. Investigate cancellations and runner errors as incomplete checks. |
| 3 | Build a signed candidate using the release workflow and install on a clean Apple Silicon Mac. Cover first launch, a local agent turn, microphone capture, daemon restart and update from the prior supported release. | Gatekeeper accepts the stapled DMG. The app finds both sidecars and their libraries after relocation. The updater verifies and installs the candidate. See the [release procedure](../../RELEASE.md). |
| 4 | Pair a physical iPhone and Watch, background the phone, disconnect and reconnect the hub, and send a new decision and a recorded utterance. | The new decision appears once, replayed decisions stay quiet, and the recording reaches the intended chat. |

## Dependency audit on December 11

The compatible lockfile updates took the Tauri shell from 28 RustSec package/advisory matches to zero and the root workspace from 53 to 22. Fourteen matches come from two ZIP versions. Of the 16 distinct advisories, 12 fail the workspace policy and four have existing exceptions. The failing packages are zip, libsqlite3-sys, rmcp, curve25519-dalek and crypto-bigint. The exceptions cover lopdf, quick-xml and rsa. All 16 have patched releases. [Hosted audit](https://github.com/make-tuned-unit/permagent-runtime/actions/runs/48821631153/job/150111756946)

The document libraries still constrain ZIP below the patched version. Update or replace those readers alongside the direct ZIP dependencies. For SQLite, align SQLx, rusqlite and Spectral before exercising existing databases. For MCP, upgrade SACP and the Code Mode dependencies alongside the runtime. For cryptography, verify JWT signing and verification and exercise both supported Mac architectures. The direct lopdf update in Reader and MCP can proceed independently. Refresh RustSec data before tagging.

The Command Center production npm audit returned zero advisories. Migrating Vitest and its coverage plugin to 4.1.12 removed the tinypool dependency. The dev-inclusive audit reported zero critical, six high and six moderate findings after the migration.

Both the regular and instrumented frontend runs passed 7,186 tests with four opt-in tests skipped. The new runner counted 36,728 of 49,881 executable lines as covered, establishing a 73.63% baseline with the existing half-point tolerance. Vitest 1 counted 178,344 lines in the earlier candidate, so percentages across this migration use different denominators. [Frontend tests](https://github.com/make-tuned-unit/permagent-runtime/actions/runs/48831124099/job/150145552127) · [Vitest 4 coverage](https://github.com/make-tuned-unit/permagent-runtime/actions/runs/48831123842/job/150145552560) · [Vitest 1 coverage](https://github.com/make-tuned-unit/permagent-runtime/actions/runs/48817892862/job/150098458438)

## Performance

The World walking probe now rejects distant static meshes before raycasting. In the authored 213-mesh habitat, 200 alternating 0.05 m steps from the arrival point took 3,800 mesh raycasts, down from 809,400 on the prior revision. Both runs completed all steps and returned to the same coordinates. The collision regression covers transformed static meshes, a side obstacle, and an actor moving into the path.

For the agent harness, start with the benchmark in the [jcode review](../research/JCODE_HARNESS_REVIEW_2026-12-11.md). Measure daemon and child-process memory, p95 first visible text, and post-cancellation recovery with 1, 4 and 8 active sessions on the same host. Use the baseline to select a concurrency or eviction change. The review also specifies tests for overlapping file edits and for batching updates to hidden chats without losing stream order.
