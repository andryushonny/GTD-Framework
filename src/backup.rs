//! Snapshots, rotation, restore, and the single-instance lock.

use std::collections::HashSet;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::Utc;

use crate::config::Paths;
use crate::db::Db;

const PREFIX: &str = "gtd-";
const SUFFIX: &str = ".db";

/// Holds an exclusive OS lock on `gtd.lock` while alive: two bots (or a bot and
/// `gtd restore`) can never write the same data folder at once.
pub struct InstanceLock {
    _file: File,
}

impl InstanceLock {
    pub fn acquire(path: &Path) -> Result<Self> {
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
            .with_context(|| format!("cannot open {}", path.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(Self { _file: file }),
            Err(fs::TryLockError::WouldBlock) => {
                bail!("another gtd is already running on {}", path.parent().unwrap_or(path).display())
            }
            Err(fs::TryLockError::Error(e)) => Err(e).context("cannot lock data folder"),
        }
    }

    /// True if a running bot holds the lock.
    pub fn is_held(path: &Path) -> bool {
        path.exists() && Self::acquire(path).is_err()
    }
}

/// Verifies a database file: opens it read-only and runs integrity_check.
pub fn verify(path: &Path) -> Result<()> {
    let db = Db::open_readonly(path)?;
    db.integrity_check().with_context(|| format!("{} is corrupted", path.display()))
}

fn snapshot_name(tag: &str) -> String {
    format!("{PREFIX}{}{tag}{SUFFIX}", Utc::now().format("%Y%m%d-%H%M%S-%3f"))
}

/// Writes a verified snapshot to `dest` (must not exist yet).
pub fn snapshot_to(db: &Db, dest: &Path) -> Result<()> {
    if dest.exists() {
        bail!("{} already exists", dest.display());
    }
    let tmp = dest.with_extension("partial");
    let _ = fs::remove_file(&tmp);
    db.vacuum_into(&tmp).context("VACUUM INTO failed")?;
    verify(&tmp)?;
    fs::rename(&tmp, dest)?;
    Ok(())
}

/// Snapshot into backups/, then rotate. Returns the new file.
pub fn run(db: &Db, paths: &Paths, keep_last: usize, keep_daily: usize) -> Result<PathBuf> {
    fs::create_dir_all(&paths.backups)?;
    let dest = paths.backups.join(snapshot_name(""));
    snapshot_to(db, &dest)?;
    let removed = rotate(&paths.backups, keep_last, keep_daily)?;
    db.meta_set("backup_last", &Utc::now().timestamp().to_string())?;
    tracing::info!(file = %dest.display(), removed, "backup done");
    Ok(dest)
}

/// Snapshot files in `dir`, newest first.
pub fn list(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> = match fs::read_dir(dir) {
        Ok(rd) => rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(PREFIX) && n.ends_with(SUFFIX))
            })
            .collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
        Err(e) => return Err(e.into()),
    };
    // Names start with a sortable UTC timestamp.
    files.sort();
    files.reverse();
    Ok(files)
}

/// Keeps the newest `keep_last` snapshots plus the newest one of each of the
/// last `keep_daily` days. Pre-restore snapshots are never deleted.
pub fn rotate(dir: &Path, keep_last: usize, keep_daily: usize) -> Result<usize> {
    let files: Vec<PathBuf> =
        list(dir)?.into_iter().filter(|p| !p.to_string_lossy().contains("pre-restore")).collect();
    let mut keep: HashSet<&PathBuf> = files.iter().take(keep_last.max(1)).collect();
    let mut days = HashSet::new();
    for f in &files {
        let name = f.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let day = name.get(PREFIX.len()..PREFIX.len() + 8).unwrap_or_default().to_string();
        if days.len() < keep_daily && days.insert(day) {
            keep.insert(f);
        }
    }
    let mut removed = 0;
    for f in &files {
        if !keep.contains(f) {
            fs::remove_file(f).with_context(|| format!("cannot remove {}", f.display()))?;
            removed += 1;
        }
    }
    Ok(removed)
}

/// Replaces the live database with `src`. The bot must be stopped.
/// The current database is saved to backups/ first, so a restore can be undone.
pub fn restore(paths: &Paths, src: &Path, synchronous: &str) -> Result<Option<PathBuf>> {
    let _lock = InstanceLock::acquire(&paths.lock).context("stop the bot before restoring")?;
    verify(src)?;
    fs::create_dir_all(&paths.backups)?;
    let mut saved = None;
    if paths.db.exists() {
        let cur = Db::open(&paths.db, synchronous)?;
        let dest = paths.backups.join(snapshot_name("-pre-restore"));
        snapshot_to(&cur, &dest)?;
        drop(cur);
        saved = Some(dest);
    }
    let tmp = paths.db.with_extension("restore");
    fs::copy(src, &tmp).with_context(|| format!("cannot copy {}", src.display()))?;
    // Write access is required to flush on Windows.
    File::options().write(true).open(&tmp)?.sync_all()?;
    // A stale WAL from the old database must never be replayed onto the new one.
    for ext in ["db-wal", "db-shm"] {
        let p = paths.db.with_extension(ext);
        if p.exists() {
            fs::remove_file(&p)?;
        }
    }
    fs::rename(&tmp, &paths.db)?;
    // Open once: migrates an older snapshot to the current schema.
    Db::open(&paths.db, synchronous)?.integrity_check()?;
    Ok(saved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_keeps_recent_and_daily() {
        let dir = tempfile::tempdir().unwrap();
        let names = [
            "gtd-20261201-010000.db",
            "gtd-20261202-010000.db",
            "gtd-20261203-010000.db",
            "gtd-20261203-070000.db",
            "gtd-20261204-010000.db",
            "gtd-20261204-070000.db",
            "gtd-20261201-000000-pre-restore.db",
        ];
        for n in names {
            fs::write(dir.path().join(n), b"x").unwrap();
        }
        // newest 2 + newest per day for 3 days
        let removed = rotate(dir.path(), 2, 3).unwrap();
        let left: Vec<String> = list(dir.path())
            .unwrap()
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into())
            .collect();
        assert_eq!(removed, 2);
        assert_eq!(
            left,
            vec![
                "gtd-20261204-070000.db",
                "gtd-20261204-010000.db",
                "gtd-20261203-070000.db",
                "gtd-20261202-010000.db",
                "gtd-20261201-000000-pre-restore.db",
            ]
        );
    }

    #[test]
    fn snapshot_restore_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path(), Path::new("data"));
        paths.create_dirs().unwrap();
        let db = Db::open(&paths.db, "FULL").unwrap();
        db.capture((1, 1, ""), "keep me", 1, 1, 2).unwrap();
        let snap = run(&db, &paths, 5, 5).unwrap();
        db.capture((1, 1, ""), "after backup", 2, 1, 3).unwrap();
        drop(db);
        let saved = restore(&paths, &snap, "FULL").unwrap();
        assert!(saved.is_some());
        let db = Db::open(&paths.db, "FULL").unwrap();
        let day = crate::gtd::parse_date("2026-01-01").unwrap();
        assert_eq!(db.counts(Some(1), day).unwrap().inbox, 1);
    }

    #[test]
    fn lock_is_exclusive() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("gtd.lock");
        let l = InstanceLock::acquire(&p).unwrap();
        assert!(InstanceLock::acquire(&p).is_err());
        assert!(InstanceLock::is_held(&p));
        drop(l);
        assert!(!InstanceLock::is_held(&p));
    }
}
