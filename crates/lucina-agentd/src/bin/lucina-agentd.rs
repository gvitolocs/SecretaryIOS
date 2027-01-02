//! lucina-agentd: serve the agents API on a unix socket until SIGTERM/SIGINT.
//! Shutdown closes every session and exits 0 within the unit's 10 s stop timeout.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use lucina_agentd::api::router;
use lucina_agentd::config::{default_socket, default_state_dir, dev_enabled};
use lucina_agentd::lane::LaneConfig;
use lucina_agentd::manager::{GateConfig, Manager, Options};
use lucina_agentd::mock::{MockAltProvider, MockProvider, MockSlowProvider};
use lucina_agentd::notify::Notifier;
use lucina_agentd::peer::Peer;
use lucina_agentd::process::Registry;
use lucina_agentd::provider::Provider;
use lucina_agentd::providers;
use lucina_agentd::store::Store;
use tokio::net::{TcpListener, UnixListener};
use tokio::signal::unix::{signal, SignalKind};

#[derive(Parser, Debug)]
#[command(name = "lucina-agentd", version, about = "Lucina Agents daemon")]
struct Args {
    #[arg(long)]
    state_dir: Option<PathBuf>,
    #[arg(long)]
    socket: Option<PathBuf>,
    /// Also listen on this loopback address (e.g. 127.0.0.1:6768)
    #[arg(long)]
    listen: Option<std::net::SocketAddr>,
    /// Register only the mock providers (tests).
    #[arg(long)]
    no_real_providers: bool,
}

