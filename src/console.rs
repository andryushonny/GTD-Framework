//! Terminal output: the live status line (`gtd run`) and the report (`gtd status`).

use std::io::{IsTerminal, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Result;
use chrono::Utc;
use tokio::sync::watch;

use crate::backup::{self, InstanceLock};
use crate::bot::{App, sleep_or_stop};
use crate::config::Settings;
use crate::db::{Counts, Db};

fn ago(secs: i64) -> String {
    match secs {
        s if s < 0 => "never".into(),
        s if s < 90 => format!("{s}s ago"),
        s if s < 5400 => format!("{}m ago", s / 60),
        s if s < 172_800 => format!("{}h ago", s / 3600),
        s => format!("{}d ago", s / 86_400),
    }
}

fn uptime(d: Duration) -> String {
    let s = d.as_secs();
    if s < 3600 {
        format!("{}m", s / 60)
    } else if s < 86_400 {
        format!("{}h{:02}m", s / 3600, s % 3600 / 60)
    } else {
        format!("{}d{:02}h", s / 86_400, s % 86_400 / 3600)
    }
}

fn lists(c: &Counts) -> String {
    format!(
        "inbox {} | next {} | due {} | waiting {} | upcoming {} | someday {}",
        c.inbox,
        c.next,
        c.due,
        c.waiting,
        c.scheduled - c.due,
        c.someday
    )
}

fn backup_age(db: &Db) -> String {
    let last = db.meta_get("backup_last").ok().flatten().and_then(|v| v.parse::<i64>().ok());
    last.map_or("never".into(), |t| ago(Utc::now().timestamp() - t))
}

/// Redraws one line in place every `refresh_sec` while running in a terminal.
pub async fn status_line(app: Arc<App>, mut shutdown: watch::Receiver<bool>) {
    let c = &app.s.cfg.console;
    if !c.status_line || !std::io::stdout().is_terminal() {
        return;
    }
    let every = Duration::from_secs(c.refresh_sec);
    loop {
        let line = (|| -> Result<String> {
            let counts = app.db.counts(None, app.today())?;
            let st = &app.stats;
            let online = st.online.load(Ordering::Relaxed);
            Ok(format!(
                "GTD {} up {} | users {} | {} | backup {} | errors {}",
                if online { "\x1b[32m● online\x1b[0m" } else { "\x1b[33m● connecting\x1b[0m" },
                uptime(st.started.elapsed()),
                app.db.user_count()?,
                lists(&counts),
                backup_age(&app.db),
                st.errors.load(Ordering::Relaxed),
            ))
        })()
        .unwrap_or_else(|e| format!("GTD status error: {e}"));
        {
            let mut out = std::io::stdout().lock();
            let _ = write!(out, "\r\x1b[2K{line}");
            let _ = out.flush();
        }
        if sleep_or_stop(&mut shutdown, every).await {
            println!();
            break;
        }
    }
}

fn size(p: &Path) -> String {
    match std::fs::metadata(p).map(|m| m.len()) {
        Ok(b) if b >= 1 << 20 => format!("{:.1} MB", b as f64 / f64::from(1 << 20)),
        Ok(b) => format!("{} KB", b.div_ceil(1024)),
        Err(_) => "-".into(),
    }
}

/// `gtd status`: works whether the bot is running or not.
pub fn report(s: &Settings, config_path: &Path) -> Result<()> {
    let p = &s.paths;
    println!("GTD Framework {}", env!("CARGO_PKG_VERSION"));
    println!("config    {}", config_path.display());
    println!("data      {}", p.data_dir.display());
    let running = InstanceLock::is_held(&p.lock);
    println!("bot       {}", if running { "running" } else { "stopped" });
    if !p.db.exists() {
        println!("database  none yet (it is created on first `gtd run`)");
        return Ok(());
    }
    let db = Db::open_readonly(&p.db)?;
    let today = Utc::now().with_timezone(&s.tz).date_naive();
    println!("database  {} (schema v{}, {})", p.db.display(), db.schema_version()?, size(&p.db));
    println!("users     {}", db.user_count()?);
    let c = db.counts(None, today)?;
    println!("lists     {}", lists(&c));
    println!("archive   done {} | trash {}", c.done, c.trash);
    for u in db.users()?.iter().take(20) {
        let uc = db.counts(Some(u.id), today)?;
        println!("  user {:<12} inbox {} next {} due {}", u.id, uc.inbox, uc.next, uc.due);
    }
    let files = backup::list(&p.backups)?;
    match files.first() {
        Some(f) => println!(
            "backups   {} files, latest {} ({}, {})",
            files.len(),
            f.file_name().unwrap_or_default().to_string_lossy(),
            size(f),
            backup_age(&db)
        ),
        None => println!("backups   none"),
    }
    println!("logs      {}", p.logs.display());
    Ok(())
}
