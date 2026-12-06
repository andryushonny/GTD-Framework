//! Telegram side: own long-polling loop, message and button handling.

pub mod ui;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use chrono::{NaiveDate, Utc};
use teloxide_core::prelude::*;
use teloxide_core::types::{
    AllowedUpdate, CallbackQuery, Message, MessageId, ParseMode, ReplyMarkup, Update, UpdateKind,
};
use teloxide_core::{ApiError, RequestError};
use tokio::sync::watch;

use crate::config::Settings;
use crate::db::{Capture, Completed, Db};
use crate::gtd::{self, Recur, Status};
use crate::logging::redact;
use ui::Screen;

/// Live numbers for the console status line.
pub struct Stats {
    pub started: Instant,
    pub bot_name: Mutex<String>,
    pub last_error: Mutex<Option<(i64, String)>>,
    pub online: AtomicBool,
    pub errors: AtomicU64,
    pub updates: AtomicU64,
    pub last_ok: AtomicI64,
}

impl Stats {
    /// Counts an error and keeps its text for the console.
    pub fn error(&self, msg: impl Into<String>) {
        self.errors.fetch_add(1, Ordering::Relaxed);
        *self.last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some((now_ts(), msg.into()));
    }

    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            bot_name: Mutex::new(String::new()),
            last_error: Mutex::new(None),
            online: AtomicBool::new(false),
            errors: AtomicU64::new(0),
            updates: AtomicU64::new(0),
            last_ok: AtomicI64::new(0),
        }
    }
}

pub struct App {
    pub bot: Bot,
    pub db: Arc<Db>,
    pub s: Arc<Settings>,
    pub stats: Arc<Stats>,
    rate: Mutex<HashMap<i64, (i64, u32)>>,
}

pub fn build_bot(s: &Settings, token: String) -> Result<Bot> {
    let mut cb = teloxide_core::net::default_reqwest_settings()
        .timeout(Duration::from_secs(u64::from(s.cfg.bot.poll_timeout_sec) + 20));
    if let Some(p) = &s.cfg.network.proxy {
        cb = cb.proxy(reqwest::Proxy::all(p)?);
    }
    let mut bot = Bot::with_client(token, cb.build().context("cannot build HTTP client")?);
    if let Some(u) = &s.cfg.network.api_url {
        bot = bot.set_api_url(reqwest::Url::parse(u)?);
    }
    Ok(bot)
}

fn now_ts() -> i64 {
    Utc::now().timestamp()
}

impl App {
    pub fn new(bot: Bot, db: Arc<Db>, s: Arc<Settings>, stats: Arc<Stats>) -> Self {
        Self { bot, db, s, stats, rate: Mutex::new(HashMap::new()) }
    }

    pub fn today(&self) -> NaiveDate {
        Utc::now().with_timezone(&self.s.tz).date_naive()
    }

    fn allow(&self, user: i64) -> bool {
        let limit = self.s.cfg.limits.max_msgs_per_minute;
        if limit == 0 {
            return true;
        }
        let minute = now_ts() / 60;
        let mut m = self.rate.lock().unwrap_or_else(|e| e.into_inner());
        if m.len() > 10_000 {
            m.retain(|_, (min, _)| *min == minute);
        }
        let e = m.entry(user).or_insert((minute, 0));
        if e.0 != minute {
            *e = (minute, 0);
        }
        e.1 += 1;
        e.1 <= limit
    }

    // ---------- Telegram calls: failures are logged, never fatal ----------

    pub async fn send(&self, chat: i64, text: String, markup: Option<ReplyMarkup>) {
        let menu = matches!(markup, Some(ReplyMarkup::Keyboard(_)));
        let mut req = self.bot.send_message(ChatId(chat), text).parse_mode(ParseMode::Html);
        if let Some(m) = markup {
            req = req.reply_markup(m);
        }
        match req.send().await {
            Ok(m) => self.track(chat, m.id, menu).await,
            Err(e) => log_send_error(chat, &e),
        }
    }

