use crate::configuration;
use crate::state;
use anyhow::{Context, Result};
use axum_server::{Handle, Server};
use permagent::events;
#[cfg(any(feature = "rustls-tls", feature = "native-tls"))]
use permagent_daemon::tls::setup_tls;
use std::net::SocketAddr;
use std::time::Duration;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tracing::info;

#[cfg(unix)]
async fn shutdown_signal() {
    use tokio::signal::unix::{signal, SignalKind};

    let mut sigint = signal(SignalKind::interrupt()).expect("failed to install SIGINT handler");
    let mut sigterm = signal(SignalKind::terminate()).expect("failed to install SIGTERM handler");

    tokio::select! {
        _ = sigint.recv() => {},
        _ = sigterm.recv() => {},
    }
}

#[cfg(not(unix))]
async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}

pub async fn run(host: Option<String>, port: Option<u16>) -> Result<()> {
    // Set the provider used by the HTTPS listener and tunnel before background
    // tasks open connections. Transitive dependencies enable multiple providers.
    #[cfg(feature = "rustls-tls")]
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    // Claim the endpoint before opening the profile or scheduling work. A second
    // instance on an occupied port must leave the profile untouched. Clients
    // verify /api/version once the router can actually answer.
    let settings = configuration::Settings::new()?.with_overrides(host, port);
    let requested_addr = settings.socket_addr()?;
    let listener = tokio::net::TcpListener::bind(requested_addr)
        .await
        .with_context(|| format!("failed to bind daemon at {requested_addr}"))?;
    let addr = listener.local_addr()?;

    let tls_config = if settings.tls {
        Some(
            setup_tls(
                settings.tls_cert_path.as_deref(),
                settings.tls_key_path.as_deref(),
            )
            .await?
            .config,
        )
    } else {
        None
    };

    let _profile_lock =
        crate::profile_backup::daemon_lock(&permagent::config::paths::Paths::data_dir())?;
    crate::logging::setup_logging(Some("permagentd"))?;

    // CORS tightened from `Any` to the known app origins (C1/C2 audit): the
    // Tauri webview, loopback dev/served origins, same-origin companion
    // devices, plus `PERMAGENT_ALLOWED_ORIGINS` extras. Same allowlist as the
    // server-side origin guard (which enforces even when CORS wouldn't).
    // `last-event-id` is sent by EventSource on cross-origin auto-reconnects
    // (the Tauri webview's SSE to 127.0.0.1:3001 is cross-origin).
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(|origin, parts| {
            let host = parts
                .headers
                .get(axum::http::header::HOST)
                .and_then(|v| v.to_str().ok());
            origin.to_str().is_ok_and(|origin| {
                crate::middleware::origin_guard::origin_allowed(
                    origin,
                    host,
                    crate::middleware::origin_guard::env_allowed_origins().as_deref(),
                )
            })
        }))
        .allow_methods([
            axum::http::Method::GET,
            axum::http::Method::POST,
            axum::http::Method::PUT,
            axum::http::Method::DELETE,
            axum::http::Method::PATCH,
            axum::http::Method::OPTIONS,
        ])
        .allow_headers([
            axum::http::header::AUTHORIZATION,
            axum::http::header::CONTENT_TYPE,
            axum::http::HeaderName::from_static("last-event-id"),
            // Preview version marker only. The authenticated owner and live
            // scope are checked independently on the decision route.
            axum::http::HeaderName::from_static("x-permagent-reviewed-decision"),
        ]);

    // Serve only the minimal startup response until all routes are ready.
    // Dropping the JoinSet on any initialization error stops the listener.
    use axum::handler::HandlerWithoutStateExt;
    let gate = permagent_daemon::start_gate::StartGate::new(cors.clone());
    let dispatch = gate.clone();
    let service = (move |request: axum::extract::Request| dispatch.respond(request))
        .into_make_service_with_connect_info::<SocketAddr>();
    let handle = Handle::new();
    let server = Server::<SocketAddr>::from_listener(listener).handle(handle.clone());
    let mut servers = tokio::task::JoinSet::new();
    servers.spawn(async move {
        if let Some(tls_config) = tls_config {
            #[cfg(feature = "rustls-tls")]
            let acceptor = axum_server::tls_rustls::RustlsAcceptor::new(tls_config);
            #[cfg(feature = "native-tls")]
            let acceptor = axum_server::tls_openssl::OpenSSLAcceptor::new(tls_config);

            server.acceptor(acceptor).serve(service).await
        } else {
            server.serve(service).await
        }
    });
    let mut stopping = tokio::spawn(shutdown_signal());

    // Cap the launchd-managed daemon.err/daemon.log files (#560 F5) — the
    // HTTP access log below raises their growth rate.
    crate::logging::spawn_launchd_log_rotation();

    // Start both coding tools' first usage readings on background threads, so
    // the Home card and the agent brief find them done. Never delays startup.
    permagent::config::worker_quota::warm_quota_readings();

    // Tell in-process extensions (browser guard + bridge URLs) which port this
    // daemon is really bound to, so a non-default port (staging) is not
    // mistaken for the default one. Set before any agent is constructed.
    std::env::set_var(
        permagent::agents::platform_extensions::browser::CONTROL_PLANE_PORT_ENV,
        addr.port().to_string(),
    );

    // Production startup only: keep deliberately brainless AppState unit fixtures
    // unchanged, while a fresh downloadable install gets an empty local Brain.
    use permagent_daemon::brain_bootstrap::{initialize_fresh_brain, BootstrapOutcome};
    match initialize_fresh_brain(&permagent::config::paths::Paths::data_dir()) {
        Ok(BootstrapOutcome::Created) => info!("Created empty first-user Brain ontology; mounting next"),
        Ok(BootstrapOutcome::ExistingOntology) => {}
        Ok(BootstrapOutcome::ExistingUninitialized) => tracing::warn!(
            "Existing Brain directory has no ontology; automatic setup skipped to preserve data. Long-term memory requires explicit repair."
        ),
        Err(error) => tracing::warn!(%error, "First-user Brain setup failed; long-term memory may be unavailable"),
    }

    // Stamp this build's first start before any chat is restored, so the
    // one-time voice-model heal can never reach a choice made after it.
    permagent::execution::manager::record_voice_heal_stamp();

    let opening = state::AppState::new(settings.tls);
    tokio::pin!(opening);
    let app_state = tokio::select! {
        biased;
        _ = &mut stopping => {
            // Do not drop an in-flight schema update. No production routes
            // or scheduled workers should start in response to a quit.
            if matches!(permagent::start_progress::step(), "copying_database" | "updating_database") {
                opening.await?;
            }
            handle.shutdown();
            return Ok(());
        }
        state = &mut opening => state?,
    };

    // More setup below can yield. A quit or listener error during that
    // setup must not publish the API or start the next group of workers.
    let mut interrupted = || -> Result<bool> {
        if let Some(served) = servers.try_join_next() {
            served??;
            return Ok(true);
        }
        if stopping.is_finished() {
            handle.shutdown();
            return Ok(true);
        }
        Ok(false)
    };
    if interrupted()? {
        return Ok(());
    }

    // D10: the goal dispatcher the promotion/unpark nudges call. Without it, a
    // dependent promoted Triage→Ready when its parent was approved, and a goal
    // unparked by an answered decision, both sit in Ready with no worker until
    // a human calls `resume_roadmap` — that tool was the only caller of
    // `dispatch_eligible_goals` in the tree. Idempotent (OnceLock).
    //
    // Installed HERE, in the serving daemon, and deliberately NOT in
    // `AppState::new`: dozens of tests build an `AppState`, and installing a
    // real dispatcher there would let a test approval spawn a real worker
    // process. Without it those tests keep exactly today's behavior. Adds no
    // eligibility rule either way — the roadmap_paused tag, the Ready column
    // gate, the budget check and the atomic Ready→InProgress claim all still
    // decide who runs.
    permagent::agents::platform_extensions::orchestrator::install_dispatch_hook(
        std::sync::Arc::new(permagent::session::SessionManager::instance()),
    );
    info!("Goal dispatch hook installed (auto-dispatch on promotion/unpark)");
    // R2b: reconcile goals interrupted by the previous daemon lifecycle, at
    // boot rather than waiting for the first agent session to load the
    // orchestrator extension. A machine that restarts and then sits idle used
    // to leave its in-flight goals stranded in `in_progress`. That late trigger
    // is still in place and is idempotent — both claim the same process-wide
    // guard, so only whichever fires first sweeps.
    //
    // Readiness ordering is explicit, not a race against the reconciler's
    // short delay: this runs AFTER the dispatch hook above, because AppState
    // construction can take longer than two seconds and a reconcile that
    // requeued work before the hook existed would strand it with no worker.
    permagent::agents::platform_extensions::orchestrator::spawn_boot_reconcile(
        std::sync::Arc::new(permagent::session::SessionManager::instance()),
    );

    // Seed preset workspaces if user has none
    if let Ok(pool) = app_state.session_manager().pool_clone().await {
        // Here and not in `AppState::new`, as with the two above: only the
        // serving daemon may decide that nobody waits for a card.
        match permagent::approval_card::close_orphaned(&pool).await {
            Ok(0) => {}
            Ok(closed) => info!("Closed {closed} approval cards whose process is gone"),
            Err(e) => tracing::warn!("Failed to close approval cards of an earlier run: {e}"),
        }
        match permagent::workspaces::seed_presets_if_empty(&pool).await {
            Ok(true) => info!("Seeded preset workspaces"),
            Ok(false) => {}
            Err(e) => tracing::warn!("Failed to seed workspaces: {}", e),
        }
        // Additive migration: ensure Projects workspace exists for existing users
        match permagent::workspaces::ensure_projects_workspace(&pool).await {
            Ok(true) => info!("Added Projects workspace for existing user"),
            Ok(false) => {}
            Err(e) => tracing::warn!("Failed to add Projects workspace: {}", e),
        }
        // Additive migration: ensure Grow workspace exists for existing users
        match permagent::workspaces::ensure_grow_workspace(&pool).await {
            Ok(true) => info!("Added Grow workspace for existing user"),
            Ok(false) => {}
            Err(e) => tracing::warn!("Failed to add Grow workspace: {}", e),
        }
        match permagent::workspaces::ensure_people_workspace(&pool).await {
            Ok(true) => info!("Added People workspace for existing user"),
            Ok(false) => {}
            Err(e) => tracing::warn!("Failed to add People workspace: {}", e),
        }
        match permagent::workspaces::ensure_finance_workspace(&pool).await {
            Ok(true) => info!("Added Finance workspace for existing user"),
            Ok(false) => {}
            Err(e) => tracing::warn!("Failed to add Finance workspace: {}", e),
        }
        // Normalize preset sidebar order to the code-owned canon (runs every
        // start; user-created workspaces untouched).
        match permagent::workspaces::ensure_canonical_workspace_order(&pool).await {
            Ok(true) => info!("Reordered sidebar workspaces to the canonical order"),
            Ok(false) => {}
            Err(e) => tracing::warn!("Failed to normalize workspace order: {}", e),
        }
    }

    // Initialize the default provider from config.yaml so new sessions work
    // immediately. Runs on EVERY daemon start (CLI-spawned or launchctl-loaded)
    // so runtime state matches config.yaml, the single source of truth.
    //
    // SPAWNED, NOT AWAITED — this is load-bearing. It used to be awaited right
    // here, before the router was built and long before the listener bound, so
    // a slow provider took the ENTIRE daemon with it. Observed 2026-07-30:
    // `providers::create("anthropic", …)` did not return for 5h22m. The process
    // looked perfectly healthy the whole time — background timers ticked, WAL
    // checkpoints ran, the log showed a clean 2-second boot — while nothing
    // could reach it, because the bind was 190 lines further down the same
    // function. It bound 20ms after the call finally returned.
    //
    // Nothing about serving the UI, projects, sessions or analytics needs a
    // model provider, so it must never gate the listener.
    if interrupted()? {
        return Ok(());
    }
    tokio::spawn(init_default_provider(app_state.clone()));

    // Generate a random secret for the tunnel forwarding protocol.
    // The local server no longer checks this header — it is only used by the
    // tunnel proxy to authenticate forwarded requests to the remote endpoint.
    let tunnel_secret = hex::encode(rand::random::<[u8; 32]>());
    app_state
        .tunnel_manager
        .set_server_secret(tunnel_secret)
        .await;

    // 2026-11-06 (QA Area 6 S1): mint the local bridge credential BEFORE the
    // router snapshots it. Loopback alone can't gate the bridge routes behind
    // `tailscale serve`; this per-start token (0600 file + in-process copy) can.
    // Deliberately NOT in CORS allow_headers: no web page may send it.
    permagent::security::bridge_credential::install_for_daemon();
    let app = crate::routes::configure(app_state.clone()).layer(cors);
    if interrupted()? {
        return Ok(());
    }

    // Opt-in LAN voice-only listener for the standalone watch (default OFF);
    // serves `/voice` + `/voice/health` only. See `voice_gateway.rs`.
    crate::voice_gateway::spawn(app_state.clone(), settings.voice_gateway.clone());

    // Files that an interrupted storage clean-up had taken go back to their
    // places. Nothing waits for it.
    crate::routes::findings::put_back_at_start();

    let tunnel_manager = app_state.tunnel_manager.clone();
    tokio::spawn(async move {
        tunnel_manager.check_auto_start().await;
    });

    let gateway_manager = app_state.gateway_manager.clone();
    tokio::spawn(async move {
        gateway_manager.check_auto_start().await;
    });

    // Echo / the Watcher (#672): gentle, rare proactive nudges from the hub.
    crate::proactive::spawn(app_state.clone());

    // Watcher project insights: one grounded observation per UTC day across
    // the portfolio, placed on the relevant project's Overview card.
    crate::watcher_insights::spawn(app_state.clone());
    // Pull web analytics from each project's own site relay (outbound only —
    // the daemon is never reachable from the internet).
    crate::analytics_drain::spawn(app_state.clone());
    // Warm the Analytics tab and Actions board figures once the daemon has settled.
    crate::grow_prewarm::spawn(app_state.clone());
    // Keep the model price table current: a weekly fetch of models.dev, through
    // the sovereignty egress guard. Pricing underlies every spend figure.
    crate::pricing_refresh::spawn();
    // Keep each configured provider's model list current (and refresh prices
    // first when they are a week old) so new models appear without a manual
    // refresh. Daily, per-provider timeout, egress-guarded.
    crate::model_discovery::spawn();
    // Seed the featured local GGUF models into an empty registry, so Settings
    // → Models → Local models is not blank on a fresh install. Metadata only,
    // egress-guarded, and a no-op once every featured model is listed.
    #[cfg(feature = "local-inference")]
    crate::routes::local_inference::spawn_featured_seed();
    // Re-evaluate open growth-action measurement windows. Local arithmetic over
    // events the drain above already pulled; no model call, no network.
    crate::growth_sweep::spawn(app_state.clone());

    // The Forecaster's market collection pass. HTTP and arithmetic over public
    // sources; no model call. Weekly by default, and it collects only series a
    // human has approved.
    crate::forecaster_sweep::spawn(app_state.clone());

    // The Council's weekly debate. No-ops unless `council_enabled` is set;
    // re-reads the flag every tick so a Settings flip needs no restart.
    crate::council_sweep::spawn(app_state.clone());

    // Agent health: turn on process-wide recording (call sites with no pool in
    // hand are inert until this), then tell the owner once a day when an agent
    // has stopped working. Visibility only; nothing here touches an agent.
    permagent::agent_health::enable_global_recording();
    crate::agent_health_sweep::spawn(app_state.clone());

    // Strix — the security sweep. No-ops unless `strix_enabled` is set, and
    // says so in the log either way.
    crate::strix::spawn(app_state.clone());
    // Owner-configured static SARIF files are polled independently of Strix;
    // this is a bounded local file import, never an active scan.
    crate::guard_passive_source::spawn(app_state.clone());

    // Security fixes: Guard finding -> verified fix -> one tap to ship. Quiet
    // until the Guard reports a new finding on a project that has not opted out.
    crate::security_autopatch::spawn(app_state.clone());

    // The Steward's git-health sweep. Detect/propose only (cleanup is
    // user-only via the Decision Inbox); no-ops unless `steward_scan_enabled`
    // is set, and says so in the log either way.
    crate::steward_sweep::spawn(app_state.clone());

    // RSI-14 heat on open holdings. Daily dedup; copy names the threshold,
    // never a sell. Independent of the Finance GET poll.
    crate::finance_rsi_sweep::spawn(app_state.clone());

    // Picker at 15:30 ET on trading days; The Financier judges with Opus.
    crate::picker_close_scan::spawn(app_state.clone());

    // Central notification policy (#66): classify workflow facts once, then
    // route them according to the user's channel thresholds.
    crate::notification_router::spawn(app_state.clone());

    if interrupted()? {
        return Ok(());
    }
    let shutdown_handle = handle.clone();
    tokio::spawn(async move {
        let _ = stopping.await;
        events::emit(events::daemon_stopped("user_request"));
        // Give subscribers a chance to flush the final event, then bound the
        // drain below the desktop supervisor's two-second SIGKILL deadline.
        tokio::time::sleep(Duration::from_millis(50)).await;
        shutdown_handle.graceful_shutdown(Some(Duration::from_secs(1)));
    });

    gate.publish(app);
    let scheme = if settings.tls { "https" } else { "http" };
    info!("listening on {scheme}://{addr}");
    events::emit(events::daemon_started(
        env!("CARGO_PKG_VERSION"),
        &std::env::var("PERMAGENT_CONFIG").unwrap_or_default(),
        &std::env::var("PERMAGENT_SPECTRAL_DB").unwrap_or_default(),
    ));

    let served = servers
        .join_next()
        .await
        .context("missing daemon listener")?;
    served??;

    #[cfg(feature = "otel")]
    if permagent::otel::otlp::is_otlp_initialized() {
        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
        permagent::otel::otlp::shutdown_otlp();
    }

    info!("server shutdown complete");
    Ok(())
}

