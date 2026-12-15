// Deep async state machines (headless run + checkpoint resume) exceed the default query depth.
#![recursion_limit = "512"]
use anyhow::Result;
use clap::Parser;
use permagent_cli::cli::{prepare_code, run_cli, Cli};

// The runtime comes from `permagent::runtime::build_runtime`, not `#[tokio::main]`:
// a headless reviewer round needs more than tokio's default 2 MiB worker stack
// (see that module's documentation).
fn main() -> Result<()> {
    // Pin the approval policy only in this process, before any runtime
    // threads exist. A dry run must also precede file logging and telemetry.
    let first = std::env::args_os().nth(1);
    let prepared = match first.as_deref().and_then(|arg| arg.to_str()) {
        Some("--help" | "-h" | "help" | "--version" | "-V") => {
            // Clap displays help/version and exits before creating a profile.
            Cli::parse();
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        Some("repair") => {
            let status = permagent_cli::cli::run_repair(&Cli::parse())?;
            std::process::exit(status);
        }
        Some("code") => {
            let Some((cli, mode)) = prepare_code()? else {
                return Ok(());
            };
            std::env::set_var("GOOSE_MODE", mode.to_string());
            Some(cli)
        }
        _ => None,
    };
    permagent::runtime::build_runtime()?.block_on(async_main(prepared))
}

async fn async_main(prepared: Option<Cli>) -> Result<()> {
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

    // Eval-only monotonic clock, anchored before CLI configuration/startup.
    permagent::session::run_timing::begin_from_env();
    // Y16c (harness loop, G19 HIGH): stamp process start (unix seconds) as
    // early as possible so a headless goal's wallclock cap
    // (`headless_wallclock_cap_patch`, crates/goose — which cannot see this
    // binary's own start `Instant` across the crate boundary) can be
    // anchored to real elapsed process time instead of only the goal's own
    // (possibly late) `first_dispatched_at`. Never overrides an
    // already-set value: a wrapper that stamped this even earlier (e.g.
    // before spawning this binary) wins.
    if std::env::var("PERMAGENT_HEADLESS_STARTED_AT").is_err() {
        std::env::set_var(
            "PERMAGENT_HEADLESS_STARTED_AT",
            chrono::Utc::now().timestamp().to_string(),
        );
    }

    // Capture panics to local crash reports for diagnostics (#299). Installed
    // before anything else so a panic during startup is recorded. Bundling is
    // consent-gated; capture is local-only (no upload — see #327).
    permagent::session::crash_capture::install_panic_hook();

    if let Err(e) = permagent_cli::logging::setup_logging(None) {
        eprintln!("Warning: Failed to initialize logging: {}", e);
    }

    let result = run_cli(prepared.unwrap_or_else(Cli::parse)).await;

    #[cfg(feature = "otel")]
    if permagent::otel::otlp::is_otlp_initialized() {
        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
        permagent::otel::otlp::shutdown_otlp();
    }

    // A headless coding-harness run whose goals only await the user's review
    // is not an error: say so and exit with its own documented code
    // (`permagent_cli::session::run_outcome`), never anyhow's "Error: …" / 1.
    if let Some(code) = permagent_cli::session::run_outcome::awaiting_review_exit_code(&result) {
        if let Err(error) = &result {
            eprintln!("{error}");
        }
        std::process::exit(code);
    }

    // A run the provider refused for billing or authentication (no fallback)
    // exits with its own code, naming the provider and what to do.
    if let Some(code) = permagent_cli::session::run_outcome::provider_refused_exit_code(&result) {
        if let Err(error) = &result {
            eprintln!("{error}");
        }
        std::process::exit(code);
    }

    result
}