    /// Remembers a chat message and deletes the ones beyond the last
    /// `keep_chat_messages`, so the chat always stays short.
    async fn track(&self, chat: i64, msg: MessageId, menu: bool) {
        let keep = self.s.cfg.gtd.keep_chat_messages;
        if keep == 0 {
            return;
        }
        let old = match self
            .db
            .log_msg(chat, i64::from(msg.0), menu, now_ts())
            .and_then(|_| self.db.old_msgs(chat, keep))
        {
            Ok(old) => old,
            Err(e) => {
                tracing::warn!(error = %e, "chat log failed");
                return;
            }
        };
        if old.is_empty() {
            return;
        }
        let ids: Vec<MessageId> = old.iter().map(|id| MessageId(*id as i32)).collect();
        // Best effort: messages older than 48 h cannot be deleted; forget them anyway.
        if let Err(e) = self.bot.delete_messages(ChatId(chat), ids).send().await {
            tracing::debug!(chat, error = %e, "deleteMessages failed");
        }
        if let Err(e) = self.db.forget_msgs(chat, &old) {
            tracing::warn!(error = %e, "chat log cleanup failed");
        }
    }

    pub async fn send_screen(&self, chat: i64, (text, kb): Screen) {
        let markup = (!kb.inline_keyboard.is_empty()).then_some(ReplyMarkup::InlineKeyboard(kb));
        self.send(chat, text, markup).await;
    }

    async fn send_with_menu(&self, chat: i64, text: String) {
        self.send(chat, text, Some(ReplyMarkup::Keyboard(ui::main_keyboard()))).await;
    }

    /// Replaces a message in place (cards flip without spamming the chat).
    async fn edit(&self, chat: i64, msg: MessageId, (text, kb): Screen) {
        let req = self
            .bot
            .edit_message_text(ChatId(chat), msg, text.clone())
            .parse_mode(ParseMode::Html)
            .reply_markup(kb.clone());
        match req.send().await {
            Ok(_) | Err(RequestError::Api(ApiError::MessageNotModified)) => {}
            Err(RequestError::Api(ApiError::MessageCantBeEdited | ApiError::MessageToEditNotFound)) => {
                self.send_screen(chat, (text, kb)).await;
            }
            Err(e) => log_send_error(chat, &e),
        }
    }

    // ---------- Updates ----------

    /// Handles one update. `next_offset` must be stored only if this returns Ok.
    /// Err = storage problem: the poll loop retries the same update.
    async fn handle(&self, upd: &Update, next_offset: i64) -> Result<()> {
        match &upd.kind {
            UpdateKind::Message(m) => self.on_message(m, next_offset).await,
            UpdateKind::CallbackQuery(q) => self.on_callback(q).await,
            _ => Ok(()),
        }
    }

