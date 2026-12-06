//! Time-based jobs: morning digest, weekly review prompt, backups, purge.
//! Each job records its last run in the database, so restarts never repeat it.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use chrono::{Datelike, NaiveTime, Utc};
use teloxide_core::prelude::*;
use teloxide_core::types::InputFile;
use tokio::sync::watch;

use crate::backup;
use crate::bot::{App, sleep_or_stop, ui};
use crate::config::SendBackups;

const TICK: Duration = Duration::from_secs(30);
/// A daily job fires only within this window after its time (no 23:00 "good morning").
const WINDOW_MIN: i64 = 180;
/// Pause between messages to many users (Telegram allows ~30/s).
const FANOUT_PAUSE: Duration = Duration::from_millis(50);

pub async fn run(app: Arc<App>, mut shutdown: watch::Receiver<bool>) {
    loop {
        if let Err(e) = tick(&app).await {
            app.stats.errors.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            tracing::error!(error = %format!("{e:#}"), "scheduler job failed");
        }
        if sleep_or_stop(&mut shutdown, TICK).await {
            break;
        }
    }
}

fn due_now(at: Option<NaiveTime>, now: NaiveTime) -> bool {
    at.is_some_and(|t| {
        let mins = (now - t).num_minutes();
        (0..WINDOW_MIN).contains(&mins)
    })
}

/// Runs `key` at most once per `period` value (e.g. per date). Marks first:
/// after a crash a user may miss one digest but is never spammed twice.
fn claim(app: &App, key: &str, period: &str) -> Result<bool> {
    if app.db.meta_get(key)?.as_deref() == Some(period) {
        return Ok(false);
    }
    app.db.meta_set(key, period)?;
    Ok(true)
}

async fn tick(app: &App) -> Result<()> {
    let local = Utc::now().with_timezone(&app.s.tz);
    let today = local.date_naive();
    let time = local.time();
    let day = today.to_string();
    let gtd = &app.s.cfg.gtd;

    if due_now(app.s.digest_at, time) && claim(app, "digest_day", &day)? {
        digest(app).await?;
    }
    if today.weekday() == app.s.review_day
        && due_now(app.s.review_at, time)
        && claim(app, "review_day", &day)?
    {
        review_prompt(app).await?;
    }

    // Backups.
    let b = &app.s.cfg.backup;
    if b.interval_hours > 0 {
        let last: i64 = app.db.meta_get("backup_last")?.and_then(|v| v.parse().ok()).unwrap_or(0);
        if Utc::now().timestamp() - last >= i64::from(b.interval_hours) * 3600 {
            backup::run(&app.db, &app.s.paths, b.keep_last, b.keep_daily)?;
        }
    }
    let period = match app.s.send_backups {
        SendBackups::Off => None,
        SendBackups::Daily => Some(day.clone()),
        SendBackups::Weekly => Some(format!("{}-W{:02}", today.iso_week().year(), today.iso_week().week())),
    };
    if let Some(p) = period
        && !app.s.cfg.bot.admin_user_ids.is_empty()
        && claim(app, "backup_sent", &p)?
    {
        send_backup_to_admins(app).await?;
    }

    // Purge old trash once a day.
    if claim(app, "purge_day", &day)? {
        let now = Utc::now().timestamp();
        let trash_before = now - i64::from(gtd.trash_retention_days) * 86_400;
        let done_before =
            (gtd.done_retention_days > 0).then(|| now - i64::from(gtd.done_retention_days) * 86_400);
        let n = app.db.purge(trash_before, done_before)?;
        if n > 0 {
            tracing::info!(removed = n, "purged old trash/done items");
        }
    }
    Ok(())
}

async fn digest(app: &App) -> Result<()> {
    let today = app.today();
    let now = Utc::now().timestamp();
    let follow = i64::from(app.s.cfg.gtd.waiting_followup_days);
    let mut sent = 0;
    for u in app.db.users()? {
        let c = app.db.counts(Some(u.id), today)?;
        let stale = if follow > 0 { app.db.stale_waiting(u.id, now - follow * 86_400)? } else { vec![] };
        if c.due + c.next + c.inbox == 0 && stale.is_empty() {
            continue;
        }
        let mut head = String::from("☀️ <b>Good morning!</b>\n");
        if c.inbox > 0 {
            head.push_str(&format!("📥 {} in Inbox to sort.\n", c.inbox));
        }
        if !stale.is_empty() {
            head.push_str(&format!("⏳ Waiting over {follow} days. Follow up?\n"));
            for it in &stale {
                head.push_str(&format!("• {}\n", ui::esc(&it.text)));
            }
        }
        head.push('\n');
        let screen = ui::now_list(&app.db, u.id, app.s.cfg.gtd.now_list_limit, today, &head)?;
        app.send_screen(u.chat_id, screen).await;
        sent += 1;
        tokio::time::sleep(FANOUT_PAUSE).await;
    }
    tracing::info!(users = sent, "morning digest sent");
    Ok(())
}

async fn review_prompt(app: &App) -> Result<()> {
    let today = app.today();
    let mut sent = 0;
    for u in app.db.users()? {
        let c = app.db.counts(Some(u.id), today)?;
        if c.inbox + c.next + c.waiting + c.someday + c.scheduled == 0 {
            continue;
        }
        app.send_screen(u.chat_id, ui::review_intro()).await;
        sent += 1;
        tokio::time::sleep(FANOUT_PAUSE).await;
    }
    tracing::info!(users = sent, "weekly review prompt sent");
    Ok(())
}

async fn send_backup_to_admins(app: &App) -> Result<()> {
    let b = &app.s.cfg.backup;
    // Reuse a snapshot made in the last hour (e.g. the startup one).
    let last: i64 = app.db.meta_get("backup_last")?.and_then(|v| v.parse().ok()).unwrap_or(0);
    let recent = backup::list(&app.s.paths.backups)?
        .into_iter()
        .find(|p| !p.to_string_lossy().contains("pre-restore"))
        .filter(|_| Utc::now().timestamp() - last < 3600);
    let file = match recent {
        Some(f) => f,
        None => backup::run(&app.db, &app.s.paths, b.keep_last, b.keep_daily)?,
    };
    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let size = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
    for admin in &app.s.cfg.bot.admin_user_ids {
        let res = app
            .bot
            .send_document(ChatId(*admin), InputFile::file(file.clone()))
            .caption(format!("🗄 GTD backup {name} ({} KB). Restore: gtd restore <file>", size / 1024))
            .send()
            .await;
        match res {
            Ok(_) => tracing::info!(admin, file = %name, "backup sent to admin"),
            Err(e) => {
                tracing::warn!(admin, error = %e, "cannot send backup to admin (did they /start the bot?)")
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window() {
        let t = |s| NaiveTime::parse_from_str(s, "%H:%M").unwrap();
        assert!(due_now(Some(t("08:30")), t("08:30")));
        assert!(due_now(Some(t("08:30")), t("11:00")));
        assert!(!due_now(Some(t("08:30")), t("08:29")));
        assert!(!due_now(Some(t("08:30")), t("23:00")));
        assert!(!due_now(None, t("08:30")));
    }
}
