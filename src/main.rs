mod api;
mod bounce;
mod config;
mod queue;
mod smtp;
mod vmta;

use anyhow::Result;
use clap::Parser;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::signal;
use tokio::sync::mpsc;
use tracing::{info, warn};
use tracing_subscriber::{EnvFilter, fmt};

use crate::api::ApiServer;
use crate::config::PmtaConfig;
use crate::queue::store::QueueStore;
use crate::queue::QueueManager;
use crate::smtp::SmtpServer;
use crate::vmta::VmtaRotator;

#[derive(Parser, Debug)]
#[command(name = "smta-rs", about = "High-performance bulk email MTA", version)]
struct Cli {
    /// Path to config file
    #[arg(short, long, default_value_t = default_config_path())]
    config: String,

    /// Path to SQLite queue database
    #[arg(short, long, default_value_t = default_db_path())]
    db: String,

    /// Log format: text or json
    #[arg(long, default_value = "text")]
    log_format: String,
}

#[cfg(windows)]
fn windows_program_data() -> String {
    std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".to_string())
}

#[cfg(windows)]
fn default_config_path() -> String {
    format!(r"{}\smta-rs\smta.conf", windows_program_data())
}
#[cfg(not(windows))]
fn default_config_path() -> String {
    "/etc/smta-rs/smta.conf".to_string()
}

#[cfg(windows)]
fn default_db_path() -> String {
    format!(r"{}\smta-rs\queue.db", windows_program_data())
}
#[cfg(not(windows))]
fn default_db_path() -> String {
    "/var/spool/smta-rs/queue.db".to_string()
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    // Init logging
    if cli.log_format == "json" {
        tracing_subscriber::fmt()
            .json()
            .with_env_filter(EnvFilter::from_default_env().add_directive("info".parse()?))
            .init();
    } else {
        fmt()
            .with_env_filter(EnvFilter::from_default_env().add_directive("info".parse()?))
            .init();
    }

    info!("smta-rs v{} starting", env!("CARGO_PKG_VERSION"));

    // Load config
    let config = if std::path::Path::new(&cli.config).exists() {
        info!("Loading config from {}", cli.config);
        PmtaConfig::from_file(&cli.config)?
    } else {
        warn!("Config file not found at {}, using defaults", cli.config);
        PmtaConfig::default()
    };
    let config = Arc::new(config);

    // Open queue store
    let db_dir = std::path::Path::new(&cli.db)
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_path_buf())
        .unwrap_or_else(std::env::temp_dir);
    std::fs::create_dir_all(&db_dir)?;
    let store = Arc::new(QueueStore::new(&cli.db)?);
    info!("Queue store opened at {}", cli.db);

    // Build VMTA rotator
    let domain_pins: HashMap<String, String> = config
        .domains
        .iter()
        .filter_map(|(d, cfg)| cfg.vmta.as_ref().map(|v| (d.clone(), v.clone())))
        .collect();

    let rotator = Arc::new(VmtaRotator::new(config.vmtas.clone(), domain_pins));

    // Shutdown channels
    let (smtp_tx, smtp_rx) = mpsc::channel::<()>(1);
    let (api_tx, api_rx) = mpsc::channel::<()>(1);
    let (queue_tx, queue_rx) = mpsc::channel::<()>(1);

    // Spawn SMTP server
    let smtp_server = SmtpServer::new(
        Arc::clone(&config),
        Arc::clone(&store),
        Arc::clone(&rotator),
    );
    let smtp_handle = tokio::spawn(async move {
        if let Err(e) = smtp_server.run(smtp_rx).await {
            tracing::error!("SMTP server error: {}", e);
        }
    });

    // Spawn API server
    let api_server = ApiServer::new(
        Arc::clone(&config),
        Arc::clone(&store),
        Arc::clone(&rotator),
    );
    let api_handle = tokio::spawn(async move {
        if let Err(e) = api_server.run(api_rx).await {
            tracing::error!("API server error: {}", e);
        }
    });

    // Spawn queue manager
    let queue_manager = QueueManager::new(
        Arc::clone(&store),
        Arc::clone(&config),
        Arc::clone(&rotator),
    );
    let queue_handle = tokio::spawn(async move {
        queue_manager.run(queue_rx).await;
    });

    info!("All services started. Press Ctrl+C to stop.");

    // Wait for shutdown signal
    signal::ctrl_c().await?;
    info!("Shutdown signal received");

    // Graceful shutdown
    let _ = smtp_tx.send(()).await;
    let _ = api_tx.send(()).await;
    let _ = queue_tx.send(()).await;

    let _ = tokio::join!(smtp_handle, api_handle, queue_handle);
    info!("smta-rs stopped cleanly");

    Ok(())
}
