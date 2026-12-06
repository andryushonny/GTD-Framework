//! Logging: daily-rotated file + terminal, independent levels.

use std::io::IsTerminal;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer, Registry, fmt};

use crate::config::LogCfg;

static LOG_CONTENT: AtomicBool = AtomicBool::new(false);

/// Text for logs: the real text only when `logging.log_content` is on.
pub fn redact(text: &str) -> String {
    if LOG_CONTENT.load(Ordering::Relaxed) {
        text.to_string()
    } else {
        format!("<{} chars>", text.chars().count())
    }
}

/// Keep the returned guard alive for the whole run: it flushes the file log.
pub fn init(cfg: &LogCfg, logs_dir: Option<&Path>) -> Result<Option<WorkerGuard>> {
    LOG_CONTENT.store(cfg.log_content, Ordering::Relaxed);
    let file_filter = EnvFilter::try_new(&cfg.level).context("logging.level")?;
    let console_filter = EnvFilter::try_new(&cfg.console_level).context("logging.console_level")?;
    let json = cfg.format == "json";

    let mut layers: Vec<Box<dyn Layer<Registry> + Send + Sync>> = Vec::new();
    let mut guard = None;

    if let (true, Some(dir)) = (cfg.to_file, logs_dir) {
        let appender = RollingFileAppender::builder()
            .rotation(Rotation::DAILY)
            .filename_prefix("gtd")
            .filename_suffix("log")
            .max_log_files(cfg.retention_days.max(1))
            .build(dir)
            .with_context(|| format!("cannot open log dir {}", dir.display()))?;
        let (writer, g) = tracing_appender::non_blocking(appender);
        guard = Some(g);
        let layer = fmt::layer().with_ansi(false).with_writer(writer);
        layers.push(if json {
            layer.json().with_filter(file_filter).boxed()
        } else {
            layer.with_filter(file_filter).boxed()
        });
    }

    let ansi = std::io::stderr().is_terminal();
    let layer = fmt::layer().with_ansi(ansi).with_target(false).with_writer(std::io::stderr);
    layers.push(if json {
        layer.json().with_filter(console_filter).boxed()
    } else {
        layer.with_filter(console_filter).boxed()
    });

    tracing_subscriber::registry().with(layers).try_init().context("logger already initialised")?;

    std::panic::set_hook(Box::new(|info| {
        tracing::error!(target: "panic", "{info}");
        eprintln!("panic: {info}");
    }));
    Ok(guard)
}
