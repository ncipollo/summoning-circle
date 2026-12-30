//! Finds a process's current log file. Nothing here creates files or directories.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context as _, Result, bail};

use super::{RotatingLog, retention};
use crate::feature::config;
use crate::feature::config::process::ProcessKind;

/// Which file a process's newest output is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    /// Daemons write to the live `<name>.log`.
    Live,
    /// Shell output is captured into dated files.
    Dated,
}

/// The logs of one process.
#[derive(Debug)]
pub struct Source {
    log: RotatingLog,
    layout: Layout,
}

impl Source {
    /// Looks `name` up in the config. A process that isn't there (or a config that can't be
    /// read) may still have logs, so its layout is then taken from what is on disk.
    pub fn find(config_path: &Path, log_dir: &Path, name: &str) -> Result<Self> {
        ensure_plain_name(name)?;
        let log = RotatingLog::new(log_dir, name);
        let configured = configured_layout(config_path, name);
        let layout = configured.unwrap_or_else(|| layout_on_disk(&log));
        let source = Self { log, layout };

        if source.current().is_none() {
            match configured {
                Some(_) => bail!("no logs yet for '{name}'"),
                None => bail!("no process named '{name}' and no logs for it"),
            }
        }
        Ok(source)
    }

    /// The file holding the newest output, if there is one right now.
    pub fn current(&self) -> Option<PathBuf> {
        match self.layout {
            Layout::Live => Some(self.log.live_path()).filter(|path| path.is_file()),
            Layout::Dated => newest_dated(&self.log),
        }
    }

    /// The newest archive of a live log, which holds its output just after a rotation.
    pub(super) fn archive(&self) -> Option<PathBuf> {
        match self.layout {
            Layout::Live => newest_dated(&self.log),
            Layout::Dated => None,
        }
    }
}

/// Writes the path of the current log, and nothing else, to `out`.
pub fn print_path(source: &Source, out: &mut impl Write) -> Result<()> {
    let path = source.current().context("the log file is gone")?;
    match writeln!(out, "{}", path.display()) {
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => {
            Err(error).context("could not write the path")
        }
        _ => Ok(()),
    }
}

/// Rejects names that would reach outside the process's own directory.
fn ensure_plain_name(name: &str) -> Result<()> {
    let reserved = matches!(name, "" | "." | ".." | ".agent-archive");
    if reserved || name.contains('/') {
        bail!("'{name}' is not a process name");
    }
    Ok(())
}

fn configured_layout(config_path: &Path, name: &str) -> Option<Layout> {
    let config = config::load(config_path).ok()?;
    let entry = config.processes.iter().find(|entry| entry.name == name)?;
    Some(match entry.kind {
        ProcessKind::Shell { .. } => Layout::Dated,
        ProcessKind::Daemon { .. } => Layout::Live,
    })
}

/// The layout of whichever file was modified most recently.
fn layout_on_disk(log: &RotatingLog) -> Layout {
    let live = modified(&log.live_path());
    let dated = newest_dated(log).and_then(|path| modified(&path));

    if live.is_some() && live >= dated {
        Layout::Live
    } else {
        Layout::Dated
    }
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|data| data.modified()).ok()
}

/// The file for the latest date. A full file (`.1.log`) is older than the same day's `.log`.
fn newest_dated(log: &RotatingLog) -> Option<PathBuf> {
    fs::read_dir(&log.dir)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let date = retention::file_date(&name, &log.process_name)?;
            let still_open = entry.path() == log.dated_path(date);
            Some((date, still_open, entry.path()))
        })
        .max()
        .map(|(_, _, path)| path)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use tempfile::TempDir;

    use super::{Source, print_path};

    const CONFIG: &str = r#"
        [[process]]
        name = "api"
        type = "shell"
        command = "true"

        [[process]]
        name = "db"
        type = "daemon"
        start = "true"
        stop = "true"
        status = "true"
    "#;

    fn setup(files: &[&str]) -> TempDir {
        let dir = TempDir::new().expect("temp dir should create");
        fs::write(dir.path().join("config.toml"), CONFIG).expect("config should write");
        for file in files {
            let path = dir.path().join("logs").join(file);
            fs::create_dir_all(path.parent().expect("has a parent")).expect("dir should create");
            fs::write(path, "line\n").expect("log should write");
        }
        dir
    }

    fn find(dir: &Path, name: &str) -> anyhow::Result<Source> {
        Source::find(&dir.join("config.toml"), &dir.join("logs"), name)
    }

    fn current_name(dir: &TempDir, name: &str) -> String {
        let path = find(dir.path(), name)
            .expect("source should be found")
            .current()
            .expect("a log should exist");
        path.file_name()
            .expect("has a name")
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn a_shell_process_resolves_to_its_newest_dated_file() {
        let dir = setup(&[
            "api/api.2026-01-01.log",
            "api/api.2026-01-02.1.log",
            "api/api.2026-01-02.log",
            "api/api.log",
        ]);

        assert_eq!(current_name(&dir, "api"), "api.2026-01-02.log");
    }

    #[test]
    fn a_full_file_is_used_when_it_is_all_there_is_for_the_newest_date() {
        let dir = setup(&["api/api.2026-01-01.log", "api/api.2026-01-02.1.log"]);

        assert_eq!(current_name(&dir, "api"), "api.2026-01-02.1.log");
    }

    #[test]
    fn a_daemon_resolves_to_its_live_file() {
        let dir = setup(&["db/db.log", "db/db.2026-01-02.log"]);

        assert_eq!(current_name(&dir, "db"), "db.log");
    }

    #[test]
    fn a_removed_process_is_resolved_from_disk() {
        let dir = setup(&["old/old.2026-01-02.log"]);

        assert_eq!(current_name(&dir, "old"), "old.2026-01-02.log");
    }

    #[test]
    fn a_configured_process_without_logs_is_an_error_and_creates_nothing() {
        let dir = setup(&[]);

        let error = find(dir.path(), "api").expect_err("there is no log");

        assert_eq!(error.to_string(), "no logs yet for 'api'");
        assert!(!dir.path().join("logs").exists());
    }

    #[test]
    fn an_unknown_name_is_an_error() {
        let dir = setup(&[]);

        let error = find(dir.path(), "nope").expect_err("unknown name");

        assert!(error.to_string().contains("no process named 'nope'"));
    }

    #[test]
    fn names_that_escape_the_log_dir_are_rejected() {
        let dir = setup(&[]);

        for name in ["", ".", "..", "a/b", ".agent-archive"] {
            let error = find(dir.path(), name).expect_err("name should be rejected");
            assert!(error.to_string().contains("is not a process name"));
        }
    }

    #[test]
    fn print_path_writes_only_the_path() {
        let dir = setup(&["db/db.log"]);
        let mut out = Vec::new();

        print_path(&find(dir.path(), "db").expect("found"), &mut out).expect("should print");

        let expected = format!("{}\n", dir.path().join("logs/db/db.log").display());
        assert_eq!(out, expected.into_bytes());
    }
}
