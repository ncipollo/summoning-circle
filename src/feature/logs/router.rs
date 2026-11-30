//! Captures a child's output through a pipe and routes it into its log files, so files can
//! change while the child keeps running.
//!
//! The pipe dies with the supervisor, so a child that outlives it gets a broken pipe on its
//! next write. That suits shell processes, which the next supervisor stops and relaunches.
//! Daemons are adopted instead, so they write to a file directly.

use std::io::{self, PipeReader, PipeWriter, Read};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use anyhow::{Context as _, Result};
use chrono::Local;
use tokio::sync::oneshot;
use tokio::time;
use tracing::warn;

use super::writer::DailyWriter;
use super::{MAX_LOG_BYTES, RotatingLog};

const BUFFER_BYTES: usize = 64 * 1024;

/// The routers started for one process, one per launch.
#[derive(Default)]
pub struct Routers {
    /// Each resolves once its router has written everything and stopped.
    unfinished: Mutex<Vec<oneshot::Receiver<()>>>,
}

impl Routers {
    /// Starts a router into `log` and returns the pipe feeding it. It runs until every copy of
    /// the returned writer is closed, including those inherited by child processes.
    ///
    /// Reading happens on its own thread so a busy runtime can't stall the child.
    pub fn start(&self, log: RotatingLog) -> Result<PipeWriter> {
        let (reader, writer) = io::pipe().context("could not create log pipe")?;
        let (done, finished) = oneshot::channel();
        let name = log.process_name.clone();
        let mut sink = DailyWriter::new(log, MAX_LOG_BYTES);

        thread::Builder::new()
            .name(format!("log-{name}"))
            .spawn(move || {
                route(reader, &name, |output| {
                    sink.write_on(Local::now().date_naive(), output)
                });
                let _ = done.send(());
            })
            .context("could not start log router")?;

        let mut unfinished = self.lock();
        unfinished
            .retain_mut(|router| router.try_recv() == Err(oneshot::error::TryRecvError::Empty));
        unfinished.push(finished);
        Ok(writer)
    }

    /// Waits for routers to write out what's left in their pipes. Gives up after `timeout`,
    /// since a background child can hold a pipe open indefinitely.
    pub async fn drain(&self, timeout: Duration) {
        let routers = std::mem::take(&mut *self.lock());
        let all_finished = async {
            for router in routers {
                let _ = router.await;
            }
        };
        let _ = time::timeout(timeout, all_finished).await;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<oneshot::Receiver<()>>> {
        self.unfinished
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// Passes everything read from `pipe` to `sink`, unchanged, until the pipe closes. A failing
/// sink loses output but never stops the reading: a full pipe would freeze the child.
fn route(mut pipe: PipeReader, name: &str, mut sink: impl FnMut(&[u8]) -> Result<()>) {
    let mut buffer = vec![0; BUFFER_BYTES];
    let mut failing = false;

    loop {
        let length = match pipe.read(&mut buffer) {
            Ok(0) => return,
            Ok(length) => length,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                warn!(name, %error, "could not read process output");
                return;
            }
        };

        let result = sink(&buffer[..length]);
        // Warn when failures start, not for every chunk they cost.
        if let Err(error) = &result
            && !failing
        {
            warn!(
                name,
                error = format!("{error:#}"),
                "discarding process output"
            );
        }
        failing = result.is_err();
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{self, Write as _};
    use std::thread;
    use std::time::Duration;

    use anyhow::bail;
    use tempfile::TempDir;
    use tokio::time::Instant;

    use super::{Routers, route};
    use crate::feature::logs::RotatingLog;

    #[tokio::test]
    async fn writes_everything_sent_through_the_pipe_unchanged() {
        let dir = TempDir::new().expect("temp dir should create");
        let log = RotatingLog::new(dir.path(), "api");
        let routers = Routers::default();

        let mut pipe = routers.start(log.clone()).expect("router should start");
        pipe.write_all(b"partial ").expect("write should succeed");
        pipe.write_all(b"line").expect("write should succeed");
        drop(pipe);
        routers.drain(Duration::from_secs(5)).await;

        assert_eq!(log.read_all(), "partial line");
    }

    #[tokio::test]
    async fn drain_gives_up_while_a_pipe_is_still_open() {
        let dir = TempDir::new().expect("temp dir should create");
        let routers = Routers::default();
        let _pipe = routers
            .start(RotatingLog::new(dir.path(), "api"))
            .expect("router should start");

        let started = Instant::now();
        routers.drain(Duration::from_millis(50)).await;

        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn keeps_reading_when_the_log_cannot_be_written() {
        let dir = TempDir::new().expect("temp dir should create");
        let blocker = dir.path().join("not-a-dir");
        fs::write(&blocker, "").expect("write should succeed");
        let routers = Routers::default();
        let mut pipe = routers
            .start(RotatingLog::new(&blocker, "api"))
            .expect("router should start");

        // Far more than a pipe holds, so this only returns if the router keeps reading.
        let writer = tokio::task::spawn_blocking(move || pipe.write_all(&[b'x'; 4 * 1024 * 1024]));

        tokio::time::timeout(Duration::from_secs(10), writer)
            .await
            .expect("writer should not block")
            .expect("writer should not panic")
            .expect("write should succeed");
        routers.drain(Duration::from_secs(5)).await;
    }

    #[test]
    fn resumes_writing_once_the_sink_recovers() {
        let (reader, mut pipe) = io::pipe().expect("pipe should create");
        let writer = thread::spawn(move || {
            pipe.write_all(&[b'x'; 1024 * 1024])
                .expect("write should succeed");
        });
        let mut calls = 0;
        let mut written = 0;

        route(reader, "api", |output| {
            calls += 1;
            if calls == 1 {
                bail!("disk full");
            }
            written += output.len();
            Ok(())
        });
        writer.join().expect("writer should not panic");

        assert!(written > 0);
    }
}