    async fn on_message(&self, m: &Message, next_offset: i64) -> Result<()> {
        if !m.chat.is_private() {
            return Ok(());
        }
        let Some(from) = m.from.as_ref() else { return Ok(()) };
        if from.is_bot {
            return Ok(());
        }
        let user = from.id.0 as i64;
        let chat = m.chat.id.0;
        let name = from.full_name();
        self.track(chat, m.id, false).await;
        let now = now_ts();
        let limits = &self.s.cfg.limits;

        let Some(text) = m.text().or(m.caption()).map(str::trim).filter(|t| !t.is_empty()) else {
            self.send(chat, "Only text is saved for now. Send it as a message.".into(), None).await;
            return Ok(());
        };

        if !self.db.user_exists(user)? {
            if limits.max_users > 0 && self.db.user_count()? >= i64::from(limits.max_users) {
                tracing::warn!(user, "max_users reached, new user refused");
                self.send(chat, "Sorry, this bot is full. Run your own: it is open source.".into(), None)
                    .await;
                return Ok(());
            }
            tracing::info!(user, "new user");
        }

        match text {
            "/start" | "/help" => {
                self.db.touch_user(user, chat, &name, now)?;
                self.send_with_menu(chat, ui::WELCOME.into()).await;
                return Ok(());
            }
            t if t.starts_with(ui::BTN_INBOX) => {
                self.db.touch_user(user, chat, &name, now)?;
                let s = ui::inbox(&self.db, user, false, self.today(), now)?;
                self.send_screen(chat, s).await;
                return Ok(());
            }
            t if t.starts_with(ui::BTN_NOW) => {
                self.db.touch_user(user, chat, &name, now)?;
                let s = ui::now_list(&self.db, user, self.s.cfg.gtd.now_list_limit, self.today(), "")?;
                self.send_screen(chat, s).await;
                return Ok(());
            }
            t if t.starts_with(ui::BTN_REVIEW) => {
                self.db.touch_user(user, chat, &name, now)?;
                self.send_screen(chat, ui::review_intro()).await;
                return Ok(());
            }
            _ => {}
        }

        // ---- Capture ----
        if !self.allow(user) {
            tracing::warn!(user, "rate limit hit");
            self.send(
                chat,
                "⚠️ Too fast. This message was NOT saved, send it again in a minute.".into(),
                None,
            )
            .await;
            return Ok(());
        }
        let len = text.chars().count();
        if len > limits.max_text_len {
            self.send(
                chat,
                format!(
                    "⚠️ Too long ({len} chars, max {}). NOT saved. Split it into parts.",
                    limits.max_text_len
                ),
                None,
            )
            .await;
            return Ok(());
        }
        if self.db.open_item_count(user)? >= i64::from(limits.max_items_per_user) {
            self.send(
                chat,
                "⚠️ Your lists are full. NOT saved. Finish or delete something first.".into(),
                None,
            )
            .await;
            return Ok(());
        }
        // Saved in the same transaction as the Telegram offset: never lost, never doubled.
        let res = self.db.capture((user, chat, &name), text, i64::from(m.id.0), now, next_offset)?;
        match res {
            Capture::Saved(id) => tracing::info!(user, item = id, text = %redact(text), "captured"),
            Capture::Duplicate(id) => tracing::info!(user, item = id, "re-delivered message, already saved"),
        }
        self.send_with_menu(chat, "✓ Saved to Inbox".into()).await;
        Ok(())
    }

    async fn on_callback(&self, q: &CallbackQuery) -> Result<()> {
        let user = q.from.id.0 as i64;
        let target = q.message.as_ref().map(|m| (m.chat().id.0, m.id()));
        let toast = match (q.data.as_deref().and_then(ui::parse_cb), target) {
            (Some(cb), Some((chat, msg))) => self.on_button(user, chat, msg, &cb).await?,
            _ => None,
        };
        let mut ans = self.bot.answer_callback_query(q.id.clone());
        if let Some(t) = toast {
            ans = ans.text(t);
        }
        if let Err(e) = ans.send().await {
            tracing::debug!(error = %e, "answerCallbackQuery failed");
        }
        Ok(())
    }

    /// What to show after an action, depending on where the user is.
    fn after(&self, user: i64, ctx: char, id: i64) -> Result<Screen> {
        let (today, now) = (self.today(), now_ts());
        match ctx {
            'i' => ui::inbox(&self.db, user, false, today, now),
            'n' => ui::now_list(&self.db, user, self.s.cfg.gtd.now_list_limit, today, ""),
            c => ui::review(&self.db, user, c, id, today, now),
        }
    }