/// Build the configured default provider and install it, off the boot path.
///
/// Bounded: a provider that never answers reports itself instead of hanging
/// forever. The timeout is generous — a cold provider handshake on a slow link
/// is legitimate — but finite, which is the whole point. Failure is not fatal:
/// sessions surface a provider error, which is far better than an unreachable
/// daemon, and Settings can re-configure without a restart.
async fn init_default_provider(app_state: std::sync::Arc<state::AppState>) {
    const PROVIDER_INIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(90);

    let config = permagent::config::Config::global();
    let Ok(name) = config.get_goose_provider() else {
        tracing::warn!(
            "GOOSE_PROVIDER not configured — run 'permagent setup' or configure via Settings"
        );
        return;
    };
    let model_name: Result<String, _> = config.get_goose_model();
    let model = match &model_name {
        Ok(m) => permagent::model::ModelConfig::new(m).ok(),
        Err(_) => None,
    };

    let started = std::time::Instant::now();
    // Spawned as its own task, and the deadline applied to the JOIN HANDLE
    // rather than to `create()` directly.
    //
    // `create()` resolves the provider's API key through `Config::get_secret`,
    // which reaches the macOS keychain via a synchronous FFI call
    // (`SecKeychainFindGenericPassword`). `tokio::time::timeout` cannot
    // interrupt a blocking sync call: it polls the inner future inline, so when
    // that poll blocks, the timeout's own timer never gets polled again and can
    // never fire. Awaiting `create()` directly therefore produced a deadline
    // that looked like a safety net and was not one — a wedged keychain hung
    // boot forever and NONE of the four arms below ever logged. The daemon
    // served HTTP normally, had no provider, and said nothing about why.
    //
    // Diagnosed by sampling a stuck process: all 397 samples in
    // SecKeychainFindGenericPassword beneath tokio::time::timeout::poll.
    //
    // With the work in a separate task the timeout lives in a different task
    // and does fire. The blocked task still holds a worker thread until the OS
    // call returns — that is a real remaining cost, and the honest trade is
    // that one wedged thread is much better than a silent daemon.
    let create_name = name.clone();
    let handle = tokio::spawn(async move {
        permagent::providers::create(&create_name, model.unwrap_or_default(), vec![]).await
    });
    match tokio::time::timeout(PROVIDER_INIT_TIMEOUT, handle).await {
        Ok(Err(join_err)) => {
            tracing::error!(
                "Default provider '{}' initializer panicked or was cancelled: {} — \
                 leaving it unset. Sessions will report a provider error until it is \
                 reconfigured in Settings.",
                name,
                join_err
            );
        }
        Ok(Ok(Ok(provider))) => {
            app_state.agent_manager.set_default_provider(provider).await;
            info!(
                "Default provider initialized: {} (model: {}) in {:?}",
                name,
                model_name.as_deref().unwrap_or("default"),
                started.elapsed()
            );
        }
        Ok(Ok(Err(e))) => {
            tracing::warn!("Failed to initialize default provider '{}': {}", name, e);
        }
        Err(_) => {
            tracing::error!(
                "Default provider '{}' did not initialize within {:?} — leaving it unset. \
                 Sessions will report a provider error until it is reconfigured in Settings. \
                 The daemon is otherwise serving normally. A common cause is a macOS \
                 keychain read that never returns; the credential is reachable again \
                 once the keychain is unlocked, and Settings can re-configure without \
                 a restart.",
                name,
                PROVIDER_INIT_TIMEOUT
            );
        }
    }
}

#[cfg(test)]
mod startup_order_tests {
    #[test]
    fn restart_dispatcher_is_installed_before_boot_reconciliation() {
        // Wiring regression complements the core injected-dispatch recovery
        // test: AppState tests must never install or trigger real workers.
        let serving = include_str!("agent.rs");
        let install = serving.find("::install_dispatch_hook(").unwrap();
        let reconcile = serving.find("::spawn_boot_reconcile(").unwrap();
        assert!(install < reconcile);
        let state = include_str!("../state.rs");
        assert!(!state.contains("::spawn_boot_reconcile("));
    }
}
