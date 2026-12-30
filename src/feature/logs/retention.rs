//! Naming and age-based pruning of date-stamped log files.

use std::fs;
use std::path::Path;

use chrono::NaiveDate;
use tracing::warn;

/// Files dated more than this many days before today are deleted.
const RETENTION_DAYS: i64 = 7;
const DATE_FORMAT: &str = "%Y-%m-%d";

/// The name of the log file for `prefix` on `date`: `<prefix>.YYYY-MM-DD.log`.
pub fn file_name(prefix: &str, date: NaiveDate) -> String {
    format!("{prefix}.{}.log", date.format(DATE_FORMAT))
}

/// The name a day's file takes once it fills up: `<prefix>.YYYY-MM-DD.1.log`.
pub fn full_file_name(prefix: &str, date: NaiveDate) -> String {
    format!("{prefix}.{}.1.log", date.format(DATE_FORMAT))
}

/// Deletes the expired files in `dir` named by `file_name` or `full_file_name` for `prefix`.
/// Anything else is left alone. Best effort: failures are logged and skipped, since log
/// housekeeping must never stop the caller from logging.
pub fn prune(dir: &Path, prefix: &str, today: NaiveDate) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            warn!(dir = %dir.display(), %error, "could not list logs to prune");
            return;
        }
    };

    for entry in entries.flatten() {
        let name = entry.file_name();
        let expired = name
            .to_str()
            .and_then(|name| file_date(name, prefix))
            .is_some_and(|date| (today - date).num_days() > RETENTION_DAYS);

        if expired && let Err(error) = fs::remove_file(entry.path()) {
            warn!(path = %entry.path().display(), %error, "could not prune old log");
        }
    }
}

pub(super) fn file_date(name: &str, prefix: &str) -> Option<NaiveDate> {
    let stamp = name
        .strip_prefix(prefix)?
        .strip_prefix('.')?
        .strip_suffix(".log")?;
    let stamp = stamp.strip_suffix(".1").unwrap_or(stamp);
    let date = NaiveDate::parse_from_str(stamp, DATE_FORMAT).ok()?;
    // Parsing is lenient about padding, so require one of the exact forms produced above.
    (file_name(prefix, date) == name || full_file_name(prefix, date) == name).then_some(date)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use chrono::NaiveDate;
    use tempfile::TempDir;

    use super::{file_name, prune};

    fn today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 3, 10).expect("date should be valid")
    }

    fn touch(dir: &TempDir, name: &str) {
        fs::write(dir.path().join(name), "").expect("write should succeed");
    }

    #[test]
    fn formats_a_zero_padded_name() {
        assert_eq!(file_name("api", today()), "api.2026-03-10.log");
    }

    #[test]
    fn keeps_seven_days_old_and_deletes_eight() {
        let dir = TempDir::new().expect("temp dir should create");
        touch(&dir, "api.2026-03-03.log");
        touch(&dir, "api.2026-03-02.log");

        prune(dir.path(), "api", today());

        assert!(dir.path().join("api.2026-03-03.log").exists());
        assert!(!dir.path().join("api.2026-03-02.log").exists());
    }

    #[test]
    fn deletes_expired_full_files() {
        let dir = TempDir::new().expect("temp dir should create");
        touch(&dir, "api.2026-03-02.1.log");

        prune(dir.path(), "api", today());

        assert!(!dir.path().join("api.2026-03-02.1.log").exists());
    }

    #[test]
    fn leaves_files_that_do_not_match_the_pattern() {
        let dir = TempDir::new().expect("temp dir should create");
        let unrelated = [
            "api.log",
            "api.2020-1-1.log",
            "api.2020-01-01.2.log",
            "api.2020-13-01.log",
            "api.2020-01-01.txt",
            "apiary.2020-01-01.log",
            "api.extra.2020-01-01.log",
        ];
        for name in unrelated {
            touch(&dir, name);
        }

        prune(dir.path(), "api", today());

        for name in unrelated {
            assert!(dir.path().join(name).exists(), "{name} should be kept");
        }
    }

    #[test]
    fn skips_an_entry_it_cannot_delete() {
        let dir = TempDir::new().expect("temp dir should create");
        // `remove_file` fails on a directory.
        fs::create_dir(dir.path().join("api.2020-01-01.log")).expect("dir should create");
        touch(&dir, "api.2020-01-02.log");

        prune(dir.path(), "api", today());

        assert!(!dir.path().join("api.2020-01-02.log").exists());
    }

    #[test]
    fn tolerates_a_missing_directory() {
        let dir = TempDir::new().expect("temp dir should create");

        prune(&dir.path().join("missing"), "api", today());
    }
}
