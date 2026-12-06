//! SQLite storage. One connection, all access serialised through a mutex:
//! queries take microseconds, and a single writer can never deadlock itself.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use anyhow::{Context, Result, bail};
use chrono::NaiveDate;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params};

use crate::gtd::{self, Recur, Status};

/// Schema migrations. Index + 1 = schema version (PRAGMA user_version).
/// Never edit an applied migration: append a new one.
const MIGRATIONS: &[&str] = &[
    r#"
CREATE TABLE users (
    id          INTEGER PRIMARY KEY,           -- Telegram user id
    chat_id     INTEGER NOT NULL,              -- private chat id
    name        TEXT    NOT NULL DEFAULT '',
    created_at  INTEGER NOT NULL,              -- unix seconds
    last_seen   INTEGER NOT NULL
);
CREATE TABLE items (
    id          INTEGER PRIMARY KEY,
    user_id     INTEGER NOT NULL REFERENCES users(id),
    text        TEXT    NOT NULL,
    status      TEXT    NOT NULL CHECK (status IN
                  ('inbox','next','waiting','scheduled','someday','done','trash')),
    due         TEXT,                          -- YYYY-MM-DD, local date
    recur       TEXT    CHECK (recur IN ('daily','weekly','monthly')),
    tg_msg_id   INTEGER,                       -- source message, for de-duplication
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL,
    status_at   INTEGER NOT NULL               -- when it entered the current list
);
CREATE UNIQUE INDEX items_source ON items(user_id, tg_msg_id) WHERE tg_msg_id IS NOT NULL;
CREATE INDEX items_list ON items(user_id, status, id);
CREATE TABLE done_log (
    id          INTEGER PRIMARY KEY,
    item_id     INTEGER NOT NULL,
    user_id     INTEGER NOT NULL,
    due         TEXT,
    done_at     INTEGER NOT NULL
);
CREATE TABLE meta (
    key         TEXT PRIMARY KEY,
    value       TEXT NOT NULL
);
"#,
    r#"
-- Messages visible in each chat, so old ones can be deleted (keeps the chat clean).
CREATE TABLE chat_log (
    chat_id     INTEGER NOT NULL,
    msg_id      INTEGER NOT NULL,
    menu        INTEGER NOT NULL DEFAULT 0,    -- carries the bottom menu keyboard
    at          INTEGER NOT NULL,
    PRIMARY KEY (chat_id, msg_id)
);
"#,
];

pub const SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;

#[derive(Debug, Clone)]
pub struct Item {
    pub id: i64,
    pub text: String,
    pub status: Status,
    pub due: Option<NaiveDate>,
    pub recur: Option<Recur>,
    pub status_at: i64,
}

const ITEM_COLS: &str = "id, text, status, due, recur, status_at";

fn item_from_row(r: &Row) -> rusqlite::Result<Item> {
    let status: String = r.get(2)?;
    let due: Option<String> = r.get(3)?;
    let recur: Option<String> = r.get(4)?;
    Ok(Item {
        id: r.get(0)?,
        text: r.get(1)?,
        status: Status::parse(&status).unwrap_or(Status::Inbox),
        due: due.as_deref().and_then(gtd::parse_date),
        recur: recur.as_deref().and_then(Recur::parse),
        status_at: r.get(5)?,
    })
}

