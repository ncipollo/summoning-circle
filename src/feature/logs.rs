//! Process logs: where they live, how output reaches them, and how they stay bounded.

mod follow;
pub mod locate;
pub mod maintenance;
mod retention;
pub mod router;
pub mod tail;
mod truncate;
mod writer;

use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use chrono::NaiveDate;

/// The size at which a log file is rotated before the day is over.
const MAX_LOG_BYTES: u64 = 10 * 1024 * 1024;

/// The log files of a single process, kept in their own subdirectory `<log_dir>/<name>/`, so
/// pruning one process can't touch another's logs. Dates are local, so file names match the
/// user's calendar.
#[derive(Debug, Clone)]
pub struct RotatingLog {
    dir: PathBuf,
    process_name: String,
}

impl RotatingLog {
    pub fn new(log_dir: impl AsRef<Path>, process_name: impl Into<String>) -> Self {
        let process_name = process_name.into();
        Self {
            dir: log_dir.as_ref().join(&process_name),
            process_name,
        }
    }

    /// Opens the undated live log, `<name>.log`, for a process that writes to the file itself
    /// and can't be moved to a new one. `maintenance` rotates it in place.
    pub fn open_live(&self) -> Result<File> {
        self.open_append(&self.live_path())
    }

    fn live_path(&self) -> PathBuf {
        self.dir.join(format!("{}.log", self.process_name))
    }

    /// `<name>.YYYY-MM-DD.log`
    fn dated_path(&self, date: NaiveDate) -> PathBuf {
        self.dir
            .join(retention::file_name(&self.process_name, date))
    }

    /// Where a day's file goes when it fills up: `<name>.YYYY-MM-DD.1.log`.
    fn full_path(&self, date: NaiveDate) -> PathBuf {
        self.dir
            .join(retention::full_file_name(&self.process_name, date))
    }

    fn open_append(&self, path: &Path) -> Result<File> {
        fs::create_dir_all(&self.dir)
            .with_context(|| format!("could not create log dir {}", self.dir.display()))?;
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .with_context(|| format!("could not open log file at {}", path.display()))
    }

    /// Reads everything logged, waiting a while for it to match `expected`, since captured
    /// output is written in the background. Spares tests from predicting dated file names.
    #[cfg(test)]
    pub async fn wait_for(&self, expected: &str) -> String {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let contents = self.read_all();
            if contents == expected || tokio::time::Instant::now() >= deadline {
                return contents;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    #[cfg(test)]
    fn read_all(&self) -> String {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return String::new();
        };
        let mut paths: Vec<PathBuf> = entries
            .map(|entry| entry.expect("entry should read").path())
            .collect();
        paths.sort();
        paths
            .iter()
            .map(|path| fs::read_to_string(path).expect("log file should read"))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write as _;

    use tempfile::TempDir;

    use super::RotatingLog;

    #[test]
    fn open_live_appends_to_an_undated_file() {
        let dir = TempDir::new().expect("temp dir should create");
        let log = RotatingLog::new(dir.path(), "db");

        for line in ["one\n", "two\n"] {
            let mut file = log.open_live().expect("open should succeed");
            file.write_all(line.as_bytes())
                .expect("write should succeed");
        }

        let contents =
            fs::read_to_string(dir.path().join("db/db.log")).expect("log file should exist");
        assert_eq!(contents, "one\ntwo\n");
    }

    #[test]
    fn errors_with_the_path_when_the_log_dir_cannot_be_created() {
        let dir = TempDir::new().expect("temp dir should create");
        let blocker = dir.path().join("not-a-dir");
        fs::write(&blocker, "").expect("write should succeed");

        let error = RotatingLog::new(&blocker, "db")
            .open_live()
            .expect_err("open should fail");

        assert!(error.to_string().contains(&blocker.display().to_string()));
    }

    #[test]
    fn errors_with_the_path_when_the_log_file_cannot_be_opened() {
        let dir = TempDir::new().expect("temp dir should create");
        let path = dir.path().join("db/db.log");
        fs::create_dir_all(&path).expect("dir should create");

        let error = RotatingLog::new(dir.path(), "db")
            .open_live()
            .expect_err("open should fail");

        assert!(error.to_string().contains(&path.display().to_string()));
    }
}
