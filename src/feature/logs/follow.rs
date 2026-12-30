//! Follows a log as it grows, moving with it when the date changes, a full file is set aside,
//! or a live log is truncated.

use std::fs::{self, File};
use std::io::{self, Read as _, Seek as _, SeekFrom, Write};
use std::os::unix::fs::MetadataExt as _;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context as _, Result};
use tokio::time;

use super::locate::Source;

const POLL_INTERVAL: Duration = Duration::from_millis(250);

pub struct Follower {
    source: Source,
    file: File,
    inode: u64,
}

impl Follower {
    /// Continues from `file`'s current position.
    pub fn new(source: Source, file: File) -> Result<Self> {
        let inode = file.metadata().context("could not inspect log")?.ino();
        Ok(Self {
            source,
            file,
            inode,
        })
    }

    /// Copies new output to `out` until writing or reading fails.
    pub async fn run(mut self, out: &mut impl Write) -> Result<()> {
        loop {
            time::sleep(POLL_INTERVAL).await;
            self.poll(out)?;
        }
    }

    fn poll(&mut self, out: &mut impl Write) -> Result<()> {
        // Looked up before draining, so nothing written to the old file is left behind.
        let replacement = self.replacement();
        self.drain(out)?;

        if let Some(path) = replacement
            // The file can be moved again before it is opened; the next poll finds it.
            && let Ok(file) = File::open(&path)
        {
            self.inode = file.metadata().context("could not inspect log")?.ino();
            self.file = file;
            self.drain(out)?;
        }
        out.flush()?;
        Ok(())
    }

    /// The current log, if it is no longer the open file. Compared by inode, since a file
    /// keeps being the same one when renamed.
    fn replacement(&self) -> Option<PathBuf> {
        let path = self.source.current()?;
        let inode = fs::metadata(&path).ok()?.ino();
        (inode != self.inode).then_some(path)
    }

    /// Copies what the open file holds beyond the current position, stopping at its present
    /// length so a fast writer can't keep this from returning.
    fn drain(&mut self, out: &mut impl Write) -> Result<()> {
        let length = self.file.metadata().context("could not inspect log")?.len();
        let mut position = self.file.stream_position()?;
        if length < position {
            position = self.file.seek(SeekFrom::Start(0))?;
        }
        io::copy(&mut (&mut self.file).take(length - position), out)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File, OpenOptions};
    use std::io::{Seek as _, SeekFrom, Write as _};
    use std::path::{Path, PathBuf};

    use tempfile::TempDir;

    use super::Follower;
    use crate::feature::logs::locate::Source;

    /// Follows from the end of `name`, the only log of a process with no config entry.
    fn follow(name: &str) -> (TempDir, PathBuf, Follower) {
        let dir = TempDir::new().expect("temp dir should create");
        let path = dir.path().join("api").join(name);
        fs::create_dir_all(dir.path().join("api")).expect("dir should create");
        fs::write(&path, "seen\n").expect("log should write");

        let source = Source::find(&dir.path().join("none.toml"), dir.path(), "api")
            .expect("source should be found");
        let mut file = File::open(&path).expect("log should open");
        file.seek(SeekFrom::End(0)).expect("should seek");
        let follower = Follower::new(source, file).expect("should follow");
        (dir, path, follower)
    }

    fn append(path: &Path, text: &str) {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut file| file.write_all(text.as_bytes()))
            .expect("should append");
    }

    fn polled(follower: &mut Follower) -> String {
        let mut out = Vec::new();
        follower.poll(&mut out).expect("poll should succeed");
        String::from_utf8(out).expect("test output is UTF-8")
    }

    #[test]
    fn prints_only_what_is_new() {
        let (_dir, path, mut follower) = follow("api.2026-01-01.log");

        append(&path, "new\n");

        assert_eq!(polled(&mut follower), "new\n");
        assert_eq!(polled(&mut follower), "");
    }

    #[test]
    fn moves_to_the_next_days_file_after_finishing_the_old_one() {
        let (_dir, path, mut follower) = follow("api.2026-01-01.log");

        append(&path, "last\n");
        append(&path.with_file_name("api.2026-01-02.log"), "first\n");

        assert_eq!(polled(&mut follower), "last\nfirst\n");
    }

    #[test]
    fn follows_through_a_full_file_being_set_aside() {
        let (_dir, path, mut follower) = follow("api.2026-01-01.log");
        let full = path.with_file_name("api.2026-01-01.1.log");

        append(&path, "last\n");
        fs::rename(&path, &full).expect("should rename");
        assert_eq!(polled(&mut follower), "last\n");
        append(&path, "first\n");

        assert_eq!(polled(&mut follower), "first\n");
    }

    #[test]
    fn starts_over_when_a_live_log_is_truncated() {
        let (_dir, path, mut follower) = follow("api.log");

        fs::write(&path, "a\n").expect("should truncate");

        assert_eq!(polled(&mut follower), "a\n");
    }
}
