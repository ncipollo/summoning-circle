//! Writes captured output into daily files, switching files as the date and size require.

use std::fs;
use std::io::{self, Write as _};
use std::path::Path;

use anyhow::{Context as _, Result};
use chrono::NaiveDate;

use super::{RotatingLog, retention};

/// Appends a process's output to its file for the day. A day's file that fills up is set
/// aside, replacing any earlier one, so a day takes at most about twice `max_bytes`.
///
/// The file is reopened for every write. More than one writer can exist for a process (a
/// background child can outlive a relaunch), and none may hang on to a file another has
/// since set aside.
pub struct DailyWriter {
    log: RotatingLog,
    max_bytes: u64,
    pruned_on: Option<NaiveDate>,
}

impl DailyWriter {
    pub fn new(log: RotatingLog, max_bytes: u64) -> Self {
        Self {
            log,
            max_bytes,
            pruned_on: None,
        }
    }

    pub fn write_on(&mut self, today: NaiveDate, output: &[u8]) -> Result<()> {
        let path = self.log.dated_path(today);
        self.set_aside_if_full(&path, today, output.len() as u64)?;
        self.log
            .open_append(&path)?
            .write_all(output)
            .with_context(|| format!("could not write to {}", path.display()))?;
        self.prune_once_a_day(today);
        Ok(())
    }

    fn set_aside_if_full(&self, path: &Path, today: NaiveDate, incoming: u64) -> Result<()> {
        let size = match fs::metadata(path) {
            Ok(metadata) => metadata.len(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(error).with_context(|| format!("could not inspect {}", path.display()));
            }
        };

        if size > 0 && size + incoming > self.max_bytes {
            fs::rename(path, self.log.full_path(today))
                .with_context(|| format!("could not set aside {}", path.display()))?;
        }
        Ok(())
    }

    fn prune_once_a_day(&mut self, today: NaiveDate) {
        if self.pruned_on != Some(today) {
            retention::prune(&self.log.dir, &self.log.process_name, today);
            self.pruned_on = Some(today);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use chrono::NaiveDate;
    use tempfile::TempDir;

    use super::DailyWriter;
    use crate::feature::logs::RotatingLog;

    fn date(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 3, day).expect("date should be valid")
    }

    fn writer(dir: &TempDir, max_bytes: u64) -> DailyWriter {
        DailyWriter::new(RotatingLog::new(dir.path(), "api"), max_bytes)
    }

    fn read(dir: &TempDir, name: &str) -> String {
        fs::read_to_string(dir.path().join("api").join(name)).expect("log file should exist")
    }

    #[test]
    fn switches_files_when_the_date_changes() {
        let dir = TempDir::new().expect("temp dir should create");
        let mut writer = writer(&dir, 1024);

        for (day, line) in [(1, "one\n"), (1, "two\n"), (2, "three\n")] {
            writer
                .write_on(date(day), line.as_bytes())
                .expect("write should succeed");
        }

        assert_eq!(read(&dir, "api.2026-03-01.log"), "one\ntwo\n");
        assert_eq!(read(&dir, "api.2026-03-02.log"), "three\n");
    }

    #[test]
    fn prunes_expired_files_as_days_pass() {
        let dir = TempDir::new().expect("temp dir should create");
        let mut writer = writer(&dir, 1024);

        writer
            .write_on(date(1), b"old")
            .expect("write should succeed");
        writer
            .write_on(date(8), b"kept")
            .expect("write should succeed");
        assert!(dir.path().join("api/api.2026-03-01.log").exists());
        writer
            .write_on(date(9), b"new")
            .expect("write should succeed");

        assert!(!dir.path().join("api/api.2026-03-01.log").exists());
        assert!(dir.path().join("api/api.2026-03-08.log").exists());
    }

    #[test]
    fn keeps_only_the_latest_full_file_for_a_day() {
        let dir = TempDir::new().expect("temp dir should create");
        let mut writer = writer(&dir, 8);

        for chunk in ["aaaaaa", "bbbbbb", "cccccc"] {
            writer
                .write_on(date(1), chunk.as_bytes())
                .expect("write should succeed");
        }

        assert_eq!(read(&dir, "api.2026-03-01.1.log"), "bbbbbb");
        assert_eq!(read(&dir, "api.2026-03-01.log"), "cccccc");
    }

    #[test]
    fn two_writers_share_the_current_file_after_it_is_set_aside() {
        let dir = TempDir::new().expect("temp dir should create");
        let mut first = writer(&dir, 8);
        let mut second = writer(&dir, 8);

        first
            .write_on(date(1), b"aaaaaa")
            .expect("write should succeed");
        second
            .write_on(date(1), b"bbbb")
            .expect("write should succeed");
        first
            .write_on(date(1), b"cc")
            .expect("write should succeed");

        assert_eq!(read(&dir, "api.2026-03-01.1.log"), "aaaaaa");
        assert_eq!(read(&dir, "api.2026-03-01.log"), "bbbbcc");
    }
}
