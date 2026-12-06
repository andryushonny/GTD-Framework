//! GTD Framework: a self-hosted Telegram bot for Getting Things Done.
//! One binary, one SQLite file. Copyright (C) 2026 Andrey Lyapeikov. AGPL-3.0-only.

mod backup;
mod bot;
mod config;
mod console;
mod db;
mod gtd;
mod logging;
mod scheduler;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use teloxide_core::prelude::*;
use tokio::sync::watch;

use crate::backup::InstanceLock;
use crate::config::Settings;
use crate::db::Db;

#[derive(Parser)]
#[command(name = "gtd", version, about = "Self-hosted Telegram bot for Getting Things Done")]
struct Cli {
    /// Path to config.yaml. The .env and data folder are resolved next to it.
    #[arg(short, long, global = true, default_value = "config.yaml")]
    config: PathBuf,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create config.yaml, .env and the data folder (never overwrites)
    Init,
    /// Run the bot (default). Ctrl+C stops it cleanly.
    Run,
    /// Show state: running or not, list sizes, last backup
    Status,
    /// Make a verified backup now (also works while the bot runs)
    Backup {
        /// Write to this file instead of the backups folder (for moving to a server)
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Replace the database with a backup file (stop the bot first)
    Restore { file: PathBuf },
    /// Validate config and database without starting the bot
    Check,
}

fn main() {
    let cli = Cli::parse();
    if let Err(e) = real_main(cli) {
        tracing::error!("{e:#}");
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

fn real_main(cli: Cli) -> Result<()> {
    match cli.cmd.unwrap_or(Cmd::Run) {
        Cmd::Init => init(&cli.config),
        Cmd::Run => {
            let s = Settings::load(&cli.config)?;
            s.paths.create_dirs()?;
            let _guard = logging::init(&s.cfg.logging, Some(&s.paths.logs))?;
            tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(run(s))
        }
        Cmd::Status => console::report(&Settings::load(&cli.config)?, &cli.config),
        Cmd::Backup { out } => {
            let s = Settings::load(&cli.config)?;
            if !s.paths.db.exists() {
                bail!("no database at {}", s.paths.db.display());
            }
            let db = Db::open(&s.paths.db, &s.cfg.storage.synchronous)?;
            let file = match out {
                Some(path) => {
                    backup::snapshot_to(&db, &path)?;
                    path
                }
                None => {
                    s.paths.create_dirs()?;
                    backup::run(&db, &s.paths, s.cfg.backup.keep_last, s.cfg.backup.keep_daily)?
                }
            };
            println!("backup written and verified: {}", file.display());
            Ok(())
        }
        Cmd::Restore { file } => {
            let s = Settings::load(&cli.config)?;
            s.paths.create_dirs()?;
            let saved = backup::restore(&s.paths, &file, &s.cfg.storage.synchronous)?;
            if let Some(p) = saved {
                println!("previous database saved to {}", p.display());
            }
            println!("restored from {}. Start the bot: gtd run", file.display());
            Ok(())
        }
        Cmd::Check => {
            let s = Settings::load(&cli.config)?;
            println!("config ok: {}", cli.config.display());
            match Settings::token() {
                Ok(_) => println!("token  ok (set)"),
                Err(e) => println!("token  MISSING: {e}"),
            }
            if s.paths.db.exists() {
                backup::verify(&s.paths.db)?;
                println!("database ok: {}", s.paths.db.display());
            } else {
                println!("database not created yet");
            }
            Ok(())
        }
    }
}

fn write_new(path: &Path, content: &str) -> Result<bool> {
    if path.exists() {
        return Ok(false);
    }
    std::fs::write(path, content).with_context(|| format!("cannot write {}", path.display()))?;
    Ok(true)
}

fn init(config_path: &Path) -> Result<()> {
    if let Some(dir) = config_path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let made = write_new(config_path, config::EXAMPLE_CONFIG)?;
    println!("{} {}", if made { "created" } else { "exists " }, config_path.display());
    let s = Settings::load(config_path)?;
    let env = s.paths.base_dir.join(".env");
    let made = write_new(&env, config::EXAMPLE_ENV)?;
    println!("{} {}", if made { "created" } else { "exists " }, env.display());
    s.paths.create_dirs()?;
    println!("ready   {}", s.paths.data_dir.display());
    if Settings::token().is_err() {
        println!("\nNext: put your token from @BotFather into {} and run `gtd run`.", env.display());
    }
    Ok(())
}

async fn run(s: Settings) -> Result<()> {
    let token = Settings::token()?;
    let _lock = InstanceLock::acquire(&s.paths.lock)?;
    let s = Arc::new(s);
    tracing::info!(version = env!("CARGO_PKG_VERSION"), data = %s.paths.data_dir.display(), "starting");

    let db = Arc::new(Db::open(&s.paths.db, &s.cfg.storage.synchronous)?);
    db.integrity_check().context(
        "database is damaged. Stop here and restore the latest file from backups/: gtd restore <file>",
    )?;
    if s.cfg.backup.on_startup {
        backup::run(&db, &s.paths, s.cfg.backup.keep_last, s.cfg.backup.keep_daily)?;
    }

    let (stop_tx, stop_rx) = watch::channel(false);
    tokio::spawn(async move {
        wait_for_signal().await;
        tracing::info!("stop requested");
        let _ = stop_tx.send(true);
    });

    let bot = bot::build_bot(&s, token)?;
    let stats = Arc::new(bot::Stats::new());
    let app = Arc::new(bot::App::new(bot.clone(), db.clone(), s.clone(), stats));

    // Check the token and drop any webhook (getUpdates is refused while one is set).
    let mut rx = stop_rx.clone();
    let mut wait = std::time::Duration::from_secs(1);
    loop {
        match bot.get_me().send().await {
            Ok(me) => {
                tracing::info!(bot = %me.username(), "connected to Telegram");
                if std::io::IsTerminal::is_terminal(&std::io::stdout()) {
                    println!("GTD bot @{} is running. Ctrl+C to stop.", me.username());
                }
                break;
            }
            Err(teloxide_core::RequestError::Api(teloxide_core::ApiError::InvalidToken)) => {
                bail!("Telegram rejected TELEGRAM_BOT_TOKEN. Get a valid one from @BotFather")
            }
            Err(e) => {
                tracing::warn!(error = %e, "cannot reach Telegram, retrying");
                if bot::sleep_or_stop(&mut rx, wait).await {
                    return Ok(());
                }
                wait = (wait * 2).min(std::time::Duration::from_secs(60));
            }
        }
    }
    if let Err(e) = bot.delete_webhook().send().await {
        tracing::warn!(error = %e, "deleteWebhook failed");
    }

    let sched = tokio::spawn(scheduler::run(app.clone(), stop_rx.clone()));
    let status = tokio::spawn(console::status_line(app.clone(), stop_rx.clone()));
    bot::poll(app.clone(), stop_rx).await;
    let _ = sched.await;
    let _ = status.await;

    if s.cfg.backup.on_shutdown
        && let Err(e) = backup::run(&db, &s.paths, s.cfg.backup.keep_last, s.cfg.backup.keep_daily)
    {
        tracing::error!(error = %format!("{e:#}"), "shutdown backup failed");
    }
    tracing::info!("stopped cleanly");
    Ok(())
}

async fn wait_for_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
