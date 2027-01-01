mod agent_health_sweep;
mod agent_state_tick;
mod analytics;
mod analytics_agent_bridge;
mod analytics_drain;
mod analytics_sessions;
mod app_catalog;
mod automation;
mod grow_prewarm;
pub(crate) use permagent::backup;
mod brain_ops;
mod chat_model;
mod commands;
// Legacy inbox payloads and draft fixtures are retained for compatibility tests.
#[cfg(test)]
mod concierge;
mod configuration;
mod council_sweep;
mod device_registry;
mod error;
mod event_at_backfill;
mod forecaster_sweep;
mod growth_diagnosis;
mod growth_sweep;
mod guard_passive_source;
mod logging;
mod middleware;
mod model_discovery;
mod notification_router;
mod openapi;
mod pricing_refresh;
mod proactive;
mod profile_backup;
/// Pin this test binary's config to a temp root before any test body runs.
///
/// `lib.rs` arms the identical initialiser (#1017) and this file did not — but
/// `main.rs` re-declares `mod routes` and `mod state`, so every route test is
/// compiled a SECOND time into the `permagentd` bin test binary. Nothing pinned
/// the root there before the process-global `SESSION_STORAGE` `LazyLock`
/// captured `Paths::spectral_db()`, so it captured the developer's real
/// `~/.permagent` and those tests wrote fixture projects into the user's own
/// database. Forty of them turned up in the Projects tab.
///
/// `test_support::test_root()` is not sufficient alone: it pins correctly, but
/// only from the first test that calls it, and the global pool is fixed by
/// whatever touches it first. `test_support::tests::
/// the_session_db_never_resolves_to_the_real_permagent_dir` compiles into both
/// roots and fails loudly if either ever loses this again.
#[cfg(test)]
#[ctor::ctor(unsafe)]
fn pin_config_for_daemon_bin_tests() {
    permagent::config::base::pin_config_to_temp_root_for_tests();
}

/// `main.rs` re-declares `mod routes`, so route tests that name
/// `crate::brain_bootstrap` need it at this crate's root too. It is the
/// library's module, not a second copy.
#[cfg(test)]
use permagent_daemon::brain_bootstrap;

mod finance_rsi_sweep;
mod picker_close_scan;
mod routes;
mod security_autopatch;
mod session_event_bus;
mod state;
mod steward_sweep;
mod strix;
mod watcher_insights;
// The route modules are compiled into BOTH crate roots (this bin and the lib),
// so the shared test-support helper their `#[cfg(test)]` modules reference must
// be declared in both roots — see the matching decl in lib.rs (#858).
#[cfg(test)]
mod test_support;
mod tunnel;
// Some verification items (test-support consts/fields) are only consumed by
// the lib target's tests; the bin needs the module for the startup hook wire.
#[allow(dead_code)]
mod verification;
mod voice;
#[allow(dead_code)]
mod voice_gateway;
mod wal_checkpoint;

use std::path::PathBuf;

use clap::{Parser, Subcommand};
use permagent::agents::validate_extensions;
use permagent_mcp::{
    mcp_server_runner::{serve, McpCommand},
    AutoVisualiserRouter, ComputerControllerServer, MemoryServer, TutorialServer,
};

