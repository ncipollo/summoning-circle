//! Rotating log files: one date-stamped file per process per day, with bounded retention.

pub mod agent;
mod retention;

use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use chrono::{Local, NaiveDate};

/// The daily log files of a single process, kept in their own subdirectory as
/// `<log_dir>/<name>/<name>.YYYY-MM-DD.log`, so pruning one process can't touch another's logs.
///
/// Rotation happens in `open`: a handle that stays open keeps writing to the file for the day
/// it was opened on.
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

    /// Opens today's log file for appending, creating it as needed, and prunes this process's
    /// expired files. "Today" is the local date, so file names match the user's calendar.
    pub fn open(&self) -> Result<File> {
        self.open_on(Local::now().date_naive())
    }

    fn open_on(&self, today: NaiveDate) -> Result<File> {
        fs::create_dir_all(&self.dir)
            .with_context(|| format!("could not create log dir {}", self.dir.display()))?;

        let path = self
            .dir
            .join(retention::file_name(&self.process_name, today));
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("could not open log file at {}", path.display()))?;

        retention::prune(&self.dir, &self.process_name, today);
        Ok(file)
    }

    /// Everything this process has logged. Spares tests from predicting the dated file name.
    #[cfg(test)]
    pub fn read_all(&self) -> String {
        let mut paths: Vec<PathBuf> = fs::read_dir(&self.dir)
            .expect("log dir should exist")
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

    use chrono::{Local, NaiveDate};
    use tempfile::TempDir;

    use super::RotatingLog;

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).expect("date should be valid")
    }

    #[test]
    fn names_the_file_after_the_process_and_date() {
        let dir = TempDir::new().expect("temp dir should create");
        let log = RotatingLog::new(dir.path(), "api");

        log.open_on(date(2026, 3, 5)).expect("open should succeed");

        assert!(dir.path().join("api/api.2026-03-05.log").exists());
    }

    #[test]
    fn open_uses_the_local_date() {
        let dir = TempDir::new().expect("temp dir should create");
        let log = RotatingLog::new(dir.path(), "api");

        let before = Local::now().date_naive();
        log.open().expect("open should succeed");
        let after = Local::now().date_naive();

        let exists = |day: NaiveDate| dir.path().join(format!("api/api.{day}.log")).exists();
        assert!(exists(before) || exists(after));
    }

    #[test]
    fn appends_to_an_existing_file() {
        let dir = TempDir::new().expect("temp dir should create");
        let log = RotatingLog::new(dir.path(), "api");
        let today = date(2026, 3, 5);

        for line in ["one\n", "two\n"] {
            let mut file = log.open_on(today).expect("open should succeed");
            file.write_all(line.as_bytes())
                .expect("write should succeed");
        }

        let contents = fs::read_to_string(dir.path().join("api/api.2026-03-05.log"))
            .expect("log file should exist");
        assert_eq!(contents, "one\ntwo\n");
    }

    #[test]
    fn starts_a_new_file_each_day_and_prunes_expired_ones() {
        let dir = TempDir::new().expect("temp dir should create");
        let log = RotatingLog::new(dir.path(), "api");

        log.open_on(date(2026, 3, 1)).expect("open should succeed");
        log.open_on(date(2026, 3, 8)).expect("open should succeed");
        assert!(dir.path().join("api/api.2026-03-01.log").exists());

        log.open_on(date(2026, 3, 9)).expect("open should succeed");
        assert!(!dir.path().join("api/api.2026-03-01.log").exists());
        assert!(dir.path().join("api/api.2026-03-08.log").exists());
        assert!(dir.path().join("api/api.2026-03-09.log").exists());
    }

    #[test]
    fn errors_with_the_path_when_the_log_dir_cannot_be_created() {
        let dir = TempDir::new().expect("temp dir should create");
        let blocker = dir.path().join("not-a-dir");
        fs::write(&blocker, "").expect("write should succeed");

        let error = RotatingLog::new(&blocker, "api")
            .open()
            .expect_err("open should fail");

        assert!(error.to_string().contains(&blocker.display().to_string()));
    }

    #[test]
    fn errors_with_the_path_when_the_log_file_cannot_be_opened() {
        let dir = TempDir::new().expect("temp dir should create");
        let path = dir.path().join("api/api.2026-03-05.log");
        fs::create_dir_all(&path).expect("dir should create");

        let error = RotatingLog::new(dir.path(), "api")
            .open_on(date(2026, 3, 5))
            .expect_err("open should fail");

        assert!(error.to_string().contains(&path.display().to_string()));
    }
}
