mod config;
mod dokploy;
mod model;
mod retention;
mod s3;
mod scheduler;
mod state;
mod sync;
mod timestamp;
mod tui;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Result};
use clap::Parser;

use crate::config::{Config, ENV_API_KEY, ENV_BASE_URL};
use crate::model::{LogLevel, Shared};
use crate::state::StateStore;
use crate::sync::Engine;

#[derive(Parser, Debug)]
#[command(
    name = "dokploy-backuper",
    version,
    about = "Mirror Dokploy database & volume backups from S3 to local storage"
)]
struct Cli {
    /// Path to config.toml or to a directory containing it (default: OS config dir / dokploy-backuper / config.toml).
    /// `state.json` is stored next to the config file.
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,

    /// Don't start the TUI; run the scheduler and print log lines to stdout
    #[arg(long)]
    headless: bool,

    /// Discover backup sources from Dokploy, print them, and exit
    #[arg(long)]
    discover: bool,

    /// Discover + sync all enabled sources once, then exit
    #[arg(long)]
    sync_once: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    let config_path = match cli.config {
        Some(p) => resolve_config_arg(p),
        None => Config::default_path()?,
    };
    let config = Config::load(&config_path)?;

    let state_path = Config::state_path(&config_path);
    let state = StateStore::load(state_path)?;

    let shared = Arc::new(Mutex::new(Shared {
        configured: config.server.is_configured(),
        ..Default::default()
    }));

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let engine = Engine::new(config_path.clone(), shared.clone(), tx, state);
    engine.reload_config();

    if cli.discover || cli.sync_once {
        if !config.server.is_configured() {
            bail!(
                "Dokploy is not configured in {} — set [server].base_url and api_key, or env {ENV_BASE_URL} / {ENV_API_KEY}",
                config_path.display()
            );
        }
        engine.discover().await;
        let (err, sources) = {
            let s = shared.lock().unwrap();
            (s.discovery_error.clone(), s.sources.clone())
        };
        if let Some(e) = err {
            bail!("discovery failed: {e}");
        }
        println!("Discovered {} backup source(s):", sources.len());
        for s in &sources {
            println!(
                "  [{}] {}  (key: {})  schedule: {}  enabled: {}",
                s.def.kind.tag(),
                s.def.label,
                s.def.key,
                s.schedule,
                s.enabled
            );
        }
        if cli.sync_once {
            engine.sync_all().await;
            tokio::time::sleep(Duration::from_millis(200)).await;
            let logs = shared.lock().unwrap().logs.clone();
            println!("\nLog:");
            for e in logs {
                println!(
                    "  {} {:<4} {}",
                    e.at.format("%Y-%m-%d %H:%M:%S UTC"),
                    e.level.tag(),
                    e.msg
                );
            }
            let failed = shared
                .lock()
                .unwrap()
                .sources
                .iter()
                .filter(|s| s.error.is_some())
                .count();
            if failed > 0 {
                bail!("{failed} source(s) failed to sync");
            }
        } else {
            println!("\nLog:");
            for e in shared.lock().unwrap().logs.clone() {
                println!(
                    "  {} {:<4} {}",
                    e.at.format("%Y-%m-%d %H:%M:%S UTC"),
                    e.level.tag(),
                    e.msg
                );
            }
        }
        return Ok(());
    }

    if cli.headless {
        let _log_task = tokio::spawn(print_logs(shared.clone()));
        engine.log(
            LogLevel::Info,
            format!("headless mode started (config: {})", config_path.display()),
        );
        scheduler::spawn(engine);
        let _ = tokio::signal::ctrl_c().await;
        return Ok(());
    }

    engine.log(
        LogLevel::Info,
        format!(
            "dokploy-backuper started (config: {})",
            config_path.display()
        ),
    );
    if !config.storage.root.trim().is_empty() {
        engine.refresh_all_local();
    }
    scheduler::spawn(engine.clone());

    let tui_result = tokio::task::spawn_blocking(move || {
        tui::run(engine, shared, config_path, config, rx)
    })
    .await;

    match tui_result {
        Ok(res) => res,
        Err(e) => Err(anyhow::anyhow!("TUI task failed: {e}")),
    }
}

/// If `--config` points to a directory (existing dir or a trailing separator),
/// use `config.toml` inside it.
fn resolve_config_arg(p: PathBuf) -> PathBuf {
    let raw = p.to_string_lossy();
    let ends_sep = raw.ends_with('/') || raw.ends_with('\\');
    if p.is_dir() || ends_sep {
        p.join("config.toml")
    } else {
        p
    }
}

/// Prints new log entries to stdout (used by --headless / --discover / --sync-once).
async fn print_logs(shared: Arc<Mutex<Shared>>) {
    let mut printed = 0usize;
    let mut first = true;
    loop {
        let logs = shared.lock().unwrap().logs.clone();
        if first {
            // Only print entries emitted after startup.
            printed = logs.len();
            first = false;
        }
        if logs.len() < printed {
            printed = 0;
        }
        for e in logs.iter().skip(printed) {
            println!(
                "{} {:<4} {}",
                e.at.format("%Y-%m-%d %H:%M:%S"),
                e.level.tag(),
                e.msg
            );
        }
        printed = logs.len();
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}
