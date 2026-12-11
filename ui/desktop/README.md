# Permagent Desktop

Tauri-based macOS application. Single double-click launch with the daemon
embedded as a sidecar binary.

## Quick start

```bash
# From the repository root, build a local macOS bundle
cd ui/desktop
npm ci
npm run build:all:local

# Result:
#   src-tauri/target/release/bundle/macos/Permagent.app
#   src-tauri/target/release/bundle/dmg/Permagent_1.31.0_aarch64.dmg
```

For the signed release and updater artifacts, follow the [release guide](../../RELEASE.md).

## Development

Run the daemon and Tauri dev mode separately:

```bash
# Terminal 1: daemon
cargo run --release --bin permagentd -- agent

# Terminal 2: Tauri dev (opens app window with hot-reload)
cd ui/desktop && npm run dev
```

The dev window points at the Vite dev server (`:5273`) which proxies
API calls to the daemon on `:3001`.

## Build pipeline

| Script | What it does |
|--------|-------------|
| `build:icons` | Generate .icns + PNGs from logo |
| `build:ui` | Build command-center to dist/ |
| `build:daemon` | `cargo build --release --bin permagentd` |
| `build:sidecar` | Copy daemon binary with arch-specific name |
| `build` / `build:local` | Build the app bundle, then verify its Mach-O dependency closure and run isolated daemon/CLI version smokes |
| `build:all` | All of the above + app bundle verification |

## Architecture

```
Permagent.app
├── Contents/MacOS/
│   ├── permagent-app
│   ├── permagentd
│   └── permagent
├── Contents/Frameworks/   (speech runtime libraries)
└── Contents/Resources/    (browser UI, voice models and helper programs)
```

The window opens while a worker checks the daemon. If another process owns
port 3001, the app waits for the daemon's version endpoint to respond. When a
daemon LaunchAgent is installed, launchd owns its lifecycle. A fresh installation
starts the bundled daemon and supervises it until the app quits.

## Distribution

Production DMGs target Apple Silicon. Release builds are signed and notarized
through the repository's release workflow.