#[derive(Parser)]
#[command(author, version, about, long_about = None)]
#[command(propagate_version = true)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Run the agent server
    Agent {
        /// Bind address (overrides config.yaml and env vars)
        #[arg(long)]
        host: Option<String>,
        /// Listen port (overrides config.yaml and env vars)
        #[arg(long)]
        port: Option<u16>,
    },
    /// Save the stopped profile, including local credentials, into a new private directory.
    ProfileBackup {
        /// New directory outside the active profile (use an encrypted volume).
        output: PathBuf,
    },
    /// Recover a profile backup at its original path. Move the old profile aside first.
    ProfileRestore {
        /// Directory previously created by profile-backup.
        backup: PathBuf,
    },
    /// Run the MCP server
    Mcp {
        #[arg(value_parser = clap::value_parser!(McpCommand))]
        server: McpCommand,
    },
    /// Serve the read-only goal-context bridge over stdio (dispatch-internal).
    ///
    /// Spawned by the goal dispatcher, never by a user: the external-CLI worker
    /// launches this through its `--mcp-config`, and it answers board / project
    /// / notes / session reads for exactly the one project named here. Read-only
    /// — nothing it exposes can change Permagent state.
    #[command(name = "goal-context-mcp")]
    GoalContextMcp {
        /// The dispatched goal's project id. The bridge refuses to start
        /// without a project that exists, and serves no other.
        #[arg(long)]
        project: String,
    },
    /// Validate a bundled-extensions JSON file
    #[command(name = "validate-extensions")]
    ValidateExtensions {
        /// Path to the bundled-extensions JSON file
        path: PathBuf,
    },
}

// The runtime comes from `permagent::runtime::build_runtime`, not `#[tokio::main]`:
// a headless reviewer round needs more than tokio's default 2 MiB worker stack
// (see that module's documentation).
fn main() -> anyhow::Result<()> {
    // iCloud download policy for the daemon only: children may download, the
    // daemon's own threads never do. Must run before the runtime is built.
    permagent::icloud::init_daemon_policy();
    permagent::runtime::build_runtime()?.block_on(async_main())
}

async fn async_main() -> anyhow::Result<()> {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--permagent-code-mode-worker")
    {
        #[cfg(feature = "code-mode")]
        return permagent::agents::platform_extensions::code_mode_worker::run_worker_stdio()
            .await
            .map_err(anyhow::Error::msg);
        #[cfg(not(feature = "code-mode"))]
        anyhow::bail!("Code Mode worker requested from a binary built without code-mode");
    }

    // Capture panics to local crash reports for diagnostics (#299). Installed
    // first so a panic anywhere in startup is recorded. Bundling is consent-gated.
    permagent::session::crash_capture::install_panic_hook();

    let cli = Cli::parse();

    match cli.command {
        Commands::Agent { host, port } => {
            commands::agent::run(host, port).await?;
        }
        Commands::ProfileBackup { output } => {
            profile_backup::create(&permagent::config::paths::Paths::data_dir(), &output)?;
            println!("Created profile backup at {}", output.display());
        }
        Commands::ProfileRestore { backup } => {
            let root = permagent::config::paths::Paths::data_dir();
            let report = profile_backup::restore(&backup, &root)?;
            println!("Restored profile at {}", root.display());
            if !report.dropped_links.is_empty() {
                println!(
                    "Left out {} worker-environment symbolic link(s) with absolute targets; they are rebuilt on demand:",
                    report.dropped_links.len()
                );
                for link in &report.dropped_links {
                    println!("  {}", link.display());
                }
            }
        }
        Commands::Mcp { server } => {
            logging::setup_logging(Some(&format!("mcp-{}", server.name())))?;
            match server {
                McpCommand::AutoVisualiser => serve(AutoVisualiserRouter::new()).await?,
                McpCommand::ComputerController => serve(ComputerControllerServer::new()).await?,
                McpCommand::Memory => serve(MemoryServer::new()).await?,
                McpCommand::Tutorial => serve(TutorialServer::new()).await?,
            }
        }
        Commands::GoalContextMcp { project } => {
            // stdout IS the JSON-RPC channel here, so logging goes to a file
            // like the other MCP servers rather than corrupting the stream.
            logging::setup_logging(Some("mcp-goal-context"))?;
            permagent::agents::platform_extensions::goal_context_mcp::serve_stdio(&project).await?;
        }
        Commands::ValidateExtensions { path } => {
            match validate_extensions::validate_bundled_extensions(&path) {
                Ok(msg) => println!("{msg}"),
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            }
        }
    }

    Ok(())
}