async fn shutdown_signal() {
    let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
    let mut int = signal(SignalKind::interrupt()).expect("SIGINT handler");
    tokio::select! {
        _ = term.recv() => {}
        _ = int.recv() => {}
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    let args = Args::parse();
    // No home and no flag: a plain error, never a guessed directory.
    let state_dir = match args.state_dir {
        Some(d) => d,
        None => default_state_dir()?,
    };
    let socket = match args.socket {
        Some(s) => s,
        None => default_socket()?,
    };

    // `lagent mcp`, which agents run, finds this socket through the environment.
    std::env::set_var(lucina_agentd::config::SOCKET_ENV, &socket);
    std::fs::create_dir_all(&state_dir)?;
    let registry = Registry::open(&state_dir)?;
    let reaped = registry.reap_leftovers();
    if !reaped.is_empty() {
        tracing::warn!(
            count = reaped.len(),
            "reaped provider processes from a previous run"
        );
    }
    let lanes = LaneConfig::load();
    let mut providers: Vec<Arc<dyn Provider>> = if args.no_real_providers {
        Vec::new()
    } else {
        providers::installed(&lanes, &registry)
    };
    if dev_enabled() {
        providers.push(Arc::new(MockProvider));
        providers.push(Arc::new(MockSlowProvider));
        providers.push(Arc::new(MockAltProvider));
    }
    let notifier = Notifier::from_env();
    if notifier.is_none() {
        tracing::info!(
            "notifications off: set {} and {}",
            lucina_agentd::notify::URL_ENV,
            lucina_agentd::notify::TOKEN_ENV
        );
    }
    let permission_ttl = std::env::var("LUCINA_AGENTD_PERMISSION_TTL_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3600);
    let pipeline = lucina_agentd::pipeline::Config::from_env(&state_dir);
    // LA-C089: which build root this host has, and where the merge queue's targets go.
    tracing::info!(
        build_root = %pipeline.build_root.as_deref().map_or("none (no <passwd home>/mnt/mybook)".into(), |r| r.display().to_string()),
        target_root = %pipeline.target_root.display(),
        "pipeline build root"
    );
    let options = Options {
        registry: Some(registry.clone()),
        notifier,
        permission_ttl: Duration::from_secs(permission_ttl),
        gate: GateConfig::from_env(),
        workspaces: lucina_agentd::workspaces::Config::from_env(),
        terminals: lucina_agentd::terminals::Config::from_env(&state_dir),
        pipeline,
        devices: lucina_agentd::devices::Config::from_env(&state_dir),
        work: lucina_agentd::manager::WorkConfig::from_env(&state_dir),
        caps: lucina_agentd::manager::CapsConfig::from_env(),
        queue: lucina_agentd::manager::QueueConfig::from_env(),
        breaker_file: Some(state_dir.join("provider-breaker.json")),
        full_access_providers: lucina_agentd::config::ServiceConfig::load().full_access_providers,
    };
    let manager = Manager::open_with(Store::open(&state_dir)?, providers, lanes, options)?;
    manager.spawn_sweeper();
    manager.spawn_left_refresher();
    manager.spawn_pipeline();
    manager.spawn_work();
    manager.spawn_command_sweeper();
    manager.spawn_session_sweeper();
    manager.spawn_terminal_ticker();
    manager.terminals().configure(|c| {
        c.socket = Some(socket.clone());
        c.listen_port = args.listen.map(|a| a.port());
    });
    manager.spawn_scheduler();
    manager.spawn_finish_watcher();
    manager.spawn_indexer();
    manager.spawn_antigravity_poller();
    // VS-C130: notice when a provider that ran out takes work again, and set what waited going.
    manager.spawn_provider_watch();
    // LA-C169, P1-11B: the store's hygiene, on a timer (and once more as the daemon stops).
    manager.spawn_maintenance();
    let bridge = lucina_agentd::approvals_bridge::spawn_from_env(&manager);

    if let Some(dir) = socket.parent() {
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    if socket.exists() {
        std::fs::remove_file(&socket)?;
    }
    let unix = UnixListener::bind(&socket)?;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
    tracing::info!(socket = %socket.display(), state = %state_dir.display(), dev = dev_enabled(), "lucina-agentd listening");

    let app = router(manager.clone());
    let (stop_tx, _) = tokio::sync::broadcast::channel::<()>(1);
    let mut servers = Vec::new();
    {
        let mut rx = stop_tx.subscribe();
        let app = app.clone();
        servers.push(tokio::spawn(async move {
            axum::serve(unix, app.into_make_service_with_connect_info::<Peer>())
                .with_graceful_shutdown(async move {
                    let _ = rx.recv().await;
                })
                .await
        }));
    }
    if let Some(addr) = args.listen {
        if !addr.ip().is_loopback() {
            return Err(format!("--listen must be a loopback address, got {addr}").into());
        }
        let tcp = TcpListener::bind(addr).await?;
        let mut rx = stop_tx.subscribe();
        servers.push(tokio::spawn(async move {
            axum::serve(tcp, app.into_make_service_with_connect_info::<Peer>())
                .with_graceful_shutdown(async move {
                    let _ = rx.recv().await;
                })
                .await
        }));
    }

    shutdown_signal().await;
    tracing::info!("shutting down");
    manager.close_streams();
    let _ = stop_tx.send(());
    // Long-lived streams (SSE) would hold the graceful drain open: cap it.
    let drained = tokio::time::timeout(Duration::from_secs(3), async {
        for s in servers {
            let _ = s.await;
        }
        // The approvals bridge withdraws what is still open, then ends.
        if let Some(b) = bridge {
            let _ = b.await;
        }
    })
    .await;
    tracing::debug!(drained = drained.is_ok(), "servers stopped");
    // Provider processes get up to 4 s (each closes with a 3 s grace): 3 + 4 s stays
    // under the unit's 10 s stop timeout.
    let _ = tokio::time::timeout(Duration::from_secs(4), manager.shutdown()).await;
    // LA-C169, P1-11B: the WAL is checkpointed and truncated on the way out, so the state dir
    // is left as one database and not a database plus its 64 MB log.
    manager.run_maintenance();
    let _ = std::fs::remove_file(&socket);
    Ok(())
}
