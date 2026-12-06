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

fn dashboard(app: &App) -> Result<Vec<String>> {
    let st = &app.stats;
    let c = app.db.counts(None, app.today())?;
    let name = st.bot_name.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let online = st.online.load(Ordering::Relaxed);
    let last_error = match &*st.last_error.lock().unwrap_or_else(|e| e.into_inner()) {
        Some((at, msg)) => {
            let msg: String = msg.chars().take(70).collect();
            format!("{} ({msg})", ago(Utc::now().timestamp() - at))
        }
        None => "-".into(),
    };
    let local = Utc::now().with_timezone(&app.s.tz);
    Ok(vec![
        format!(
            "GTD Framework {}{}",
            env!("CARGO_PKG_VERSION"),
            if name.is_empty() { String::new() } else { format!("  @{name}") }
        ),
        format!(
            "{}   up {}   errors {}",
            if online { "\x1b[32m● online\x1b[0m" } else { "\x1b[33m● connecting\x1b[0m" },
            uptime(st.started.elapsed()),
            st.errors.load(Ordering::Relaxed)
        ),
        String::new(),
        format!("users      {}", app.db.user_count()?),
        format!("inbox      {}", c.inbox),
        format!("next       {}", c.next),
        format!("due today  {}", c.due),
        format!("waiting    {}", c.waiting),
        format!("upcoming   {}", c.scheduled - c.due),
        format!("someday    {}", c.someday),
        String::new(),
        format!("backup     {}", backup_age(&app.db)),
        format!("last error {last_error}"),
        format!("updated    {}   Ctrl+C to stop", local.format("%H:%M:%S")),
    ])
}

/// Live status block, redrawn in place every `refresh_sec` while in a terminal.
pub async fn status_line(app: Arc<App>, mut shutdown: watch::Receiver<bool>) {
    let c = &app.s.cfg.console;
    if !c.status_line || !std::io::stdout().is_terminal() {
        return;
    }
    let every = Duration::from_secs(c.refresh_sec);
    let mut first = true;
    loop {
        let lines = dashboard(&app).unwrap_or_else(|e| vec![format!("GTD status error: {e}")]);
        {
            let mut out = std::io::stdout().lock();
            // First time: clear the screen. Then: go home, overwrite each line,
            // clear what is left below (e.g. log lines printed meanwhile).
            let _ = write!(out, "{}", if first { "\x1b[2J\x1b[H" } else { "\x1b[H" });
            for l in &lines {
                let _ = writeln!(out, "{l}\x1b[K");
            }
            let _ = write!(out, "\x1b[J");
            let _ = out.flush();
        }
        first = false;
        if sleep_or_stop(&mut shutdown, every).await {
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
