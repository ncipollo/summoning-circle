//! Bounds the supervisor's own `agent.out.log` and `agent.err.log`.
//!
//! launchd opens these in append mode and holds on to them, so renaming one would just send
//! further output to the renamed file. Instead their contents are copied into a dated archive
//! and the live file is truncated in place, keeping its newest output. Bytes written between
//! the copy and the truncate are lost, which is acceptable for logs.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result};
use chrono::{Local, NaiveDate};
use tokio::task::JoinHandle;
use tokio::time;
use tracing::warn;

use super::retention;

/// The file stems launchd writes to, as configured in `launchd::agent`.
const LIVE_LOGS: [&str; 2] = ["agent.out", "agent.err"];
const ARCHIVE_DIR_NAME: &str = ".agent-archive";
const CHECK_INTERVAL: Duration = Duration::from_secs(60 * 60);
const LIMITS: Limits = Limits {
    keep: 64 * 1024,
    max: 10 * 1024 * 1024,
};

/// Sizes in bytes.
#[derive(Clone, Copy)]
struct Limits {
    /// How much recent output stays in the live file. A file no bigger than this is left alone.
    keep: u64,
    /// The size at which a live file is rotated again the same day, and the cap on each archive.
    max: u64,
}

/// A running maintenance task, which stops when this is dropped.
pub struct Maintenance(JoinHandle<()>);

impl Drop for Maintenance {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Checks the agent logs under `log_dir` now, then hourly.
pub fn keep_bounded(log_dir: PathBuf) -> Maintenance {
    Maintenance(tokio::spawn(async move {
        let mut interval = time::interval(CHECK_INTERVAL);
        loop {
            interval.tick().await;
            maintain(&log_dir, Local::now().date_naive(), LIMITS);
        }
    }))
}

/// Rotates whichever live logs are due and prunes expired archives. Best effort: failures are
/// logged and skipped.
fn maintain(log_dir: &Path, today: NaiveDate, limits: Limits) {
    let archive_dir = log_dir.join(ARCHIVE_DIR_NAME);

    for stem in LIVE_LOGS {
        let live = log_dir.join(format!("{stem}.log"));
        let archive = archive_dir.join(retention::file_name(stem, today));
        if let Err(error) = rotate_if_due(&live, &archive, limits) {
            warn!(path = %live.display(), error = format!("{error:#}"), "could not rotate agent log");
        }
        if archive_dir.is_dir() {
            retention::prune(&archive_dir, stem, today);
        }
    }
}

/// A live log is due once it outgrows `keep`, if it has no archive yet today or has reached
/// `max`.
fn rotate_if_due(live: &Path, archive: &Path, limits: Limits) -> Result<()> {
    let size = match fs::metadata(live) {
        Ok(metadata) => metadata.len(),
        // Nothing to do when not running under launchd.
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("could not inspect log"),
    };

    if size > limits.keep && (size >= limits.max || !archive.exists()) {
        rotate(live, archive, limits)?;
    }
    Ok(())
}

/// Archives `live`, then truncates it in place. The live file is only touched once its
/// contents are safely archived.
fn rotate(live: &Path, archive: &Path, limits: Limits) -> Result<()> {
    let contents = read_tail(live, limits.max).context("could not read log")?;
    append_capped(archive, &contents, limits.max)
        .with_context(|| format!("could not write archive {}", archive.display()))?;
    truncate_to(live, recent_lines(&contents, limits.keep)).context("could not truncate log")
}

/// The newest `limit` bytes of the file at `path`.
fn read_tail(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let start = file.metadata()?.len().saturating_sub(limit);
    file.seek(SeekFrom::Start(start))?;

    let mut contents = Vec::new();
    file.take(limit).read_to_end(&mut contents)?;
    Ok(contents)
}

/// Adds `contents` to the archive, dropping its oldest bytes beyond `max`.
fn append_capped(archive: &Path, contents: &[u8], max: u64) -> io::Result<()> {
    if let Some(parent) = archive.parent() {
        fs::create_dir_all(parent)?;
    }

    let mut combined = match fs::read(archive) {
        Ok(existing) => existing,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error),
    };
    combined.extend_from_slice(contents);
    let excess = combined.len().saturating_sub(max as usize);
    fs::write(archive, &combined[excess..])
}

/// The last `limit` bytes of `contents`, starting on a line boundary where there is one.
fn recent_lines(contents: &[u8], limit: u64) -> &[u8] {
    let start = contents.len().saturating_sub(limit as usize);
    let tail = &contents[start..];
    if start == 0 || contents[start - 1] == b'\n' {
        return tail;
    }

    tail.iter()
        .position(|&byte| byte == b'\n')
        .map_or(tail, |newline| &tail[newline + 1..])
}

/// Replaces the file's contents without replacing the file, so launchd's handle stays valid.
fn truncate_to(path: &Path, contents: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().append(true).open(path)?;
    file.set_len(0)?;
    file.write_all(contents)
}

#[cfg(test)]
mod tests {
    use std::fs::{self, OpenOptions};
    use std::io::Write as _;
    use std::path::Path;
    use std::time::Duration;

    use chrono::NaiveDate;
    use tempfile::TempDir;

    use super::{LIMITS, Limits, keep_bounded, maintain, recent_lines};

    const SMALL: Limits = Limits { keep: 8, max: 32 };