    async fn on_button(
        &self,
        user: i64,
        chat: i64,
        msg: MessageId,
        cb: &ui::Cb<'_>,
    ) -> Result<Option<String>> {
        let (today, now) = (self.today(), now_ts());
        let ctx = cb.ctx;
        if !matches!(ctx, 'i' | 'I' | 'n' | 'N' | 'W' | 'S' | 'U' | 'R') {
            return Ok(None);
        }

        // Screens that are not about one item.
        match (ctx, cb.act) {
            ('R', "G") => {
                self.edit(chat, msg, ui::review(&self.db, user, 'I', 0, today, now)?).await;
                return Ok(None);
            }
            ('n', "L") => {
                self.edit(chat, msg, self.after(user, 'n', 0)?).await;
                return Ok(None);
            }
            (_, "K") => {
                self.edit(chat, msg, ui::review(&self.db, user, ctx, cb.id, today, now)?).await;
                return Ok(None);
            }
            (_, "X") => {
                let s = match ui::next_step(ctx) {
                    Some(n) => ui::review(&self.db, user, n, 0, today, now)?,
                    None => ui::review(&self.db, user, ctx, i64::MAX, today, now)?,
                };
                self.edit(chat, msg, s).await;
                return Ok(None);
            }
            _ => {}
        }

        let Some(item) = self.db.item(user, cb.id)? else {
            self.edit(chat, msg, self.after(user, ctx, cb.id)?).await;
            return Ok(Some("Already gone".into()));
        };
        let id = item.id;
        let mut toast = None;
        let moved = |status: Status| -> Result<Option<String>> {
            self.db.move_to(user, id, status, now)?;
            tracing::info!(user, item = id, to = status.as_str(), "moved");
            Ok(Some(format!("→ {}", status.title())))
        };

        match cb.act {
            // Pure navigation: show a sub-screen for this item.
            "O" => {
                self.edit(chat, msg, ui::now_item(&item, today, now)).await;
                return Ok(None);
            }
            "B" => {
                let s = match ctx {
                    'n' => ui::now_item(&item, today, now),
                    'i' | 'I' => self.after(user, ctx, 0)?,
                    c => ui::review(&self.db, user, c, id - 1, today, now)?,
                };
                self.edit(chat, msg, s).await;
                return Ok(None);
            }
            "t" => {
                self.edit(chat, msg, ui::date_picker(ctx, &item, today)).await;
                return Ok(None);
            }
            "C" => {
                let month = cb
                    .args
                    .first()
                    .and_then(|m| gtd::parse_date_code(&format!("{m}01")))
                    .filter(|m| *m >= gtd::prev_month(today) && *m < today + chrono::Duration::days(3660))
                    .unwrap_or(today);
                self.edit(chat, msg, ui::calendar(ctx, &item, month.max(today), today)).await;
                return Ok(None);
            }
            "D" => {
                if let Some(day) = cb.args.first().and_then(|d| gtd::parse_date_code(d)) {
                    self.edit(chat, msg, ui::repeat_picker(ctx, &item, day, today)).await;
                }
                return Ok(None);
            }

            // Actions that change the item, then go on.
            "R" => {
                let day = cb.args.first().and_then(|d| gtd::parse_date_code(d));
                let recur = cb.args.get(1).and_then(|r| Recur::parse(r));
                if let Some(day) = day {
                    self.db.schedule(user, id, day, recur, now)?;
                    tracing::info!(user, item = id, due = %day, recur = recur.map(Recur::as_str), "scheduled");
                    toast = Some(format!("📅 {}", gtd::rel_date(day, today)));
                }
            }
            "d" => {
                toast = match self.db.complete(user, id, today, now)? {
                    Some(Completed::Rescheduled(next)) => {
                        tracing::info!(user, item = id, next = %next, "done, repeats");
                        Some(format!("✅ Done. Next: {}", gtd::rel_date(next, today)))
                    }
                    _ => {
                        tracing::info!(user, item = id, "done");
                        Some("✅ Done".into())
                    }
                };
            }
            "n" => toast = moved(Status::Next)?,
            "w" => toast = moved(Status::Waiting)?,
            "s" => toast = moved(Status::Someday)?,
            "x" => {
                moved(Status::Trash)?;
                toast = Some("🗑 Deleted".into());
            }
            "k" => toast = Some("👍".into()),
            _ => return Ok(None),
        }
        self.edit(chat, msg, self.after(user, ctx, id)?).await;
        Ok(toast)
    }
}