#[derive(Debug, Clone, Copy)]
pub struct User {
    pub id: i64,
    pub chat_id: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Capture {
    Saved(i64),
    /// Telegram re-delivered a message we already stored.
    Duplicate(i64),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Completed {
    Done,
    /// Repeating item: moved to its next date.
    Rescheduled(NaiveDate),
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Counts {
    pub inbox: i64,
    pub next: i64,
    pub waiting: i64,
    pub scheduled: i64,
    pub due: i64,
    pub someday: i64,
    pub done: i64,
    pub trash: i64,
}

pub struct Db {
    conn: Mutex<Connection>,
}

impl Db {
    /// Opens (creating if needed) and migrates the database.
    pub fn open(path: &Path, synchronous: &str) -> Result<Self> {
        let conn = Connection::open(path).with_context(|| format!("cannot open {}", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        let mode: String = conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            bail!("cannot enable WAL journal (got {mode}); is the folder on a network drive?");
        }
        let sync = synchronous.to_ascii_uppercase();
        conn.execute_batch(&format!("PRAGMA synchronous={sync}; PRAGMA foreign_keys=ON;"))?;
        let db = Self { conn: Mutex::new(conn) };
        db.migrate()?;
        Ok(db)
    }

    /// Read-only access for `gtd status` while the bot runs (WAL allows it).
    pub fn open_readonly(path: &Path) -> Result<Self> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| format!("cannot open {}", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        // A panic elsewhere must not take storage down: SQLite state is still valid.
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn migrate(&self) -> Result<()> {
        let mut c = self.lock();
        let current: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if current > SCHEMA_VERSION {
            bail!("database schema v{current} is newer than this gtd (v{SCHEMA_VERSION}); update the binary");
        }
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(current as usize) {
            let v = i as i64 + 1;
            let tx = c.transaction()?;
            tx.execute_batch(sql).with_context(|| format!("migration v{v} failed"))?;
            tx.pragma_update(None, "user_version", v)?;
            tx.commit()?;
            tracing::info!(version = v, "database migrated");
        }
        Ok(())
    }

    pub fn schema_version(&self) -> Result<i64> {
        Ok(self.lock().query_row("PRAGMA user_version", [], |r| r.get(0))?)
    }

    pub fn integrity_check(&self) -> Result<()> {
        let res: String = self.lock().query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        if res != "ok" {
            bail!("integrity_check failed: {res}");
        }
        Ok(())
    }

    /// Consistent snapshot of the live database into a new file.
    pub fn vacuum_into(&self, dest: &Path) -> Result<()> {
        let dest = dest.to_str().context("backup path is not valid UTF-8")?;
        self.lock().execute("VACUUM INTO ?1", [dest])?;
        Ok(())
    }

    // ---- meta ----

    pub fn meta_get(&self, key: &str) -> Result<Option<String>> {
        Ok(self.lock().query_row("SELECT value FROM meta WHERE key=?1", [key], |r| r.get(0)).optional()?)
    }

    pub fn meta_set(&self, key: &str, value: &str) -> Result<()> {
        self.lock().execute(
            "INSERT INTO meta(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// Next Telegram update id to ask for. Stored, so a restart resumes exactly.
    pub fn offset(&self) -> Result<i64> {
        Ok(self.meta_get("tg_offset")?.and_then(|v| v.parse().ok()).unwrap_or(0))
    }

    pub fn set_offset(&self, offset: i64) -> Result<()> {
        self.meta_set("tg_offset", &offset.to_string())
    }

    // ---- chat cleanup ----

    pub fn log_msg(&self, chat_id: i64, msg_id: i64, menu: bool, now: i64) -> Result<()> {
        self.lock().execute(
            "INSERT INTO chat_log(chat_id,msg_id,menu,at) VALUES(?1,?2,?3,?4) ON CONFLICT DO NOTHING",
            params![chat_id, msg_id, menu, now],
        )?;
        Ok(())
    }

    /// Messages to delete: all but the newest `keep`, and never the newest message
    /// that carries the menu keyboard (deleting it can hide the menu).
    pub fn old_msgs(&self, chat_id: i64, keep: usize) -> Result<Vec<i64>> {
        let c = self.lock();
        let mut st = c.prepare(
            "SELECT msg_id FROM (
                 SELECT msg_id FROM chat_log WHERE chat_id=?1 ORDER BY msg_id DESC LIMIT 100 OFFSET ?2
             )
             WHERE msg_id <> coalesce((SELECT max(msg_id) FROM chat_log WHERE chat_id=?1 AND menu=1), -1)
             ORDER BY msg_id DESC",
        )?;
        let rows = st.query_map(params![chat_id, keep as i64], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn forget_msgs(&self, chat_id: i64, ids: &[i64]) -> Result<()> {
        let mut c = self.lock();
        let tx = c.transaction()?;
        for id in ids {
            tx.execute("DELETE FROM chat_log WHERE chat_id=?1 AND msg_id=?2", params![chat_id, id])?;
        }
        tx.commit()?;
        Ok(())
    }

    // ---- users ----

    pub fn touch_user(&self, id: i64, chat_id: i64, name: &str, now: i64) -> Result<()> {
        self.lock().execute(
            "INSERT INTO users(id,chat_id,name,created_at,last_seen) VALUES(?1,?2,?3,?4,?4)
             ON CONFLICT(id) DO UPDATE SET chat_id=excluded.chat_id, name=excluded.name, last_seen=excluded.last_seen",
            params![id, chat_id, name, now],
        )?;
        Ok(())
    }

    pub fn user_exists(&self, id: i64) -> Result<bool> {
        Ok(self.lock().query_row("SELECT 1 FROM users WHERE id=?1", [id], |_| Ok(())).optional()?.is_some())
    }

    pub fn user_count(&self) -> Result<i64> {
        Ok(self.lock().query_row("SELECT count(*) FROM users", [], |r| r.get(0))?)
    }

    pub fn users(&self) -> Result<Vec<User>> {
        let c = self.lock();
        let mut st = c.prepare("SELECT id, chat_id FROM users ORDER BY id")?;
        let rows = st.query_map([], |r| Ok(User { id: r.get(0)?, chat_id: r.get(1)? }))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn open_item_count(&self, user_id: i64) -> Result<i64> {
        Ok(self.lock().query_row(
            "SELECT count(*) FROM items WHERE user_id=?1 AND status NOT IN ('done','trash')",
            [user_id],
            |r| r.get(0),
        )?)
    }

    // ---- capture ----

    /// Saves a new Inbox item AND advances the Telegram offset in ONE transaction:
    /// either both happen or neither, so a message is never lost or doubled.
    pub fn capture(
        &self,
        user: (i64, i64, &str),
        text: &str,
        tg_msg_id: i64,
        now: i64,
        next_offset: i64,
    ) -> Result<Capture> {
        let (user_id, chat_id, name) = user;
        let mut c = self.lock();
        let tx = c.transaction()?;
        tx.execute(
            "INSERT INTO users(id,chat_id,name,created_at,last_seen) VALUES(?1,?2,?3,?4,?4)
             ON CONFLICT(id) DO UPDATE SET chat_id=excluded.chat_id, name=excluded.name, last_seen=excluded.last_seen",
            params![user_id, chat_id, name, now],
        )?;
        let inserted = tx.execute(
            "INSERT INTO items(user_id,text,status,tg_msg_id,created_at,updated_at,status_at)
             VALUES(?1,?2,'inbox',?3,?4,?4,?4) ON CONFLICT DO NOTHING",
            params![user_id, text, tg_msg_id, now],
        )?;
        let res = if inserted == 1 {
            Capture::Saved(tx.last_insert_rowid())
        } else {
            let id = tx.query_row(
                "SELECT id FROM items WHERE user_id=?1 AND tg_msg_id=?2",
                params![user_id, tg_msg_id],
                |r| r.get(0),
            )?;
            Capture::Duplicate(id)
        };
        tx.execute(
            "INSERT INTO meta(key,value) VALUES('tg_offset',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [next_offset.to_string()],
        )?;
        tx.commit()?;
        Ok(res)
    }

    // ---- reading lists ----

    pub fn item(&self, user_id: i64, id: i64) -> Result<Option<Item>> {
        Ok(self
            .lock()
            .query_row(
                &format!("SELECT {ITEM_COLS} FROM items WHERE id=?1 AND user_id=?2"),
                params![id, user_id],
                item_from_row,
            )
            .optional()?)
    }

    /// First item of a list with id > `after`. Lists are walked in capture order.
    pub fn next_in(&self, user_id: i64, status: Status, after: i64) -> Result<Option<Item>> {
        Ok(self
            .lock()
            .query_row(
                &format!(
                    "SELECT {ITEM_COLS} FROM items WHERE user_id=?1 AND status=?2 AND id>?3 ORDER BY id LIMIT 1"
                ),
                params![user_id, status.as_str(), after],
                item_from_row,
            )
            .optional()?)
    }

    /// Items of a list with id >= `from` (used for "N left").
    pub fn count_from(&self, user_id: i64, status: Status, from: i64) -> Result<i64> {
        Ok(self.lock().query_row(
            "SELECT count(*) FROM items WHERE user_id=?1 AND status=?2 AND id>=?3",
            params![user_id, status.as_str(), from],
            |r| r.get(0),
        )?)
    }

    /// Now = dated items due today or earlier (oldest first), then Next.
    pub fn now_items(&self, user_id: i64, today: NaiveDate, limit: usize) -> Result<Vec<Item>> {
        let c = self.lock();
        let mut st = c.prepare(&format!(
            "SELECT {ITEM_COLS} FROM items
             WHERE user_id=?1 AND ((status='scheduled' AND due<=?2) OR status='next')
             ORDER BY CASE status WHEN 'scheduled' THEN 0 ELSE 1 END, due, id
             LIMIT ?3"
        ))?;
        let rows = st.query_map(params![user_id, gtd::fmt_date(today), limit as i64], item_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn stale_waiting(&self, user_id: i64, before: i64) -> Result<Vec<Item>> {
        let c = self.lock();
        let mut st = c.prepare(&format!(
            "SELECT {ITEM_COLS} FROM items WHERE user_id=?1 AND status='waiting' AND status_at<?2 ORDER BY id LIMIT 20"
        ))?;
        let rows = st.query_map(params![user_id, before], item_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Per-list counts; `user_id = None` for the whole database.
    pub fn counts(&self, user_id: Option<i64>, today: NaiveDate) -> Result<Counts> {
        let c = self.lock();
        let mut st = c.prepare(
            "SELECT status, count(*), sum(CASE WHEN due<=?2 THEN 1 ELSE 0 END)
             FROM items WHERE (?1 IS NULL OR user_id=?1) GROUP BY status",
        )?;
        let mut counts = Counts::default();
        let mut rows = st.query(params![user_id, gtd::fmt_date(today)])?;
        while let Some(r) = rows.next()? {
            let s: String = r.get(0)?;
            let n: i64 = r.get(1)?;
            let due: Option<i64> = r.get(2)?;
            match Status::parse(&s) {
                Some(Status::Inbox) => counts.inbox = n,
                Some(Status::Next) => counts.next = n,
                Some(Status::Waiting) => counts.waiting = n,
                Some(Status::Scheduled) => {
                    counts.scheduled = n;
                    counts.due = due.unwrap_or(0);
                }
                Some(Status::Someday) => counts.someday = n,
                Some(Status::Done) => counts.done = n,
                Some(Status::Trash) => counts.trash = n,
                None => {}
            }
        }
        Ok(counts)
    }

    // ---- changing items ----

    /// Moves an item to an undated list (Next, Waiting, Someday, Trash, Inbox).
    pub fn move_to(&self, user_id: i64, id: i64, status: Status, now: i64) -> Result<bool> {
        let n = self.lock().execute(
            "UPDATE items SET status=?1, due=NULL, recur=NULL, status_at=?2, updated_at=?2
             WHERE id=?3 AND user_id=?4",
            params![status.as_str(), now, id, user_id],
        )?;
        Ok(n == 1)
    }

    pub fn schedule(
        &self,
        user_id: i64,
        id: i64,
        due: NaiveDate,
        recur: Option<Recur>,
        now: i64,
    ) -> Result<bool> {
        let n = self.lock().execute(
            "UPDATE items SET status='scheduled', due=?1, recur=?2, status_at=?3, updated_at=?3
             WHERE id=?4 AND user_id=?5",
            params![gtd::fmt_date(due), recur.map(Recur::as_str), now, id, user_id],
        )?;
        Ok(n == 1)
    }

    /// Marks done. A repeating item is logged and moved to its next date instead.
    pub fn complete(&self, user_id: i64, id: i64, today: NaiveDate, now: i64) -> Result<Option<Completed>> {
        let mut c = self.lock();
        let tx = c.transaction()?;
        let item = tx
            .query_row(
                &format!("SELECT {ITEM_COLS} FROM items WHERE id=?1 AND user_id=?2"),
                params![id, user_id],
                item_from_row,
            )
            .optional()?;
        let Some(item) = item else { return Ok(None) };
        tx.execute(
            "INSERT INTO done_log(item_id,user_id,due,done_at) VALUES(?1,?2,?3,?4)",
            params![id, user_id, item.due.map(gtd::fmt_date), now],
        )?;
        let res = match (item.recur, item.due) {
            (Some(r), Some(due)) => {
                let next = gtd::next_due(due, r, today);
                tx.execute(
                    "UPDATE items SET status='scheduled', due=?1, updated_at=?2, status_at=?2 WHERE id=?3",
                    params![gtd::fmt_date(next), now, id],
                )?;
                Completed::Rescheduled(next)
            }
            _ => {
                tx.execute(
                    "UPDATE items SET status='done', status_at=?1, updated_at=?1 WHERE id=?2",
                    params![now, id],
                )?;
                Completed::Done
            }
        };
        tx.commit()?;
        Ok(Some(res))
    }

    /// Physically removes old trash (and old done items if `done_before` is set).
    pub fn purge(&self, trash_before: i64, done_before: Option<i64>) -> Result<usize> {
        let c = self.lock();
        let mut n = c.execute("DELETE FROM items WHERE status='trash' AND status_at<?1", [trash_before])?;
        if let Some(t) = done_before {
            n +=
                c.execute("DELETE FROM items WHERE status='done' AND recur IS NULL AND status_at<?1", [t])?;
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> (tempfile::TempDir, Db) {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.db"), "FULL").unwrap();
        (dir, db)
    }

    fn day(s: &str) -> NaiveDate {
        gtd::parse_date(s).unwrap()
    }

    #[test]
    fn capture_is_idempotent_and_moves_offset() {
        let (_d, db) = db();
        let r1 = db.capture((1, 1, "a"), "buy milk", 10, 100, 501).unwrap();
        let r2 = db.capture((1, 1, "a"), "buy milk", 10, 101, 502).unwrap();
        let Capture::Saved(id) = r1 else { panic!() };
        assert_eq!(r2, Capture::Duplicate(id));
        assert_eq!(db.offset().unwrap(), 502);
        assert_eq!(db.counts(Some(1), day("2026-12-06")).unwrap().inbox, 1);
    }

    #[test]
    fn users_are_isolated() {
        let (_d, db) = db();
        let Capture::Saved(id) = db.capture((1, 1, "a"), "mine", 1, 1, 1).unwrap() else { panic!() };
        db.capture((2, 2, "b"), "theirs", 1, 1, 2).unwrap();
        assert!(db.item(2, id).unwrap().is_none());
        assert!(!db.move_to(2, id, Status::Trash, 5).unwrap());
        assert_eq!(db.item(1, id).unwrap().unwrap().status, Status::Inbox);
    }

    #[test]
    fn now_list_and_repeat() {
        let (_d, db) = db();
        let today = day("2026-12-06");
        let mut ids = vec![];
        for (i, t) in ["a", "b", "c"].iter().enumerate() {
            let Capture::Saved(id) = db.capture((1, 1, ""), t, i as i64, 1, 1).unwrap() else { panic!() };
            ids.push(id);
        }
        db.move_to(1, ids[0], Status::Next, 2).unwrap();
        db.schedule(1, ids[1], day("2026-12-05"), Some(Recur::Weekly), 2).unwrap();
        db.schedule(1, ids[2], day("2026-12-09"), None, 2).unwrap();
        let now: Vec<i64> = db.now_items(1, today, 10).unwrap().iter().map(|i| i.id).collect();
        assert_eq!(now, vec![ids[1], ids[0]]);
        assert_eq!(
            db.complete(1, ids[1], today, 3).unwrap(),
            Some(Completed::Rescheduled(day("2026-12-12")))
        );
        assert_eq!(db.complete(1, ids[0], today, 3).unwrap(), Some(Completed::Done));
        assert!(db.now_items(1, today, 10).unwrap().is_empty());
        let c = db.counts(Some(1), today).unwrap();
        assert_eq!((c.scheduled, c.due, c.done), (2, 0, 1));
    }

    #[test]
    fn chat_cleanup_keeps_last_and_menu() {
        let (_d, db) = db();
        db.log_msg(1, 10, true, 0).unwrap(); // menu message
        for id in 11..=17 {
            db.log_msg(1, id, false, 0).unwrap();
        }
        db.log_msg(2, 99, false, 0).unwrap(); // other chat untouched
        let old = db.old_msgs(1, 5).unwrap();
        assert_eq!(old, vec![12, 11]);
        db.forget_msgs(1, &old).unwrap();
        assert!(db.old_msgs(1, 5).unwrap().is_empty());
        db.log_msg(1, 18, true, 0).unwrap(); // newer menu: 10 may go now
        assert_eq!(db.old_msgs(1, 5).unwrap(), vec![13, 10]);
    }

    #[test]
    fn purge_only_old_trash() {
        let (_d, db) = db();
        let Capture::Saved(a) = db.capture((1, 1, ""), "a", 1, 1, 1).unwrap() else { panic!() };
        let Capture::Saved(b) = db.capture((1, 1, ""), "b", 2, 1, 1).unwrap() else { panic!() };
        db.move_to(1, a, Status::Trash, 10).unwrap();
        db.move_to(1, b, Status::Trash, 100).unwrap();
        assert_eq!(db.purge(50, None).unwrap(), 1);
        assert!(db.item(1, a).unwrap().is_none());
        assert!(db.item(1, b).unwrap().is_some());
    }
}