    fn date(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 3, day).expect("date should be valid")
    }

    fn read(dir: &TempDir, path: &str) -> String {
        fs::read_to_string(dir.path().join(path)).expect("file should exist")
    }

    fn write(path: &Path, contents: &str) {
        fs::write(path, contents).expect("write should succeed");
    }

    #[test]
    fn archives_a_large_log_and_keeps_its_recent_lines() {
        let dir = TempDir::new().expect("temp dir should create");
        write(&dir.path().join("agent.out.log"), "one\ntwo\nthree\n");
        write(&dir.path().join("agent.err.log"), "four\nfive\nsix\n");

        maintain(dir.path(), date(10), SMALL);

        assert_eq!(read(&dir, "agent.out.log"), "three\n");
        assert_eq!(read(&dir, "agent.err.log"), "six\n");
        assert_eq!(
            read(&dir, ".agent-archive/agent.out.2026-03-10.log"),
            "one\ntwo\nthree\n"
        );
        assert_eq!(
            read(&dir, ".agent-archive/agent.err.2026-03-10.log"),
            "four\nfive\nsix\n"
        );
    }

    #[test]
    fn leaves_a_small_log_alone() {
        let dir = TempDir::new().expect("temp dir should create");
        write(&dir.path().join("agent.out.log"), "tiny\n");

        maintain(dir.path(), date(10), SMALL);

        assert_eq!(read(&dir, "agent.out.log"), "tiny\n");
        assert!(!dir.path().join(".agent-archive").exists());
    }

    #[test]
    fn rotates_once_a_day_until_the_log_reaches_the_max_size() {
        let dir = TempDir::new().expect("temp dir should create");
        let live = dir.path().join("agent.out.log");
        write(&live, "first rotation\n");
        maintain(dir.path(), date(10), SMALL);

        write(&live, "under the max\n");
        maintain(dir.path(), date(10), SMALL);
        assert_eq!(read(&dir, "agent.out.log"), "under the max\n");

        write(&live, "this line is well past the max size\n");
        maintain(dir.path(), date(10), SMALL);
        assert_eq!(read(&dir, "agent.out.log"), "");
    }

    #[test]
    fn rotates_again_the_next_day() {
        let dir = TempDir::new().expect("temp dir should create");
        let live = dir.path().join("agent.out.log");
        write(&live, "first day\n");
        maintain(dir.path(), date(10), SMALL);

        write(&live, "second day\n");
        maintain(dir.path(), date(11), SMALL);

        assert_eq!(
            read(&dir, ".agent-archive/agent.out.2026-03-11.log"),
            "second day\n"
        );
    }

    #[test]
    fn caps_each_archive_at_the_newest_max_bytes() {
        let dir = TempDir::new().expect("temp dir should create");
        let live = dir.path().join("agent.out.log");

        for letter in ["a", "b"] {
            write(&live, &letter.repeat(40));
            maintain(dir.path(), date(10), SMALL);
        }

        let archive = read(&dir, ".agent-archive/agent.out.2026-03-10.log");
        assert_eq!(archive.len(), 32);
        assert!(archive.ends_with('b'));
    }

    #[test]
    fn prunes_expired_archives_even_when_nothing_is_due() {
        let dir = TempDir::new().expect("temp dir should create");
        let archive_dir = dir.path().join(".agent-archive");
        fs::create_dir(&archive_dir).expect("dir should create");
        write(&archive_dir.join("agent.out.2026-03-01.log"), "old");
        write(&archive_dir.join("agent.err.2026-03-09.log"), "new");

        maintain(dir.path(), date(10), SMALL);

        assert!(!archive_dir.join("agent.out.2026-03-01.log").exists());
        assert!(archive_dir.join("agent.err.2026-03-09.log").exists());
    }

    #[test]
    fn leaves_the_live_log_alone_when_it_cannot_be_archived() {
        let dir = TempDir::new().expect("temp dir should create");
        write(&dir.path().join(".agent-archive"), "not a directory");
        write(&dir.path().join("agent.out.log"), "keep all of this\n");

        maintain(dir.path(), date(10), SMALL);

        assert_eq!(read(&dir, "agent.out.log"), "keep all of this\n");
    }

    #[test]
    fn an_open_append_handle_keeps_writing_to_the_live_file() {
        let dir = TempDir::new().expect("temp dir should create");
        let mut launchd = OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.path().join("agent.out.log"))
            .expect("log should open");
        launchd
            .write_all(b"one\ntwo\nthree\n")
            .expect("write should succeed");

        maintain(dir.path(), date(10), SMALL);
        launchd.write_all(b"four\n").expect("write should succeed");

        assert_eq!(read(&dir, "agent.out.log"), "three\nfour\n");
    }

    #[test]
    fn recent_lines_keeps_a_partial_line_when_there_is_no_boundary() {
        assert_eq!(recent_lines(b"abcdefgh", 4), b"efgh");
        assert_eq!(recent_lines(b"ab\ncd\n", 3), b"cd\n");
        assert_eq!(recent_lines(b"ab", 4), b"ab");
    }

    #[tokio::test]
    async fn keep_bounded_checks_immediately() {
        let dir = TempDir::new().expect("temp dir should create");
        let live = dir.path().join("agent.out.log");
        let oversized = "line\n".repeat(LIMITS.keep as usize);
        write(&live, &oversized);

        let _maintenance = keep_bounded(dir.path().to_path_buf());
        tokio::time::sleep(Duration::from_millis(500)).await;

        let size = fs::metadata(&live).expect("log should exist").len();
        assert!(size <= LIMITS.keep, "live log is still {size} bytes");
    }
}
