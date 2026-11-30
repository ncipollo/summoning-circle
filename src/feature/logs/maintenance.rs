//! Periodic upkeep of everything under the log directory.
//!
//! launchd holds the supervisor's `agent.out.log` and `agent.err.log` open, and daemons hold
//! their live `<name>/<name>.log` open, so both are rotated by copy and truncate. Expired
//! files are pruned for every process, including ones that are quiet or no longer configured.
//! All of this works from what is on disk, so it carries on across supervisor restarts.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{Local, NaiveDate};
use tokio::task::JoinHandle;
use tokio::time;
use tracing::warn;

use super::truncate::{self, Limits};
use super::{MAX_LOG_BYTES, RotatingLog, retention};

/// The file stems launchd writes to, as configured in `launchd::agent`.
const AGENT_LOGS: [&str; 2] = ["agent.out", "agent.err"];
const AGENT_ARCHIVE_DIR_NAME: &str = ".agent-archive";
const CHECK_INTERVAL: Duration = Duration::from_secs(60 * 60);
const AGENT_LIMITS: Limits = Limits {
    keep: 64 * 1024,
    max: MAX_LOG_BYTES,
};
/// Nothing is kept back, so a quiet daemon's output still moves into dated files and expires.
const DAEMON_LIMITS: Limits = Limits {
    keep: 0,
    max: MAX_LOG_BYTES,
};

/// A running maintenance task, which stops when this is dropped.
pub struct Maintenance(JoinHandle<()>);

impl Drop for Maintenance {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Checks the logs under `log_dir` now, then hourly.
pub fn keep_bounded(log_dir: PathBuf) -> Maintenance {
    Maintenance(tokio::spawn(async move {
        let mut interval = time::interval(CHECK_INTERVAL);
        loop {
            interval.tick().await;
            maintain(&log_dir, Local::now().date_naive());
        }
    }))
}

/// Best effort: failures are logged and skipped.
fn maintain(log_dir: &Path, today: NaiveDate) {
    maintain_agent_logs(log_dir, today);
    for name in process_names(log_dir) {
        maintain_process_logs(log_dir, &name, today);
    }
}

fn maintain_agent_logs(log_dir: &Path, today: NaiveDate) {
    let archive_dir = log_dir.join(AGENT_ARCHIVE_DIR_NAME);

    for stem in AGENT_LOGS {
        let live = log_dir.join(format!("{stem}.log"));
        let archive = archive_dir.join(retention::file_name(stem, today));
        rotate(&live, &archive, AGENT_LIMITS);
        if archive_dir.is_dir() {
            retention::prune(&archive_dir, stem, today);
        }
    }
}

/// Only daemons have a live log to rotate; every process has dated files to prune.
fn maintain_process_logs(log_dir: &Path, name: &str, today: NaiveDate) {
    let log = RotatingLog::new(log_dir, name);
    rotate(&log.live_path(), &log.dated_path(today), DAEMON_LIMITS);
    retention::prune(&log_dir.join(name), name, today);
}

fn rotate(live: &Path, archive: &Path, limits: Limits) {
    if let Err(error) = truncate::rotate_if_due(live, archive, limits) {
        warn!(path = %live.display(), error = format!("{error:#}"), "could not rotate log");
    }
}

/// The processes with a log directory under `log_dir`.
fn process_names(log_dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(log_dir) else {
        // Nothing has been logged yet.
        return Vec::new();
    };

    entries
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name != AGENT_ARCHIVE_DIR_NAME)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write as _;
    use std::path::Path;
    use std::time::Duration;

    use chrono::NaiveDate;
    use tempfile::TempDir;

    use super::{AGENT_LIMITS, keep_bounded, maintain};
    use crate::feature::logs::RotatingLog;

    fn date(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 3, day).expect("date should be valid")
    }

    fn read(dir: &TempDir, path: &str) -> String {
        fs::read_to_string(dir.path().join(path)).expect("file should exist")
    }

    fn write(path: &Path, contents: &str) {
        fs::create_dir_all(path.parent().expect("path should have a parent"))
            .expect("dir should create");
        fs::write(path, contents).expect("write should succeed");
    }

    #[test]
    fn archives_each_agent_log_and_keeps_recent_output_live() {
        let dir = TempDir::new().expect("temp dir should create");
        let oversized = "line\n".repeat(AGENT_LIMITS.keep as usize);
        write(&dir.path().join("agent.out.log"), &oversized);
        write(&dir.path().join("agent.err.log"), &oversized);

        maintain(dir.path(), date(10));

        for stem in ["agent.out", "agent.err"] {
            let live = read(&dir, &format!("{stem}.log"));
            assert!(!live.is_empty() && live.len() as u64 <= AGENT_LIMITS.keep);
            let archive = read(&dir, &format!(".agent-archive/{stem}.2026-03-10.log"));
            assert_eq!(archive, oversized);
        }
    }

    #[test]
    fn rotates_a_daemon_log_daily_while_the_daemon_keeps_writing() {
        let dir = TempDir::new().expect("temp dir should create");
        let mut daemon = RotatingLog::new(dir.path(), "db")
            .open_live()
            .expect("open should succeed");

        daemon.write_all(b"monday\n").expect("write should succeed");
        maintain(dir.path(), date(10));
        daemon
            .write_all(b"tuesday\n")
            .expect("write should succeed");
        maintain(dir.path(), date(11));
        daemon.write_all(b"later\n").expect("write should succeed");

        assert_eq!(read(&dir, "db/db.2026-03-10.log"), "monday\n");
        assert_eq!(read(&dir, "db/db.2026-03-11.log"), "tuesday\n");
        assert_eq!(read(&dir, "db/db.log"), "later\n");
    }

    #[test]
    fn prunes_every_process_without_touching_live_logs() {
        let dir = TempDir::new().expect("temp dir should create");
        let expired = [
            "api/api.2026-03-01.log",
            "api/api.2026-03-01.1.log",
            ".agent-archive/agent.out.2026-03-01.log",
        ];
        for path in expired {
            write(&dir.path().join(path), "old");
        }
        write(&dir.path().join("api/api.2026-03-09.log"), "new");
        write(&dir.path().join("db/db.log"), "");

        maintain(dir.path(), date(10));

        for path in expired {
            assert!(!dir.path().join(path).exists(), "{path} should be pruned");
        }
        assert!(dir.path().join("api/api.2026-03-09.log").exists());
        assert!(dir.path().join("db/db.log").exists());
    }

    #[tokio::test]
    async fn keep_bounded_checks_immediately() {
        let dir = TempDir::new().expect("temp dir should create");
        let live = dir.path().join("agent.out.log");
        write(&live, &"line\n".repeat(AGENT_LIMITS.keep as usize));

        let _maintenance = keep_bounded(dir.path().to_path_buf());
        tokio::time::sleep(Duration::from_millis(500)).await;

        let size = fs::metadata(&live).expect("log should exist").len();
        assert!(size <= AGENT_LIMITS.keep, "live log is still {size} bytes");
    }
}
