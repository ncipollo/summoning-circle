//! Rotation for live logs that something else holds open in append mode.
//!
//! Renaming such a file would just send further output to the renamed file. Instead its
//! contents are copied into a dated archive and the live file is truncated in place. Bytes
//! written between the copy and the truncate are lost.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::Path;

use anyhow::{Context as _, Result};

/// Sizes in bytes.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// How much recent output stays in the live file. A file no bigger than this is left alone.
    pub keep: u64,
    /// The size at which a live file is rotated again the same day, and the cap on each archive.
    pub max: u64,
}

/// Rotates `live` into `archive` if it is due: it has outgrown `keep`, and either has no
/// archive yet today or has reached `max`. A missing live log is not an error.
pub fn rotate_if_due(live: &Path, archive: &Path, limits: Limits) -> Result<()> {
    let size = match fs::metadata(live) {
        Ok(metadata) => metadata.len(),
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
    use std::path::{Path, PathBuf};

    use tempfile::TempDir;

    use super::{Limits, recent_lines, rotate_if_due};

    const SMALL: Limits = Limits { keep: 8, max: 32 };

    fn paths(dir: &TempDir) -> (PathBuf, PathBuf) {
        (dir.path().join("live.log"), dir.path().join("old/day.log"))
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).expect("file should exist")
    }

    fn rotate_after_writing(live: &Path, archive: &Path, contents: &str) {
        fs::write(live, contents).expect("write should succeed");
        rotate_if_due(live, archive, SMALL).expect("rotation should succeed");
    }

    #[test]
    fn archives_a_large_log_and_keeps_its_recent_lines() {
        let dir = TempDir::new().expect("temp dir should create");
        let (live, archive) = paths(&dir);

        rotate_after_writing(&live, &archive, "one\ntwo\nthree\n");

        assert_eq!(read(&live), "three\n");
        assert_eq!(read(&archive), "one\ntwo\nthree\n");
    }

    #[test]
    fn leaves_a_small_log_alone() {
        let dir = TempDir::new().expect("temp dir should create");
        let (live, archive) = paths(&dir);

        rotate_after_writing(&live, &archive, "tiny\n");

        assert_eq!(read(&live), "tiny\n");
        assert!(!archive.exists());
    }

    #[test]
    fn rotates_once_per_archive_until_the_log_reaches_the_max_size() {
        let dir = TempDir::new().expect("temp dir should create");
        let (live, archive) = paths(&dir);
        rotate_after_writing(&live, &archive, "first rotation\n");

        rotate_after_writing(&live, &archive, "under the max\n");
        assert_eq!(read(&live), "under the max\n");

        rotate_after_writing(&live, &archive, "this line is well past the max size\n");
        assert_eq!(read(&live), "");
    }

    #[test]
    fn caps_the_archive_at_the_newest_max_bytes() {
        let dir = TempDir::new().expect("temp dir should create");
        let (live, archive) = paths(&dir);

        rotate_after_writing(&live, &archive, &"a".repeat(40));
        rotate_after_writing(&live, &archive, &"b".repeat(40));

        let contents = read(&archive);
        assert_eq!(contents.len(), 32);
        assert!(contents.ends_with('b'));
    }

    #[test]
    fn leaves_the_live_log_alone_when_it_cannot_be_archived() {
        let dir = TempDir::new().expect("temp dir should create");
        let (live, archive) = paths(&dir);
        fs::write(dir.path().join("old"), "not a directory").expect("write should succeed");
        fs::write(&live, "keep all of this\n").expect("write should succeed");

        rotate_if_due(&live, &archive, SMALL).expect_err("rotation should fail");

        assert_eq!(read(&live), "keep all of this\n");
    }

    #[test]
    fn an_open_append_handle_keeps_writing_to_the_live_file() {
        let dir = TempDir::new().expect("temp dir should create");
        let (live, archive) = paths(&dir);
        let mut writer = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&live)
            .expect("log should open");
        writer
            .write_all(b"one\ntwo\nthree\n")
            .expect("write should succeed");

        rotate_if_due(&live, &archive, SMALL).expect("rotation should succeed");
        writer.write_all(b"four\n").expect("write should succeed");

        assert_eq!(read(&live), "three\nfour\n");
    }

    #[test]
    fn recent_lines_keeps_a_partial_line_when_there_is_no_boundary() {
        assert_eq!(recent_lines(b"abcdefgh", 4), b"efgh");
        assert_eq!(recent_lines(b"ab\ncd\n", 3), b"cd\n");
        assert_eq!(recent_lines(b"ab", 4), b"ab");
        assert_eq!(recent_lines(b"ab\ncd", 0), b"");
    }
}
