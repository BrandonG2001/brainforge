//! Logging to a daily rolling file in the platform data directory.
//!
//! The level defaults to `warn,brainforge=info` and can be changed with the `RUST_LOG` environment
//! variable, e.g. `RUST_LOG=brainforge=debug`.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use directories::ProjectDirs;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{Builder, Rotation};
use tracing_subscriber::EnvFilter;

use crate::app::APP_NAME;

/// Log files are named `brainforge.<date>.log`.
const LOG_FILE_PREFIX: &str = "brainforge";

/// Used when `RUST_LOG` is unset: BrainForge's own `info` lines, only warnings from
/// dependencies (wgpu and winit are very chatty at `info`).
const DEFAULT_LOG_FILTER: &str = "warn,brainforge=info";

/// Number of daily log files kept before the oldest is deleted.
const MAX_LOG_FILES: usize = 7;

/// Platform log directory, e.g. `%LOCALAPPDATA%\BrainForge\data\logs` on Windows or
/// `~/.local/share/brainforge/logs` on Linux.
///
/// # Returns
///
/// The directory log files are written to
///
/// # Errors
///
/// Returns an error if the user's home directory cannot be determined.
pub fn default_log_dir() -> Result<PathBuf> {
    ProjectDirs::from("", "", APP_NAME)
        .map(|dirs| dirs.data_local_dir().join("logs"))
        .context("could not determine the user's home directory")
}

/// Install the global logger, writing to `log_dir` on a background thread.
///
/// # Arguments
///
/// * `log_dir` - Directory for log files; created if missing
///
/// # Returns
///
/// A guard that flushes pending log lines when dropped; keep it alive until exit.
///
/// # Errors
///
/// Returns an error if the directory or log file cannot be created, or if a global
/// logger is already installed.
pub fn init(log_dir: &Path) -> Result<WorkerGuard> {
    fs::create_dir_all(log_dir)
        .with_context(|| format!("could not create log directory {}", log_dir.display()))?;
    let appender = Builder::new()
        .rotation(Rotation::DAILY)
        .filename_prefix(LOG_FILE_PREFIX)
        .filename_suffix("log")
        .max_log_files(MAX_LOG_FILES)
        .build(log_dir)
        .context("could not open the log file")?;
    // Writes happen on a worker thread so logging never blocks the UI.
    let (writer, guard) = tracing_appender::non_blocking(appender);
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(DEFAULT_LOG_FILTER));
    tracing_subscriber::fmt()
        .with_writer(writer)
        .with_ansi(false)
        .with_env_filter(filter)
        .try_init()
        .map_err(|error| anyhow!("could not install the logger: {error}"))?;
    Ok(guard)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_log_dir_ends_in_logs() {
        let log_dir = default_log_dir().unwrap();

        assert!(log_dir.ends_with("logs"));
    }

    #[test]
    fn init_writes_log_lines_to_a_file() {
        let log_dir = tempfile::tempdir().unwrap();

        let guard = init(log_dir.path()).unwrap();
        tracing::info!("logging test line");
        drop(guard);

        let log_file = fs::read_dir(log_dir.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        let contents = fs::read_to_string(log_file.path()).unwrap();
        assert!(
            log_file
                .file_name()
                .to_string_lossy()
                .starts_with(LOG_FILE_PREFIX)
        );
        assert!(contents.contains("logging test line"));
    }
}
