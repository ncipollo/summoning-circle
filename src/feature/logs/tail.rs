//! Prints the end of a log, byte for byte so color survives, and optionally follows it.

use std::fs::File;
use std::io::{self, Read as _, Seek as _, SeekFrom, Write};
use std::path::Path;

use anyhow::{Context as _, Result};
use tokio::signal;

use super::follow::Follower;
use super::locate::Source;

const BLOCK_BYTES: u64 = 64 * 1024;
/// Ends any color left open by where the output was cut.
const RESET: &[u8] = b"\x1b[0m";

#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// How many lines of existing output to show.
    pub lines: usize,
    pub follow: bool,
    /// Whether the output is a terminal, which needs its colors reset afterwards.
    pub terminal: bool,
}

pub async fn run(source: Source, options: Options, out: &mut impl Write) -> Result<()> {
    let result = show(source, options, out).await;
    let reset = if options.terminal {
        out.write_all(RESET).and_then(|()| out.flush())
    } else {
        Ok(())
    };

    ignore_closed_output(result.and_then(|()| reset.context("could not reset colors")))
}

async fn show(source: Source, options: Options, out: &mut impl Write) -> Result<()> {
    let path = source.current().context("the log file is gone")?;
    let file = print_end(&source, &path, options.lines, out)?;
    out.flush()?;

    if !options.follow {
        return Ok(());
    }

    let follower = Follower::new(source, file)?;
    if options.terminal {
        // Interrupting is how following ends, so catch it to leave the terminal clean.
        tokio::select! {
            result = follower.run(out) => result,
            signal = signal::ctrl_c() => signal.context("could not wait for Ctrl-C"),
        }
    } else {
        follower.run(out).await
    }
}

/// Prints the last `lines` of the log at `path`, returning it positioned after what was
/// printed. A live log that was just rotated is empty, so its archive is shown instead.
fn print_end(source: &Source, path: &Path, lines: usize, out: &mut impl Write) -> Result<File> {
    let mut file = open(path)?;

    let archive = match file.metadata()?.len() {
        0 => source.archive(),
        _ => None,
    };
    match archive {
        Some(archive) => print_lines(&mut open(&archive)?, lines, out)?,
        None => print_lines(&mut file, lines, out)?,
    }

    Ok(file)
}

fn open(path: &Path) -> Result<File> {
    File::open(path).with_context(|| format!("could not open log at {}", path.display()))
}

fn print_lines(file: &mut File, lines: usize, out: &mut impl Write) -> Result<()> {
    let end = file.metadata()?.len();
    let start = start_of_last_lines(file, end, lines).context("could not read log")?;
    file.seek(SeekFrom::Start(start))?;
    io::copy(&mut file.take(end - start), out)?;
    Ok(())
}

/// The offset at which the last `lines` lines of the first `end` bytes begin. Reads backwards
/// in blocks, so a large file isn't read in full.
fn start_of_last_lines(file: &mut File, end: u64, lines: usize) -> io::Result<u64> {
    if lines == 0 {
        return Ok(end);
    }

    let mut block = Vec::new();
    let mut remaining = lines;
    let mut block_end = end;
    while block_end > 0 {
        let block_start = block_end.saturating_sub(BLOCK_BYTES);
        block.resize((block_end - block_start) as usize, 0);
        file.seek(SeekFrom::Start(block_start))?;
        file.read_exact(&mut block)?;

        for (index, &byte) in block.iter().enumerate().rev() {
            let offset = block_start + index as u64;
            // The newline ending the file doesn't start another line.
            if byte == b'\n' && offset + 1 != end {
                remaining -= 1;
                if remaining == 0 {
                    return Ok(offset + 1);
                }
            }
        }
        block_end = block_start;
    }
    Ok(0)
}

/// A reader such as `head` closing the pipe is a normal way to finish.
fn ignore_closed_output(result: Result<()>) -> Result<()> {
    match result {
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|error| error.kind() == io::ErrorKind::BrokenPipe) =>
        {
            Ok(())
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{self, Write};

    use tempfile::TempDir;

    use super::{BLOCK_BYTES, Options, run};
    use crate::feature::logs::locate::Source;

    const OPTIONS: Options = Options {
        lines: 2,
        follow: false,
        terminal: false,
    };

    /// A process with no config entry, so its layout comes from the files.
    fn source(files: &[(&str, &[u8])]) -> (TempDir, Source) {
        let dir = TempDir::new().expect("temp dir should create");
        fs::create_dir_all(dir.path().join("api")).expect("dir should create");
        for (name, contents) in files {
            fs::write(dir.path().join("api").join(name), contents).expect("log should write");
        }
        let source = Source::find(&dir.path().join("none.toml"), dir.path(), "api")
            .expect("source should be found");
        (dir, source)
    }

    async fn output(contents: &[u8], options: Options) -> Vec<u8> {
        let (_dir, source) = source(&[("api.2026-01-01.log", contents)]);
        let mut out = Vec::new();
        run(source, options, &mut out).await.expect("should tail");
        out
    }

    #[tokio::test]
    async fn prints_the_last_lines() {
        assert_eq!(output(b"a\nb\nc\n", OPTIONS).await, b"b\nc\n");
    }

    #[tokio::test]
    async fn keeps_an_unfinished_last_line() {
        assert_eq!(output(b"a\nb\nc", OPTIONS).await, b"b\nc");
    }

    #[tokio::test]
    async fn prints_a_short_log_in_full() {
        assert_eq!(output(b"a\n", OPTIONS).await, b"a\n");
    }

    #[tokio::test]
    async fn prints_nothing_when_asked_for_no_lines() {
        let options = Options {
            lines: 0,
            ..OPTIONS
        };

        assert_eq!(output(b"a\n", options).await, b"");
    }

    #[tokio::test]
    async fn finds_lines_longer_than_a_read_block() {
        let long = "x".repeat(BLOCK_BYTES as usize * 2);
        let contents = format!("first\n{long}\nlast\n");

        let out = output(contents.as_bytes(), OPTIONS).await;

        assert_eq!(out, format!("{long}\nlast\n").into_bytes());
    }

    #[tokio::test]
    async fn passes_color_and_invalid_utf8_through() {
        let contents = b"\x1b[31mred \xff\x1b[0m\n";

        assert_eq!(output(contents, OPTIONS).await, contents);
    }

    #[tokio::test]
    async fn resets_color_on_a_terminal() {
        let options = Options {
            terminal: true,
            ..OPTIONS
        };

        assert_eq!(
            output(b"\x1b[31mred\n", options).await,
            b"\x1b[31mred\n\x1b[0m"
        );
    }

    #[tokio::test]
    async fn an_empty_live_log_falls_back_to_its_archive() {
        let (dir, _) = source(&[("api.2026-01-01.log", b"old\n"), ("api.log", b"")]);
        let config = dir.path().join("config.toml");
        fs::write(
            &config,
            "[[process]]\nname = \"api\"\ntype = \"daemon\"\n\
             start = \"true\"\nstop = \"true\"\nstatus = \"true\"\n",
        )
        .expect("config should write");
        let source = Source::find(&config, dir.path(), "api").expect("found");
        let mut out = Vec::new();

        run(source, OPTIONS, &mut out).await.expect("should tail");

        assert_eq!(out, b"old\n");
    }

    struct ClosedPipe;

    impl Write for ClosedPipe {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_closed_output_is_not_an_error() {
        let (_dir, source) = source(&[("api.2026-01-01.log", b"a\n")]);

        run(source, OPTIONS, &mut ClosedPipe)
            .await
            .expect("a closed pipe should end quietly");
    }
}
