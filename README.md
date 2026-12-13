# Permagent Runtime

Fork of Goose (Apache 2.0, AAIF/Linux Foundation) evolved into the Permagent agent OS.

**Stack:** Rust execution engine + Tauri shell + MCP toolsheds + Spectral memory (SQLite temporal KG) + Command Center (Vite + React SPA on localhost)

**Current state:** Apple Silicon macOS app with a web-based Command Center and Rust daemon; the repository also builds/tests on Linux in CI. Gmail reading is user-driven through the Command Center browser (there is no native Gmail OAuth or unattended setup). `permagent integrations connect slack` validates a bot token with Slack `auth.test` and stores it; it does not send a message or prove delivery. Mesh has a default-off, explicitly trusted whole-request batch inference pool; it is not an open volunteer network, distributed layer-split inference, or shared knowledge store. The release workflow packages a macOS `.dmg` and updater artifacts and requires signing/notarization configuration to publish; check the GitHub Releases page for what has actually been published.

Connect a household service to the hub with the CLI. [Home server setup](docs/operations/HOME_SERVER.md)

**Canonical spec:** `specs/SPEC_PHASE1_CANONICAL.md`
**Fork strategy:** `specs/FORK_STRATEGY_AND_AUTOSKILLS_SPEC.md`
**Gap decisions:** `specs/SPEC_OPUS_GAP_FIXES.md`

**Goose upstream:** `github.com/block/goose` (forked, do not track upstream except for security patches)
**Goose clone for audit reference:** `/Users/henry/projects/goose`
