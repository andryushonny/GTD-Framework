//! config.yaml + .env loading and validation.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::{NaiveTime, Weekday};
use chrono_tz::Tz;
use serde::Deserialize;

pub const EXAMPLE_CONFIG: &str = include_str!("../config.example.yaml");
pub const EXAMPLE_ENV: &str = include_str!("../.env.example");
pub const TOKEN_VAR: &str = "TELEGRAM_BOT_TOKEN";

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub bot: BotCfg,
    pub gtd: GtdCfg,
    pub limits: LimitsCfg,
    pub storage: StorageCfg,
    pub backup: BackupCfg,
    pub logging: LogCfg,
    pub console: ConsoleCfg,
    pub network: NetCfg,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BotCfg {
    pub timezone: String,
    pub poll_timeout_sec: u32,
    pub admin_user_ids: Vec<i64>,
}

impl Default for BotCfg {
    fn default() -> Self {
        Self { timezone: "UTC".into(), poll_timeout_sec: 25, admin_user_ids: vec![] }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GtdCfg {
    pub keep_chat_messages: usize,
    pub morning_digest: Option<String>,
    pub weekly_review_day: String,
    pub weekly_review_time: Option<String>,
    pub waiting_followup_days: u32,
    pub trash_retention_days: u32,
    pub done_retention_days: u32,
    pub now_list_limit: usize,
}

impl Default for GtdCfg {
    fn default() -> Self {
        Self {
            keep_chat_messages: 10,
            morning_digest: Some("08:30".into()),
            weekly_review_day: "sun".into(),
            weekly_review_time: Some("18:00".into()),
            waiting_followup_days: 7,
            trash_retention_days: 30,
            done_retention_days: 0,
            now_list_limit: 30,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LimitsCfg {
    pub max_text_len: usize,
    pub max_msgs_per_minute: u32,
    pub max_users: u32,
    pub max_items_per_user: u32,
}

impl Default for LimitsCfg {
    fn default() -> Self {
        Self { max_text_len: 4096, max_msgs_per_minute: 30, max_users: 0, max_items_per_user: 10_000 }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StorageCfg {
    pub data_dir: PathBuf,
    pub synchronous: String,
}

impl Default for StorageCfg {
    fn default() -> Self {
        Self { data_dir: "gtd-data".into(), synchronous: "FULL".into() }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BackupCfg {
    pub interval_hours: u32,
    pub on_startup: bool,
    pub on_shutdown: bool,
    pub keep_last: usize,
    pub keep_daily: usize,
    pub send_to_admins: String,
}

impl Default for BackupCfg {
    fn default() -> Self {
        Self {
            interval_hours: 6,
            on_startup: true,
            on_shutdown: true,
            keep_last: 8,
            keep_daily: 14,
            send_to_admins: "daily".into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LogCfg {
    pub level: String,
    pub console_level: String,
    pub to_file: bool,
    pub format: String,
    pub retention_days: usize,
    pub log_content: bool,
}

impl Default for LogCfg {
    fn default() -> Self {
        Self {
            level: "info".into(),
            console_level: "warn".into(),
            to_file: true,
            format: "pretty".into(),
            retention_days: 14,
            log_content: false,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ConsoleCfg {
    pub status_line: bool,
    pub refresh_sec: u64,
}

impl Default for ConsoleCfg {
    fn default() -> Self {
        Self { status_line: true, refresh_sec: 5 }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NetCfg {
    pub proxy: Option<String>,
    pub api_url: Option<String>,
    pub retry_backoff_max_sec: u64,
}

impl Default for NetCfg {
    fn default() -> Self {
        Self { proxy: None, api_url: None, retry_backoff_max_sec: 60 }
    }
}

/// How often admins get a backup file in Telegram.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendBackups {
    Off,
    Daily,
    Weekly,
}

/// Parsed, validated settings derived from [`Config`].
#[derive(Debug, Clone)]
pub struct Settings {
    pub cfg: Config,
    pub tz: Tz,
    pub digest_at: Option<NaiveTime>,
    pub review_day: Weekday,
    pub review_at: Option<NaiveTime>,
    pub send_backups: SendBackups,
    pub paths: Paths,
}

/// All filesystem locations. Everything is under `data_dir`.
#[derive(Debug, Clone)]
pub struct Paths {
    pub base_dir: PathBuf,
    pub data_dir: PathBuf,
    pub db: PathBuf,
    pub backups: PathBuf,
    pub logs: PathBuf,
    pub lock: PathBuf,
}

impl Paths {
    pub fn new(base_dir: &Path, data_dir: &Path) -> Self {
        let data_dir = if data_dir.is_absolute() { data_dir.to_path_buf() } else { base_dir.join(data_dir) };
        Self {
            base_dir: base_dir.to_path_buf(),
            db: data_dir.join("gtd.db"),
            backups: data_dir.join("backups"),
            logs: data_dir.join("logs"),
            lock: data_dir.join("gtd.lock"),
            data_dir,
        }
    }

    pub fn create_dirs(&self) -> Result<()> {
        for d in [&self.data_dir, &self.backups, &self.logs] {
            std::fs::create_dir_all(d).with_context(|| format!("cannot create {}", d.display()))?;
        }
        Ok(())
    }
}

fn parse_time(field: &str, v: &Option<String>) -> Result<Option<NaiveTime>> {
    match v.as_deref().map(str::trim) {
        None | Some("") | Some("off") | Some("null") => Ok(None),
        Some(s) => NaiveTime::parse_from_str(s, "%H:%M")
            .map(Some)
            .with_context(|| format!("{field}: expected HH:MM, got {s:?}")),
    }
}

impl Settings {
    /// Loads `config_path` (must exist) and the `.env` next to it.
    pub fn load(config_path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(config_path).with_context(|| {
            format!("cannot read {} (run `gtd init` to create it)", config_path.display())
        })?;
        let cfg: Config = if text.trim().is_empty() {
            Config::default()
        } else {
            serde_yaml::from_str(&text).with_context(|| format!("invalid {}", config_path.display()))?
        };
        let base_dir = config_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .to_path_buf();
        let env_path = base_dir.join(".env");
        if env_path.exists() {
            dotenvy::from_path(&env_path).with_context(|| format!("invalid {}", env_path.display()))?;
        }
        Self::from_config(cfg, &base_dir)
    }

    pub fn from_config(cfg: Config, base_dir: &Path) -> Result<Self> {
        let tz: Tz = cfg
            .bot
            .timezone
            .parse()
            .map_err(|_| anyhow::anyhow!("bot.timezone: unknown time zone {:?}", cfg.bot.timezone))?;
        if !(1..=50).contains(&cfg.bot.poll_timeout_sec) {
            bail!("bot.poll_timeout_sec must be 1..50");
        }
        let digest_at = parse_time("gtd.morning_digest", &cfg.gtd.morning_digest)?;
        let review_at = parse_time("gtd.weekly_review_time", &cfg.gtd.weekly_review_time)?;
        let review_day: Weekday = cfg
            .gtd
            .weekly_review_day
            .parse()
            .map_err(|_| anyhow::anyhow!("gtd.weekly_review_day: expected mon..sun"))?;
        if cfg.gtd.now_list_limit == 0 || cfg.gtd.now_list_limit > 90 {
            bail!("gtd.now_list_limit must be 1..90");
        }
        if cfg.limits.max_text_len == 0 {
            bail!("limits.max_text_len must be > 0");
        }
        match cfg.storage.synchronous.to_ascii_uppercase().as_str() {
            "FULL" | "NORMAL" | "EXTRA" => {}
            other => bail!("storage.synchronous: expected FULL|NORMAL|EXTRA, got {other:?}"),
        }
        let send_backups = match cfg.backup.send_to_admins.to_ascii_lowercase().as_str() {
            "off" | "false" | "no" => SendBackups::Off,
            "daily" => SendBackups::Daily,
            "weekly" => SendBackups::Weekly,
            other => bail!("backup.send_to_admins: expected off|daily|weekly, got {other:?}"),
        };
        if cfg.backup.keep_last == 0 {
            bail!("backup.keep_last must be >= 1");
        }
        match cfg.logging.format.as_str() {
            "pretty" | "json" => {}
            other => bail!("logging.format: expected pretty|json, got {other:?}"),
        }
        if cfg.console.refresh_sec == 0 {
            bail!("console.refresh_sec must be >= 1");
        }
        if let Some(p) = &cfg.network.proxy {
            reqwest::Proxy::all(p).with_context(|| format!("network.proxy: invalid URL {p:?}"))?;
        }
        if let Some(u) = &cfg.network.api_url {
            reqwest::Url::parse(u).with_context(|| format!("network.api_url: invalid URL {u:?}"))?;
        }
        let paths = Paths::new(base_dir, &cfg.storage.data_dir);
        Ok(Self { tz, digest_at, review_day, review_at, send_backups, paths, cfg })
    }

    pub fn token() -> Result<String> {
        let t = std::env::var(TOKEN_VAR).unwrap_or_default();
        let t = t.trim();
        if t.is_empty() {
            bail!("{TOKEN_VAR} is not set. Put it in .env next to config.yaml (see .env.example)");
        }
        Ok(t.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_config_is_valid_and_matches_defaults() {
        let cfg: Config = serde_yaml::from_str(EXAMPLE_CONFIG).unwrap();
        let s = Settings::from_config(cfg.clone(), Path::new("/tmp/x")).unwrap();
        assert_eq!(s.paths.db, Path::new("/tmp/x/gtd-data/gtd.db"));
        let d = Config::default();
        assert_eq!(cfg.bot.poll_timeout_sec, d.bot.poll_timeout_sec);
        assert_eq!(cfg.gtd.morning_digest, d.gtd.morning_digest);
        assert_eq!(cfg.limits.max_items_per_user, d.limits.max_items_per_user);
        assert_eq!(cfg.backup.keep_daily, d.backup.keep_daily);
        assert_eq!(cfg.logging.retention_days, d.logging.retention_days);
    }

    #[test]
    fn rejects_unknown_keys_and_bad_values() {
        assert!(serde_yaml::from_str::<Config>("bot:\n  tokn: x\n").is_err());
        let cfg: Config = serde_yaml::from_str("bot:\n  timezone: Mars/Base\n").unwrap();
        assert!(Settings::from_config(cfg, Path::new(".")).is_err());
        let cfg: Config = serde_yaml::from_str("gtd:\n  morning_digest: '25:00'\n").unwrap();
        assert!(Settings::from_config(cfg, Path::new(".")).is_err());
    }
}