fn log_send_error(chat: i64, e: &RequestError) {
    match e {
        RequestError::Api(ApiError::BotBlocked | ApiError::UserDeactivated) => {
            tracing::info!(chat, "user blocked the bot")
        }
        _ => tracing::warn!(chat, error = %e, "telegram send failed"),
    }
}

/// Long-polling loop. The offset lives in SQLite and moves only after an update
/// is fully handled (for text messages: in the same transaction as the save).
pub async fn poll(app: Arc<App>, mut shutdown: watch::Receiver<bool>) {
    let max_backoff = Duration::from_secs(app.s.cfg.network.retry_backoff_max_sec.max(1));
    let mut backoff = Duration::from_secs(1);
    let mut failing: (i64, u32) = (-1, 0);
    let timeout = app.s.cfg.bot.poll_timeout_sec;

    loop {
        if *shutdown.borrow() {
            break;
        }
        let offset = match app.db.offset() {
            Ok(o) => o,
            Err(e) => {
                tracing::error!(error = %e, "cannot read offset from database");
                app.stats.error(format!("database: {e}"));
                if sleep_or_stop(&mut shutdown, backoff).await {
                    break;
                }
                backoff = (backoff * 2).min(max_backoff);
                continue;
            }
        };
        let req = app
            .bot
            .get_updates()
            .offset(i32::try_from(offset).unwrap_or(i32::MAX))
            .timeout(timeout)
            .allowed_updates(vec![AllowedUpdate::Message, AllowedUpdate::CallbackQuery]);
        let res = tokio::select! {
            r = req.send() => r,
            _ = shutdown.changed() => break,
        };
        let updates = match res {
            Ok(u) => {
                app.stats.online.store(true, Ordering::Relaxed);
                app.stats.last_ok.store(now_ts(), Ordering::Relaxed);
                backoff = Duration::from_secs(1);
                u
            }
            Err(e) => {
                app.stats.online.store(false, Ordering::Relaxed);
                app.stats.error(format!("telegram: {e}"));
                match &e {
                    RequestError::Api(ApiError::TerminatedByOtherGetUpdates) => tracing::error!(
                        "another program is polling this bot token. Stop the other copy (only one may run)"
                    ),
                    RequestError::Api(ApiError::InvalidToken) => {
                        tracing::error!("Telegram rejected the bot token; check TELEGRAM_BOT_TOKEN")
                    }
                    _ => tracing::warn!(error = %e, retry_in = ?backoff, "getUpdates failed"),
                }
                if sleep_or_stop(&mut shutdown, backoff).await {
                    break;
                }
                backoff = (backoff * 2).min(max_backoff);
                continue;
            }
        };

        for u in updates {
            let id = i64::from(u.id.0);
            let next = id + 1;
            app.stats.updates.fetch_add(1, Ordering::Relaxed);
            match app.handle(&u, next).await {
                Ok(()) => {
                    failing = (-1, 0);
                    if let Err(e) = app.db.set_offset(next) {
                        tracing::error!(error = %e, "cannot store offset");
                        app.stats.error(format!("database: {e}"));
                        break;
                    }
                }
                Err(e) => {
                    app.stats.error(format!("{e:#}"));
                    failing = if failing.0 == id { (id, failing.1 + 1) } else { (id, 1) };
                    if failing.1 >= 5 {
                        tracing::error!(update = id, error = %format!("{e:#}"), "update failed 5 times, skipping it");
                        let _ = app.db.set_offset(next);
                    } else {
                        tracing::error!(update = id, attempt = failing.1, error = %format!("{e:#}"), "update failed, will retry");
                        if sleep_or_stop(&mut shutdown, Duration::from_secs(2)).await {
                            return;
                        }
                    }
                    break; // re-fetch from the stored offset
                }
            }
        }
    }
    tracing::info!("polling stopped");
}

/// Sleeps; returns true if shutdown was requested meanwhile.
pub async fn sleep_or_stop(shutdown: &mut watch::Receiver<bool>, d: Duration) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(d) => *shutdown.borrow(),
        _ = shutdown.changed() => true,
    }
}
