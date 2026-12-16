# Permagent Runtime

Permagent is a coding harness and agent runtime built on [Goose](https://github.com/block/goose) (Apache 2.0). Run a coding task in your terminal, route work across your configured models and review what changed.

## Start in the terminal

**Apple silicon Mac** · [Install, try the offline demo and connect a model](scripts/terminal/README.md) · [Releases](https://github.com/make-tuned-unit/permagent-runtime/releases)

Look for `permagent-macos-arm64.zip` and its `.sha256` file on the same release. If those assets are absent, build from this checkout. For a minimal CLI with Rust 1.94+ and the native build dependencies installed, run

```sh
./build_cli.sh --no-default-features --features rustls-tls
./target/release/permagent code --dry-run "Fix a failing test"
```

Once installed, run `permagent configure`. In a trusted Git checkout with a commit, try

```sh
permagent packs recommend
permagent code "Find one regression, add a test and verify the fix"
```

Interactive sessions ask for tool approvals. Unattended runs require an explicit `--auto`. Review the [routing controls and exit codes](scripts/terminal/README.md#control-routing) before automating tasks.

## Benchmark evidence

[Inspect the test protocols, replay instructions and cost audits](docs/benchmarks/PUBLIC_EVIDENCE.md). Results are scoped to the exact workload, harness and models that ran.

## Runtime and desktop

**Stack:** Rust execution engine + Tauri shell + MCP toolsheds + Spectral memory (SQLite temporal KG) + Command Center (Vite + React SPA on localhost)

**Current state:** Apple Silicon macOS app with a web-based Command Center and Rust daemon; the repository also builds/tests on Linux in CI. Gmail reading is user-driven through the Command Center browser (there is no native Gmail OAuth or unattended setup). `permagent integrations connect slack` validates a bot token with Slack `auth.test` and stores it; it does not send a message or prove delivery. The release workflow packages a macOS `.dmg` and updater artifacts and requires signing/notarization configuration to publish; check the GitHub Releases page for what has actually been published.

Use **Quick actions** (⌘⇧K or Ctrl+Shift+K) to find workspaces, project notes, meeting controls, agent activity and model settings. Searches are local. Chat suggestions open as editable drafts.

**Mesh** has an opt-in whole-request batch pool and a separate two-device split experiment in verified Agora rooms. Search for “share a model” to reach the gate. See the [office Wi-Fi plan and measurements](docs/architecture/MESH_OFFICE.md) for the supported model, sharing boundaries and offline placement calculator. Larger groups are a planning exercise today.

Connect a household service to the hub with the CLI. [Home server setup](docs/operations/HOME_SERVER.md)

**Canonical spec:** `specs/SPEC_PHASE1_CANONICAL.md`
**Fork strategy:** `specs/FORK_STRATEGY_AND_AUTOSKILLS_SPEC.md`
**Gap decisions:** `specs/SPEC_OPUS_GAP_FIXES.md`

**Goose upstream:** `github.com/block/goose` (forked, do not track upstream except for security patches)
