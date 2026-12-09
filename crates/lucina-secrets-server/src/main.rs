//! The `lucina-secrets-server` binary: serve the vault, or ask it one
//! question and exit.
//!
//! Nothing here prints a secret. `seed-identity` takes the client secret from
//! a file rather than argv, so it never lands in `ps` or a shell history, and
//! `sync-status` answers with counts, timestamps and a status string only.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use lucina_secrets_server::config::{Args, ServerConfig};
use lucina_secrets_server::crypto;
use lucina_secrets_server::model::Role;
use lucina_secrets_server::{api, App};
use zeroize::Zeroizing;

#[derive(Debug, Parser)]
#[command(
    name = "lucina-secrets-server",
    version,
    about = "Lucina's own encrypted secrets vault, speaking Infisical's API"
)]
struct Cli {
    #[command(flatten)]
    args: Args,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Run the vault and its replication loop. The default.
    Serve,
    /// Add a machine identity, or rotate the secret of one that exists.
    SeedIdentity {
        /// What the identity is called.
        #[arg(long)]
        name: String,
        /// The Universal Auth client id.
        #[arg(long)]
        client_id: String,
        /// File holding the client secret (0600, read and forgotten).
        #[arg(long, value_name = "FILE")]
        secret_file: PathBuf,
        /// `owner` writes, `reader` only reads.
        #[arg(long, default_value = "owner")]
        role: String,
    },
    /// Pull every project, folder and secret from the backup vault in.
    ImportFromBackup,
    /// Report the replication queue and exit.
    SyncStatus {
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
    },
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("lucina-secrets-server: {e}");
            ExitCode::from(2)
        }
    }
}

type Exit = Result<(), Box<dyn std::error::Error + Send + Sync>>;

fn run(cli: Cli) -> Exit {
    // The serve path logs to stdout for journald; the one-shot commands keep
    // stdout for their own answer and log to stderr.
    let cmd = cli.cmd.unwrap_or(Cmd::Serve);
    let filter = env_filter("info");
    match cmd {
        Cmd::Serve => tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(lucina_secrets::log::RedactingMakeWriter::new(
                std::io::stdout,
            ))
            .init(),
        _ => tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(lucina_secrets::log::RedactingMakeWriter::new(
                std::io::stderr,
            ))
            .init(),
    }

    let app = App::start(ServerConfig::load(&cli.args)?)?;
    match cmd {
        Cmd::Serve => runtime()?.block_on(serve(app))?,
        Cmd::SeedIdentity {
            name,
            client_id,
            secret_file,
            role,
        } => seed_identity(&app, &name, &client_id, &secret_file, &role)?,
        Cmd::ImportFromBackup => runtime()?.block_on(import_from_backup(&app))?,
        Cmd::SyncStatus { json } => sync_status(&app, json)?,
    }
    Ok(())
}

fn runtime() -> Result<tokio::runtime::Runtime, std::io::Error> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
}

fn env_filter(default: &str) -> tracing_subscriber::EnvFilter {
    tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default))
}

async fn serve(app: std::sync::Arc<App>) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let listener = tokio::net::TcpListener::bind(&app.cfg.listen).await?;
    // The backlog is retried in the background; a vault with no backup
    // configured has nothing to retry.
    let worker = api::spawn_sync_worker(app.clone());
    tracing::info!(
        listen = %app.cfg.listen,
        data_dir = %app.cfg.data_dir.display(),
        projects = app.vault.project_count(),
        backup = app.cfg.backup.as_ref().map(|b| b.url.clone()).unwrap_or_default(),
        "lucinasecrets ready"
    );
    axum::serve(listener, app.router())
        .with_graceful_shutdown(stopped())
        .await?;
    if let Some(h) = worker {
        h.abort();
    }
    Ok(())
}

/// Ctrl-C, or SIGTERM from systemd.
async fn stopped() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = match signal(SignalKind::terminate()) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(error = %e, "cannot watch SIGTERM; Ctrl-C alone will stop us");
                let _ = tokio::signal::ctrl_c().await;
                return;
            }
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = term.recv() => {},
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}

fn seed_identity(
    app: &App,
    name: &str,
    client_id: &str,
    secret_file: &PathBuf,
    role: &str,
) -> Exit {
    let role = Role::parse(role).ok_or("role is neither owner/admin nor reader/read")?;
    // Zeroizing so the secret is gone when this function returns, and never
    // travels through argv.
    let mut raw = Zeroizing::new(std::fs::read(secret_file)?);
    while matches!(raw.last(), Some(b'\n' | b'\r')) {
        raw.pop();
    }
    let secret = std::str::from_utf8(&raw)?;
    let (identity, created) = app.vault.seed_identity(name, client_id, secret, role)?;
    tracing::info!(identity = %identity.name, role = role.as_str(), created, "identity ready");
    println!(
        "{} identity {} ({client_id})",
        if created { "created" } else { "rotated" },
        identity.name
    );
    Ok(())
}

async fn import_from_backup(app: &App) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let client = app
        .backup
        .as_ref()
        .ok_or("no backup vault is configured (LUCINA_SECRETS_BACKUP_URL)")?;
    let counts = client.import_into(&app.vault).await?;
    println!(
        "imported {} projects, {} folders, {} secrets ({} changed)",
        counts.projects, counts.folders, counts.secrets, counts.updated
    );
    Ok(())
}

fn sync_status(app: &App, json: bool) -> Exit {
    let (last_synced_at, last_error, pending) = app.vault.queue_summary();
    let body = serde_json::json!({
        "service": "lucinasecrets",
        "vaultFile": app.vault_file().display().to_string(),
        "keyPrivate": crypto::mode_is_private(&app.cfg.master_key_file),
        "projects": app.vault.project_count(),
        "secrets": app.vault.secret_count(),
        "backup": {
            "configured": app.backup.is_some(),
            "url": app.cfg.backup.as_ref().map(|b| b.url.clone()).unwrap_or_default(),
            "lastSyncedAt": last_synced_at,
            "pendingCount": pending,
            "lastError": last_error,
        },
    });
    if json {
        println!("{body}");
    } else {
        println!("{}", serde_json::to_string_pretty(&body)?);
    }
    Ok(())
}
